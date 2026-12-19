#!/usr/bin/env python3
"""Daily rust upstream check for `2020K9/carrotpilot` `rust`.

Replaces the old 04:30 KST Pickle/Metamuse upstream port automation with a
GitHub Actions report. It finds what upstream branches changed since the last
check, separates commits already reflected in `rust` from new ones, flags
commits that touch the K9 preserve list, and dry-runs a cherry-pick of every
new commit with `git merge-tree` to say whether it applies cleanly or which
files conflict. It ONLY reports to Discord; it never pushes to `rust`
(user instruction 2026-12-19: import only after decisions, report what came in).

Schedule: 30 19 * * * UTC = 04:30 KST (see .github/workflows/rust-upstream-watch.yml).

Env:
  GH_TOKEN                workflow token (gh api)
  DISCORD_WEBHOOK_RUST    rust channel webhook (fallback DISCORD_WEBHOOK_MINE)
  DISCORD_WEBHOOK_MINE    fallback webhook
  DRY_RUN                 true = log the report, do not post/save state
  FORCE                   true = also re-analyse each upstream branch's tip commit
  WATCH_REPO_DIR          git repository directory of the checked out `rust` branch (default cwd)
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys

from watch_common import (
    GhError,
    env_bool,
    gh_api,
    now_kst,
    one_line,
    post_discord,
    state_get,
    state_put,
    truncate,
)

RUST_REPO = os.environ.get("WATCH_STATE_REPO") or os.environ.get("GITHUB_REPOSITORY") or "2020K9/carrotpilot"
RUST_BRANCH = "rust"
STATE_FILE = "rust_upstream.json"

TARGETS = [
    ("ajouatom/openpilot", "bin9208/carrot-rust-dev"),
    ("bin9208/openpilot-rust", "codex/md-upstream-sync"),
    ("bin9208/openpilot-rust", "claude/md-noo-signal"),
    ("bin9208/openpilot-rust", "claude/tunaisgod-ports-dev"),
]

# K9 / Jetson customisations that must not be blindly overwritten (old action.md).
PRESERVE_RULES = [
    (
        "젯슨 JetLink 도구(tools/jetlink)",
        [r"^tools/jetlink/"],
    ),
    (
        "HUD K9 PARAMS·NOO 배지(snapshot.rs)",
        [r"^rust/crates/jetlink/src/hud/snapshot\.rs$"],
    ),
    (
        "JetLink K9 릴리스 URL(jetson_pick.rs)",
        [r"^rust/crates/jetlink/src/jetson_pick\.rs$"],
    ),
    (
        "당근웹 git 900초 타임아웃",
        [
            r"^rust/crates/carrot-server/src/tools/git_branch\.rs$",
            r"^rust/crates/carrot-server/src/tools/context_git\.rs$",
            r"^rust/crates/carrot-server/src/tools/git_checkout\.rs$",
            r"^rust/crates/carrot-server/src/auto_update_pull\.rs$",
        ],
    ),
    (
        "K9 조향 튜닝 PARAMS",
        [
            r"^openpilot/common/params_keys\.h$",
            r"^rust/crates/control-policy/src/drive\.rs$",
            r"^rust/crates/controlsd/src/(curve_gain|turn_gain|lat_limit|controller)\.rs$",
        ],
    ),
    (
        "콤마 빌드 묶음(11묶음)",
        [
            r"^rust/tools/device_build\.sh$",
            r"^rust/tools/device_build_plan\.py$",
        ],
    ),
    (
        "GitHub Actions 워크플로(.github/workflows)",
        [r"^\.github/workflows/"],
    ),
    (
        "자동화 감시 스크립트(.github/scripts)",
        [r"^\.github/scripts/"],
    ),
]

# Upstream commits deferred on 2026-12-16 (need a user decision / missing prerequisite).
EXCLUDED = {
    "8ab4f71": "K9 기본값 결정 필요 + road.rs 충돌",
    "6c8483b": "GreenStart 선행 커밋 없음",
    "e186880": "NOO 신호 인식기 — 기기 미확인",
}

_CHERRY_RE = re.compile(r"cherry picked from commit ([0-9a-fA-F]{7,40})")


# --------------------------------------------------------------------------- #
# git / gh helpers
# --------------------------------------------------------------------------- #
def git(args, cwd=None, check=True, timeout=120):
    env = dict(os.environ)
    env.setdefault("GIT_TERMINAL_PROMPT", "0")
    proc = subprocess.run(
        ["git", *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        errors="replace",
        timeout=timeout,
        env=env,
    )
    if check and proc.returncode != 0:
        tail = " ".join((proc.stderr or proc.stdout or "").split())[-400:]
        raise RuntimeError(f"git {' '.join(args[:4])} failed rc={proc.returncode}: {tail}")
    return proc


def commit_exists(cwd, sha):
    return git(["cat-file", "-e", f"{sha}^{{commit}}"], cwd=cwd, check=False).returncode == 0


def fetch_upstream(cwd, repo, branch, dest_ref, depth):
    url = f"https://github.com/{repo}.git"
    proc = git(
        [
            "fetch",
            "--no-tags",
            "--update-shallow",
            f"--depth={depth}",
            url,
            f"refs/heads/{branch}:{dest_ref}",
        ],
        cwd=cwd,
        check=False,
        timeout=240,
    )
    if proc.returncode != 0:
        tail = " ".join((proc.stderr or proc.stdout or "").split())[-400:]
        return False, tail
    return True, ""


def compare_range(repo, old, new):
    try:
        return gh_api(f"repos/{repo}/compare/{old}...{new}")
    except GhError as exc:
        if exc.status in (404, 422):
            return None
        raise


def commit_api(repo, sha):
    return gh_api(f"repos/{repo}/commits/{sha}")


# --------------------------------------------------------------------------- #
# Applied / preserved analysis
# --------------------------------------------------------------------------- #
def normalize_subject(subject):
    value = " ".join(str(subject or "").split())
    value = _CHERRY_RE.sub("", value)
    value = re.sub(r"\[skip ci\]", "", value, flags=re.IGNORECASE)
    value = value.replace("`", "'")
    return value.strip().lower()


def load_rust_history(pages=3):
    """Collect cherry-picked SHAs and subjects already present on `rust`."""
    picked = set()
    subjects = set()
    for page in range(1, pages + 1):
        try:
            items = gh_api(
                f"repos/{RUST_REPO}/commits?sha={RUST_BRANCH}&per_page=100&page={page}"
            )
        except GhError:
            break
        if not isinstance(items, list) or not items:
            break
        for item in items:
            message = ((item.get("commit") or {}).get("message")) or ""
            for match in _CHERRY_RE.finditer(message):
                picked.add(match.group(1).lower())
            first = message.splitlines()[0] if message else ""
            norm = normalize_subject(first)
            if norm:
                subjects.add(norm)
        if len(items) < 100:
            break
    return picked, subjects


def applied_kind(sha, subject, picked, rust_subjects):
    low = sha.lower()
    for candidate in picked:
        if low.startswith(candidate) or candidate.startswith(low):
            return "cherry_pick"
    if normalize_subject(subject) in rust_subjects:
        return "subject"
    return None


def preserve_hits(filenames):
    hits = []
    for label, patterns in PRESERVE_RULES:
        for filename in filenames:
            if any(re.search(pattern, filename) for pattern in patterns):
                if label not in hits:
                    hits.append(label)
                break
    return hits


def excluded_reason(sha):
    for prefix, reason in EXCLUDED.items():
        if sha.lower().startswith(prefix):
            return reason
    return None


def simulate_cherry_picks(cwd, rust_head, candidates):
    """Dry-run git cherry-picks onto `rust` HEAD without touching the worktree.

    Uses `git merge-tree --write-tree --merge-base=<commit^> <sim_tree> <commit>`
    which performs the same three-way merge as `git cherry-pick` and returns a
    tree oid (clean) or exits 1 with the conflicting paths.
    """
    result = {}
    sim = rust_head
    for entry in candidates:
        sha = entry["sha"]
        if entry.get("merge"):
            result[sha] = {"status": "merge", "conflict_files": []}
            continue
        if not commit_exists(cwd, sha):
            result[sha] = {
                "status": "unknown",
                "conflict_files": [],
                "reason": "커밋 객체 없음",
            }
            continue
        parent = None
        parents = entry.get("parents") or []
        parent = parents[0] if parents else None
        if not parent:
            check = git(["rev-parse", "--verify", f"{sha}^"], cwd=cwd, check=False)
            parent = check.stdout.strip() if check.returncode == 0 else None
        if not parent or not commit_exists(cwd, parent):
            result[sha] = {
                "status": "unknown",
                "conflict_files": [],
                "reason": "부모 커밋 객체 없음(얕은 가져오기 한계)",
            }
            continue
        proc = git(
            ["merge-tree", "--write-tree", f"--merge-base={parent}", sim, sha],
            cwd=cwd,
            check=False,
            timeout=120,
        )
        if proc.returncode == 0:
            lines = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
            tree = lines[0] if lines else ""
            result[sha] = {"status": "clean", "conflict_files": [], "tree": tree}
            if tree:
                sim = tree
        elif proc.returncode == 1:
            lines = proc.stdout.splitlines()
            conflict_files = []
            for line in lines[1:]:
                if not line.strip():
                    break
                match = re.match(r"^\d{6} [0-9a-f]+ [123]\t(.+)$", line)
                if match and match.group(1) not in conflict_files:
                    conflict_files.append(match.group(1))
            if not conflict_files:
                for line in lines:
                    match = re.search(r"CONFLICT \([^)]*\): .* in (.+)$", line)
                    if match and match.group(1) not in conflict_files:
                        conflict_files.append(match.group(1))
            result[sha] = {"status": "conflict", "conflict_files": conflict_files}
        else:
            result[sha] = {
                "status": "unknown",
                "conflict_files": [],
                "reason": " ".join((proc.stderr or proc.stdout).split())[:160],
            }
    return result


# --------------------------------------------------------------------------- #
# Report builder
# --------------------------------------------------------------------------- #
CATEGORY_EMOJI = {
    "clean": "✅",
    "conflict": "⚠️",
    "preserved": "🛑",
    "merge": "🔀",
    "excluded": "⏸️",
    "unknown": "❔",
}


def build_embed(rust_head, report_targets, now):
    totals = {
        "commits": 0,
        "clean": 0,
        "conflict": 0,
        "preserved": 0,
        "merge": 0,
        "excluded": 0,
        "unknown": 0,
        "applied": 0,
    }
    sections = []
    for target in report_targets:
        entries = target["entries"]
        applied = target["applied"]
        totals["commits"] += len(entries) + len(applied)
        totals["applied"] += len(applied)
        for entry in entries:
            totals[entry["category"]] = totals.get(entry["category"], 0) + 1
        old7 = (target.get("old") or "")[:7]
        new7 = target["new"][:7]
        lines = [
            f"**🔹 `{target['repo']}` · `{target['branch']}`** "
            f"`{old7}` → `{new7}` ({len(entries) + len(applied)}개)"
        ]
        if not entries and applied:
            lines.append("- ♻️ 새 커밋 모두 이미 반영됨")
        for entry in reversed(entries):
            sha7 = entry["sha"][:7]
            subject = one_line(entry["subject"], 96)
            emoji = CATEGORY_EMOJI.get(entry["category"], "•")
            nfiles = len(entry.get("files") or [])
            stats = entry.get("stats") or {}
            additions = int(stats.get("additions", 0) or 0)
            deletions = int(stats.get("deletions", 0) or 0)
            detail = ""
            category = entry["category"]
            if category == "clean":
                first_file = entry.get("files", [""])[0] if entry.get("files") else ""
                detail = f"파일 {nfiles}개 (+{additions}/-{deletions})"
                if first_file:
                    detail += f" · `{one_line(first_file, 48)}`"
            elif category == "conflict":
                cf = entry.get("conflict_files") or []
                cf_text = ", ".join(f"`{one_line(f, 48)}`" for f in cf[:3]) or "경로 확인 필요"
                detail = f"충돌: {cf_text} · 파일 {nfiles}개"
            elif category == "preserved":
                labels = " · ".join(entry.get("preserve_hits") or [])
                detail = f"보존 경로: {labels}"
                if entry.get("sim_status") == "conflict" and entry.get("conflict_files"):
                    cf_text = ", ".join(
                        f"`{one_line(f, 48)}`" for f in entry["conflict_files"][:2]
                    )
                    detail += f" · 충돌: {cf_text}"
                elif entry.get("sim_status") == "clean":
                    detail += " · 충돌 없음"
            elif category == "merge":
                detail = f"병합 커밋 — 수동 확인 · 파일 {nfiles}개"
            elif category == "excluded":
                detail = f"기존 보류 커밋({entry.get('reason', '')}) — 제외"
            else:
                detail = f"체리픽 판정 불가({entry.get('sim_reason', '')}) · 파일 {nfiles}개"
            lines.append(f"- {emoji} `{sha7}` {subject} — {detail}")
        if applied:
            shown = ", ".join(f"`{sha[:7]}`" for sha in applied[:8])
            more = f" 외 {len(applied) - 8}건" if len(applied) > 8 else ""
            lines.append(f"- ♻️ 이미 반영: {shown}{more}")
        sections.append("\n".join(lines))

    summary = (
        f"**📌 대상**: `{RUST_REPO}` `{RUST_BRANCH}` (`{rust_head[:8]}`)\n"
        f"**📊 새 상류 커밋 {totals['commits']}개** · "
        f"✅ 체리픽 가능 {totals['clean']} · ⚠️ 충돌 {totals['conflict']} · "
        f"🛑 보존 확인 {totals['preserved']} · 🔀 병합 {totals['merge']} · "
        f"⏸️ 보류 제외 {totals['excluded']} · ♻️ 이미 반영 {totals['applied']}"
    )
    footer = (
        "\n\n**ℹ️** 이 확인은 보고만 하며 `rust`에 푸시하지 않습니다. "
        "이식·병합은 내용을 확인한 뒤 별도로 진행하세요."
    )
    description = truncate(summary + "\n\n" + "\n\n".join(sections) + footer, 4096)
    title = truncate(f"⚙️ 러스트 상류 확인 · {now.strftime('%m/%d %H:%M KST')}", 250)
    return {
        "color": 3447003,
        "author": {
            "name": f"{RUST_REPO} · {RUST_BRANCH}",
            "url": f"https://github.com/{RUST_REPO}/tree/{RUST_BRANCH}",
            "icon_url": "https://github.com/2020K9.png",
        },
        "title": title,
        "url": f"https://github.com/{RUST_REPO}/tree/{RUST_BRANCH}",
        "description": description,
    }


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #
def analyze_branch(cwd, rust_head, repo, branch, old, new, commits, picked, rust_subjects, ref_index):
    """Classify the new commits of one upstream branch."""
    ordered = list(commits)
    applied = []
    candidates = []

    for entry in ordered:
        sha = entry.get("sha") or ""
        message = ((entry.get("commit") or {}).get("message")) or ""
        subject = message.splitlines()[0] if message else ""
        parents = [p.get("sha") for p in (entry.get("parents") or []) if isinstance(p, dict)]
        reason = excluded_reason(sha)
        if reason:
            candidates.append(
                {
                    "sha": sha,
                    "subject": subject,
                    "parents": parents or [entry.get("parent_sha") or ""],
                    "merge": False,
                    "category": "excluded",
                    "reason": reason,
                    "files": [],
                    "stats": {},
                }
            )
            continue
        how = applied_kind(sha, subject, picked, rust_subjects)
        if how:
            applied.append(sha)
            continue
        detail = None
        try:
            detail = commit_api(repo, sha)
        except GhError as exc:
            print(f"commit detail failed for {repo} {sha[:7]}: {exc}", file=sys.stderr)
        files = []
        stats = {}
        api_parents = parents
        if isinstance(detail, dict):
            files = [f.get("filename", "") for f in (detail.get("files") or []) if f.get("filename")]
            stats = detail.get("stats") or {}
            api_parents = [p.get("sha") for p in (detail.get("parents") or []) if isinstance(p, dict)] or api_parents
            detail_message = ((detail.get("commit") or {}).get("message")) or ""
            if detail_message and not subject:
                subject = detail_message.splitlines()[0]
        candidates.append(
            {
                "sha": sha,
                "subject": subject,
                "parents": api_parents,
                "merge": len(api_parents) > 1,
                "files": files,
                "stats": stats,
                "preserve_hits": preserve_hits(files),
            }
        )

    # Fetch the upstream objects (shallow, only what we need) and dry-run cherry-picks.
    needs_sim = [c for c in candidates if not c["merge"] and c.get("category") != "excluded"]
    sim_results = {}
    fetch_note = ""
    if needs_sim:
        ready = True
        for c in needs_sim:
            if not commit_exists(cwd, c["sha"]):
                ready = False
                break
            parents = c.get("parents") or []
            if parents and not commit_exists(cwd, parents[0]):
                ready = False
                break
        if ready:
            sim_results = simulate_cherry_picks(cwd, rust_head, candidates)
        else:
            depth = min(max(len(ordered) * 2 + 4, 4), 120)
            ok, err = fetch_upstream(cwd, repo, branch, f"refs/watch/{ref_index}", depth)
            if ok:
                sim_results = simulate_cherry_picks(cwd, rust_head, candidates)
            else:
                fetch_note = f"상류 객체를 가져오지 못했습니다: {err}"
                print(f"fetch failed for {repo} {branch}: {err}", file=sys.stderr)

    entries = []
    for c in candidates:
        if c.get("category") == "excluded":
            entries.append(c)
            continue
        sim = sim_results.get(c["sha"], {})
        sim_status = sim.get("status", "merge" if c["merge"] else "unknown")
        c["sim_status"] = sim_status
        c["conflict_files"] = sim.get("conflict_files", [])
        c["sim_reason"] = sim.get("reason", fetch_note if not sim_results else "")
        if c["merge"]:
            c["category"] = "merge"
        elif c.get("preserve_hits"):
            c["category"] = "preserved"
        elif sim_status == "conflict":
            c["category"] = "conflict"
        elif sim_status == "clean":
            c["category"] = "clean"
        else:
            c["category"] = "unknown"
            if not c["sim_reason"]:
                c["sim_reason"] = "판정 정보 없음"
        entries.append(c)
    return {"entries": entries, "applied": applied}


def main(argv):
    dry_run = env_bool("DRY_RUN") or "--dry-run" in argv
    force = env_bool("FORCE") or "--force" in argv
    cwd = os.environ.get("WATCH_REPO_DIR") or os.getcwd()
    git(["rev-parse", "--is-inside-work-tree"], cwd=cwd)
    rust_head = git(["rev-parse", "HEAD"], cwd=cwd).stdout.strip()
    now = now_kst()
    print(f"rust_head={rust_head[:12]} force={force} dry_run={dry_run}")

    picked, rust_subjects = load_rust_history(3)
    print(f"rust recent history: cherry_picked={len(picked)} subjects={len(rust_subjects)}")

    prev_doc = state_get(STATE_FILE)
    prev_map = {}
    if isinstance(prev_doc, dict) and isinstance(prev_doc.get("upstream"), dict):
        prev_map = prev_doc["upstream"]
    first_run = not prev_map

    current_map = {}
    branch_infos = []
    for repo, branch in TARGETS:
        key = f"{repo}#{branch}"
        info = gh_api(f"repos/{repo}/branches/{branch}")
        sha = ((info.get("commit") or {}).get("sha")) or ""
        current_map[key] = sha
        branch_infos.append({"repo": repo, "branch": branch, "key": key, "new": sha, "old": prev_map.get(key)})

    if first_run and not force:
        doc = {
            "version": 1,
            "initialized_at": now.isoformat(timespec="seconds"),
            "updated_at": now.isoformat(timespec="seconds"),
            "upstream": current_map,
        }
        for info in branch_infos:
            print(f"baseline {info['key']} {info['new'][:7]}")
        if dry_run:
            print("DRY_RUN: baseline state not saved")
        else:
            state_put(STATE_FILE, doc, "chore(watch): initialize rust upstream baseline")
        return 0

    report_targets = []
    any_upstream_change = False
    for index, info in enumerate(branch_infos):
        repo, branch, key, new, old = (
            info["repo"],
            info["branch"],
            info["key"],
            info["new"],
            info["old"],
        )
        if old is None:
            if not force:
                print(f"new target {key}: recorded baseline {new[:7]} without reporting")
                continue
        if old is not None and old == new and not force:
            print(f"unchanged {key} {new[:7]}")
            continue
        any_upstream_change = True
        commits = []
        display_old = old or ""
        if old is None or old == new:
            # --force: analyse the tip commit of each branch as if it just arrived.
            detail = commit_api(repo, new)
            parents = [p.get("sha") for p in (detail.get("parents") or []) if isinstance(p, dict)]
            display_old = parents[0] if parents else (old or new)
            commits = [
                {
                    "sha": new,
                    "commit": detail.get("commit") or {},
                    "parents": detail.get("parents") or [],
                }
            ]
            source = "force-tip"
        else:
            comparison = compare_range(repo, old, new)
            if comparison:
                commits = comparison.get("commits") or []
                source = "compare"
            else:
                detail = commit_api(repo, new)
                parents = [p.get("sha") for p in (detail.get("parents") or []) if isinstance(p, dict)]
                display_old = parents[0] if parents else old
                commits = [
                    {
                        "sha": new,
                        "commit": detail.get("commit") or {},
                        "parents": detail.get("parents") or [],
                    }
                ]
                source = "compare-missing-fallback"
        print(f"changed {key} {(display_old or old or '')[:7]} -> {new[:7]} commits={len(commits)} ({source})")
        if not commits:
            continue
        analyzed = analyze_branch(
            cwd,
            rust_head,
            repo,
            branch,
            display_old,
            new,
            commits,
            picked,
            rust_subjects,
            index,
        )
        report_targets.append(
            {
                "repo": repo,
                "branch": branch,
                "key": key,
                "old": display_old,
                "new": new,
                "entries": analyzed["entries"],
                "applied": analyzed["applied"],
            }
        )

    doc = {
        "version": 1,
        "initialized_at": (prev_doc or {}).get("initialized_at") or now.isoformat(timespec="seconds"),
        "updated_at": now.isoformat(timespec="seconds"),
        "upstream": current_map,
    }

    if not any_upstream_change or not report_targets:
        print("상류 변경 없음")
        if current_map != prev_map and not dry_run:
            state_put(STATE_FILE, doc, "chore(watch): update rust upstream state")
        return 0

    embed = build_embed(rust_head, report_targets, now)

    if dry_run:
        print("DRY_RUN report:")
        print(json.dumps(embed, ensure_ascii=False, indent=1))
    else:
        webhook = (os.environ.get("DISCORD_WEBHOOK_RUST") or "").strip()
        if not webhook:
            webhook = (os.environ.get("DISCORD_WEBHOOK_MINE") or "").strip()
        if not webhook:
            print("discord webhook secret is missing (DISCORD_WEBHOOK_RUST/MINE)", file=sys.stderr)
            return 1
        status = post_discord(webhook, embed)
        print(f"discord rust: HTTP {status}")
        if status not in (200, 204):
            return 1

    if not dry_run and current_map != prev_map:
        state_put(STATE_FILE, doc, f"chore(watch): update rust upstream state ({len(report_targets)} branch)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
