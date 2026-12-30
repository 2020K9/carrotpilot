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

# Extra vocabulary for the commit messages seen in the watched upstream repos
# (openpilot / carrot-rust / kovapilot). Kept as one more update block so the
# longest-key regex below picks these phrases up automatically.
_GLOSSARY.update({
    # car makes / models
    "hyundai": "현대차", "kia": "기아", "genesis": "제네시스", "honda": "혼다",
    "toyota": "토요타", "lexus": "렉서스", "ford": "포드", "chevrolet": "쉐보레",
    "tesla": "테슬라", "subaru": "스바루", "mazda": "마즈다", "volkswagen": "폭스바겐",
    "chrysler": "크라이슬러", "rivian": "리비안", "nissan": "닛산",
    "elantra": "아반떼", "avante": "아반떼", "sonata": "쏘나타", "grandeur": "그랜저",
    "carnival": "카니발", "sorento": "쏘렌토", "sportage": "스포티지", "ioniq 5": "아이오닉 5",
    "ioniq": "아이오닉", "kona": "코나", "tucson": "투싼", "santa fe": "싼타페",
    "palisade": "팰리세이드", "casper": "캐스퍼",
    "hda": "HDA(고속도로 주행 보조)", "sla": "SLA(속도 제한 보조)",
    "fca": "FCA(전방 충돌 방지)", "bvm": "BVM(사각지대 영상)", "acc": "ACC(차간거리 유지)",
    "atc": "ATC(교차로·회전 보조)", "scc": "SCC(스마트 크루즈 컨트롤)",
    "panda": "판다(Panda)", "comma 3x": "콤마 3X", "comma 3": "콤마 3",
    "comma four": "콤마 4", "c3x": "콤마 3X", "c4": "콤마 4", "c3": "콤마 3",
    "egpu": "외장 GPU(eGPU)", "jetson": "젯슨(Jetson)", "onroad": "주행 화면(onroad)",
    "springbock": "Springbock", "scarab": "Scarab", "parallax": "Parallax",
    "carstate": "CarState(차량 상태)", "controlsstate": "controlsState(제어 상태)",
    "carrot-man": "carrot-man", "carrot-server": "carrot-server", "carrot-recovery": "carrot-recovery",
    "carrot-navi": "carrot-navi", "carrotassist": "CarrotAssist", "ccnc": "CCNC(현대 내비·계기판)",
    "modeld": "modeld(모델 프로세스)", "drivingd": "drivingd(주행)", "plannerd": "plannerd(플래너)",
    "selfdrived": "selfdrived(감독)", "pandad": "pandad(판다 프로세스)",
    # words common in upstream commit titles
    "shallow": "얕은", "depth": "깊이", "tip": "최신 끝", "deliver": "전달",
    "indicator": "방향지시등", "indicators": "방향지시등", "approach": "접근",
    "turn pocket": "회전 차로", "pocket": "회전 차로", "override": "운전자 개입",
    "history": "이력", "polling": "주기적 확인", "strength": "세기",
    "gap": "차간 거리", "gaps": "차간 거리", "explain": "설명", "monitoring": "감시",
    "automatically": "자동으로", "refinement": "정밀 조정", "accepted": "받아들인",
    "policies": "정책", "edge": "경계", "edges": "경계", "sustained": "지속되는",
    "sharp": "급한", "arrival": "도착", "arrivals": "도착", "instruction": "안내",
    "age": "경과 시간", "succeed": "성공", "formatter": "코드 정리 도구", "touched": "건드린",
    "needed": "필요한", "abandoned": "남아 있던", "actions": "동작", "tools": "도구",
    "foreign": "외부", "add-ons": "추가 기능", "extrapolation": "예측 연장",
    "forecast": "예측", "effect": "효과", "seventh": "일곱 번째", "compiler": "컴파일러",
    "warnings": "경고", "warning": "경고", "indices": "인덱스", "index": "인덱스",
    "phone": "폰", "connected": "연결된", "factor": "계수", "probe": "시험",
    "distance": "거리", "distances": "거리", "warm": "미리 준비", "stall": "멈춤",
    "stalls": "멈춤", "moving": "움직이는", "bounded": "범위가 정해진",
    "precompute": "미리 계산", "native": "네이티브", "layout": "배치", "layouts": "배치",
    "reuse": "재사용", "handoff": "넘김", "traffic": "교통", "standby": "대기",
    "big": "큰", "action": "동작", "package": "패키지", "packages": "패키지",
    "bring": "들여오기", "modern": "모던", "closely": "더 가깝게",
    "queues": "대기열", "limiter": "속도 제한", "sync": "동기화", "zones": "대역", "zone": "대역",
    "loading": "불러오기", "picture": "사진", "drawn": "그린", "unresponsive": "응답 없는",
    "long": "긴", "commands": "명령", "command": "명령", "centring": "차선 중앙 유지",
    "centering": "차선 중앙 유지", "gradually": "점차", "learns": "학습",
    "standalone": "독립형", "convention": "규약", "wire": "연결", "direct": "직접",
    "diagnostic": "진단", "response": "응답", "handling": "처리", "front-relative": "앞차 기준",
    "merger": "병합기", "testing": "시험", "beside": "옆에", "guidance": "길안내",
    "same-speed": "동일 속도", "needs": "필요", "ramp": "램프", "extras": "추가 항목",
    "popup": "팝업", "zoom": "확대", "parser": "해석기", "jerk": "가속도 변화",
    "boost": "보강", "passes": "전달", "prepared": "준비된", "plot": "그래프",
    "clearance": "간격", "centered": "가운데 정렬", "offset": "치우친",
    "whole-metre": "1미터 단위", "signs": "표지", "consistent": "일관된",
    "communication": "통신", "alerts": "경고", "alert": "경고", "clone": "복제본",
    "speed camera": "속도위반 단속 카메라", "speed cameras": "속도위반 단속 카메라",
    "speed sign": "속도 표지", "speed signs": "속도 표지", "remaining": "남은",
    "tenths": "0.1 단위", "meter": "미터", "meters": "미터", "metre": "미터", "metres": "미터",
    "pycapnp": "pycapnp", "actuator": "액추에이터", "timestamp": "타임스탬프",
    "time zone": "시간대", "time zones": "시간대", "packing": "묶음 처리",
    "metadata": "부가 정보", "hot paths": "자주 실행되는 경로", "hot path": "자주 실행되는 경로",
    "msgq": "msgq(프로세스 간 메시지 큐)", "socket": "소켓", "header": "헤더",
    "gil": "GIL(파이썬 전역 잠금)", "polled": "미리 확인해 둔", "redundant": "불필요한",
    "scans": "검사", "scan": "검사", "bluetooth": "블루투스", "daemon": "데몬",
    "delivery": "전달", "withdrawal": "철회", "cereal": "cereal(내부 메시지 형식)",
    "assistant": "어시스턴트", "vision": "카메라 인식", "appended": "덧붙인",
    "fields": "필드", "read-only": "읽기 전용", "schema": "스키마(구조표)",
    "fresh": "새로 받은", "cached": "캐시된", "revoke": "취소", "pending": "대기 중인",
    "maneuvers": "기동", "promptly": "즉시", "verified": "검증된", "link": "연결",
    "research": "연구", "snapshot": "스냅샷(현재 값 사본)", "retired": "더 이상 쓰지 않는",
    "summary": "요약", "extractor": "추출기", "retire": "없애기", "personal": "개인",
    "comparison": "비교", "weights": "가중치", "participation": "참여", "alongside": "함께",
    "synchronous": "동기식", "cover": "포함", "overlapped": "겹친", "integration": "통합",
    "logging": "기록", "overlap": "겹쳐 실행", "preparation": "준비", "navigation": "길안내",
    "reconnects": "재연결", "engaged": "켜진", "green": "초록색", "above": "위", "row": "줄",
    "panel": "패널", "training": "학습", "limitations": "한계", "lab": "실험", "study": "연구",
    "reject": "거부", "peers": "상대 기기", "scale": "조정", "danger": "위험",
    "closing": "가까워질 때", "blind spot": "사각지대", "colors": "색", "alignment": "정렬",
    "connection": "연결", "sessions": "세션", "isolate": "분리", "i/o": "입출력",
    "transfer": "전송", "browsers": "브라우저", "dependencies": "의존성", "unrelated": "관련 없는",
    "feature": "기능", "imports": "불러오기", "spec": "규격 문서", "oom": "메모리 부족(OOM)",
    "guard": "보호 장치", "capture": "캡처", "source": "원본", "bridged": "끊긴 구간을 건넌",
    "entry": "진입", "sensor": "센서", "fixtures": "시험 재료", "re-entry": "재진입",
    "slowing": "느려지는", "refine": "다듬기", "following": "뒤따르기",
    "geometry": "형상 정보", "bundles": "묶음", "frames": "프레임", "crashes": "비정상 종료",
    "outlast": "더 오래 이어지면", "initialize": "초기화", "selection": "선택",
    "lateral": "횡방향(조향)", "yield": "양보", "exits": "종료", "runtime": "런타임",
    "retraining": "재학습", "profiles": "프로필", "dismiss": "닫기", "visible": "보이는",
    "dialogs": "대화상자", "android": "안드로이드", "optimized": "최적화된",
    "sign": "서명", "signed": "서명된", "pin": "고정", "pinned": "고정된",
    "can-fd": "CAN-FD", "canfd": "CAN-FD", "arm64": "ARM64",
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


def diff_excerpt(detail, max_files=5, max_lines=24, limit=1000):
    """Short added/removed diff lines for the LLM prompt (grounding)."""
    lines = []
    used_lines = 0
    used_files = 0
    for item in (detail or {}).get("files") or []:
        if not isinstance(item, dict):
            continue
        name = item.get("filename") or ""
        if not name or _is_test_path(name):
            continue
        patch = item.get("patch") or ""
        if not patch:
            continue
        picked = []
        for pl in patch.splitlines():
            if pl.startswith(("+++", "---", "@@", "diff ", "index ")):
                continue
            if pl.startswith(("+", "-")):
                picked.append(pl[0] + " " + one_line(pl[1:], 140))
            if len(picked) >= 10:
                break
        if not picked:
            continue
        lines.append(f"{short_path(name, 60)}:")
        lines.extend("  " + p for p in picked)
        used_lines += len(picked)
        used_files += 1
        if used_lines >= max_lines or used_files >= max_files:
            break
    return "\n".join(lines)[:limit]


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
    file_names = [
        f.get("filename") for f in ((detail or {}).get("files") or []) if isinstance(f, dict) and f.get("filename")
    ]
    body_text = "\n".join(_body_text_lines(message))
    excerpt = diff_excerpt(detail) if detail else ""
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
        "body": body_text,
        "files": file_names[:8],
        "diff": excerpt,
        "sentence": ko_commit_sentence(message, file_names),
    }


def _body_text_lines(message):
    """Commit body text with trailers stripped (input for the LLM prompt)."""
    _, bullets, paragraphs = _body_lines(message)
    lines = []
    if paragraphs:
        lines.append(" ".join(paragraphs))
    lines.extend(bullets)
    return lines


def format_commit_bullet(insight, prefix="", suffix_facts=None, notes_override=None, sentence=None):
    """Render one clean Discord bullet: `- <sha7> <쉬운 한국어 문장>`.

    No file path / function name listing: the sentence says what changed and why.
    `sentence` (LLM summary) overrides the deterministic insight sentence.
    """
    text = (sentence or "").strip() or str(insight.get("sentence") or "").strip()
    if not text:
        text = one_line(insight.get("display") or insight.get("subject") or "", 300)
    text = one_line(text, 380)
    if text and not text.endswith((".", "!", "?", "…", ")")):
        text += "."
    head = f"- {prefix}`{insight['sha7']}` {text}"
    facts = [f for f in (suffix_facts or []) if f]
    if facts:
        head += " · " + " · ".join(facts)
    return head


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


def _cached_detail(repo, sha, cache):
    detail = cache.get(sha)
    if detail is None:
        detail = commit_detail(repo, sha)
        cache[sha] = detail
    return detail


def summarize_highlights(repo, ordered, limit=4, detail_cache=None, context=""):
    """Return summary lines for the 🇰🇷 요약 section (LLM first, sentence fallback)."""
    picked, rest, pins = select_highlights(ordered, limit=limit)
    cache = detail_cache if detail_cache is not None else {}
    insights = []
    for entry in picked:
        sha = entry.get("sha") or ""
        detail = _cached_detail(repo, sha, cache)
        insights.append(build_commit_insight(repo, entry, detail))
    llm_map = {}
    if insights:
        llm_map = llm_summarize_commits(
            [
                {
                    "sha7": ins["sha7"],
                    "subject": ins["subject"],
                    "body": ins.get("body") or "",
                    "files": ins.get("files") or [],
                    "facts": ins.get("facts") or [],
                    "diff": ins.get("diff") or "",
                }
                for ins in insights
            ],
            context=context or repo,
        )
    lines = [format_commit_bullet(ins, sentence=llm_map.get(ins["sha7"])) for ins in insights]
    if pins:
        if len(pins) > 1:
            lines.append(build_pin_bullet(repo, pins))
        else:
            entry = pins[0]
            sha = entry.get("sha") or ""
            detail = _cached_detail(repo, sha, cache)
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


_SCOPE_WORDS.update({
    "hyundai": "현대차", "card": "차량 카드(card)", "pandad": "판다(pandad)",
    "panda": "판다(Panda)", "selfdrived": "감독(selfdrived)", "drivingd": "주행(drivingd)",
    "driving-modeld": "주행 모델", "modeld": "모델(modeld)", "parsingd": "해석(parsingd)",
    "sensord": "센서(sensord)", "controls": "제어", "controlsd": "제어(controlsd)",
    "longitudinal": "종방향(가감속)", "navigation": "길안내", "desire": "주행 의도(desire)",
    "noo": "NOO", "parallax": "Parallax", "settings": "설정", "build": "빌드",
    "prebuilt": "프리빌드", "tools": "도구", "web": "웹", "usb": "USB",
    "usb hud": "USB HUD", "web logs": "웹 로그", "screen recording": "화면 녹화",
    "shallow pull": "얕은 복제판 pull", "merge": "병합", "carrot-navi": "당근 내비",
    "carrot-server": "당근웹(carrot-server)", "carrot-recovery": "당근 복구(carrot-recovery)",
    "carrot-man": "carrot-man", "carrotassist": "CarrotAssist", "jetlink orin": "젯슨 Orin JetLink",
    "jetlink": "젯슨 JetLink", "manager": "관리자(manager)", "docs": "문서",
})


def translate_scope(scope):
    parts = [p.strip() for p in str(scope or "").split(",") if p.strip()]
    words = [_SCOPE_WORDS.get(p.lower(), p) for p in parts]
    if len(words) > 1:
        return "·".join(words)
    return words[0] if words else ""


# --------------------------------------------------------------------------- #
# Easy Korean sentence summaries (LLM first, deterministic sentence fallback)
# --------------------------------------------------------------------------- #
# GitHub Models was retired on 2026-07-30, so the LLM provider is an
# OpenAI-compatible endpoint keyed by SUMMARY_LLM_API_KEY. A Gemini API key
# (starts with "AIza" or "AQ.") automatically uses Google's OpenAI-compatible
# endpoint and the free-tier gemini-3.5-flash-lite model when no explicit
# SUMMARY_LLM_BASE_URL / SUMMARY_LLM_MODEL is given. With no key at all, one
# GitHub Models attempt is still made with the workflow token (harmless, it
# just logs the retirement error) and the deterministic sentence builder below
# is used. Secrets are only ever read from the environment.
GEMINI_OPENAI_BASE = "https://generativelanguage.googleapis.com/v1beta/openai"
GEMINI_KEY_PREFIXES = ("AIza", "AQ.")
GEMINI_DEFAULT_MODEL = "gemini-3.5-flash-lite"
GEMINI_FALLBACK_MODELS = ("gemini-3.5-flash-lite", "gemini-2.5-flash")
OPENAI_DEFAULT_BASE = "https://api.openai.com/v1"
OPENAI_DEFAULT_MODEL = "gpt-4o-mini"
GITHUB_MODELS_URL = "https://models.github.ai/inference/chat/completions"
GITHUB_MODELS_DEFAULT_MODEL = "openai/gpt-4o-mini"

_LLM_FAILED_PROVIDERS = set()


class LLMError(RuntimeError):
    def __init__(self, provider, status, detail):
        self.provider = provider
        self.status = status
        self.detail = detail
        super().__init__(f"{provider} status={status} {detail}")


def _llm_log(message):
    print(f"[summary] {message}", flush=True)


def reset_llm_state():
    """Clear the per-process LLM provider cache (used by tests)."""
    _LLM_FAILED_PROVIDERS.clear()


def is_gemini_key(key):
    return str(key or "").strip().startswith(GEMINI_KEY_PREFIXES)


def summary_llm_plan():
    """Return the ordered list of LLM provider attempts for this process."""
    plan = []
    key = (os.environ.get("SUMMARY_LLM_API_KEY") or os.environ.get("OPENAI_API_KEY") or "").strip()
    if key:
        base = (os.environ.get("SUMMARY_LLM_BASE_URL") or "").strip()
        gemini = is_gemini_key(key) or "generativelanguage.googleapis.com" in base
        if not base:
            base = GEMINI_OPENAI_BASE if gemini else OPENAI_DEFAULT_BASE
        model_env = (os.environ.get("SUMMARY_LLM_MODEL") or "").strip()
        if model_env:
            models = [model_env]
        elif gemini:
            models = list(GEMINI_FALLBACK_MODELS)
        else:
            models = [OPENAI_DEFAULT_MODEL]
        plan.append(
            {
                "name": "SUMMARY_LLM_API_KEY",
                "url": base.rstrip("/") + "/chat/completions",
                "models": models,
                "token": key,
                "gemini": gemini,
            }
        )
        return plan
    token = (os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or "").strip()
    if token:
        plan.append(
            {
                "name": "GitHub Models",
                "url": GITHUB_MODELS_URL,
                "models": [(os.environ.get("GITHUB_MODELS_MODEL") or GITHUB_MODELS_DEFAULT_MODEL).strip()],
                "token": token,
                "gemini": False,
            }
        )
    return plan


def _llm_http_error_detail(exc):
    status = getattr(exc, "code", None)
    try:
        raw = exc.read().decode("utf-8", "replace")
    except Exception:  # noqa: BLE001
        raw = ""
    detail = raw
    try:
        data = json.loads(raw)
        err = data.get("error")
        if isinstance(err, dict):
            detail = err.get("message") or raw
        elif isinstance(err, str):
            detail = err
    except Exception:  # noqa: BLE001
        pass
    return status, one_line(detail or f"HTTP {status}", 200)


def _call_chat(provider, model, messages, timeout=60, max_tokens=2500):
    body = json.dumps(
        {
            "model": model,
            "messages": messages,
            "temperature": 0.2,
            "max_tokens": max_tokens,
        }
    ).encode("utf-8")
    request = urllib.request.Request(
        provider["url"],
        data=body,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Accept": "application/json",
            "Authorization": f"Bearer {provider['token']}",
            "User-Agent": "carrotpilot-gha-watch/3.0",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:
        status, detail = _llm_http_error_detail(exc)
        raise LLMError(provider["name"], status, detail) from None
    except Exception as exc:  # noqa: BLE001
        raise LLMError(provider["name"], None, one_line(str(exc), 200)) from None
    try:
        data = json.loads(raw)
    except Exception:  # noqa: BLE001
        raise LLMError(provider["name"], 200, f"JSON 응답 아님: {one_line(raw, 120)}") from None
    try:
        content = data["choices"][0]["message"]["content"]
    except Exception:  # noqa: BLE001
        raise LLMError(provider["name"], 200, f"응답 형식 이상: {one_line(raw, 160)}") from None
    if isinstance(content, list):
        content = "".join(
            str(part.get("text") or "") if isinstance(part, dict) else str(part) for part in content
        )
    content = str(content or "").strip()
    if not content:
        raise LLMError(provider["name"], 200, "빈 응답")
    return content


def llm_chat_completion(messages, timeout=60, max_tokens=2500):
    """Call the configured LLM once; None when no provider works."""
    plan = summary_llm_plan()
    if not plan:
        _llm_log("LLM 설정 없음(SUMMARY_LLM_API_KEY 없음) — 규칙 기반 문장 요약을 사용합니다.")
        return None
    for provider in plan:
        name = provider["name"]
        if name in _LLM_FAILED_PROVIDERS:
            continue
        errors = []
        for model in provider["models"]:
            try:
                text = _call_chat(provider, model, messages, timeout=timeout, max_tokens=max_tokens)
                _llm_log(f"LLM 요약 성공 — provider={name} model={model}")
                return text
            except LLMError as exc:
                errors.append(f"{model}: {exc.detail}")
                if exc.status in (400, 404) and model != provider["models"][-1]:
                    continue
                break
            except Exception as exc:  # noqa: BLE001
                errors.append(f"{model}: {one_line(str(exc), 160)}")
                break
        _LLM_FAILED_PROVIDERS.add(name)
        _llm_log(f"LLM 요약 실패 — {name}: {' | '.join(errors)} — 규칙 기반 문장 요약으로 대체합니다.")
    return None


SUMMARY_LLM_SYSTEM_PROMPT = """너는 2020 기아 K9에 설치한 오픈파일럿(운전 보조·자율주행 보조 장치) 저장소의 새 커밋을 차주에게 설명하는 한국어 요약가다.
차주는 개발자가 아니므로, 초등학생도 바로 이해할 수 있을 만큼 쉽고 자세한 한국어로 설명하라.

규칙:
1. 입력된 커밋마다 정확히 한 줄로 "- <7자리 SHA>: <요약>" 형식으로 답한다. 다른 말·머리말·빈 줄을 넣지 않는다.
2. 각 요약은 "어떤 차/모듈에서 무엇을 고쳤거나 개선했거나 추가했는지"가 한눈에 들어오는 자연스러운 한국어 문장 1~2개로 쓴다. "~했습니다. / ~개선했습니다. / ~추가했습니다."로 끝낸다.
3. 어려운 영어 약어·기술 용어는 쉬운 말로 풀어서 설명하고, 꼭 필요한 이름만 괄호 안에 원래 이름을 함께 쓴다. (예: "CAN-FD(더 빠르게 주고받는 차량용 CAN 버스)", "SubMaster(화면에 띄울 값을 모아 두는 곳)")
4. 파일 경로·함수명·변수명은 나열하지 않는다. 어색한 직역투("사용 CLU11 크루즈 버튼 CN7" 같은 말) 금지.
5. 중요한 차종/모듈명(2020 기아 K9, 아반떼 CN7, 콤마(comma 3X/4), 젯슨(Jetson), Springbok, Scarab, Parallax, JetLink, NOO 등)과 주의사항(펌웨어 업데이트 필요, 재부팅 필요, 호환성/위험 주의 등)은 정확히 그대로 포함한다.
6. 2020 K9 / 구형 현대차 CAN / 콤마 / 젯슨에서 실제 주행·동작이 바뀌는 변경이면 문장 맨 앞에 [K9]·[콤마]·[젯슨] 중 해당 표시를 붙인다(여러 개면 "[K9][젯슨]"처럼). GitHub 워크플로·CI·문서만 바뀐 커밋에는 붙이지 않는다.
7. 반드시 제공된 제목·본문·바뀐 파일·diff 발췌에 실제로 나온 내용만 근거로 쓴다. 제목이 짧거나 정보가 없으면 짐작으로 기능을 지어내지 말고, diff에서 보이는 사실만 간단히 설명한다(예: "워크플로에 환경변수 3줄을 추가했습니다").
8. 이미 한국어인 제목도 차주가 이해하기 쉬운 말로 풀어서 다시 쓴다."""

_COMMON_NOTE = (
    "참고: 이 저장소는 2020 기아 K9에 오픈파일럿(콤마 3X/4)과 젯슨(Jetson) 보조 컴퓨터를 붙여 쓰는 개인 포크다. "
    "커밋 메시지에 나오는 Jetson/젯슨은 차 안에 붙인 보조 컴퓨터, 콤마(comma)는 운전 보조 본체, "
    "K9은 차종, 현대차 CAN은 차 안 통신선이다."
)


def _summary_prompt(commits, context=""):
    lines = [_COMMON_NOTE]
    if context:
        lines.append(f"저장소/브랜치: {context}")
    lines.append("")
    lines.append("아래 커밋들을 요약하라:")
    for idx, item in enumerate(commits, 1):
        lines.append(f"[{idx}] sha: {item.get('sha7', '')}")
        lines.append(f"제목: {one_line(item.get('subject') or '', 240)}")
        body = one_line(item.get("body") or "", 700)
        if body:
            lines.append(f"본문: {body}")
        files = item.get("files") or []
        if files:
            lines.append("바뀐 파일: " + ", ".join(str(f) for f in files[:8]))
        facts = item.get("facts") or []
        if facts:
            lines.append("특징: " + " / ".join(one_line(f, 120) for f in facts[:4]))
        diff = item.get("diff") or ""
        if diff:
            lines.append("diff 발췌:")
            lines.append(diff)
        lines.append("")
    return "\n".join(lines).strip()


_LLM_LINE_RE = re.compile(
    r"^(?:\d+[.)]\s*)?(?:[-*•]\s*)?\[?`?([0-9a-fA-F]{7,40})`?\]?\s*[:：\-–—]\s*(.+?)\s*$"
)


def parse_llm_summaries(text, shas):
    """Parse "- <sha7>: <summary>" lines into {sha7: summary}."""
    wanted = {str(s).lower()[:7]: str(s)[:7] for s in shas if s}
    out = {}
    for raw in str(text or "").splitlines():
        line = raw.replace("**", "").strip()
        if not line:
            continue
        match = _LLM_LINE_RE.match(line)
        if not match:
            continue
        sha = match.group(1).lower()[:7]
        body = one_line(match.group(2), 380)
        body = body.lstrip("-–—:• ").strip()
        if sha in wanted and body:
            out[wanted[sha]] = body
    return out


def llm_summarize_commits(items, context=""):
    """Summarize commit items in one LLM batch; {} when unavailable/failed.

    Each item: {"sha7", "subject", "body", "files", "facts"}. Returns
    {sha7: natural Korean summary sentence} only for commits the model answered.
    """
    cleaned = [it for it in (items or []) if str(it.get("sha7") or "").strip()]
    if not cleaned:
        return {}
    cleaned = cleaned[:12]
    messages = [
        {"role": "system", "content": SUMMARY_LLM_SYSTEM_PROMPT},
        {"role": "user", "content": _summary_prompt(cleaned, context=context)},
    ]
    text = llm_chat_completion(messages)
    if not text:
        return {}
    result = parse_llm_summaries(text, [it["sha7"] for it in cleaned])
    missing = [str(it["sha7"]) for it in cleaned if it["sha7"] not in result]
    if missing:
        _llm_log(f"LLM 응답에 빠진 커밋 {len(missing)}건({', '.join(missing)}) — 해당 커밋은 규칙 기반 문장을 사용합니다.")
    return result


# --------------------------------------------------------------------------- #
# Deterministic fallback: sentence-style Korean without an LLM
# --------------------------------------------------------------------------- #
_KO_TYPE_PAST = {
    "새 기능": "추가했습니다",
    "버그 수정": "수정했습니다",
    "구조 정리": "정리했습니다",
    "성능 개선": "개선했습니다",
    "문서": "정리했습니다",
    "시험": "추가했습니다",
    "CI": "정리했습니다",
    "정리": "정리했습니다",
    "빌드": "빌드했습니다",
    "프리빌드": "빌드했습니다",
    "되돌리기": "되돌렸습니다",
    "병합": "병합했습니다",
    "릴리스": "릴리스했습니다",
    "서식": "정리했습니다",
}

_KO_END_PAST = [
    ("했음", "했습니다"),
    ("끔", "껐습니다"),
    ("켬", "켰습니다"),
    ("담음", "담았습니다"),
    ("채움", "채웠습니다"),
    ("비움", "비웠습니다"),
    ("맞춤", "맞췄습니다"),
    ("지킴", "지켰습니다"),
    ("나눔", "나눴습니다"),
    ("세움", "세웠습니다"),
    ("모음", "모았습니다"),
    ("되었음", "되었습니다"),
    ("됨", "되었습니다"),
    ("함", "했습니다"),
    ("올림", "올렸습니다"),
    ("줌", "줬습니다"),
    ("고침", "고쳤습니다"),
    ("없앰", "없앴습니다"),
    ("막음", "막았습니다"),
    ("넣음", "넣었습니다"),
    ("뺌", "뺐습니다"),
    ("바꿈", "바꿨습니다"),
    ("줄임", "줄였습니다"),
    ("높임", "높였습니다"),
    ("낮춤", "낮췄습니다"),
    ("지움", "지웠습니다"),
    ("추가", "추가했습니다"),
    ("제거", "제거했습니다"),
    ("삭제", "삭제했습니다"),
    ("수정", "수정했습니다"),
    ("변경", "변경했습니다"),
    ("개선", "개선했습니다"),
    ("적용", "적용했습니다"),
    ("반영", "반영했습니다"),
    ("복원", "복원했습니다"),
    ("복구", "복구했습니다"),
    ("통일", "통일했습니다"),
    ("교체", "교체했습니다"),
    ("정리", "정리했습니다"),
    ("갱신", "갱신했습니다"),
    ("도입", "도입했습니다"),
    ("확장", "확장했습니다"),
    ("보완", "보완했습니다"),
    ("강화", "강화했습니다"),
    ("완화", "완화했습니다"),
    ("연결", "연결했습니다"),
    ("해제", "해제했습니다"),
    ("설정", "설정했습니다"),
    ("고정", "고정했습니다"),
    ("이식", "이식했습니다"),
    ("병합", "병합했습니다"),
    ("분리", "분리했습니다"),
    ("표시", "표시했습니다"),
    ("숨김", "숨겼습니다"),
    ("활성화", "활성화했습니다"),
    ("비활성화", "비활성화했습니다"),
    ("저장", "저장했습니다"),
    ("해석", "해석했습니다"),
    ("검증", "검증했습니다"),
    ("확인", "확인했습니다"),
    ("서명", "서명했습니다"),
    ("게시", "게시했습니다"),
    ("배포", "배포했습니다"),
    ("업로드", "업로드했습니다"),
    ("다운로드", "다운로드했습니다"),
    ("설치", "설치했습니다"),
    ("실행", "실행했습니다"),
    ("종료", "종료했습니다"),
    ("시작", "시작했습니다"),
    ("재시작", "재시작했습니다"),
    ("초기화", "초기화했습니다"),
    ("빌드", "빌드했습니다"),
    ("릴리스", "릴리스했습니다"),
    ("완료", "완료했습니다"),
    ("이동", "이동했습니다"),
    ("처리", "처리했습니다"),
]

_KO_PARTICLE_ENDINGS = set("을를에선로와과의도만은는이가로써서")


def _has_batchim(word):
    text = str(word or "").strip()
    if not text:
        return False
    last = text[-1]
    code = ord(last)
    if 0xAC00 <= code <= 0xD7A3:
        return (code - 0xAC00) % 28 != 0
    if last.isdigit():
        return last in "013678"
    if last.isalpha() and ord(last) < 128:
        return last.lower() not in "aeiouyw"
    return False


def ko_josa(word, with_batchim, without_batchim):
    """Pick the Korean particle form that matches the last syllable."""
    return with_batchim if _has_batchim(word) else without_batchim


def _ko_finish_verb(core, type_ko):
    """Turn a Korean noun/verb phrase into a "~했습니다" sentence predicate."""
    core = core.strip().rstrip(".。")
    for ending, past in _KO_END_PAST:
        if core.endswith(ending):
            return core[: -len(ending)] + past
    verb = _KO_TYPE_PAST.get(type_ko, "변경했습니다")
    if core and core[-1] in _KO_PARTICLE_ENDINGS:
        return f"{core} {verb}"
    return f"{core}{ko_josa(core, '을', '를')} {verb}"


def _ko_korean_rest_sentence(rest, type_ko):
    text = str(rest or "").strip()
    tail = ""
    match = re.search(r"\s*(\([^()]*\))\s*$", text)
    if match:
        tail = " " + match.group(1).strip()
        text = text[: match.start()].strip()
    text = re.sub(r"\s*[—–]\s*", ", ", text)
    text = re.sub(r"\s+", " ", text).strip()
    text = re.sub(r"\s*·\s*", ", ", text)
    return _ko_finish_verb(text, type_ko) + f"{tail}."


_EN_VERB_PAST = {
    "add": "추가했습니다", "adds": "추가했습니다", "added": "추가했습니다",
    "fix": "수정했습니다", "fixes": "수정했습니다", "fixed": "수정했습니다",
    "remove": "제거했습니다", "removes": "제거했습니다", "removed": "제거했습니다",
    "drop": "제거했습니다", "drops": "제거했습니다", "dropped": "제거했습니다",
    "delete": "삭제했습니다", "deletes": "삭제했습니다", "deleted": "삭제했습니다",
    "update": "업데이트했습니다", "updates": "업데이트했습니다", "updated": "업데이트했습니다",
    "refresh": "최신 상태로 갱신했습니다", "refreshes": "최신 상태로 갱신했습니다",
    "refreshed": "최신 상태로 갱신했습니다",
    "keep": "유지했습니다", "keeps": "유지했습니다", "kept": "유지했습니다",
    "retain": "유지했습니다", "retains": "유지했습니다", "preserve": "보존했습니다",
    "show": "표시했습니다", "shows": "표시했습니다", "display": "표시했습니다",
    "displays": "표시했습니다", "hide": "숨겼습니다", "hides": "숨겼습니다",
    "wait": "기다리도록 했습니다", "waits": "기다리도록 했습니다",
    "preload": "미리 준비했습니다", "preloads": "미리 준비했습니다",
    "prefault": "미리 준비했습니다", "warm": "미리 준비했습니다",
    "precompute": "미리 계산했습니다", "reuse": "재사용했습니다",
    "cache": "캐시했습니다", "caches": "캐시했습니다",
    "select": "선택했습니다", "selects": "선택했습니다", "choose": "선택했습니다",
    "use": "사용했습니다", "uses": "사용했습니다",
    "run": "실행했습니다", "runs": "실행했습니다",
    "ship": "배포했습니다", "ships": "배포했습니다", "shipped": "배포했습니다",
    "deliver": "전달했습니다", "delivers": "전달했습니다", "delivered": "전달했습니다",
    "port": "이식했습니다", "ports": "이식했습니다", "ported": "이식했습니다",
    "sign": "서명했습니다", "signs": "서명했습니다", "signed": "서명했습니다",
    "pin": "고정했습니다", "pins": "고정했습니다", "pinned": "고정했습니다",
    "revert": "되돌렸습니다", "reverts": "되돌렸습니다",
    "disable": "껐습니다", "disables": "껐습니다", "disabled": "껐습니다",
    "enable": "켰습니다", "enables": "켰습니다", "enabled": "켰습니다",
    "allow": "허용했습니다", "allows": "허용했습니다",
    "support": "지원하도록 했습니다", "supports": "지원하도록 했습니다",
    "include": "포함했습니다", "includes": "포함했습니다",
    "test": "시험했습니다", "tests": "시험했습니다",
    "exercise": "시험했습니다", "exercises": "시험했습니다",
    "cover": "다뤘습니다", "covers": "다뤘습니다",
    "match": "맞췄습니다", "matches": "맞췄습니다",
    "move": "옮겼습니다", "moves": "옮겼습니다",
    "isolate": "분리했습니다", "isolates": "분리했습니다",
    "render": "표시했습니다", "renders": "표시했습니다",
    "explain": "설명했습니다", "explains": "설명했습니다",
    "wire": "연결했습니다", "wires": "연결했습니다",
    "connect": "연결했습니다", "connects": "연결했습니다",
    "feed": "전달했습니다", "feeds": "전달했습니다",
    "track": "추적했습니다", "tracks": "추적했습니다",
    "initialize": "초기화했습니다", "initializes": "초기화했습니다",
    "yield": "양보했습니다", "yields": "양보했습니다",
    "dismiss": "닫았습니다", "dismisses": "닫았습니다",
    "smooth": "부드럽게 다듬었습니다", "smooths": "부드럽게 다듬었습니다",
    "supply": "제공했습니다", "supplies": "제공했습니다",
    "bring": "들여왔습니다", "brings": "들여왔습니다",
    "follow": "따르도록 했습니다", "follows": "따르도록 했습니다",
    "integrate": "반영했습니다", "integrates": "반영했습니다",
    "share": "공유했습니다", "shares": "공유했습니다",
    "publish": "게시했습니다", "publishes": "게시했습니다",
    "guard": "막았습니다", "guards": "막았습니다",
    "skip": "건너뛰었습니다", "skips": "건너뛰었습니다",
    "measure": "측정했습니다", "measures": "측정했습니다",
    "remember": "기억했습니다", "remembers": "기억했습니다",
    "reduce": "줄였습니다", "reduces": "줄였습니다",
    "improve": "개선했습니다", "improves": "개선했습니다",
    "align": "맞췄습니다", "aligns": "맞췄습니다",
    "overlap": "겹쳐 실행했습니다", "overlaps": "겹쳐 실행했습니다",
    "defer": "뒤로 미뤘습니다", "defers": "뒤로 미뤘습니다",
    "retire": "없앴습니다", "retires": "없앴습니다",
    "distinguish": "구별했습니다", "distinguishes": "구별했습니다",
    "compare": "비교했습니다", "compares": "비교했습니다",
    "replay": "다시 실행했습니다", "replays": "다시 실행했습니다",
    "replace": "교체했습니다", "replaces": "교체했습니다",
    "build": "빌드했습니다", "builds": "빌드했습니다",
    "install": "설치했습니다", "installs": "설치했습니다",
    "download": "다운로드했습니다", "downloads": "다운로드했습니다",
    "recover": "복구했습니다", "recovers": "복구했습니다",
    "receive": "받았습니다", "receives": "받았습니다",
    "scale": "조정했습니다", "scales": "조정했습니다",
    "stop": "막았습니다", "stops": "막았습니다",
    "prevent": "막았습니다", "prevents": "막았습니다", "block": "막았습니다",
    "stamp": "찍었습니다", "stamps": "찍었습니다",
    "send": "보냈습니다", "sends": "보냈습니다", "pass": "전달했습니다",
    "set": "설정했습니다", "sets": "설정했습니다",
    "put": "넣었습니다", "puts": "넣었습니다",
    "lower": "낮췄습니다", "lowers": "낮췄습니다",
    "raise": "높였습니다", "raises": "높였습니다", "increase": "높였습니다",
    "clear": "정리했습니다", "clears": "정리했습니다", "clean": "정리했습니다",
    "split": "분리했습니다", "rename": "이름을 바꿨습니다", "merge": "병합했습니다",
    "release": "해제했습니다", "revoke": "취소했습니다", "revokes": "취소했습니다",
    "delay": "미뤘습니다", "hold": "유지했습니다",
}


def _split_en_clauses(text):
    words = re.findall(r"\S+", str(text or "").strip())
    clauses = []
    cur = []
    for word in words:
        clean = word.strip(",;.").lower()
        if cur:
            prev = cur[-1].strip(",;.").lower()
            if cur[-1].endswith(";") or (
                cur[-1].endswith(",") and clean in _EN_VERB_PAST
            ) or (prev == "and" and clean in _EN_VERB_PAST):
                if prev == "and":
                    cur = cur[:-1]
                clauses.append(" ".join(cur))
                cur = []
        cur.append(word)
    if cur:
        clauses.append(" ".join(cur))
    out = []
    for clause in clauses:
        clause = re.sub(r"^[,;]\s*", "", " ".join(clause.split())).strip().strip(",;").strip()
        if clause:
            out.append(clause)
    return out


def _en_obj_to_ko(text):
    value = re.sub(r"^(?:a|an|the)\s+", "", str(text or "").strip(), flags=re.I)
    value = re.sub(r"\s+", " ", value).strip(" ,.;:")
    return gloss_phrase(value, 200) if value else ""


def _en_clause_to_ko(clause):
    text = re.sub(r"\s+", " ", str(clause or "").strip()).strip(" ,.;:")
    if not text:
        return ""
    m = re.match(r"^keep\s+(.+?)\s+out of\s+(.+)$", text, re.I)
    if m:
        obj = _en_obj_to_ko(m.group(1))
        place = _en_obj_to_ko(m.group(2))
        return f"{obj}{ko_josa(obj, '을', '를')} {place}에서 빼냈습니다"
    m = re.match(r"^wait\s+(for|until)\s+(.+)$", text, re.I)
    if m:
        obj = _en_obj_to_ko(m.group(2))
        if m.group(1).lower() == "until":
            return f"{obj}{ko_josa(obj, '을', '를')} 때까지 기다리도록 했습니다"
        return f"{obj}{ko_josa(obj, '을', '를')} 기다리도록 했습니다"
    m = re.match(r"^(.+?)\s+as\s+(?:a|an|the)\s+(.+)$", text, re.I)
    if m:
        obj = _en_obj_to_ko(m.group(1))
        role = _en_obj_to_ko(m.group(2))
        return f"{obj}{ko_josa(obj, '을', '를')} {role}로 추가했습니다"
    words = text.split()
    first = words[0].lower()
    if first in _EN_VERB_PAST and len(words) > 1:
        verb = _EN_VERB_PAST[first]
        obj = _en_obj_to_ko(" ".join(words[1:]))
        if obj:
            if obj[-1] in _KO_PARTICLE_ENDINGS:
                return f"{obj} {verb}"
            return f"{obj}{ko_josa(obj, '을', '를')} {verb}"
        return verb
    obj = _en_obj_to_ko(text)
    return f"{obj} 반영했습니다" if obj else ""


def _ko_english_rest_sentence(rest, type_ko, where=""):
    clauses = _split_en_clauses(rest)
    pieces = [piece for piece in (_en_clause_to_ko(c) for c in clauses) if piece]
    if not pieces:
        pieces = [f"{_en_obj_to_ko(rest)} {_KO_TYPE_PAST.get(type_ko, '변경했습니다')}".strip()]
    sentence = ", ".join(pieces).rstrip(".") + "."
    if where:
        sentence = f"{where}에서 {sentence}"
    return sentence


def _split_scope_prefix(subject):
    """Split "scope: rest" including multi-module scopes such as "a, b: rest"."""
    match = re.match(r"^([A-Za-z][A-Za-z0-9 ,_+/\.-]{1,42}?):\s+(.+)$", str(subject or "").strip(), re.S)
    if not match:
        return "", str(subject or "").strip()
    prefix = match.group(1).strip()
    if prefix.lower() in _TYPE_KO:
        return "", str(subject or "").strip()
    return prefix, match.group(2).strip()


def ko_commit_sentence(message, files=None):
    """Return a readable Korean sentence for a commit (no LLM needed)."""
    raw = str(message or "").strip()
    subject_raw = raw.splitlines()[0] if raw else ""
    subject = re.sub(r"\s*\[(?:skip ci|ci skip|no ci)\]\s*", " ", subject_raw, flags=re.I).strip()
    if not subject:
        return "변경 내용을 확인했습니다."
    type_ko, scope, rest = split_conventional(subject)
    if not scope and not type_ko:
        scope, rest = _split_scope_prefix(subject)
    where = translate_scope(scope) if scope else ""
    if has_hangul(rest):
        sentence = _ko_korean_rest_sentence(rest, type_ko)
        if where and not sentence.startswith(where):
            sentence = f"{where}에서 {sentence}"
        return one_line(sentence, 380)
    return one_line(_ko_english_rest_sentence(rest, type_ko, where=where), 380)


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
    summary_lines = summarize_highlights(repo, ordered, limit=highlight_limit, context=f"{repo} {branch}")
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
