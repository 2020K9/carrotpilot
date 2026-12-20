"""Shared helpers for the carrotpilot GitHub Actions watch workflows.

The scripts run inside GitHub Actions with the workflow token (GH_TOKEN) and
the GitHub CLI (`gh`, preinstalled on the runners) so no third-party Python
packages are needed. State is kept as JSON files on the `ci-state` branch so
that the watched branches (especially `rust`) never get state commits.

This module also holds the Discord embed poster (with safe chunking under the
Discord limits: description 4096, embed total 6000, message total 6000, 10
embeds per message) and the deterministic Korean summary engine that turns a
commit (full message + body + changed file list + diff patch) into a readable
Korean detail line with the 7-character SHA, file/module names and the
concrete behaviour change. It runs without any LLM/API key.

Optionally, when SUMMARY_LLM_API_KEY (or OPENAI_API_KEY) is present in the
environment, `llm_polish()` may ask an OpenAI-compatible chat endpoint to
polish a summary line; any failure silently falls back to the deterministic
result so the workflows never depend on it.
"""
from __future__ import annotations

import base64
import json
import os
import re
import subprocess
import time
import urllib.error
import urllib.request
from datetime import datetime, timedelta, timezone

KST = timezone(timedelta(hours=9))

STATE_REPO_DEFAULT = "2020K9/carrotpilot"
STATE_BRANCH = "ci-state"
# Branches that must never be watched (the state branch would otherwise
# report its own state commits forever).
SKIP_BRANCHES = ("ci-state",)

_STATUS_RE = re.compile(r"HTTP (\d{3})")


class GhError(RuntimeError):
    def __init__(self, endpoint, code, stdout, stderr):
        self.endpoint = endpoint
        self.code = code
        self.stdout = stdout or ""
        self.stderr = stderr or ""
        match = _STATUS_RE.search(self.stderr) or _STATUS_RE.search(self.stdout)
        self.status = int(match.group(1)) if match else None
        tail = " ".join(self.stderr.split())[-400:]
        super().__init__(f"gh api {endpoint} failed rc={code} status={self.status}: {tail}")


def gh_api(endpoint, method=None, body=None, allow_404=False, timeout=60):
    """Call the GitHub REST API through `gh api` and return parsed JSON."""
    cmd = ["gh", "api", endpoint]
    if method:
        cmd += ["--method", method]
    stdin = None
    if body is not None:
        cmd += ["--input", "-"]
        stdin = json.dumps(body)
    try:
        proc = subprocess.run(cmd, input=stdin, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        raise RuntimeError(f"gh api {endpoint} timed out after {timeout}s") from exc
    if proc.returncode != 0:
        err = GhError(endpoint, proc.returncode, proc.stdout, proc.stderr)
        if allow_404 and err.status == 404:
            return None
        raise err
    out = proc.stdout.strip()
    if not out:
        return None
    try:
        return json.loads(out)
    except json.JSONDecodeError:
        return out


def state_repo():
    return os.environ.get("WATCH_STATE_REPO") or os.environ.get("GITHUB_REPOSITORY") or STATE_REPO_DEFAULT


def state_get(path, repo=None, branch=STATE_BRANCH):
    """Read a JSON state file from the ci-state branch; None when absent."""
    repo = repo or state_repo()
    data = gh_api(f"repos/{repo}/contents/{path}?ref={branch}", allow_404=True)
    if not isinstance(data, dict) or "content" not in data:
        return None
    try:
        raw = base64.b64decode(data["content"]).decode("utf-8")
        return json.loads(raw)
    except Exception as exc:
        raise RuntimeError(f"state file {path} on {branch} is not valid JSON: {exc}") from exc


def state_put(path, obj, message, repo=None, branch=STATE_BRANCH):
    """Write a JSON state file to the ci-state branch (creating it if needed)."""
    repo = repo or state_repo()
    encoded = base64.b64encode(
        json.dumps(obj, ensure_ascii=False, indent=1).encode("utf-8")
    ).decode("ascii")
    last_error = None
    for attempt in range(4):
        ref = gh_api(f"repos/{repo}/git/ref/heads/{branch}", allow_404=True)
        if ref is None:
            head = gh_api(f"repos/{repo}/git/ref/heads/rust")
            try:
                gh_api(
                    f"repos/{repo}/git/refs",
                    method="POST",
                    body={"ref": f"refs/heads/{branch}", "sha": head["object"]["sha"]},
                )
            except GhError as exc:
                if exc.status not in (409, 422):
                    raise
        existing = gh_api(f"repos/{repo}/contents/{path}?ref={branch}", allow_404=True)
        body = {"message": message, "content": encoded, "branch": branch}
        if isinstance(existing, dict) and existing.get("sha"):
            body["sha"] = existing["sha"]
        try:
            return gh_api(f"repos/{repo}/contents/{path}", method="PUT", body=body)
        except GhError as exc:
            last_error = exc
            if exc.status in (409, 422, 500, 502, 503):
                time.sleep(2 + attempt * 2)
                continue
            raise
    raise last_error


def env_bool(name):
    return str(os.environ.get(name, "")).strip().lower() in ("1", "true", "yes", "on")


def now_kst():
    return datetime.now(KST)


def one_line(text, limit=120):
    """Collapse whitespace/newlines and neutralise Discord markdown backticks."""
    value = " ".join(str(text or "").split()).replace("`", "'")
    if len(value) > limit:
        value = value[: limit - 1].rstrip() + "…"
    return value


def truncate(text, limit):
    if len(text) <= limit:
        return text
    return text[: limit - 1].rstrip() + "…"


# --------------------------------------------------------------------------- #
# Discord posting with safe chunking
# --------------------------------------------------------------------------- #
DISCORD_DESC_LIMIT = 4096
DISCORD_TITLE_LIMIT = 256
DISCORD_FIELD_NAME_LIMIT = 256
DISCORD_FIELD_VALUE_LIMIT = 1024
DISCORD_EMBED_TOTAL_LIMIT = 6000
DISCORD_MESSAGE_TOTAL_LIMIT = 6000
DISCORD_MAX_EMBEDS_PER_MESSAGE = 10


def embed_length(embed):
    """Length Discord counts toward the 6000-char limit of one embed."""
    total = len(str(embed.get("title") or "")) + len(str(embed.get("description") or ""))
    author = embed.get("author") or {}
    total += len(str(author.get("name") or ""))
    footer = embed.get("footer") or {}
    total += len(str(footer.get("text") or ""))
    for field in embed.get("fields") or []:
        total += len(str(field.get("name") or "")) + len(str(field.get("value") or ""))
    return total


def _split_text_block(text, limit):
    """Split text on line boundaries into pieces no longer than `limit`."""
    if len(text) <= limit:
        return [text]
    chunks = []
    current = ""
    for line in text.split("\n"):
        while len(line) > limit:
            if current:
                chunks.append(current)
                current = ""
            chunks.append(line[:limit])
            line = line[limit:]
        candidate = line if not current else current + "\n" + line
        if len(candidate) > limit:
            if current:
                chunks.append(current)
            current = line
        else:
            current = candidate
    if current or not chunks:
        chunks.append(current)
    return chunks


def split_embed(embed, max_desc=3800, max_total=5900):
    """Split one embed whose description is too long into continuation embeds."""
    desc = str(embed.get("description") or "")
    if len(desc) <= DISCORD_DESC_LIMIT and embed_length(embed) <= max_total:
        return [embed]
    chunks = _split_text_block(desc, max_desc)
    total = len(chunks)
    pieces = []
    for index, chunk in enumerate(chunks):
        item = dict(embed)
        item["description"] = chunk
        if total > 1:
            base = str(embed.get("title") or "")
            suffix = f" ({'계속 ' if index else ''}{index + 1}/{total})"
            item["title"] = truncate(base, DISCORD_TITLE_LIMIT - len(suffix)) + suffix
        over = embed_length(item) - max_total
        if over > 0:
            item["description"] = truncate(chunk, max(200, len(chunk) - over))
        pieces.append(item)
    return pieces


def split_embeds_for_messages(embeds):
    """Group embeds into Discord messages: ≤10 embeds and ≤6000 chars each."""
    messages = []
    current = []
    current_len = 0
    for embed in embeds:
        for piece in split_embed(embed):
            piece_len = embed_length(piece)
            if current and (
                len(current) >= DISCORD_MAX_EMBEDS_PER_MESSAGE
                or current_len + piece_len > DISCORD_MESSAGE_TOTAL_LIMIT
            ):
                messages.append(current)
                current = []
                current_len = 0
            current.append(piece)
            current_len += piece_len
    if current:
        messages.append(current)
    return messages


def post_discord_message(webhook_url, embeds, timeout=30):
    """POST one Discord webhook message carrying up to 10 embeds."""
    payload = json.dumps(
        {"embeds": embeds, "allowed_mentions": {"parse": []}}
    ).encode("utf-8")
    last_error = None
    for attempt in range(4):
        request = urllib.request.Request(
            webhook_url,
            data=payload,
            method="POST",
            headers={
                "Content-Type": "application/json",
                "User-Agent": "carrotpilot-gha-watch/2.0",
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                response.read()
                return response.status
        except urllib.error.HTTPError as exc:
            status = exc.code
            body = exc.read().decode("utf-8", "replace")
            last_error = f"HTTP {status}: {body[:200]}"
            if status == 429:
                try:
                    wait = float(json.loads(body).get("retry_after", 5))
                except Exception:
                    wait = 5.0
                time.sleep(min(wait, 30.0) + 1.0)
                continue
            if 500 <= status < 600:
                time.sleep(2 + attempt * 2)
                continue
            raise RuntimeError(f"discord webhook rejected: {last_error}")
        except urllib.error.URLError as exc:
            last_error = str(exc)
            time.sleep(2 + attempt * 2)
            continue
    raise RuntimeError(f"discord webhook failed after retries: {last_error}")


def post_discord_embeds(webhook_url, embeds, timeout=30):
    """Send embeds to a webhook, chunking safely. Returns the HTTP statuses."""
    statuses = []
    for group in split_embeds_for_messages(list(embeds)):
        statuses.append(post_discord_message(webhook_url, group, timeout))
    return statuses


def post_discord(webhook_url, embed, timeout=30):
    """Backward-compatible wrapper: one embed (or list). Returns the last status."""
    embeds = embed if isinstance(embed, list) else [embed]
    statuses = post_discord_embeds(webhook_url, embeds, timeout)
    return statuses[-1] if statuses else 0


# --------------------------------------------------------------------------- #
# Korean summary engine (deterministic, no external API)
# --------------------------------------------------------------------------- #
_HANGUL_RE = re.compile(r"[\uac00-\ud7a3]")


def has_hangul(text):
    return bool(_HANGUL_RE.search(str(text or "")))


_CONV_RE = re.compile(r"^(?P<type>[A-Za-z]+)(?:\((?P<scope>[^)]*)\))?!?\s*:\s*(?P<rest>.*)$", re.S)
_SCOPE_ONLY_RE = re.compile(r"^(?P<scope>[A-Za-z][A-Za-z0-9 _+/-]{1,28}):\s+(?P<rest>.+)$", re.S)

_TYPE_KO = {
    "feat": "새 기능",
    "fix": "버그 수정",
    "chore": "정리",
    "docs": "문서",
    "doc": "문서",
    "refactor": "구조 정리",
    "test": "시험",
    "tests": "시험",
    "ci": "CI",
    "perf": "성능 개선",
    "style": "서식",
    "revert": "되돌리기",
    "build": "빌드",
    "prebuild": "프리빌드",
    "merge": "병합",
    "release": "릴리스",
}


def split_conventional(subject):
    """Return (type_ko, scope, rest) for `feat(scope): ...` style subjects."""
    text = str(subject or "").strip()
    match = _CONV_RE.match(text)
    if match:
        kind = match.group("type").lower()
        if kind in _TYPE_KO:
            return _TYPE_KO[kind], (match.group("scope") or "").strip(), (match.group("rest") or "").strip()
    match = _SCOPE_ONLY_RE.match(text)
    if match:
        scope = match.group("scope").strip()
        if scope.lower() not in _TYPE_KO and len(scope.split()) <= 4:
            return "", scope, match.group("rest").strip()
    return "", "", text


# English -> easy Korean glossary. Multi-word phrases and word variants are
# listed explicitly so the longest match wins.
_GLOSSARY = {
    # domain phrases
    "traffic light detection": "신호등 인식",
    "traffic light": "신호등",
    "lane change": "차선 변경",
    "lane line check": "차선선 확인",
    "lane line": "차선선",
    "lane opening": "차선 열림",
    "lane": "차선",
    "internal driving model": "내장 주행 모델",
    "driving model": "주행 모델",
    "model speed": "모델 속도",
    "speed assist": "속도 보조",
    "closed course": "폐쇄 코스",
    "closed-course": "폐쇄 코스",
    "acceleration target": "가속 목표",
    "speed limit": "제한속도",
    "set speed": "설정 속도",
    "wheel speed": "바퀴 속도",
    "wheel-speed": "바퀴 속도",
    "low speed": "저속",
    "low-speed": "저속",
    "high speed": "고속",
    "high-speed": "고속",
    "speed bump": "과속방지턱",
    "speed": "속도",
    "steering": "조향",
    "torque": "토크",
    "curvature": "곡률",
    "path end": "경로 끝",
    "route curve": "경로 커브",
    "route speed": "경로 속도",
    "route": "경로",
    "bump": "과속방지턱",
    "accelerator": "가속페달",
    "gas floor": "가속페달 하한",
    "gas": "가속페달",
    "pedal": "페달",
    "pedals": "페달",
    "brake": "브레이크",
    "braking": "제동",
    "turn signal": "방향지시등",
    "blinker": "방향지시등",
    "blinkers": "방향지시등",
    "prebuilt": "프리빌드",
    "prebuild": "프리빌드",
    "workflow": "워크플로",
    "runner": "러너",
    "cache": "캐시",
    "queue": "큐",
    "branch": "브랜치",
    "commit": "커밋",
    "commits": "커밋",
    "merge": "병합",
    "merged": "병합",
    "conflict": "충돌",
    "conflicts": "충돌",
    "release": "릴리스",
    "signed": "서명된",
    "signature": "서명",
    "dashcam": "대시캠",
    "recording": "녹화",
    "recordings": "녹화",
    "segment": "구간",
    "segments": "구간",
    "download": "다운로드",
    "downloads": "다운로드",
    "preview": "미리보기",
    "stream": "스트리밍",
    "bluetooth": "블루투스",
    "firmware": "펌웨어",
    "modem": "모뎀",
    "storage": "저장공간",
    "network": "네트워크",
    "networkmetered": "요금제 네트워크",
    "camera": "카메라",
    "radar": "레이더",
    "map": "지도",
    "navigation": "내비게이션",
    "navi": "내비",
    "junction": "교차로",
    "highway": "고속도로",
    "motorway": "고속도로",
    "tunnel": "터널",
    "roundabout": "회전교차로",
    "lead data": "앞차 데이터",
    "lead": "앞차",
    "cruise": "크루즈",
    "button": "버튼",
    "buttons": "버튼",
    "gesture": "제스처",
    "gestures": "제스처",
    "ignition": "시동",
    "boot": "부팅",
    "startup": "시작",
    "shutdown": "종료",
    "process": "프로세스",
    "processes": "프로세스",
    "manager": "관리자(manager)",
    "watchdog": "감시(watchdog)",
    "log": "로그",
    "logs": "로그",
    "loggerd": "loggerd",
    "parameter": "파라미터",
    "parameters": "파라미터",
    "settings": "설정",
    "setting": "설정",
    "menu": "메뉴",
    "web": "웹",
    "badge": "배지",
    "jetson": "젯슨",
    "comma four": "콤마 4",
    "comma": "콤마",
    "device": "기기",
    "device's": "기기의",
    "devices": "기기",
    "vehicle": "차량",
    "vehicles": "차량",
    "car": "차",
    "cars": "차",
    "driver": "운전자",
    "test inputs": "시험 입력",
    "unit test": "단위 시험",
    "tests": "시험",
    "test": "시험",
    "documentation": "문서",
    "docs": "문서",
    "guide": "안내",
    "openpilot": "오픈파일럿",
    "carrot-man": "carrot-man",
    "carrot-wip": "carrot-wip",
    "carrot": "당근",
    "planner": "주행 플래너",
    "plannerd": "주행 플래너(plannerd)",
    "controls": "제어",
    "control": "제어",
    "controller": "제어기",
    "longitudinal": "종방향(가감속)",
    "lateral": "횡방향",
    "acceleration": "가속",
    "deceleration": "감속",
    "decel": "감속",
    "red": "적색",
    "green": "녹색",
    "yellow": "황색",
    "signal": "신호",
    "signals": "신호",
    "stop": "정지",
    "stopped": "정지",
    "standstill": "정차",
    "resume": "재개",
    "resumes": "재개",
    "reset": "초기화",
    "resets": "초기화",
    "restart": "재시작",
    "restarts": "재시작",
    "lane_keep": "차선 유지",
    "steer": "조향",
    "wheel": "핸들",
    "wheels": "핸들",
    "pedal release": "페달을 놓을 때",
    "release": "해제",
    "released": "해제",
    "hold": "유지",
    "holds": "유지",
    "held": "유지",
    "active": "작동 중",
    "inactive": "꺼짐",
    "enabled": "켜짐",
    "disabled": "꺼짐",
    "default": "기본",
    "default-off": "기본 꺼짐",
    "off": "끔",
    "on": "켬",
    "value": "값",
    "values": "값",
    "option": "옵션",
    "options": "옵션",
    "switch": "스위치",
    "flag": "플래그",
    "state": "상태",
    "status": "상태",
    "error": "오류",
    "errors": "오류",
    "fault": "고장",
    "faults": "고장",
    "recovery": "복구",
    "recover": "복구",
    "warn": "경고",
    "warns": "경고",
    "warning": "경고",
    "window": "창",
    "interval": "간격",
    "timeout": "시간 제한",
    "seconds": "초",
    "second": "초",
    "minutes": "분",
    "minute": "분",
    "milliseconds": "밀리초",
    "ms": "ms",
    "frame": "프레임",
    "frames": "프레임",
    "sample": "표본",
    "samples": "표본",
    "latency": "지연",
    "timing": "타이밍",
    "overlap": "겹침",
    "overlaps": "겹침",
    "pin": "핀",
    "pinned": "고정된",
    "pins": "핀",
    "manifest": "매니페스트",
    "payload": "페이로드",
    "checksum": "체크섬",
    "digest": "해시",
    "size": "크기",
    "limit": "한계",
    "limits": "한계",
    "clamp": "상한",
    "cap": "상한",
    "floor": "하한",
    "ceiling": "상한",
    "threshold": "임계값",
    "ratio": "비율",
    "weight": "무게",
    "wheelbase": "휠베이스",
    "mass": "질량",
    "path": "경로",
    "file": "파일",
    "files": "파일",
    "folder": "폴더",
    "directory": "폴더",
    "projection": "투영",
    "project": "투영",
    "projected": "투영",
    "host": "호스트",
    "bundle": "묶음",
    "version": "버전",
    "build": "빌드",
    "builds": "빌드",
    "built": "빌드",
    "builds on": "기반",
    "compile": "컴파일",
    "compiles": "컴파일",
    "compiled": "컴파일",
    "binary": "바이너리",
    "binaries": "바이너리",
    "runtime": "런타임",
    "kernel": "커널",
    "kernels": "커널",
    "memory": "메모리",
    "backup": "백업",
    "restore": "복원",
    "restored": "복원",
    "profile": "프로필",
    "profiles": "프로필",
    "catalog": "목록",
    "list": "목록",
    "lists": "목록",
    "entry": "항목",
    "entries": "항목",
    "item": "항목",
    "items": "항목",
    "schema": "구성표",
    "range": "범위",
    "ranges": "범위",
    "section": "구간",
    "event": "이벤트",
    "events": "이벤트",
    "log message": "로그",
    "message": "메시지",
    "messages": "메시지",
    "owner": "소유자",
    "source": "출처",
    "sources": "출처",
    # verbs / adjectives
    "adds": "추가",
    "added": "추가",
    "add": "추가",
    "adding": "추가",
    "removes": "제거",
    "removed": "제거",
    "remove": "제거",
    "removing": "제거",
    "drops": "제거",
    "drop": "제거",
    "fixes": "수정",
    "fixed": "수정",
    "fix": "수정",
    "fixing": "수정",
    "keeps": "유지",
    "kept": "유지",
    "keep": "유지",
    "retains": "유지",
    "retain": "유지",
    "retained": "유지",
    "preserves": "보존",
    "preserve": "보존",
    "preserved": "보존",
    "ports": "이식",
    "ported": "이식",
    "port": "이식",
    "porting": "이식",
    "shows": "표시",
    "shown": "표시",
    "show": "표시",
    "hides": "숨김",
    "hidden": "숨김",
    "hide": "숨김",
    "allows": "허용",
    "allow": "허용",
    "requires": "필수 조건",
    "require": "필수 조건",
    "required": "필요",
    "validates": "검증",
    "validate": "검증",
    "validated": "검증",
    "rebuilds": "다시 빌드",
    "rebuild": "다시 빌드",
    "selects": "선택",
    "selected": "선택",
    "select": "선택",
    "uses": "사용",
    "used": "사용",
    "use": "사용",
    "using": "사용",
    "moves": "이동",
    "moved": "이동",
    "move": "이동",
    "renames": "이름 변경",
    "renamed": "이름 변경",
    "rename": "이름 변경",
    "splits": "분리",
    "split": "분리",
    "shares": "공유",
    "shared": "공유",
    "share": "공유",
    "overlaps": "겹쳐 실행",
    "overlap": "겹쳐 실행",
    "defers": "미룸",
    "defer": "미룸",
    "deferred": "미룸",
    "skips": "건너뜀",
    "skipped": "건너뜀",
    "skip": "건너뜀",
    "starts": "시작",
    "started": "시작",
    "start": "시작",
    "stops": "정지",
    "stop": "정지",
    "stopped": "정지",
    "closes": "닫음",
    "closed": "닫힘",
    "close": "닫음",
    "honours": "반영",
    "honors": "반영",
    "honour": "반영",
    "honor": "반영",
    "distinguishes": "구분",
    "distinguish": "구분",
    "publishes": "게시",
    "published": "게시",
    "publish": "게시",
    "expires": "만료",
    "expire": "만료",
    "continues": "계속",
    "continue": "계속",
    "waits": "대기",
    "wait": "대기",
    "checks": "확인",
    "checked": "확인",
    "check": "확인",
    "reads": "읽음",
    "read": "읽음",
    "writes": "기록",
    "write": "기록",
    "written": "기록",
    "opens": "열기",
    "open": "열기",
    "runs": "실행",
    "run": "실행",
    "running": "실행",
    "sets": "설정",
    "set": "설정",
    "prevents": "막음",
    "prevent": "막음",
    "reduces": "줄임",
    "reduced": "줄임",
    "reduce": "줄임",
    "lowers": "낮춤",
    "lower": "낮춤",
    "lowered": "낮춤",
    "raises": "높임",
    "raise": "높임",
    "increases": "높임",
    "increase": "높임",
    "handles": "처리",
    "handle": "처리",
    "supported": "지원",
    "supports": "지원",
    "support": "지원",
    "enables": "켜기",
    "enable": "켜기",
    "disabled": "꺼짐",
    "disables": "끄기",
    "disable": "끄기",
    "releases": "해제",
    "release": "해제",
    "behaves": "동작",
    "behave": "동작",
    "feeds": "전달",
    "feed": "전달",
    "follows": "따름",
    "follow": "따름",
    "matches": "일치",
    "match": "일치",
    "ignores": "무시",
    "ignore": "무시",
    "expects": "기대",
    "expect": "기대",
    "reports": "보고",
    "report": "보고",
    "warns": "경고",
    "warn": "경고",
    "filters": "걸러냄",
    "filter": "걸러냄",
    "filters out": "걸러냄",
    "blocks": "막음",
    "block": "막음",
    "locks": "고정",
    "lock": "고정",
    "clears": "지움",
    "clear": "지움",
    "cleared": "지움",
    "parses": "해석",
    "parse": "해석",
    "polls": "확인",
    "poll": "확인",
    "pauses": "일시정지",
    "pause": "일시정지",
    "resumes": "재개",
    "resumed": "재개",
    "resume": "재개",
    "applies": "적용",
    "applied": "적용",
    "apply": "적용",
    "replays": "재생",
    "replay": "재생",
    "records": "기록",
    "record": "기록",
    "plays": "재생",
    "play": "재생",
    "same": "같은",
    "only": "만",
    "more": "더",
    "less": "덜",
    "below": "아래",
    "above": "위",
    "before": "전",
    "after": "뒤",
    "until": "까지",
    "when": "때",
    "while": "동안",
    "without": "없이",
    "with": "",
    "from": "부터",
    "into": "로",
    "within": "안",
    "between": "사이",
    "through": "통해",
    "across": "가로질러",
    "under": "아래",
    "over": "넘어",
    "still": "여전히",
    "again": "다시",
    "also": "또",
    "already": "이미",
    "instead": "대신",
    "instead of": "대신",
    "each": "각",
    "every": "모든",
    "all": "모두",
    "both": "양쪽",
    "few": "몇",
    "many": "많은",
    "most": "대부분",
    "other": "다른",
    "another": "다른",
    "new": "새",
    "old": "옛",
    "next": "다음",
    "previous": "이전",
    "first": "첫",
    "last": "마지막",
    "one": "하나",
    "two": "둘",
    "three": "셋",
    "four": "넷",
    "the": "",
    "a": "",
    "an": "",
    "is": "",
    "are": "",
    "was": "",
    "were": "",
    "be": "",
    "been": "",
    "being": "",
    "of": "의",
    "to": "",
    "and": "·",
    "or": "또는",
    "in": "",
    "on": "",
    "at": "",
    "by": "",
    "for": "",
    "as": "",
    "that": "",
    "this": "",
    "these": "",
    "those": "",
    "it": "",
    "its": "그",
    "their": "그",
    "there": "",
    "then": "",
    "than": "보다",
    "so": "그래서",
    "but": "하지만",
    "if": "면",
    "not": "않음",
    "no": "없음",
    "yes": "예",
    "can": "",
    "may": "",
    "must": "필수",
    "should": "해야",
    "will": "",
    "would": "",
    "do": "",
    "does": "",
    "did": "",
    "has": "",
    "have": "",
    "had": "",
    "up": "",
    "down": "",
    "out": "",
    "off": "",
    "back": "",
    "now": "이제",
    "still": "여전히",
    "here": "",
    "where": "",
    "why": "까닭",
    "what": "",
    "how": "",
    "which": "",
    "who": "",
}

# Extra phrases and word variants (override the shorter defaults above).
_GLOSSARY.update({
    # common multi-word phrases
    "do not start": "시작하지 않음",
    "do not": "하지 않음",
    "does not": "하지 않음",
    "is set": "켜져 있을 때",
    "is not ready": "준비 안 됨",
    "not ready": "준비 안 됨",
    "closed-course model speed assist": "폐쇄 코스 모델 속도 보조",
    "default-off switch": "기본 꺼짐 스위치",
    "confirmed forward red": "정면 적색 신호 확인",
    "predicted model slowdown": "모델 감속 예측",
    "acceleration target": "가속 목표",
    "at most": "최대",
    "at least": "최소",
    "more than": "이상",
    "less than": "미만",
    "no longer": "더 이상",
    "per second": "초당",
    "only what changed": "바뀐 것만",
    "one queue per prebuilt branch": "프리빌드 브랜치마다 큐 하나",
    "prebuilt branch": "프리빌드 브랜치",
    "what changed": "바뀐 것",
    "on every commit": "커밋마다",
    "every commit": "매 커밋",
    "every path crate": "모든 경로 크레이트",
    "target cache": "대상 캐시",
    "once": "한 번",
    "right after": "직후",
    "turns off": "끔",
    "turn off": "끄기",
    "turn on": "켜기",
    "turned off": "꺼짐",
    "turned on": "켜짐",
    "instead of": "대신",
    "ahead of": "앞에서",
    "make sure": "확인",
    "works": "동작",
    "work": "동작",
    "working": "동작",
    "per": "당",
    "via": "경유",
    "toward": "쪽으로",
    "towards": "쪽으로",
    "without": "없이",
    "rather than": "대신",
    "as well as": "및",
    "such as": "예컨대",
    "due to": "때문에",
    "based on": "기반",
    "up to": "최대",
    "so that": "하도록",
    "so": "그래서",
    "only when": "일 때만",
    "never": "절대",
    "always": "항상",
    "usually": "보통",
    "usually": "보통",
    "almost": "거의",
    "already": "이미",
    # missing nouns / adjectives
    "inputs": "입력",
    "input": "입력",
    "outputs": "출력",
    "output": "출력",
    "consent": "동의",
    "local": "로컬",
    "separate": "분리",
    "separates": "분리",
    "separated": "분리",
    "separately": "따로",
    "tracks": "추적",
    "tracking": "추적",
    "tracked": "추적",
    "qualified": "조건 충족",
    "independent": "독립",
    "independently": "독립적",
    "whole": "전체",
    "extra": "추가",
    "footage": "영상",
    "location": "위치",
    "available": "사용 가능",
    "offline": "오프라인",
    "online": "온라인",
    "daemon": "데몬",
    "present": "있음",
    "libraries": "라이브러리",
    "library": "라이브러리",
    "static": "정적",
    "ship": "배포",
    "document": "문서화",
    "documents": "문서화",
    "changes": "변경",
    "change": "변경",
    "changed": "변경",
    "identify": "식별",
    "identified": "식별",
    "layout": "배치",
    "policy": "정책",
    "checkpoint": "체크포인트",
    "difference": "차이",
    "rebuilt": "다시 빌드",
    "anew": "새로",
    "newer": "더 새",
    "older": "더 오래된",
    "takes": "사용",
    "taken": "사용",
    "past": "지난",
    "future": "앞",
    "context": "문맥",
    "isolated": "고립된",
    "gentle": "완만한",
    "kink": "꺾임",
    "relaxed": "완화",
    "reversal": "역방향",
    "straighten": "곧게",
    "straightened": "곧게",
    "during": "동안",
    "exits": "종료",
    "exit": "종료",
    "predicate": "조건",
    "loop": "반복",
    "drives": "주행",
    "drive": "주행",
    "driving": "주행",
    "since": "이후",
    "restarted": "재시작",
    "restart": "재시작",
    "happened": "발생",
    "happens": "발생",
    "promptly": "즉시",
    "bypassing": "건너뛰고",
    "bypass": "건너뛰기",
    "pause": "일시정지",
    "paused": "일시정지",
    "unchanged": "변경 없음",
    "shrunk": "줄어든",
    "leave": "둠",
    "leaves": "둠",
    "left": "둠",
    "sleep": "대기",
    "sleeps": "대기",
    "due": "예정",
    "idle": "유휴",
    "finds": "찾음",
    "find": "찾음",
    "found": "찾음",
    "advance": "앞당김",
    "earliest": "가장 이른",
    "infinity": "무한",
    "capping": "제한",
    "capped": "제한",
    "finally": "마지막에",
    "block": "블록",
    "blocks": "막음",
    "blocked": "막힘",
    "surface": "표면",
    "time": "시간",
    "step": "단계",
    "steps": "단계",
    "tries": "시도",
    "try": "시도",
    "retry": "재시도",
    "retries": "재시도",
    "ready": "준비",
    "fallback": "대체",
    "otherwise": "아니면",
    "expected": "예상",
    "unexpected": "예상 밖",
    "missing": "없음",
    "frozen": "멈춘",
    "stale": "오래된",
    "fresh": "새",
    "live": "실시간",
    "stock": "순정",
    "external": "외부",
    "internal": "내장",
    "target": "목표",
    "targets": "목표",
    "accelerate": "가속",
    "accelerating": "가속",
    "gear": "기어",
    "lever": "레버",
    "paddle": "패들",
    "paddles": "패들",
    "cluster": "클러스터",
    "dashboard": "계기판",
    "screen": "화면",
    "screens": "화면",
    "renderer": "렌더러",
    "render": "그리기",
    "rendering": "그리기",
    "text": "문구",
    "texts": "문구",
    "title": "제목",
    "titles": "제목",
    "label": "라벨",
    "labels": "라벨",
    "font": "폰트",
    "fonts": "폰트",
    "glyph": "글리프",
    "pixel": "픽셀",
    "canvas": "캔버스",
    "touch": "터치",
    "spinner": "스피너",
    "wifi": "와이파이",
    "wi-fi": "와이파이",
    "ethernet": "이더넷",
    "usb": "USB",
    "serial": "시리얼",
    "can bus": "CAN 버스",
    "angle": "각도",
    "yaw": "요(yaw)",
    "curve": "커브",
    "curves": "커브",
    "bend": "커브",
    "bends": "커브",
    "straight": "직선",
    "lanes": "차선",
    "road": "도로",
    "roads": "도로",
    "city": "도심",
    "intersection": "교차로",
    "turn": "회전",
    "turning": "회전",
    "left": "왼쪽",
    "right": "오른쪽",
    "side": "쪽",
    "sides": "양쪽",
    "front": "앞",
    "rear": "뒤",
    "forward": "앞쪽",
    "backward": "뒤쪽",
    "center": "중앙",
    "centre": "중앙",
    "middle": "가운데",
    "top": "맨 위",
    "bottom": "맨 아래",
    "width": "너비",
    "height": "높이",
    "scale": "비율",
    "offset": "오프셋",
    "margin": "여백",
    "padding": "여백",
    "row": "행",
    "rows": "행",
    "column": "열",
    "line": "줄",
    "lines": "줄",
    "string": "문자열",
    "strings": "문자열",
    "number": "숫자",
    "numbers": "숫자",
    "digit": "숫자",
    "integer": "정수",
    "boolean": "불리언",
    "true": "참",
    "false": "거짓",
    "none": "없음",
    "array": "배열",
    "mapping": "매핑",
    "key": "키",
    "keys": "키",
    "name": "이름",
    "names": "이름",
    "index": "인덱스",
    "type": "종류",
    "kind": "종류",
    "mode": "모드",
    "modes": "모드",
    "toggle": "토글",
    "press": "누름",
    "pressed": "누름",
    "tap": "탭",
    "click": "클릭",
    "dialog": "대화상자",
    "fail": "실패",
    "failed": "실패",
    "failure": "실패",
    "success": "성공",
    "pass": "통과",
    "passed": "통과",
    "passing": "통과",
    "delay": "지연",
    "delayed": "지연",
    "lag": "지연",
    "jitter": "흔들림",
    "fps": "FPS",
    "cpu": "CPU",
    "gpu": "GPU",
    "egpu": "eGPU",
    "core": "코어",
    "cores": "코어",
    "thread": "스레드",
    "child": "자식",
    "parent": "부모",
    "worker": "워커",
    "pool": "풀",
    "worker pool": "워커 풀",
    "job": "작업",
    "jobs": "작업",
    "task": "작업",
    "tasks": "작업",
    "result": "결과",
    "results": "결과",
    "data": "데이터",
    "paths": "경로",
    "dir": "폴더",
    "root": "루트",
    "server": "서버",
    "client": "클라이언트",
    "app": "앱",
    "apps": "앱",
    "application": "애플리케이션",
    "browser": "브라우저",
    "page": "페이지",
    "tab": "탭",
    "panel": "패널",
    "bar": "막대",
    "icon": "아이콘",
    "color": "색",
    "colour": "색",
    "blue": "파랑",
    "orange": "주황",
    "gray": "회색",
    "white": "흰색",
    "black": "검정",
    "dark": "어두운",
    "light": "불빛",
    # more verbs
    "creates": "생성",
    "created": "생성",
    "create": "생성",
    "deletes": "삭제",
    "deleted": "삭제",
    "delete": "삭제",
    "cleaned": "정리",
    "updates": "업데이트",
    "updating": "업데이트",
    "update": "업데이트",
    "upgrade": "업그레이드",
    "downgrade": "다운그레이드",
    "installs": "설치",
    "installed": "설치",
    "install": "설치",
    "upload": "업로드",
    "uploads": "업로드",
    "uploaded": "업로드",
    "send": "전송",
    "sends": "전송",
    "sent": "전송",
    "receive": "받음",
    "receives": "받음",
    "fetch": "가져옴",
    "fetches": "가져옴",
    "pull": "가져오기",
    "push": "푸시",
    "pushes": "푸시",
    "pushed": "푸시",
    "checkout": "체크아웃",
    "checkouts": "체크아웃",
    "clone": "복제",
    "cherry-pick": "체리픽",
    "rebase": "리베이스",
    "revert": "되돌리기",
    "save": "저장",
    "saves": "저장",
    "saved": "저장",
    "load": "불러오기",
    "loads": "불러오기",
    "loaded": "불러오기",
    "format": "형식",
    "verify": "검증",
    "verifies": "검증",
    "verification": "검증",
    "confirm": "확인",
    "confirmed": "확인된",
    "detect": "감지",
    "detects": "감지",
    "detected": "감지",
    "detection": "감지",
    "predict": "예측",
    "predicted": "예측된",
    "prediction": "예측",
    "measure": "측정",
    "measured": "측정",
    "compute": "계산",
    "calculates": "계산",
    "calculate": "계산",
    "estimate": "추정",
    "report": "보고",
    "notify": "알림",
    "notification": "알림",
    "cannot": "못함",
    "doesn't": "않음",
    "don't": "않음",
    "won't": "않음",
    "isn't": "아님",
    "aren't": "아님",
    "carry": "수행",
    "carries": "수행",
    "refresh": "갱신",
    "refreshes": "갱신",
    "reconcile": "다시 맞춤",
    "reconciles": "다시 맞춤",
    "releasing": "해제",
    "rearms": "재가동",
    "re-arms": "재가동",
    "arm": "가동",
    "arms": "가동",
    "ends": "종료",
    "end": "종료",
    "coincide": "겹침",
    "coincides": "겹침",
    "continues": "계속",
})

_GLOSSARY.update({
    "model": "모델",
    "models": "모델",
    "rust": "러스트",
    "workspace": "작업공간",
    "original": "원래",
    "normal": "일반",
    "preparation": "준비",
    "lost": "잃은",
    "later": "뒤",
    "crates": "크레이트",
    "crate": "크레이트",
    "newly": "새로",
    "opened": "열린",
    "opening": "열림",
    "openings": "진입",
    "auto": "자동",
    "trigger": "트리거",
    "geometry": "기하",
    "availability": "가용성",
    "includes": "포함",
    "include": "포함",
    "included": "포함",
    "including": "포함",
    "solid": "실선",
    "crossed": "넘어선",
    "cross": "넘음",
    "crosses": "넘음",
    "request": "요청",
    "requests": "요청",
    "requested": "요청된",
    "unchanged": "변경 없음",
    "driver-confirmed": "운전자 확인",
    "assist": "보조",
    "assistance": "보조",
    "around": "주변",
    "about": "약",
    "different": "다른",
    "position": "위치",
    "order": "순서",
    "current": "현재",
    "related": "관련",
    "links": "링크",
    "picks": "선택",
    "pick": "선택",
    "registered": "등록된",
    "twice": "두 번",
    "each other": "서로",
    "well": "잘",
    "mean": "평균",
    "recorded": "기록된",
    "made": "만듦",
    "make": "만듦",
    "camera": "카메라",
    "cameras": "카메라",
    "kernels": "커널",
    "sixth": "여섯 번째",
    "six": "6",
    "one": "하나",
    "first": "첫",
    "second": "두 번째",
    "third": "세 번째",
    "half": "절반",
    "centred": "중심",
    "compact": "compact",
    "isolated": "고립된",
    "metres": "미터",
    "meters": "미터",
    "sampled": "표본 추출",
    "takes": "사용",
    "export": "내보내기",
    "exported": "내보내기",
    "import": "가져오기",
    "imports": "가져오기",
    "cargo": "cargo",
    "checks": "확인",
    "light": "불빛",
    "rain": "비",
    "weather": "날씨",
    "exit": "종료",
    "re-arms": "재가동",
    "rearms": "재가동",
    "arms": "가동",
    "arm": "가동",
    "launch": "출발",
    "launched": "출발",
    "startup": "시작",
    "start": "시작",
    "starts": "시작",
    "stopping": "정지",
    "released": "해제",
    "angle": "각도",
    "angles": "각도",
    "forward": "앞쪽",
    "back": "뒤",
    "behind": "뒤에",
    "ahead": "앞",
    "near": "근처",
    "nearby": "근처",
    "inside": "안쪽",
    "outside": "바깥",
    "higher": "더 높은",
    "lower": "더 낮은",
    "lowering": "낮춤",
    "raising": "높임",
    "increase": "증가",
    "increasing": "증가",
    "decrease": "감소",
    "decreasing": "감소",
    "fast": "빠른",
    "faster": "더 빠른",
    "slow": "느린",
    "slower": "더 느린",
    "slowdown": "감속",
    "slowdowns": "감속",
    "slowing": "감속",
    "left": "왼쪽",
    "right": "오른쪽",
    "left/right": "좌/우",
    "width": "너비",
    "pixels": "픽셀",
    "button": "버튼",
    "pressed": "누름",
    "clicked": "클릭",
    "selected": "선택",
    "selection": "선택",
    "choice": "선택",
    "screen": "화면",
    "display": "표시",
    "shows": "표시",
    "shown": "표시",
    "shown in": "표시",
    "visible": "보임",
    "visibility": "보임",
    "hide": "숨김",
    "hidden": "숨김",
    "hides": "숨김",
    "color": "색",
    "green": "녹색",
    "red": "적색",
    "signal": "신호",
    "signals": "신호",
    "lamp": "등",
    "lights": "불빛",
    "warn": "경고",
    "warned": "경고",
    "flashing": "깜박임",
    "ongoing": "진행 중",
    "recent": "최근",
    "latest": "최신",
    "earlier": "이전",
    "soon": "곧",
    "further": "더",
    "still": "여전히",
    "properly": "제대로",
    "correctly": "올바르게",
    "safely": "안전하게",
    "safety": "안전",
    "unsafe": "위험",
    "danger": "위험",
    "risk": "위험",
    "high": "높음",
    "low": "낮음",
    "medium": "중간",
    "positive": "양수",
    "negative": "음수",
    "zero": "영",
    "min": "최소",
    "max": "최대",
    "minimum": "최소",
    "maximum": "최대",
    "range": "범위",
})

_GLOSSARY.update({
    "protected": "보호된",
    "retaining": "유지",
    "retain": "유지",
    "approval": "승인",
    "predictions": "예측",
    "prediction": "예측",
    "identifies": "식별",
    "identify": "식별",
    "fill": "채움",
    "fills": "채움",
    "filled": "채움",
    "own": "자신의",
    "asks": "요청",
    "ask": "요청",
    "says": "표시",
    "whom": "대상",
    "small": "작은",
    "refused": "거부",
    "refuse": "거부",
    "contract": "계약",
    "graph": "그래프",
    "behavior conditioning": "동작 컨디셔닝",
    "behavior": "동작",
    "conditioning": "컨디셔닝",
    "float": "실수값",
    "floats": "실수값",
    "packed": "압축된",
    "last": "마지막",
    "frame": "프레임",
    "extra inputs": "추가 입력",
    "engine": "엔진",
    "warmup": "미리읽기(warmup)",
    "warm-up": "미리읽기(warmup)",
    "approval": "승인",
    "reads": "읽기",
    "read": "읽기",
    "small model": "작은 모델",
    "big model": "큰 모델",
    "app": "앱",
    "apps": "앱",
    "left": "왼쪽",
    "right": "오른쪽",
    "pick": "선택",
    "picked": "선택",
    "choose": "선택",
    "title": "제목",
    "titles": "제목",
    "says": "표시",
    "hello": "인사(hello)",
    "hello payload": "hello payload",
    "orin": "Orin",
    "orin-model": "orin-모델",
    "card": "카드",
    "cards": "카드",
    "download": "다운로드",
    "downloads": "다운로드",
    "upload": "업로드",
    "selected": "선택",
    "select": "선택",
    "base": "기반",
    "tick": "tick",
    "path_bend": "path_bend",
    "compiled": "컴파일",
    "compiles": "컴파일",
    "compile": "컴파일",
    "signal assist 2": "신호 보조 2",
    "signal assist": "신호 보조",
    "lane_line": "차선선",
    "laneahead": "앞차선",
    "laneopening": "차선 열림",
    "threshold": "임계값",
    "confirmation": "확인",
    "independent of": "독립",
    "failures": "고장",
    "failure": "고장",
    "track": "추적",
    "tracks": "추적",
    "tracked": "추적",
    "separately": "따로",
    "qualified": "조건 충족",
    "front-safety": "전방 안전",
    "safety": "안전",
    "immediate": "즉시",
    "immediately": "즉시",
    "disengagement": "해제",
    "immediate": "즉시",
    "automatic": "자동",
    "indicators": "지시등",
    "session": "세션",
    "toggle": "토글",
    "feedback": "표시",
    "dropped": "누락된",
    "rewriting": "다시 쓰지",
    "rewrite": "다시 쓰기",
    "observation": "관찰",
    "observations": "관찰",
    "hardware": "하드웨어",
    "reconcile": "다시 맞춤",
    "startup": "시작",
    "at startup": "시작할 때",
    "storage": "저장공간",
    "network metered": "요금제 네트워크",
    "smaps": "smaps",
    "sample": "표본",
    "samples": "표본",
    "sleep": "대기",
    "sleeps": "대기",
    "until": "까지",
    "due": "예정",
    "idle": "유휴",
    "finder": "finder",
    "finds": "찾음",
    "advance": "앞당김",
    "earliest": "가장 이른",
    "infinity": "무한",
    "capping": "제한",
    "cooldown": "쿨다운",
    "wakes": "깨움",
    "promptly": "즉시",
    "bypassing": "건너뛰고",
    "duty-cycle": "듀티 사이클",
    "pause": "일시정지",
    "paused": "일시정지",
    "unchanged": "변경 없음",
    "shrunk": "줄어든",
    "leave": "둠",
    "next": "다음",
    "step": "단계",
    "window": "창",
    "confirmation window": "확인 창",
    "events": "이벤트",
    "event": "이벤트",
    "fault": "고장",
    "faults": "고장",
    "keep": "유지",
    "keeps": "유지",
    "kept": "유지",
    "since": "이후",
    "predicate": "조건",
    "offroad": "오프로드",
    "loop": "반복",
    "restarted": "재시작",
    "happened": "발생",
    "drives": "주행",
    "during": "동안",
    "once": "한 번",
    "exits": "종료",
    "exits at once": "즉시 종료",
    "while": "동안",
    "when": "때",
    "inside": "안쪽",
    "every": "모든",
    "anew": "새로",
    "newer": "더 새",
    "older": "더 오래된",
    "cache": "캐시",
    "workspace": "작업공간",
    "compiled": "컴파일",
    "well": "잘",
    "crates": "크레이트",
    "crate": "크레이트",
    "changed": "변경",
    "changes": "변경",
    "queue": "큐",
    "build": "빌드",
    "only": "만",
    "what": "무엇",
    "same": "같은",
    "different": "다른",
    "input": "입력",
    "inputs": "입력",
    "output": "출력",
    "layout": "배치",
    "state": "상태",
    "policy": "정책",
    "checkpoint": "체크포인트",
    "without": "없이",
    "bundle": "묶음",
    "device-inputs": "device-inputs",
    "cameras": "카메라",
    "kernels": "커널",
    "mean": "평균",
    "difference": "차이",
    "recorded": "기록된",
    "drive": "주행",
    "frames": "프레임",
    "matches": "일치",
    "match": "일치",
    "just": "그냥",
    "badge": "배지",
    "green": "녹색",
    "active": "작동 중",
    "shown": "표시",
    "show": "표시",
    "shows": "표시",
    "shorten": "줄임",
    "short": "짧은",
    "longer": "더 이상",
    "narrow": "좁은",
    "wide": "넓은",
    "responsive": "반응형",
    "sizing": "크기 조정",
    "verified": "확인",
    "verify": "확인",
    "picker": "선택기",
    "narrow": "좁은",
    "seconds": "초",
    "minute": "분",
    "hour": "시간",
    "kst": "KST",
    "range": "범위",
    "whole": "전체",
    "segment": "구간",
    "segments": "구간",
    "stream": "스트리밍",
    "preview": "미리보기",
    "warn": "경고",
    "extra footage": "추가 영상",
    "location data": "위치 데이터",
    "before": "전",
    "downloading": "다운로드",
    "dialog": "대화상자",
    "localized": "번역된",
    "explanations": "설명",
    "web-only": "웹 전용",
    "no settings changed": "설정 변경 없음",
    "internal parameter persistence only": "내부 파라미터 저장만",
    "no changes": "변경 없음",
    "internal": "내부",
    "parameter": "파라미터",
    "persistence": "저장",
    "recover": "복구",
    "recover from": "복구",
    "dropped writes": "누락된 기록",
    "restored parameters": "복원된 파라미터",
    "startup": "시작",
    "each new": "각 새",
    "without": "없이",
    "unchanged values": "변경 없는 값",
    "picking": "선택",
    "alone": "단독",
    "any": "아무",
    "yet": "아직",
    "who": "누가",
    "whose": "그의",
    "own model": "자신의 모델",
    "app runs": "앱 실행",
    "the model library": "모델 라이브러리",
    "hello any more": "더 이상 hello",
    "no model": "모델 없음",
    "its own": "그 자신의",
    "instead": "대신",
    "between": "사이",
    "on the comma": "콤마에서",
    "whatever": "무엇이든",
    "lacks": "없는",
    "an orin pick": "Orin 선택",
    "the jetson": "젯슨",
    "is downloaded and uploaded": "다운로드·업로드됨",
    "keeps": "유지",
    "kept": "유지",
    "whatever was picked": "선택된 것",
    "model library": "모델 라이브러리",
    "extra model inputs": "추가 모델 입력",
    "into": "로 병합",
    "merge": "병합",
    "merges": "병합",
    "merged": "병합",
    "library": "라이브러리",
    "an app": "앱",
    "its": "그",
})
_GLOSS_KEYS = sorted(_GLOSSARY, key=len, reverse=True)
_GLOSS_RE = re.compile(
    r"(?<![A-Za-z0-9_])(" + "|".join(re.escape(k) for k in _GLOSS_KEYS) + r")(?![A-Za-z0-9_])",
    re.IGNORECASE,
)
_GLOSS_LOOKUP = {k.lower(): v for k, v in _GLOSSARY.items()}

# Verbs used to reorder English SVO clauses into Korean "대상: 동작" form.
_VERB_KO = {
    "adds": "추가", "add": "추가", "added": "추가", "adding": "추가",
    "removes": "제거", "remove": "제거", "removed": "제거", "removing": "제거",
    "drops": "제거", "drop": "제거", "dropped": "제거", "deletes": "삭제", "delete": "삭제", "deleted": "삭제",
    "fixes": "수정", "fix": "수정", "fixed": "수정", "fixing": "수정",
    "keeps": "유지", "keep": "유지", "kept": "유지", "retains": "유지", "retain": "유지", "retained": "유지",
    "preserves": "보존", "preserve": "보존", "preserved": "보존",
    "ports": "이식", "port": "이식", "ported": "이식", "porting": "이식",
    "shows": "표시", "show": "표시", "shown": "표시", "displays": "표시", "display": "표시",
    "hides": "숨김", "hide": "숨김", "hidden": "숨김",
    "allows": "허용", "allow": "허용", "allowed": "허용",
    "requires": "필요", "require": "필요", "required": "필요",
    "validates": "검증", "validate": "검증", "validated": "검증", "verifies": "검증", "verify": "검증",
    "rebuilds": "다시 빌드", "rebuild": "다시 빌드", "rebuilt": "다시 빌드",
    "selects": "선택", "select": "선택", "selected": "선택", "picks": "선택", "pick": "선택", "picked": "선택",
    "uses": "사용", "use": "사용", "used": "사용", "using": "사용", "takes": "사용", "taken": "사용",
    "moves": "이동", "move": "이동", "moved": "이동",
    "renames": "이름 변경", "rename": "이름 변경", "renamed": "이름 변경",
    "resets": "초기화", "reset": "초기화", "splits": "분리", "split": "분리", "separates": "분리", "separate": "분리",
    "shares": "공유", "share": "공유", "shared": "공유",
    "overlaps": "겹침", "overlap": "겹침", "defers": "미룸", "defer": "미룸", "deferred": "미룸",
    "skips": "건너뜀", "skip": "건너뜀", "skipped": "건너뜀",
    "starts": "시작", "start": "시작", "started": "시작", "stops": "정지", "stop": "정지", "stopped": "정지",
    "closes": "닫음", "close": "닫음", "closed": "닫음",
    "honours": "반영", "honors": "반영", "honour": "반영", "honor": "반영", "honoured": "반영", "honored": "반영",
    "distinguishes": "구분", "distinguish": "구분", "publishes": "게시", "publish": "게시", "published": "게시",
    "expires": "만료", "expire": "만료", "continues": "계속", "continue": "계속",
    "waits": "대기", "wait": "대기", "waiting": "대기", "waited": "대기",
    "checks": "확인", "check": "확인", "checked": "확인", "checking": "확인", "checks out": "체크아웃", "check out": "체크아웃",
    "reads": "읽음", "read": "읽음", "writes": "기록", "write": "기록", "written": "기록",
    "opens": "열기", "open": "열기", "opened": "열린",
    "runs": "실행", "run": "실행", "running": "실행",
    "sets": "설정", "set": "설정", "setting": "설정",
    "prevents": "막음", "prevent": "막음", "prevented": "막음",
    "reduces": "줄임", "reduce": "줄임", "reduced": "줄임",
    "lowers": "낮춤", "lower": "낮춤", "lowered": "낮춤",
    "raises": "높임", "raise": "높임", "increases": "높임", "increase": "높임",
    "handles": "처리", "handle": "처리", "handled": "처리",
    "supports": "지원", "support": "지원", "supported": "지원",
    "enables": "켜기", "enable": "켜기", "enabled": "켜기",
    "disables": "끄기", "disable": "끄기", "disabled": "끄기",
    "releases": "해제", "release": "해제", "released": "해제",
    "re-arms": "재가동", "rearms": "재가동", "arms": "가동", "arm": "가동",
    "ends": "종료", "end": "종료", "ended": "종료", "exits": "종료", "exit": "종료", "exited": "종료",
    "ignores": "무시", "ignore": "무시", "ignored": "무시",
    "filters": "걸러냄", "filter": "걸러냄", "filtered": "걸러냄",
    "blocks": "막음", "block": "막음", "blocked": "막음",
    "clears": "지움", "clear": "지움", "cleared": "지움",
    "reports": "보고", "report": "보고", "reported": "보고",
    "warns": "경고", "warn": "경고", "warned": "경고",
    "creates": "생성", "create": "생성", "created": "생성",
    "installs": "설치", "install": "설치", "installed": "설치",
    "downloads": "다운로드", "download": "다운로드", "upload": "업로드", "uploads": "업로드",
    "sends": "전송", "send": "전송", "sent": "전송", "receives": "받음", "receive": "받음",
    "fetches": "가져옴", "fetch": "가져옴", "pushes": "푸시", "push": "푸시", "pushed": "푸시",
    "saves": "저장", "save": "저장", "saved": "저장", "loads": "불러오기", "load": "불러오기", "loaded": "불러오기",
    "parses": "해석", "parse": "해석", "detects": "감지", "detect": "감지", "detected": "감지",
    "predicts": "예측", "predict": "예측", "measured": "측정", "measure": "측정", "computes": "계산", "calculate": "계산", "calculates": "계산",
    "estimates": "추정", "estimate": "추정", "notifies": "알림", "notify": "알림",
    "carries": "수행", "carry": "수행", "refreshes": "갱신", "refresh": "갱신",
    "reconciles": "다시 맞춤", "reconcile": "다시 맞춤", "coincide": "겹침", "coincides": "겹침",
    "follows": "따름", "follow": "따름", "matches": "일치", "match": "일치", "tracks": "추적", "track": "추적", "tracked": "추적",
    "turns off": "끔", "turned off": "꺼짐", "turns on": "켬", "turned on": "켜짐",
    "points to": "가리킴", "depends on": "의존", "leaves": "둠", "leave": "둠",
    "makes": "만듦", "make": "만듦", "made": "만듦", "pauses": "일시정지", "pause": "일시정지", "resumes": "재개", "resume": "재개",
    "tries": "시도", "try": "시도", "retries": "재시도", "retry": "재시도", "wakes": "깨움", "wake": "깨움",
}
_VERB_KO.update({
    "pin": "고정",
    "pins": "고정",
    "pinned": "고정",
    "ship": "배포",
    "ships": "배포",
    "shipped": "배포",
    "overlap": "겹쳐 실행",
    "overlaps": "겹쳐 실행",
    "overlapped": "겹쳐 실행",
    "identify": "식별",
    "identifies": "식별",
    "identified": "식별",
    "fill": "채움",
    "fills": "채움",
    "filled": "채움",
    "choose": "선택",
    "chooses": "선택",
    "chose": "선택",
    "download": "다운로드",
    "downloads": "다운로드",
    "upload": "업로드",
    "uploads": "업로드",
    "refuse": "거부",
    "refuses": "거부",
    "refused": "거부",
    "ask": "요청",
    "asks": "요청",
    "say": "표시",
    "says": "표시",
    "wake": "깨움",
    "wakes": "깨움",
    "advance": "앞당김",
    "advances": "앞당김",
    "find": "찾음",
    "finds": "찾음",
    "leave": "둠",
    "leaves": "둠",
    "shorten": "줄임",
    "shortens": "줄임",
    "separate": "분리",
    "separates": "분리",
    "expose": "노출",
    "exposes": "노출",
    "return": "반환",
    "returns": "반환",
    "redirect": "돌림",
    "redirects": "돌림",
})
_VERB_KEYS = sorted(_VERB_KO, key=len, reverse=True)
_VERB_RE = re.compile(
    r"(?<![A-Za-z0-9_])(" + "|".join(re.escape(k) for k in _VERB_KEYS) + r")(?![A-Za-z0-9_])",
    re.IGNORECASE,
)
_VERB_LOOKUP = {k.lower(): v for k, v in _VERB_KO.items()}
_CONNECTOR_KO = {
    "so": "그래서",
    "then": "그리고",
    "but": "하지만",
    "also": "또",
    "however": "하지만",
    "now": "이제",
    "only when": "",
    "when": "",
    "while": "",
    "after": "",
    "before": "",
    "until": "",
}


def _translate_clause(clause, limit=200):
    clause = clause.strip().strip(",.;: ")
    if not clause:
        return ""
    match = _VERB_RE.search(clause)
    if match:
        before = clause[: match.start()].strip(" ,")
        after = clause[match.end():].strip(" ,")
        verb_ko = _VERB_LOOKUP.get(match.group(1).lower(), "")
        if after and verb_ko and len(before.split()) <= 9:
            if not before:
                return f"{gloss_phrase(after, 160)} {verb_ko}".strip()
            before_g = gloss_phrase(before, 80)
            after_g = gloss_phrase(after, 160)
            if before_g and after_g:
                return f"{before_g}: {after_g} {verb_ko}"
            if after_g:
                return f"{after_g} {verb_ko}"
    return gloss_phrase(clause, limit)


def _split_connectors(text):
    """Split one clause chunk at connectors, keeping each connector's Korean prefix."""
    parts = re.split(
        r"\s+(only when|so|but|then|now|when|while|after|before|until)\s+",
        " " + text.strip() + " ",
    )
    result = []
    first = parts[0].strip() if parts else ""
    if first:
        result.append((None, first))
    # re.split with one capture group yields [before, conn, after, conn, after, ...]
    idx = 1
    while idx + 1 < len(parts):
        conn = parts[idx].strip().lower()
        chunk = parts[idx + 1].strip()
        if chunk:
            result.append((conn, chunk))
        idx += 2
    return result


def translate_sentence(sentence, limit=240):
    """Translate an English commit-body sentence into short Korean clauses."""
    text = str(sentence or "").strip()
    if not text:
        return ""
    if has_hangul(text):
        return one_line(text, limit)
    text = re.sub(r"^(What|Why|How|Note|Changes?):\s*", "", text, flags=re.I)
    text = re.sub(r"\s+", " ", text).strip().rstrip(".")
    items = []
    for part in re.split(r";\s*", text):
        for sub in re.split(r",\s+", part):
            sub = sub.strip()
            if not sub:
                continue
            pieces = _split_connectors(sub)
            for pos, (conn, chunk) in enumerate(pieces):
                if len(chunk) > 90 and " and " in chunk:
                    halves = chunk.split(" and ", 1)
                    if len(halves[0].split()) >= 3 and len(halves[1].split()) >= 3:
                        items.append((conn, halves[0]))
                        items.append((None, halves[1]))
                        continue
                items.append((conn, chunk))
    rendered = []
    for conn, chunk in items:
        piece = _translate_clause(chunk)
        if not piece:
            continue
        if conn:
            connector = _CONNECTOR_KO.get(conn, "")
            if connector and not piece.startswith(connector):
                piece = f"{connector} {piece}"
        rendered.append(piece)
    out = " · ".join(rendered)
    return one_line(out or gloss_phrase(text, limit), limit)

_PROTECT_RE = re.compile(
    r"`[^`]+`"
    r"|https?://\S+"
    r"|\b[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+"
    r"|\b[A-Za-z0-9_]+\.(?:rs|py|h|hpp|c|cc|cpp|json|md|sh|js|css|html|yml|yaml|toml|capnp|dbc|txt|png|svg|onnx|pkl|mjs)\b"
    r"|\b[0-9a-f]{7,40}\b"
    r"|\b[A-Za-z][A-Za-z0-9]*_[A-Za-z0-9_]+\b"
    r"|\b[a-z]+(?:[A-Z][A-Za-z0-9]*)+\b"
    r"|\b[A-Z][a-z0-9]+(?:[A-Z][a-z0-9]*)+\b"
    r"|\b[A-Z]{2,}[A-Z0-9]*\b"
    r"|\b[A-Za-z_][A-Za-z0-9_]*\("
    r"|#\d+"
    r"|\bv?\d+(?:\.\d+)*\b"
    r'|"[^"]*"|\'[^\']*\''
)


def _clean_spaces(text):
    text = re.sub(r"[ \t]+", " ", text)
    text = re.sub(r"\s+([,.·:;])", r"\1", text)
    text = re.sub(r"([,·])(?:\s*[,·])+", r"\1", text)
    text = re.sub(r"^[\s·,]+|[\s·,]+$", "", text)
    return text.strip()


def gloss_phrase(text, limit=260):
    """Translate an English phrase into easy Korean, keeping code identifiers."""
    value = str(text or "").strip()
    if not value:
        return ""
    if has_hangul(value):
        return one_line(value, limit)
    value = re.sub(r"(?<=[A-Za-z])'s\b", "의", value)
    protected = []

    def _stash(match):
        protected.append(match.group(0))
        return f"\x01{len(protected) - 1}\x02"

    stashed = _PROTECT_RE.sub(_stash, value)

    def _swap(match):
        return _GLOSS_LOOKUP.get(match.group(1).lower(), match.group(1))

    swapped = _GLOSS_RE.sub(_swap, stashed)
    # Markdown-safe: no stray backticks introduced; restore protected tokens.
    restored = re.sub(r"\x01(\d+)\x02", lambda m: protected[int(m.group(1))], swapped)
    restored = _clean_spaces(restored)
    return one_line(restored, limit)


def ko_subject(subject, limit=140):
    """Render a commit subject as a readable Korean line."""
    text = re.sub(r"\s*\[(?:skip ci|ci skip|no ci)\]\s*", " ", str(subject or ""), flags=re.I).strip()
    if not text:
        return ""
    if has_hangul(text):
        return one_line(text, limit)
    type_ko, scope, rest = split_conventional(text)
    body = gloss_phrase(rest, limit - 20) if rest else ""
    prefix = type_ko
    if scope:
        prefix = f"{prefix}({scope})" if prefix else scope
    if prefix and body:
        return one_line(f"{prefix}: {body}", limit)
    return one_line(body or prefix or text, limit)


_SKIP_BODY_PREFIXES = (
    "co-authored-by",
    "signed-off-by",
    "docs-not-needed",
    "change-id",
    "# conflicts",
    "#\t",
    "conflicts:",
    "cherry picked from commit",
    "(cherry picked from commit",
)


def _body_lines(message):
    lines = str(message or "").splitlines()
    subject = lines[0] if lines else ""
    bullets = []
    paragraphs = []
    for raw in lines[1:]:
        text = raw.strip()
        if not text:
            continue
        low = text.lower()
        if any(low.startswith(prefix) for prefix in _SKIP_BODY_PREFIXES):
            continue
        if text.startswith(("-", "*", "•")):
            bullets.append(text.lstrip("-*• ").strip())
        else:
            paragraphs.append(text)
    return subject, bullets, paragraphs


def ko_body_notes(message, max_items=2, limit=220):
    """Extract Korean detail sentences from the commit body (or gloss English)."""
    _, bullets, paragraphs = _body_lines(message)
    if not bullets and not paragraphs:
        return []
    if has_hangul(message):
        def is_test_line(line):
            low = line.lower()
            return low.startswith(("테스트:", "테스트 ", "tests:", "test:", "시험:"))

        items = [b for b in bullets if has_hangul(b)]
        if not items:
            items = [p for p in paragraphs if has_hangul(p)]
        primary = [x for x in items if not is_test_line(x)]
        picked = (primary or items)[:max_items]
        return [one_line(x, limit).rstrip(" .") for x in picked if x]
    # English: prefer bullet lines when they carry more detail, and split long
    # sentences into short clauses so the Korean stays readable.
    bullet_text = " ".join(bullets)
    para_text = " ".join(paragraphs)
    raw = bullet_text if bullets and len(bullet_text) >= 25 else (para_text or bullet_text)
    sentences = re.split(r"(?<=[.!?])\s+", raw)
    notes = []
    for sentence in sentences:
        sentence = sentence.strip()
        if len(sentence) < 18:
            continue
        pieces = _split_long_sentence(sentence, 110)
        text = " · ".join(translate_sentence(piece, 130) for piece in pieces if piece.strip())
        if text:
            notes.append(one_line(text, limit))
        if len(notes) >= max_items:
            break
    return notes


def _split_long_sentence(sentence, limit=110):
    if len(sentence) <= limit:
        return [sentence]
    parts = re.split(r"(?<=[,;])\s+", sentence)
    chunks = []
    current = ""
    for part in parts:
        candidate = part if not current else current + " " + part
        if len(candidate) > limit and current:
            chunks.append(current)
            current = part
        else:
            current = candidate
    if current:
        chunks.append(current)
    return chunks


# --------------------------------------------------------------------------- #
# Diff / patch facts
# --------------------------------------------------------------------------- #
_ADD_DEF_PATTERNS = [
    ("함수", re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)")),
    ("함수", re.compile(r"^\s*def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(")),
    ("함수", re.compile(r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s+([A-Za-z_$][\w$]*)\s*\(")),
    ("함수", re.compile(r"^\s*(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>")),
    ("구조체", re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|union)\s+([A-Za-z_][A-Za-z0-9_]*)")),
    ("클래스", re.compile(r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)")),
]
_PARAM_H_RE = re.compile(r'\{\s*"([A-Z][A-Za-z0-9_]+)"\s*,\s*\{([^}]*)\}\s*\}')
_SETTING_BLOCK_RE = re.compile(
    r'^\+.*"name"\s*:\s*"([^"]+)"[^\n]*\n(?:\+[^\n]*\n){0,3}?\+[^\n]*"title"\s*:\s*"([^"]*)"[^\n]*\n'
    r'(?:\+[^\n]*\n){0,2}?\+[^\n]*"descr"\s*:\s*"((?:[^"\\]|\\.)*)"',
    re.M,
)
_SETTING_GROUP_RE = re.compile(r'^\+\s*"group"\s*:\s*"([^"]*)"', re.M)


def _is_test_path(path):
    base = path.rsplit("/", 1)[-1]
    low = path.lower()
    return (
        base.startswith("test_")
        or base.startswith("test-")
        or "_test." in base
        or ".test." in base
        or "/tests/" in low
        or low.startswith("tests/")
    )


def analyze_commit_diff(detail, max_files_for_patch=80):
    """Extract settings/params/added symbols/key files from a commit detail JSON."""
    files = (detail or {}).get("files") or []
    info = {
        "settings_added": [],
        "params_added": [],
        "defs_added": [],
        "new_files": [],
        "deleted_files": [],
        "renamed": [],
        "test_files": 0,
    }
    params_by_name = {}
    settings_by_name = {}
    defs = []
    seen_defs = set()
    use_patch = len(files) <= max_files_for_patch
    for item in files:
        name = item.get("filename") or ""
        if not name:
            continue
        status = item.get("status")
        if status == "added":
            info["new_files"].append(name)
        elif status == "removed":
            info["deleted_files"].append(name)
        if item.get("previous_filename"):
            info["renamed"].append((item["previous_filename"], name))
        if _is_test_path(name):
            info["test_files"] += 1
            continue
        if not use_patch:
            continue
        patch = item.get("patch") or ""
        if not patch:
            continue
        base = name.rsplit("/", 1)[-1]
        if base == "params_keys.h":
            for line in patch.splitlines():
                if not line.startswith("+") or line.startswith("+++"):
                    continue
                match = _PARAM_H_RE.search(line[1:])
                if not match:
                    continue
                param_name = match.group(1)
                attrs = [part.strip() for part in match.group(2).split(",") if part.strip()]
                kind = ""
                default = ""
                for part in attrs:
                    if part in ("BOOL", "INT", "FLOAT", "STRING", "JSON", "BYTES", "TIME"):
                        kind = part
                    elif part.startswith('"') and part.endswith('"'):
                        default = part.strip('"')
                comment = ""
                if "//" in line:
                    comment = line.split("//", 1)[1].strip()
                if param_name not in params_by_name:
                    params_by_name[param_name] = {
                        "name": param_name,
                        "kind": kind,
                        "default": default,
                        "comment": comment,
                    }
        if base == "carrot_settings.json":
            for match in _SETTING_BLOCK_RE.finditer(patch):
                sname, stitle, sdescr = match.group(1), match.group(2), match.group(3)
                descr_clean = unescape_descr(sdescr)
                if sname not in settings_by_name:
                    settings_by_name[sname] = {
                        "name": sname,
                        "title": stitle.strip(),
                        "descr": descr_clean,
                    }
            # group line right above "name"
            lines = patch.splitlines()
            for idx, line in enumerate(lines):
                if '"name"' in line and line.startswith("+"):
                    m = re.search(r'"name"\s*:\s*"([^"]+)"', line)
                    if not m:
                        continue
                    sname = m.group(1)
                    group = ""
                    for back in range(idx - 1, max(-1, idx - 4), -1):
                        gm = re.search(r'"group"\s*:\s*"([^"]*)"', lines[back])
                        if gm:
                            group = gm.group(1)
                            break
                    if sname in settings_by_name and group:
                        settings_by_name[sname]["group"] = group
        # Added function/struct definitions
        for line in patch.splitlines():
            if not line.startswith("+") or line.startswith("+++"):
                continue
            body = line[1:]
            for kind_label, pattern in _ADD_DEF_PATTERNS:
                match = pattern.search(body)
                if not match:
                    continue
                symbol = match.group(1)
                if symbol.startswith("test_") or symbol in seen_defs:
                    continue
                seen_defs.add(symbol)
                defs.append({"name": symbol, "kind": kind_label, "file": name})
                break
    for param in params_by_name.values():
        s = settings_by_name.get(param["name"])
        merged = dict(param)
        if s:
            merged["title"] = s.get("title", "")
            merged["descr"] = s.get("descr", "")
            merged["group"] = s.get("group", "")
        info["params_added"].append(merged)
    for s in settings_by_name.values():
        if s["name"] not in params_by_name:
            info["settings_added"].append(s)
    info["defs_added"] = defs[:6]
    return info


def unescape_descr(value):
    text = str(value or "")
    text = text.replace("\\n", "\n").replace('\\"', '"').replace("\\\\", "\\")
    return text


def summarize_setting_fact(param):
    name = param["name"]
    pieces = [f"새 설정 `{name}`"]
    title = (param.get("title") or "").strip()
    if title:
        pieces.append(f"「{title}」")
    extras = []
    if param.get("group"):
        extras.append(f"분류 {param['group']}")
    if param.get("kind"):
        kind_text = param["kind"]
        if param.get("default") != "":
            kind_text += f", 기본 {param['default']}"
        extras.append(kind_text)
    text = "".join(pieces)
    if extras:
        text += f" ({', '.join(extras)})"
    descr = (param.get("descr") or "").strip()
    comment = (param.get("comment") or "").strip()
    first_line = descr.splitlines()[0].strip() if descr else ""
    if not first_line and comment:
        first_line = comment
    if first_line:
        first_line = re.split(r"(?<=[.!?])\s+", first_line)[0]
        text += f": {one_line(first_line, 90)}"
    return text


def summarize_defs(defs):
    grouped = {}
    for item in defs:
        grouped.setdefault(item["kind"], [])
        if item["name"] not in grouped[item["kind"]]:
            grouped[item["kind"]].append(item["name"])
    parts = []
    for kind in ("함수", "구조체", "클래스"):
        names = grouped.get(kind) or []
        if not names:
            continue
        shown = ", ".join(f"`{n}`" for n in names[:3])
        more = f" 외 {len(names) - 3}개" if len(names) > 3 else ""
        parts.append(f"추가 {kind} {shown}{more}")
    return parts


def short_path(path, limit=46):
    path = str(path or "")
    if len(path) <= limit:
        return path
    tail = path
    parts = path.split("/")
    while len(parts) > 1 and len("…/" + "/".join(parts[1:])) <= limit:
        parts = parts[1:]
        tail = ("…/" if len(parts) < len(path.split("/")) else "") + "/".join(parts)
    if len(tail) <= limit:
        return tail
    return "…" + tail[-(limit - 1):]


def file_change_brief(files, limit=3):
    cleaned = []
    for item in files or []:
        name = item.get("filename") if isinstance(item, dict) else str(item)
        if not name:
            continue
        cleaned.append(
            {
                "filename": name,
                "additions": int((item.get("additions") if isinstance(item, dict) else 0) or 0),
                "deletions": int((item.get("deletions") if isinstance(item, dict) else 0) or 0),
                "status": item.get("status") if isinstance(item, dict) else None,
            }
        )
    if not cleaned:
        return ""
    ranked = sorted(cleaned, key=lambda f: (-(f["additions"] + f["deletions"]), f["filename"]))
    parts = []
    for item in ranked[:limit]:
        parts.append(
            f"`{short_path(item['filename'], 46)}`(+{item['additions']}/-{item['deletions']})"
        )
    text = ", ".join(parts)
    if len(cleaned) > limit:
        text += f" 외 {len(cleaned) - limit}개"
    return text


def file_area(path):
    p = str(path or "")
    low = p.lower()
    base = p.rsplit("/", 1)[-1].lower()
    if p.startswith(".github/"):
        return "CI·자동화"
    if p.startswith("docs/") or "/docs/" in p or low.startswith("docs/"):
        return "문서"
    if (
        base == "params_keys.h"
        or base == "carrot_settings.json"
        or "/params.rs" in p
        or "/params.py" in p
        or "setting_profiles" in p
    ):
        return "설정"
    if any(
        key in p
        for key in (
            "tools/jetlink/",
            "rust/crates/jetlink/",
            "third_party/jetlink/",
            "selfdrive/modeld/jetlink/",
            "jetlink/data/",
        )
    ):
        return "젯슨 JetLink"
    if (
        "cluster_renderer" in base
        or "selfdrive/carrot/cluster/" in p
        or "/hud/" in p
        or base.startswith("hud")
        or "ui-application" in p and "hud" in low
    ):
        return "K9 HUD"
    if (
        "startup-ui" in p
        or "device_build" in base
        or "device_prebuild" in base
        or "prebuild" in base
        or p.startswith("rust/tools/")
    ):
        return "빌드 도구"
    if any(
        key in p
        for key in (
            "rust/crates/controlsd/",
            "rust/crates/control-policy/",
            "rust/crates/torqued/",
            "rust/crates/kova-control/",
            "selfdrive/controls/",
        )
    ):
        return "조향 제어"
    if any(
        key in p
        for key in (
            "rust/crates/plannerd/",
            "rust/crates/drivingd/",
            "rust/crates/driving-modeld/",
            "rust/crates/longitudinal_planner/",
            "selfdrive/modeld/",
        )
    ):
        return "주행 플래너"
    if p.startswith(("opendbc/", "opendbc_repo/")):
        return "차량 정의(opendbc)"
    if any(key in p for key in ("rust/crates/card/", "rust/crates/can/", "rust/crates/radar", "selfdrive/car/")):
        return "차량·CAN"
    if "carrot-server" in p or "selfdrive/carrot/web/" in p or "/web/" in p:
        return "당근웹"
    if p.startswith("rust/"):
        return "콤마 러스트"
    if p.startswith("openpilot/selfdrive/carrot/"):
        return "당근(콤마)"
    if p.startswith("openpilot/"):
        return "콤마"
    return "기타"


def areas_for_files(files, limit=3):
    counts = {}
    for item in files or []:
        name = item.get("filename") if isinstance(item, dict) else str(item)
        if not name:
            continue
        area = file_area(name)
        counts[area] = counts.get(area, 0) + 1
    if not counts:
        return []
    ordered = sorted(counts, key=lambda name: (name == "기타", -counts[name]))
    return ordered[:limit]


# --------------------------------------------------------------------------- #
# GitHub compare / commit helpers
# --------------------------------------------------------------------------- #
def compare_range(repo, old, new):
    try:
        return gh_api(f"repos/{repo}/compare/{old}...{new}")
    except GhError as exc:
        if exc.status in (404, 422):
            return None
        raise


def commit_detail(repo, sha):
    try:
        return gh_api(f"repos/{repo}/commits/{sha}")
    except GhError as exc:
        if exc.status in (404, 422):
            return None
        raise


def recent_commits(repo, sha, limit=10):
    try:
        data = gh_api(f"repos/{repo}/commits?sha={sha}&per_page={limit}")
    except GhError:
        return []
    return data if isinstance(data, list) else []


def _commit_date(entry):
    commit = entry.get("commit", {}) or {}
    return (
        (commit.get("committer") or {}).get("date")
        or (commit.get("author") or {}).get("date")
        or ""
    )


def _commit_subject(entry):
    commit = entry.get("commit", {}) or {}
    message = commit.get("message") or ""
    return message.splitlines()[0] if message else ""


def _commit_message(entry):
    return ((entry.get("commit") or {}).get("message")) or ""


def _parse_kst(iso_date):
    text = str(iso_date or "").strip()
    if not text:
        return ""
    try:
        dt = datetime.fromisoformat(text.replace("Z", "+00:00"))
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt.astimezone(KST).strftime("%m-%d %H:%M")
    except ValueError:
        return ""


def _author_short(entry):
    commit = entry.get("commit") or {}
    author = (commit.get("author") or {}).get("name") or (entry.get("author") or {}).get("login") or ""
    return re.sub(r"\[bot\]$", "", str(author)).strip() or "?"


def _is_pin_commit(entry):
    subject = _commit_subject(entry)
    name = str(((entry.get("commit") or {}).get("author") or {}).get("name") or "")
    low = subject.lower()
    if "자동 서명 핀" in subject:
        return True
    if "github-actions" in name and "호스트" in subject and "핀" in subject:
        return True
    if "github-actions" in name and low.startswith("chore(jetlink)") and "핀" in subject:
        return True
    return False


def _is_merge_commit(entry):
    return len(entry.get("parents") or []) > 1


def _commit_score(entry):
    subject = _commit_subject(entry)
    message = _commit_message(entry)
    score = 0
    type_ko, _, _ = split_conventional(subject)
    if type_ko in ("새 기능", "버그 수정", "성능 개선", "구조 정리"):
        score += 3
    elif type_ko in ("시험", "문서", "CI", "서식"):
        score += 1
    if has_hangul(subject):
        score += 2
    body = "\n".join(message.splitlines()[1:])
    if has_hangul(body):
        score += 2
    elif len(body.strip()) > 60:
        score += 1
    if _is_merge_commit(entry):
        score -= 2
    author = str(((entry.get("commit") or {}).get("author") or {}).get("name") or "")
    if "github-actions" in author:
        score -= 2
    return score


def _kst_dt(iso_date):
    text = str(iso_date or "").strip()
    if not text:
        return datetime.fromtimestamp(0, tz=timezone.utc)
    try:
        dt = datetime.fromisoformat(text.replace("Z", "+00:00"))
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt
    except ValueError:
        return datetime.fromtimestamp(0, tz=timezone.utc)


def _is_big_change(entry):
    return False


def build_commit_insight(repo, entry, detail=None, extra_facts=None):
    """Build a Korean detail insight for one commit."""
    sha = entry.get("sha") or ""
    sha7 = sha[:7]
    message = _commit_message(entry)
    if not message and detail:
        message = ((detail.get("commit") or {}).get("message")) or ""
    subject_raw = message.splitlines()[0] if message else ""
    subject_clean = re.sub(r"\s*\[(?:skip ci|ci skip|no ci)\]\s*", " ", subject_raw, flags=re.I).strip()
    type_ko, scope, rest = split_conventional(subject_clean)
    type_label = type_ko or "변경"
    if scope:
        scope_ko = translate_scope(scope)
        type_label = f"{type_ko}({scope_ko})" if type_ko else scope_ko
    date_iso = _commit_date(entry)
    if not date_iso and detail:
        date_iso = ((detail.get("commit") or {}).get("author") or {}).get("date") or ""
    kst = _parse_kst(date_iso)
    author = _author_short(entry if entry.get("commit") else detail or {})
    if has_hangul(subject_clean):
        display = rest if (type_ko or scope) and rest else subject_clean
    else:
        display = gloss_phrase(rest, 140) if rest and (type_ko or scope) else gloss_phrase(subject_clean, 140)
    notes = ko_body_notes(message, max_items=2)
    files_line = ""
    facts = []
    if detail:
        analysis = analyze_commit_diff(detail)
        files_line = file_change_brief(detail.get("files") or [])
        for param in analysis["params_added"]:
            facts.append(summarize_setting_fact(param))
        for setting in analysis["settings_added"]:
            facts.append(summarize_setting_fact(setting))
        facts.extend(summarize_defs(analysis["defs_added"]))
        if analysis["deleted_files"]:
            names = ", ".join(f"`{short_path(n, 40)}`" for n in analysis["deleted_files"][:2])
            facts.append(f"삭제 파일 {names}")
        if analysis["renamed"]:
            old_name, new_name = analysis["renamed"][0]
            facts.append(f"이름 변경 `{short_path(old_name, 34)}` → `{short_path(new_name, 34)}`")
    if extra_facts:
        facts.extend([f for f in extra_facts if f])
    return {
        "sha": sha,
        "sha7": sha7,
        "type_label": type_label,
        "author": author,
        "kst": kst,
        "subject": subject_clean,
        "display": display,
        "notes": notes,
        "files_line": files_line,
        "facts": facts,
    }


def format_commit_bullet(insight, prefix="", suffix_facts=None, notes_override=None):
    """Render one Discord markdown bullet from an insight dict."""
    head = f"- {prefix}`{insight['sha7']}` **{insight['type_label']}**"
    meta = [part for part in (insight.get("author"), f"{insight['kst']} KST" if insight.get("kst") else "") if part]
    if meta:
        head += " · " + " · ".join(meta)
    if insight.get("display"):
        head += f" — {insight['display']}"
    lines = [head]
    notes = notes_override if notes_override is not None else insight.get("notes") or []
    if notes:
        lines.append("  " + " ".join(notes))
    facts = []
    if insight.get("files_line"):
        facts.append(f"변경: {insight['files_line']}")
    facts.extend(insight.get("facts") or [])
    if suffix_facts:
        facts.extend(suffix_facts)
    if facts:
        lines.append("  " + " · ".join(facts))
    return "\n".join(lines)


def select_highlights(ordered, limit=4):
    """Pick the most significant commits (newest first) plus pin-commit groups."""
    pins = [entry for entry in ordered if _is_pin_commit(entry)]
    normals = [entry for entry in ordered if not _is_pin_commit(entry)]
    scored = sorted(
        normals,
        key=lambda entry: (-_commit_score(entry), -_kst_dt(_commit_date(entry)).timestamp()),
    )
    picked = scored[:limit]
    picked.sort(key=lambda entry: _kst_dt(_commit_date(entry)).timestamp(), reverse=True)
    picked_shas = {entry.get("sha") for entry in picked}
    rest = [entry for entry in normals if entry.get("sha") not in picked_shas]
    rest.sort(key=lambda entry: _kst_dt(_commit_date(entry)).timestamp(), reverse=True)
    return picked, rest, pins


def build_pin_bullet(repo, pins):
    """Group the auto-sign pin commits into one detailed bullet."""
    pins_sorted = sorted(pins, key=lambda entry: _kst_dt(_commit_date(entry)).timestamp(), reverse=True)
    head = pins_sorted[0]
    detail = commit_detail(repo, head.get("sha") or "")
    names = [f.get("filename") for f in (detail or {}).get("files") or [] if f.get("filename")]
    files_text = ""
    if names:
        files_text = ", ".join(f"`{short_path(n, 52)}`" for n in names[:3])
        if len(names) > 3:
            files_text += f" 외 {len(names) - 3}개"
    latest_subject = one_line(
        re.sub(r"\s*\[(?:skip ci|ci skip)\]\s*", " ", _commit_subject(head), flags=re.I).strip(), 90
    )
    count = len(pins)
    sha7 = head.get("sha", "")[:7]
    kst = _parse_kst(_commit_date(head))
    parts = [f"- `{sha7}` 외 {count - 1}건 · **자동 서명 핀 {count}건** · github-actions" + (f" · {kst} KST" if kst else "")]
    detail_line = "  젯슨 호스트 묶음 서명 핀 자동 갱신"
    if files_text:
        detail_line += f" — {files_text} 갱신"
    if latest_subject:
        detail_line += f" (최신: {latest_subject})"
    parts.append(detail_line)
    return "\n".join(parts)


def build_rest_line(rest):
    if not rest:
        return ""
    shown = rest[:3]
    items = []
    for entry in shown:
        sha7 = (entry.get("sha") or "")[:7]
        subject = one_line(_commit_subject(entry), 34)
        items.append(f"`{sha7}` {subject}")
    more = f" 외 {len(rest) - len(shown)}건" if len(rest) > len(shown) else ""
    return f"- 그 외 {len(rest)}건 — " + " · ".join(items) + more


def summarize_highlights(repo, ordered, limit=4, detail_cache=None):
    """Return (summary_lines, detail_fetcher) for the 🇰🇷 요약 section."""
    picked, rest, pins = select_highlights(ordered, limit=limit)
    cache = detail_cache if detail_cache is not None else {}
    lines = []
    for entry in picked:
        sha = entry.get("sha") or ""
        detail = cache.get(sha)
        if detail is None:
            detail = commit_detail(repo, sha)
            cache[sha] = detail
        insight = build_commit_insight(repo, entry, detail)
        lines.append(format_commit_bullet(insight))
    if pins:
        if len(pins) > 1:
            lines.append(build_pin_bullet(repo, pins))
        else:
            entry = pins[0]
            sha = entry.get("sha") or ""
            detail = cache.get(sha)
            if detail is None:
                detail = commit_detail(repo, sha)
                cache[sha] = detail
            insight = build_commit_insight(repo, entry, detail)
            lines.append(format_commit_bullet(insight))
    rest_line = build_rest_line(rest)
    if rest_line:
        lines.append(rest_line)
    if not lines:
        lines.append("- 변경 커밋 정보를 가져오지 못했습니다.")
    return lines


# --------------------------------------------------------------------------- #
# Branch target labels
# --------------------------------------------------------------------------- #
_TARGET_LABELS = {
    ("2020K9/carrotpilot", "rust"): "젯슨 Springbok · 콤마 Scarab · K9 러스트",
    ("2020K9/carrotpilot", "carrot-wip"): "K9 튜닝 · 젯슨 HUD · 콤마",
    ("2020K9/carrotpilot", "carrot-nav"): "카링킷 내비 · 콤마",
    ("2020K9/carrotpilot", "rust-t6w5-split"): "T6w5 모델 분리",
    ("ajouatom/openpilot", "bin9208/carrot-rust-dev"): "상류 러스트 · 당근 러스트 개발",
    ("ajouatom/openpilot", "carrot-wip"): "당근 원본 (콤마·K9 원본)",
    ("bin9208/openpilot-rust", "codex/md-upstream-sync"): "상류 러스트 · md 상류 동기화",
    ("janpoo6427/kovapilot", "master-jh"): "코바파일럿 (kovapilot) · K9",
    ("janpoo6427/kovapilot", "master"): "코바파일럿 (kovapilot) · K9",
    ("janpoo6427/kovapilot", "release"): "코바파일럿 릴리스",
    ("2020K9/kovapilot", "master"): "코바 제어기 · K9",
    ("2020K9/kovapilot-opendbc", "master"): "코바 차량정의 · K9",
}


_SCOPE_WORDS = {
    "hud": "HUD",
    "jetlink": "젯슨 JetLink",
    "prebuild": "프리빌드",
    "model": "모델",
    "settings": "설정",
    "carrot-man": "carrot-man",
    "card": "차량 카드",
    "manager": "관리자(manager)",
    "desire": "desire",
    "proclogd": "proclogd",
    "hardwared": "hardwared",
    "ui": "UI",
    "web": "웹",
    "carrot web": "당근웹",
    "web and usb hud": "웹·USB HUD",
    "startup-ui": "startup-ui",
    "docs": "문서",
    "carrot-navi": "당근 내비",
    "carrot": "당근",
    "plannerd": "주행 플래너(plannerd)",
    "casper ev": "Casper EV",
    "carrot-server": "당근웹",
}


def translate_scope(scope):
    parts = [p.strip() for p in str(scope or "").split(",") if p.strip()]
    words = [_SCOPE_WORDS.get(p.lower(), p) for p in parts]
    if len(words) > 1:
        return ",".join(words)
    return words[0] if words else ""


def branch_target_label(repo, branch):
    label = _TARGET_LABELS.get((repo, branch))
    if label:
        return label
    if repo.startswith("2020K9/"):
        return "K9 · 콤마·젯슨"
    if repo == "ajouatom/openpilot":
        return "당근 원본 파생"
    if repo == "bin9208/openpilot-rust":
        return "상류 러스트"
    if "kovapilot" in repo:
        return "코바파일럿"
    return repo


# --------------------------------------------------------------------------- #
# Full change embed builder
# --------------------------------------------------------------------------- #
def build_change_embed(change, highlight_limit=None):
    """Build one detailed Discord embed for a branch change (steering format)."""
    repo = change["repo"]
    branch = change["branch"]
    kind = change["kind"]
    old = change.get("old")
    new = change["new"]

    commits = []
    stats = {}
    files = []
    note = ""

    if kind == "updated":
        comparison = compare_range(repo, old, new)
        if comparison:
            commits = comparison.get("commits") or []
            stats = comparison.get("stats") or {}
            files = comparison.get("files") or []
            if comparison.get("status") == "diverged":
                note = "⚠️ 브랜치 이력이 갈라짐(강제 푸시·재작성 포함) — `old..new` 비교 기준"
        else:
            note = "⚠️ 이전 커밋을 찾지 못해 최신 커밋 기준으로 표시"
    if kind == "new_branch":
        commits = recent_commits(repo, new, 10)
        detail = commit_detail(repo, new)
        if detail:
            stats = detail.get("stats") or {}
            files = detail.get("files") or []
        note = "새 브랜치 — 최신 커밋 기준 변경량·파일 수"

    if kind == "updated" and not commits and not stats:
        detail = commit_detail(repo, new)
        if detail:
            stats = detail.get("stats") or {}
            files = detail.get("files") or []
            note = note or "최신 커밋 기준"
        commits = recent_commits(repo, new, 10)

    ordered = sorted(commits, key=_commit_date)
    total_commits = len(ordered)

    additions = int(stats.get("additions", 0) or 0)
    deletions = int(stats.get("deletions", 0) or 0)
    if additions == 0 and deletions == 0 and files:
        for item in files:
            additions += int(item.get("additions", 0) or 0)
            deletions += int(item.get("deletions", 0) or 0)
    changed_files = len(files) if files else int(stats.get("total", 0) or 0)

    areas = areas_for_files(files)
    area_text = "·".join(areas)
    target = branch_target_label(repo, branch)

    if kind == "new_branch":
        title = f"🆕 {branch} · 새 브랜치 · {target}"
        stat_line = (
            f"`{new[:7]}` (새 브랜치)   `+{additions}` / `-{deletions}`"
            f" · 파일 {changed_files}개 변경"
        )
        url = f"https://github.com/{repo}/tree/{branch}"
    else:
        title = f"🔄 {branch} · {target}"
        stat_line = (
            f"`{(old or '')[:7]}` → `{new[:7]}`   `+{additions}` / `-{deletions}`"
            f" · 파일 {changed_files}개 변경"
        )
        url = f"https://github.com/{repo}/compare/{old}...{new}"

    description = []
    target_line = f"**📌 브랜치 · 대상**: `{branch}` · {target}"
    if area_text:
        target_line += f" · 변경 영역: {area_text}"
    description.append(target_line)
    description.append(stat_line)
    if note:
        description.append(note)

    if kind == "new_branch":
        description.append(f"**📝 최근 커밋 {total_commits}개**")
    else:
        description.append(f"**📝 커밋 {total_commits}개**")
    if ordered:
        for entry in list(reversed(ordered))[:10]:
            sha7 = (entry.get("sha") or "")[:7]
            description.append(f"> `{sha7}` {one_line(_commit_subject(entry), 110)}")
        if total_commits > 10:
            description.append(f"> … 외 {total_commits - 10}건")
    else:
        description.append("> 커밋 목록을 가져오지 못했습니다")

    description.append("**🇰🇷 요약**")
    if highlight_limit is None:
        highlight_limit = 4 if total_commits <= 8 else 5
    summary_lines = summarize_highlights(repo, ordered, limit=highlight_limit)
    description.extend(summary_lines)

    owner = repo.split("/", 1)[0]
    return {
        "color": None,  # caller sets route colour
        "author": {
            "name": repo,
            "url": f"https://github.com/{repo}",
            "icon_url": f"https://github.com/{owner}.png",
        },
        "title": truncate(title, 250),
        "url": url,
        "description": "\n".join(description),
    }


# --------------------------------------------------------------------------- #
# Optional LLM polish (only when a key is provided; deterministic fallback)
# --------------------------------------------------------------------------- #
def llm_polish(text, model=None):
    """Optionally polish Korean text through an OpenAI-compatible endpoint."""
    key = (os.environ.get("SUMMARY_LLM_API_KEY") or os.environ.get("OPENAI_API_KEY") or "").strip()
    if not key:
        return text
    base = (os.environ.get("SUMMARY_LLM_BASE_URL") or "https://api.openai.com/v1").rstrip("/")
    model = model or os.environ.get("SUMMARY_LLM_MODEL") or "gpt-4o-mini"
    body = json.dumps(
        {
            "model": model,
            "temperature": 0.2,
            "messages": [
                {"role": "system", "content": "한국어 기술 요약을 짧고 정확하게 다듬어라. 고유 식별자는 유지."},
                {"role": "user", "content": text},
            ],
        }
    ).encode("utf-8")
    try:
        request = urllib.request.Request(
            f"{base}/chat/completions",
            data=body,
            method="POST",
            headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
        )
        with urllib.request.urlopen(request, timeout=25) as response:
            data = json.loads(response.read().decode("utf-8"))
        out = data["choices"][0]["message"]["content"].strip()
        return out or text
    except Exception:
        return text
