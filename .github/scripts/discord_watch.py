#!/usr/bin/env python3
"""Watch carrotpilot / carrot / rust / kovapilot repositories for new commits and
branches, summarise the changes and post Korean Discord embeds.

Replaces the old 5-minute Pickle scheduled action
(`📢-carrotpilot-업데이트-디스코드-알림`). Runs from GitHub Actions
(.github/workflows/discord-watch.yml) with the workflow token; state lives on
the `ci-state` branch (`discord_watch.json`) so watched branches are untouched.

Routing / colours follow the old action.md:
  2020K9/carrotpilot (all branches)                      -> DISCORD_WEBHOOK_MINE   blue   617946
  ajouatom/openpilot · bin9208/carrot-rust-dev           -> DISCORD_WEBHOOK_RUST   blue   3447003
  bin9208/openpilot-rust (all branches)                  -> DISCORD_WEBHOOK_RUST   blue   3447003
  ajouatom/openpilot (other branches)                    -> DISCORD_WEBHOOK_CARROT orange 15105570
  janpoo6427/kovapilot, 2020K9/kovapilot,
  2020K9/kovapilot-opendbc                             -> DISCORD_WEBHOOK_KOVA purple 10181046 (fallback MINE)

Env:
  GH_TOKEN                   workflow token (gh api)
  DISCORD_WEBHOOK_MINE       webhook URL
  DISCORD_WEBHOOK_CARROT     webhook URL
  DISCORD_WEBHOOK_RUST       webhook URL
  DISCORD_WEBHOOK_KOVA       optional; falls back to MINE
  DRY_RUN                    true = render embeds to stdout without posting/saving state
  TEST_NOTIFY                true = send one small connection-test embed to each configured webhook
"""
from __future__ import annotations

import json
import os
import sys

from watch_common import (
    GhError,
    KST,
    env_bool,
    gh_api,
    now_kst,
    one_line,
    post_discord,
    state_get,
    state_put,
    truncate,
)

REPOS = [
    "2020K9/carrotpilot",
    "ajouatom/openpilot",
    "bin9208/openpilot-rust",
    "janpoo6427/kovapilot",
]
OPTIONAL_REPOS = [
    "2020K9/kovapilot",
    "2020K9/kovapilot-opendbc",
]

STATE_FILE = "discord_watch.json"


# --------------------------------------------------------------------------- #
# GitHub helpers
# --------------------------------------------------------------------------- #
def list_branches(repo, optional=False):
    """Return {branch: sha} for a repo, or None when an optional repo is absent."""
    result = {}
    for page in range(1, 21):
        items = gh_api(
            f"repos/{repo}/branches?per_page=100&page={page}", allow_404=optional
        )
        if items is None:
            return None
        if not isinstance(items, list):
            raise RuntimeError(f"unexpected branches response for {repo}: {str(items)[:200]}")
        for branch in items:
            result[branch["name"]] = branch["commit"]["sha"]
        if len(items) < 100:
            break
    return result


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


# --------------------------------------------------------------------------- #
# Routing / formatting
# --------------------------------------------------------------------------- #
def route_target(repo, branch):
    if repo == "2020K9/carrotpilot":
        return "mine"
    if repo in ("janpoo6427/kovapilot", "2020K9/kovapilot", "2020K9/kovapilot-opendbc"):
        return "kova"
    if repo == "bin9208/openpilot-rust" or (
        repo == "ajouatom/openpilot" and branch == "bin9208/carrot-rust-dev"
    ):
        return "rust"
    return "carrot"


def color_for(repo):
    if repo.startswith("2020K9/"):
        return 617946
    if repo == "ajouatom/openpilot":
        return 15105570
    if repo == "bin9208/openpilot-rust":
        return 3447003
    if repo in ("janpoo6427/kovapilot", "2020K9/kovapilot"):
        return 10181046
    return 617946


_BRANCH_AREA_DEFAULT = {
    "rust": "K9·젯슨 러스트",
    "rust-t6w5-split": "T6w5 모델",
    "carrot-wip": "K9 튜닝·콤마",
    "bin9208/carrot-rust-dev": "상류 러스트",
    "codex/md-upstream-sync": "상류 러스트 md",
    "claude/md-noo-signal": "NOO 신호",
    "claude/tunaisgod-ports-dev": "러스트 포팅",
    "release": "코바 릴리스",
    "master": "코바 마스터",
    "master-jh": "코바 JH",
}


def _area_of(path):
    if path.startswith(
        (
            "tools/jetlink/",
            "rust/crates/jetlink/",
            "third_party/jetlink/",
            "openpilot/selfdrive/modeld/jetlink/",
        )
    ):
        return "젯슨 JetLink"
    if path.startswith(
        (
            "rust/crates/controlsd/",
            "rust/crates/control-policy/",
            "rust/crates/torqued/",
            "rust/crates/kova-control/",
        )
    ):
        return "조향 제어"
    if path.startswith(
        (
            "rust/crates/plannerd/",
            "rust/crates/drivingd/",
            "rust/crates/driving-modeld/",
            "rust/crates/longitudinal_planner/",
        )
    ):
        return "주행 플래너"
    if path.startswith(("opendbc/", "opendbc_repo/")):
        return "차량 정의(opendbc)"
    if path.startswith(("rust/crates/card/", "rust/crates/can/", "rust/crates/radar")):
        return "차량·CAN"
    if path.startswith(("rust/crates/carrot-server/", "openpilot/selfdrive/carrot/web/")):
        return "당근웹"
    if path.startswith("rust/"):
        return "콤마 러스트"
    if path.startswith("openpilot/selfdrive/carrot/"):
        return "당근"
    if path.startswith("openpilot/"):
        return "콤마"
    if path.startswith("docs/"):
        return "문서"
    if path.startswith(".github/"):
        return "CI"
    return "기타"


def area_label(branch, files):
    """Guess the affected model/config areas from the changed file paths."""
    counts = {}
    for item in files:
        path = item if isinstance(item, str) else item.get("filename", "")
        if not path:
            continue
        name = _area_of(path)
        counts[name] = counts.get(name, 0) + 1
    if not counts:
        return _BRANCH_AREA_DEFAULT.get(branch, branch or "해당 없음")
    # "기타" last, otherwise by number of changed files.
    ordered = sorted(counts, key=lambda n: (n == "기타", -counts[n]))
    label = "·".join(ordered[:3])
    if len(ordered) > 3:
        label += f" 외 {len(ordered) - 3}개"
    return label


def _commit_date(entry):
    commit = entry.get("commit", {}) or {}
    return (
        (commit.get("committer") or {}).get("date")
        or (commit.get("author") or {}).get("date")
        or ""
    )


def _subject(entry):
    commit = entry.get("commit", {}) or {}
    message = commit.get("message") or ""
    return message.splitlines()[0] if message else ""


def build_change_embed(change):
    """Build one Discord embed dict for one branch change."""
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
        if not note:
            note = "새 브랜치 — 최신 커밋 기준 변경량·파일 수"

    if kind == "updated" and not commits and not stats:
        detail = commit_detail(repo, new)
        if detail:
            stats = detail.get("stats") or {}
            files = detail.get("files") or []
            if not note:
                note = "최신 커밋 기준"
        commits = recent_commits(repo, new, 10)

    ordered = sorted(commits, key=_commit_date)
    total_commits = len(ordered)

    description = []
    areas = area_label(branch, files)
    additions = int(stats.get("additions", 0) or 0)
    deletions = int(stats.get("deletions", 0) or 0)
    if kind == "updated" and additions == 0 and deletions == 0 and files:
        # The compare API can omit `stats`; sum per-file counters instead.
        for item in files:
            additions += int(item.get("additions", 0) or 0)
            deletions += int(item.get("deletions", 0) or 0)
    changed_files = len(files)

    if kind == "new_branch":
        title = f"🆕 {branch} · 새 브랜치 · {areas}"
        stat_line = (
            f"`{new[:7]}` (새 브랜치)   `+{additions}` / `-{deletions}`"
            f" · 파일 {changed_files}개 변경"
        )
        url = f"https://github.com/{repo}/tree/{branch}"
    else:
        title = f"🔄 {branch} · {areas}"
        stat_line = (
            f"`{(old or '')[:7]}` → `{new[:7]}`   `+{additions}` / `-{deletions}`"
            f" · 파일 {changed_files}개 변경"
        )
        url = f"https://github.com/{repo}/compare/{old}...{new}"

    description.append(f"**📌 브랜치 · 대상**: `{branch}` · {areas}")
    description.append(stat_line)
    if note:
        description.append(note)

    # Commit list: newest first, at most 10 lines.
    if kind == "new_branch":
        description.append(f"**📝 최근 커밋 {total_commits}개**")
    else:
        description.append(f"**📝 커밋 {total_commits}개**")
    if ordered:
        for entry in list(reversed(ordered))[:10]:
            sha7 = entry.get("sha", "")[:7]
            description.append(f"> `{sha7}` {one_line(_subject(entry), 110)}")
        if total_commits > 10:
            description.append(f"> … 외 {total_commits - 10}건")
    else:
        description.append("> 커밋 목록을 가져오지 못했습니다")

    # Korean summary bullets: newest up to 4 non-merge commits with files/stats.
    description.append("**🇰🇷 요약**")
    summary_lines = []
    picked = [
        entry
        for entry in reversed(ordered)
        if len(entry.get("parents") or []) <= 1
    ][:4]
    for entry in picked:
        sha = entry.get("sha", "")
        sha7 = sha[:7]
        subject = one_line(_subject(entry), 100)
        detail = commit_detail(repo, sha) if sha else None
        detail_files = (detail or {}).get("files") or []
        detail_stats = (detail or {}).get("stats") or {}
        if detail_files:
            names = [one_line(f.get("filename", ""), 60) for f in detail_files[:2]]
            file_text = ", ".join(f"`{name}`" for name in names if name)
            if len(detail_files) > 2:
                file_text += f" 외 {len(detail_files) - 2}개"
            summary_lines.append(
                f"- `{sha7}` {subject} — {file_text}"
                f" (+{int(detail_stats.get('additions', 0) or 0)}"
                f"/-{int(detail_stats.get('deletions', 0) or 0)})"
            )
        else:
            summary_lines.append(f"- `{sha7}` {subject}")
    if not summary_lines:
        if ordered:
            entry = ordered[-1]
            summary_lines.append(
                f"- `{entry.get('sha', '')[:7]}` {one_line(_subject(entry), 100)}"
            )
        else:
            summary_lines.append("- 변경 커밋 정보를 가져오지 못했습니다.")
    description.extend(summary_lines)

    owner = repo.split("/", 1)[0]
    embed = {
        "color": color_for(repo),
        "author": {
            "name": repo,
            "url": f"https://github.com/{repo}",
            "icon_url": f"https://github.com/{owner}.png",
        },
        "title": truncate(title, 250),
        "url": url,
        "description": truncate("\n".join(description), 4096),
    }
    return embed


def resolve_webhook(target):
    env_names = {
        "mine": "DISCORD_WEBHOOK_MINE",
        "carrot": "DISCORD_WEBHOOK_CARROT",
        "rust": "DISCORD_WEBHOOK_RUST",
        "kova": "DISCORD_WEBHOOK_KOVA",
    }
    url = (os.environ.get(env_names.get(target, ""), "") or "").strip()
    if not url and target == "kova":
        url = (os.environ.get("DISCORD_WEBHOOK_MINE", "") or "").strip()
    return url


# --------------------------------------------------------------------------- #
# Modes
# --------------------------------------------------------------------------- #
def run_test_notify(dry_run):
    now = now_kst().strftime("%Y-%m-%d %H:%M KST")
    failed = False
    channels = (
        ("mine", "2020K9/carrotpilot"),
        ("carrot", "ajouatom/openpilot"),
        ("rust", "bin9208/openpilot-rust"),
        ("kova", "janpoo6427/kovapilot"),
    )
    for name, sample_repo in channels:
        url = resolve_webhook(name)
        if not url:
            print(f"test_notify {name}: MISSING webhook secret/env")
            failed = True
            continue
        embed = {
            "color": color_for(sample_repo),
            "title": "🔔 GitHub Actions 자동 알림 연결 점검",
            "description": (
                f"`discord-watch` 워크플로가 **{now}**에 이 채널로 연결을 확인했습니다.\n"
                "이 메시지가 보이면 새 커밋 알림이 정상 동작합니다."
            ),
        }
        if dry_run:
            print(f"test_notify {name}: DRY_RUN embed={json.dumps(embed, ensure_ascii=False)}")
            continue
        try:
            status = post_discord(url, embed)
            print(f"test_notify {name}: HTTP {status}")
            if status not in (200, 204):
                failed = True
        except Exception as exc:  # noqa: BLE001
            print(f"test_notify {name}: FAILED {exc}", file=sys.stderr)
            failed = True
    return 1 if failed else 0


def main(argv):
    dry_run = env_bool("DRY_RUN") or "--dry-run" in argv
    test_notify = env_bool("TEST_NOTIFY") or "--test-notify" in argv
    if test_notify:
        return run_test_notify(dry_run)

    current = {}
    for repo in REPOS:
        current[repo] = list_branches(repo)
    for repo in OPTIONAL_REPOS:
        try:
            branches = list_branches(repo, optional=True)
        except GhError as exc:
            if exc.status == 404:
                print(f"optional repo {repo}: not found, skipped")
                continue
            raise
        if branches is None:
            print(f"optional repo {repo}: not found, skipped")
            continue
        current[repo] = branches

    prev_doc = state_get(STATE_FILE)
    prev_repos = {}
    if isinstance(prev_doc, dict) and isinstance(prev_doc.get("repos"), dict):
        prev_repos = prev_doc["repos"]

    if not prev_repos:
        doc = {
            "version": 1,
            "updated_at": now_kst().isoformat(timespec="seconds"),
            "repos": current,
        }
        print(
            "baseline initialised: "
            + ", ".join(f"{repo}:{len(branches)}" for repo, branches in current.items())
        )
        if dry_run:
            print("DRY_RUN: state not saved")
        else:
            state_put(STATE_FILE, doc, "chore(watch): initialize discord watch baseline")
        return 0

    changes = []
    for repo, branches in current.items():
        if repo not in prev_repos:
            # Newly added watch target: record baseline silently on this run.
            print(f"new watch repo {repo}: recorded baseline without notifying")
            continue
        previous_branches = prev_repos.get(repo) or {}
        for branch, sha in sorted(branches.items()):
            old = previous_branches.get(branch)
            if old is None:
                changes.append(
                    {
                        "repo": repo,
                        "branch": branch,
                        "target": route_target(repo, branch),
                        "kind": "new_branch",
                        "old": None,
                        "new": sha,
                    }
                )
            elif old != sha:
                changes.append(
                    {
                        "repo": repo,
                        "branch": branch,
                        "target": route_target(repo, branch),
                        "kind": "updated",
                        "old": old,
                        "new": sha,
                    }
                )

    failed = False
    if changes:
        for change in changes:
            print(
                f"[{change['target']}] {change['kind'].upper()} "
                f"{change['repo']} {change['branch']} "
                f"{(change['old'] or '')[:7]} -> {change['new'][:7]}"
            )
            try:
                embed = build_change_embed(change)
            except Exception as exc:  # noqa: BLE001
                print(f"build embed failed for {change}: {exc}", file=sys.stderr)
                failed = True
                continue
            if dry_run:
                print(json.dumps(embed, ensure_ascii=False))
                continue
            url = resolve_webhook(change["target"])
            if not url:
                print(
                    f"missing webhook for target {change['target']} "
                    f"({change['repo']} {change['branch']})",
                    file=sys.stderr,
                )
                failed = True
                continue
            try:
                status = post_discord(url, embed)
                print(f"discord {change['target']}: HTTP {status}")
                if status not in (200, 204):
                    failed = True
            except Exception as exc:  # noqa: BLE001
                print(f"discord post failed ({change['target']}): {exc}", file=sys.stderr)
                failed = True
    else:
        print("no repository changes")

    doc = {
        "version": 1,
        "updated_at": now_kst().isoformat(timespec="seconds"),
        "repos": current,
    }
    if doc != prev_doc:
        if dry_run:
            print("DRY_RUN: state not saved")
        else:
            state_put(STATE_FILE, doc, f"chore(watch): update state ({len(changes)} change(s))")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
