#!/usr/bin/env python3
"""Watch carrotpilot / carrot / rust / kovapilot repositories for new commits and
branches, summarise the changes in detailed Korean Discord embeds, and report
Rust 20.8 prebuild runs (start / complete / fail).

Replaces the old 5-minute Pickle scheduled action
(`📢-carrotpilot-업데이트-디스코드-알림`). Runs from GitHub Actions
(.github/workflows/discord-watch.yml) with the workflow token; state lives on
the `ci-state` branch (`discord_watch.json`) so watched branches are untouched.
The `ci-state` branch itself is never watched (it only holds state files).

Routing / colours follow the old action.md:
  2020K9/carrotpilot (except ci-state)                    -> DISCORD_WEBHOOK_MINE   blue   617946
  ajouatom/openpilot · bin9208/carrot-rust-dev            -> DISCORD_WEBHOOK_RUST   blue   3447003
  bin9208/openpilot-rust (all branches)                   -> DISCORD_WEBHOOK_RUST   blue   3447003
  ajouatom/openpilot (other branches)                     -> DISCORD_WEBHOOK_CARROT orange 15105570
  janpoo6427/kovapilot, 2020K9/kovapilot,
  2020K9/kovapilot-opendbc                               -> DISCORD_WEBHOOK_KOVA purple 10181046 (fallback MINE)

The Rust prebuild (`Rust prebuild ARM64`, rust-prebuild-arm64.yml) progress is
sent to DISCORD_WEBHOOK_MINE:
  queued / in_progress  -> ⏳ rust · 20.8 프리빌드 만드는 중
  completed + success   -> ✅ rust · 20.8 프리빌드 완료
  completed + failure / cancelled -> ❌ rust · 20.8 프리빌드 실패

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
from datetime import datetime, timezone

from watch_common import (
    GhError,
    KST,
    SKIP_BRANCHES,
    build_change_embed,
    commit_detail,
    env_bool,
    gh_api,
    now_kst,
    post_discord_embeds,
    recent_commits,
    split_embed,
    state_get,
    state_put,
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

PREBUILD_REPO = "2020K9/carrotpilot"
PREBUILD_WORKFLOW = "rust-prebuild-arm64.yml"
PREBUILD_WORKFLOW_NAME = "Rust prebuild ARM64"
PREBUILD_RUNS_TO_CHECK = 8

COLOR_MINE = 617946
COLOR_CARROT = 15105570
COLOR_RUST = 3447003
COLOR_KOVA = 10181046


# --------------------------------------------------------------------------- #
# GitHub helpers
# --------------------------------------------------------------------------- #
def list_branches(repo, optional=False):
    """Return {branch: sha} for a repo, or None when an optional repo is absent.

    The `ci-state` branch is skipped: it only holds the watch state files and
    would otherwise report its own state commits forever.
    """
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
            name = branch["name"]
            if name in SKIP_BRANCHES:
                continue
            result[name] = branch["commit"]["sha"]
        if len(items) < 100:
            break
    return result


# --------------------------------------------------------------------------- #
# Routing / colours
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


def color_for(repo, branch=None, target=None):
    """Colour follows the webhook route (old action.md)."""
    route = target or route_target(repo, branch or "")
    if route == "mine":
        return COLOR_MINE
    if route == "carrot":
        return COLOR_CARROT
    if route == "rust":
        return COLOR_RUST
    if route == "kova":
        return COLOR_KOVA
    return COLOR_MINE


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
# Rust 20.8 prebuild run notifications
# --------------------------------------------------------------------------- #
def _parse_dt(value):
    text = str(value or "").strip()
    if not text:
        return None
    try:
        dt = datetime.fromisoformat(text.replace("Z", "+00:00"))
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt
    except ValueError:
        return None


def _fmt_kst(value, fmt="%m-%d %H:%M"):
    dt = _parse_dt(value)
    if not dt:
        return ""
    return dt.astimezone(KST).strftime(fmt)


def _fmt_duration(seconds):
    try:
        seconds = int(max(0, round(float(seconds))))
    except (TypeError, ValueError):
        return ""
    hours, rem = divmod(seconds, 3600)
    minutes, secs = divmod(rem, 60)
    if hours:
        return f"{hours}시간 {minutes}분"
    if minutes:
        return f"{minutes}분 {secs}초" if secs and minutes < 10 else f"{minutes}분"
    return f"{secs}초"


def fetch_prebuild_runs(limit=PREBUILD_RUNS_TO_CHECK):
    data = gh_api(
        f"repos/{PREBUILD_REPO}/actions/workflows/{PREBUILD_WORKFLOW}/runs?per_page={limit}"
    )
    runs = (data or {}).get("workflow_runs") or []
    runs.sort(key=lambda run: str(run.get("created_at") or ""), reverse=True)
    return runs


def fetch_run_jobs(run_id):
    try:
        data = gh_api(f"repos/{PREBUILD_REPO}/actions/runs/{run_id}/jobs?per_page=30")
    except GhError as exc:
        print(f"prebuild jobs fetch failed for run {run_id}: {exc}", file=sys.stderr)
        return []
    return (data or {}).get("jobs") or []


def prebuild_commit_subject(sha):
    if not sha:
        return ""
    try:
        detail = commit_detail(PREBUILD_REPO, sha)
    except GhError:
        return ""
    message = (((detail or {}).get("commit") or {}).get("message")) or ""
    return message.splitlines()[0] if message else ""


def _failed_steps(run_id):
    jobs = fetch_run_jobs(run_id)
    failed = []
    for job in jobs:
        job_conclusion = job.get("conclusion") or ""
        job_name = job.get("name") or "job"
        steps = job.get("steps") or []
        bad_steps = [
            step.get("name") or "step"
            for step in steps
            if (step.get("conclusion") or "") in ("failure", "cancelled", "timed_out")
        ]
        if bad_steps:
            for step_name in bad_steps[:2]:
                failed.append(f"{job_name} › {step_name}")
        elif job_conclusion in ("failure", "cancelled", "timed_out", "startup_failure"):
            failed.append(job_name)
    return failed[:3]


def build_prebuild_embed(run, phase):
    """Build the Mine-channel embed for a prebuild start / success / failure."""
    run_id = run.get("id")
    sha = str(run.get("head_sha") or "")
    sha7 = sha[:7]
    number = run.get("run_number")
    url = run.get("html_url") or f"https://github.com/{PREBUILD_REPO}/actions/runs/{run_id}"
    event = run.get("event") or ""
    event_ko = {"push": "푸시 자동", "workflow_dispatch": "수동 실행", "schedule": "예약"}.get(event, event)
    subject = prebuild_commit_subject(sha)

    if phase == "started":
        title = "⏳ rust · 20.8 프리빌드 만드는 중"
    elif phase == "success":
        title = "✅ rust · 20.8 프리빌드 완료"
    else:
        title = "❌ rust · 20.8 프리빌드 실패"

    lines = [
        f"**📌 대상**: `rust` · 20.8 프리빌드 (`{PREBUILD_WORKFLOW_NAME}`) · 실행 #{number}"
        + (f" · {event_ko}" if event_ko else ""),
        f"**커밋**: `{sha7}` {subject or '(제목 확인 불가)'}",
    ]
    started_at = _parse_dt(run.get("run_started_at") or run.get("created_at"))
    updated_at = _parse_dt(run.get("updated_at"))
    now = now_kst()

    if phase == "started":
        status = run.get("status") or "queued"
        status_ko = {
            "queued": "대기열",
            "waiting": "대기 중",
            "pending": "대기 중",
            "requested": "요청됨",
            "in_progress": "빌드 진행 중",
        }.get(status, status)
        elapsed = _fmt_duration((now - started_at).total_seconds()) if started_at else ""
        detail = f"`{status}` · {status_ko}"
        if started_at:
            detail += f" · 시작 {started_at.astimezone(KST).strftime('%m-%d %H:%M')} KST"
        if elapsed:
            detail += f" · 경과 {elapsed}"
        lines.append(detail)
        lines.append(
            "ARM64 러너에서 콤마 런타임을 빌드해 `rust-prebuilt-"
            + (sha[:12] or "…")
            + "` 릴리스로 게시합니다."
        )
    else:
        duration = ""
        if started_at:
            end = updated_at or now
            duration = _fmt_duration((end - started_at).total_seconds())
        conclusion = run.get("conclusion") or ""
        conclusion_ko = {
            "success": "성공",
            "failure": "실패",
            "cancelled": "취소됨",
            "timed_out": "시간 초과",
            "skipped": "건너뜀",
            "startup_failure": "시작 실패",
        }.get(conclusion, conclusion or "알 수 없음")
        detail = f"`{conclusion}` · 결과: {conclusion_ko}"
        if duration:
            detail += f" · 소요 {duration}"
        lines.append(detail)
        if phase == "success":
            tag = f"rust-prebuilt-{sha[:12]}" if sha else "rust-prebuilt-…"
            release_url = f"https://github.com/{PREBUILD_REPO}/releases/tag/{tag}"
            lines.append(f"**📦 릴리스**: [`{tag}`]({release_url})")
        else:
            failed = _failed_steps(run_id) if run_id else []
            if failed:
                lines.append("**실패 지점**: " + " / ".join(f"`{item}`" for item in failed))
            else:
                lines.append("**실패 지점**: 잡 정보를 가져오지 못했습니다 — Actions 링크에서 확인하세요.")
    lines.append(f"**🔗 실행**: [Actions 실행 보기]({url})")

    owner = PREBUILD_REPO.split("/", 1)[0]
    return {
        "color": COLOR_MINE,
        "author": {
            "name": PREBUILD_REPO,
            "url": f"https://github.com/{PREBUILD_REPO}",
            "icon_url": f"https://github.com/{owner}.png",
        },
        "title": title,
        "url": url,
        "description": "\n".join(lines),
    }


def process_prebuild_runs(prev_prebuild, runs, dry_run=False, with_meta=False):
    """Compare the latest prebuild runs with the stored state.

    Returns (new_prebuild_state, embeds_to_send). On the very first run (or when
    the old state has no `prebuild` section) the current runs are recorded as
    baseline without sending anything, so old runs never spam the channel.

    With with_meta=True also returns [(run_id, embed), ...] so the caller can
    advance only the runs whose notification was actually delivered.
    """
    now = now_kst().isoformat(timespec="seconds")
    if not isinstance(prev_prebuild, dict) or not isinstance(prev_prebuild.get("runs"), dict):
        recorded = {}
        for run in runs:
            rid = str(run.get("id"))
            status = run.get("status") or ""
            recorded[rid] = {
                "notified": "completed" if status == "completed" else "started",
                "conclusion": run.get("conclusion") or "",
                "sha": run.get("head_sha") or "",
                "updated_at": run.get("updated_at") or "",
            }
        print(f"prebuild baseline initialised: {len(recorded)} run(s)")
        baseline = {"updated_at": now, "runs": recorded}
        return (baseline, [], []) if with_meta else (baseline, [])

    seen = dict(prev_prebuild.get("runs") or {})
    embeds = []
    meta = []
    for run in runs:
        rid = str(run.get("id"))
        status = run.get("status") or ""
        conclusion = run.get("conclusion") or ""
        entry = seen.get(rid)
        if status == "completed":
            phase = "success" if conclusion == "success" else "failed"
            changed = (
                entry is None
                or entry.get("notified") != "completed"
                or (entry.get("conclusion") or "") != conclusion
            )
            if changed:
                embed = build_prebuild_embed(run, phase)
                embeds.append(embed)
                meta.append((rid, embed))
                print(
                    f"[mine] PREBUILD {phase.upper()} run={rid} "
                    f"sha={str(run.get('head_sha') or '')[:7]} conclusion={conclusion}"
                )
            seen[rid] = {
                "notified": "completed",
                "conclusion": conclusion,
                "sha": run.get("head_sha") or "",
                "updated_at": run.get("updated_at") or "",
            }
        else:
            # queued / requested / waiting / pending / in_progress
            if entry is None or entry.get("notified") == "completed":
                embed = build_prebuild_embed(run, "started")
                embeds.append(embed)
                meta.append((rid, embed))
                print(
                    f"[mine] PREBUILD START run={rid} "
                    f"sha={str(run.get('head_sha') or '')[:7]} status={status}"
                )
                seen[rid] = {
                    "notified": "started",
                    "conclusion": "",
                    "sha": run.get("head_sha") or "",
                    "updated_at": run.get("updated_at") or "",
                }
            else:
                seen[rid] = dict(entry)
    # Keep the records for the runs we saw plus a bounded tail of older ones.
    ordered_ids = [str(run.get("id")) for run in runs]
    pruned = {}
    for rid in ordered_ids:
        if rid in seen:
            pruned[rid] = seen[rid]
    for rid, value in seen.items():
        if rid not in pruned:
            pruned[rid] = value
    if len(pruned) > 40:
        items = sorted(
            pruned.items(), key=lambda kv: str(kv[1].get("updated_at") or ""), reverse=True
        )[:40]
        pruned = dict(items)
    state = {"updated_at": now, "runs": pruned}
    return (state, embeds, meta) if with_meta else (state, embeds)


def deliver_mine_embeds(embeds, dry_run=False):
    """Post prebuild embeds to the Mine webhook. Returns True on success."""
    if not embeds:
        return True
    if dry_run:
        for embed in embeds:
            print(json.dumps(split_embed(embed), ensure_ascii=False))
        return True
    url = resolve_webhook("mine")
    if not url:
        print("missing webhook for target mine (PREBUILD)", file=sys.stderr)
        return False
    try:
        statuses = post_discord_embeds(url, embeds)
    except Exception as exc:  # noqa: BLE001
        print(f"discord post failed (mine prebuild): {exc}", file=sys.stderr)
        return False
    ok = True
    for status in statuses:
        print(f"discord mine (prebuild): HTTP {status}")
        if status not in (200, 204):
            ok = False
    return ok


# --------------------------------------------------------------------------- #
# Connection test mode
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
            "color": color_for(sample_repo, target=name),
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
            status = post_discord_embeds(url, [embed])[-1]
            print(f"test_notify {name}: HTTP {status}")
            if status not in (200, 204):
                failed = True
        except Exception as exc:  # noqa: BLE001
            print(f"test_notify {name}: FAILED {exc}", file=sys.stderr)
            failed = True
    return 1 if failed else 0


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #
DRY_RUN_SAMPLE_TARGETS = (
    ("2020K9/carrotpilot", "rust"),
    ("ajouatom/openpilot", "carrot-wip"),
    ("bin9208/openpilot-rust", "codex/md-upstream-sync"),
    ("janpoo6427/kovapilot", "master"),
)


def dry_run_sample_changes(limit=4):
    """Build sample changes from the latest commits so DRY_RUN always shows a 🇰🇷 요약."""
    samples = []
    for repo, branch in DRY_RUN_SAMPLE_TARGETS[:limit]:
        try:
            recent = recent_commits(repo, branch, 6)
        except Exception as exc:  # noqa: BLE001
            print(f"dry_run sample fetch failed for {repo} {branch}: {exc}", file=sys.stderr)
            continue
        if not isinstance(recent, list) or len(recent) < 2:
            continue
        new = recent[0].get("sha") or ""
        old = recent[-1].get("sha") or ""
        if not new or not old or new == old:
            continue
        samples.append(
            {
                "repo": repo,
                "branch": branch,
                "target": route_target(repo, branch),
                "kind": "updated",
                "old": old,
                "new": new,
            }
        )
    return samples


def _state_changed(prev_doc, doc):
    """Compare stored content, ignoring the heartbeat updated_at stamps."""
    def content(value):
        if not isinstance(value, dict):
            return value
        out = {key: value[key] for key in ("version", "repos") if key in value}
        prebuild = value.get("prebuild")
        if isinstance(prebuild, dict):
            out["prebuild"] = {"runs": prebuild.get("runs") or {}}
        elif prebuild is not None:
            out["prebuild"] = prebuild
        return out

    return content(prev_doc) != content(doc)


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

    # Always refresh the prebuild baseline too (silently on the first run).
    try:
        prebuild_runs = fetch_prebuild_runs()
    except GhError as exc:
        print(f"prebuild runs fetch failed: {exc}", file=sys.stderr)
        prebuild_runs = None

    if not prev_repos:
        doc = {
            "version": 1,
            "updated_at": now_kst().isoformat(timespec="seconds"),
            "repos": current,
        }
        if prebuild_runs is not None:
            doc["prebuild"], _ = process_prebuild_runs(None, prebuild_runs, dry_run)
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
            if branch in SKIP_BRANCHES:
                continue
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

    # Start the next repos state from what ci-state already holds. A branch is
    # advanced to its new SHA only after its Discord embed was actually sent,
    # so a failed post keeps the old SHA and the next run sends it again.
    new_repos = {}
    for repo, branches in current.items():
        if repo not in prev_repos:
            new_repos[repo] = dict(branches)
            continue
        previous_branches = prev_repos.get(repo) or {}
        new_repos[repo] = {
            branch: sha
            for branch, sha in previous_branches.items()
            if branch in branches
        }

    if not changes and dry_run:
        changes = dry_run_sample_changes()
        if changes:
            print("DRY_RUN: no repository changes — 최신 커밋으로 요약 샘플을 생성합니다.")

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
                embed["color"] = color_for(
                    change["repo"], change["branch"], target=change["target"]
                )
            except Exception as exc:  # noqa: BLE001
                print(f"build embed failed for {change}: {exc}", file=sys.stderr)
                failed = True
                continue
            if dry_run:
                print(json.dumps(split_embed(embed), ensure_ascii=False))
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
                statuses = post_discord_embeds(url, [embed])
                ok = True
                for status in statuses:
                    print(f"discord {change['target']}: HTTP {status}")
                    if status not in (200, 204):
                        ok = False
                if not ok:
                    failed = True
                    continue
            except Exception as exc:  # noqa: BLE001
                print(f"discord post failed ({change['target']}): {exc}", file=sys.stderr)
                failed = True
                continue
            # Delivered: only now is this SHA recorded as notified.
            new_repos[change["repo"]][change["branch"]] = change["new"]
    else:
        print("no repository changes")

    # Rust 20.8 prebuild progress (start / complete / fail) to the Mine channel.
    prebuild_state = (prev_doc or {}).get("prebuild") if isinstance(prev_doc, dict) else None
    if prebuild_runs is not None:
        new_prebuild, _prebuild_embeds, prebuild_meta = process_prebuild_runs(
            prebuild_state, prebuild_runs, dry_run, with_meta=True
        )
        previous_runs = (
            (prebuild_state or {}).get("runs")
            if isinstance(prebuild_state, dict)
            else None
        ) or {}
        for rid, embed in prebuild_meta:
            if dry_run:
                print(json.dumps(split_embed(embed), ensure_ascii=False))
                continue
            if not deliver_mine_embeds([embed], dry_run):
                failed = True
                # Not delivered: restore this run's previous state so the next
                # run builds and sends the same notification again.
                if rid in previous_runs:
                    new_prebuild["runs"][rid] = previous_runs[rid]
                else:
                    new_prebuild["runs"].pop(rid, None)
    else:
        new_prebuild = prebuild_state

    doc = {
        "version": 1,
        "updated_at": now_kst().isoformat(timespec="seconds"),
        "repos": new_repos,
    }
    if new_prebuild is not None:
        doc["prebuild"] = new_prebuild
    if _state_changed(prev_doc, doc):
        if dry_run:
            print("DRY_RUN: state not saved")
        else:
            state_put(
                STATE_FILE,
                doc,
                f"chore(watch): update state ({len(changes)} change(s))",
            )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
