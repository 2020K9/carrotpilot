"""Offline tests for the watch scripts' delivery/state contract.

Added after the 9744e841 review (2026-12-20):
  * the Rust prebuild release must leave draft state on both publish paths,
  * a Discord post that fails (exception or non-200/204) must not advance
    ci-state, so the next run retries the notification,
  * on a partial success only the delivered items are recorded; the next run
    retries the failed ones and does not repeat the delivered ones.
"""
from __future__ import annotations

import copy
import json
import os
import stat
import subprocess
import sys

import pytest

HERE = os.path.dirname(__file__)
SCRIPTS_DIR = os.path.abspath(os.path.join(HERE, ".."))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
WORKFLOW = os.path.join(REPO_ROOT, ".github", "workflows", "rust-prebuild-arm64.yml")
sys.path.insert(0, SCRIPTS_DIR)

import discord_watch as dw  # noqa: E402
import rust_upstream_check as ruc  # noqa: E402


# --------------------------------------------------------------------------- #
# 1. Workflow "Publish the release": draft never sticks after a rerun
# --------------------------------------------------------------------------- #
FAKE_GH = r'''#!/usr/bin/env python3
import json
import os
import sys

state_path = os.environ["FAKE_GH_STATE"]
log_path = os.environ["FAKE_GH_LOG"]
try:
    with open(state_path, encoding="utf-8") as fh:
        state = json.load(fh)
except Exception:
    state = {}

args = sys.argv[1:]
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(" ".join(args) + "\n")


def save():
    with open(state_path, "w", encoding="utf-8") as fh:
        json.dump(state, fh)


if args[:2] == ["release", "view"]:
    sys.exit(0 if args[2] in state else 1)

if args[:2] == ["release", "create"]:
    tag = args[2]
    state[tag] = {"draft": "--draft" in args, "assets": []}
    save()
    sys.exit(0)

if args[:2] == ["release", "upload"]:
    tag = args[2]
    files = [a for a in args[3:] if not a.startswith("--")]
    entry = state.setdefault(tag, {"draft": True, "assets": []})
    if os.environ.get("FAKE_GH_FAIL_UPLOAD") == "1":
        # Interrupted mid-upload: one asset lands, then the command fails.
        for f in files[:1]:
            entry["assets"].append(os.path.basename(f))
        save()
        print("simulated upload failure", file=sys.stderr)
        sys.exit(1)
    for f in files:
        entry["assets"].append(os.path.basename(f))
    save()
    sys.exit(0)

if args[:2] == ["release", "edit"]:
    tag = args[2]
    if "--draft=false" in args:
        state.setdefault(tag, {"assets": []})["draft"] = False
        save()
        sys.exit(0)
    print("unexpected release edit flags: %r" % (args,), file=sys.stderr)
    sys.exit(2)

if args[:2] == ["release", "list"]:
    sys.exit(0)

if args[:2] == ["release", "delete"]:
    state.pop(args[2], None)
    save()
    sys.exit(0)

print("unexpected gh call: %r" % (args,), file=sys.stderr)
sys.exit(2)
'''


def _extract_publish_script():
    """Read the `Publish the release` step's run script out of the workflow."""
    with open(WORKFLOW, encoding="utf-8") as fh:
        lines = fh.read().splitlines()
    start = None
    for idx, line in enumerate(lines):
        if line.strip() == "- name: Publish the release":
            start = idx
            break
    assert start is not None, "Publish the release step not found"
    run_idx = start + 1
    while run_idx < len(lines) and not lines[run_idx].strip().startswith("run: |"):
        run_idx += 1
    assert run_idx < len(lines), "run block not found"
    base_indent = len(lines[run_idx]) - len(lines[run_idx].lstrip())
    body = []
    for line in lines[run_idx + 1:]:
        if line.strip() and (len(line) - len(line.lstrip())) <= base_indent:
            break
        body.append(line)
    indents = [len(line) - len(line.lstrip()) for line in body if line.strip()]
    margin = min(indents)
    return "\n".join(line[margin:] if line.strip() else "" for line in body) + "\n"


def _run_publish_step(tmp_path, monkeypatch, fail_upload=False):
    script = _extract_publish_script()
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir(exist_ok=True)
    gh = bin_dir / "gh"
    gh.write_text(FAKE_GH, encoding="utf-8")
    gh.chmod(gh.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    runner_temp = tmp_path / "runner"
    dist = runner_temp / "dist"
    dist.mkdir(parents=True, exist_ok=True)
    (dist / "summary.txt").write_text("88 binaries\n", encoding="utf-8")
    (dist / "plannerd.zst").write_bytes(b"a")
    (dist / "card.zst").write_bytes(b"b")

    state_file = tmp_path / "gh-state.json"
    log_file = tmp_path / "gh-log.txt"
    if not state_file.exists():
        state_file.write_text("{}", encoding="utf-8")

    env = dict(os.environ)
    env.update(
        {
            "PATH": str(bin_dir) + os.pathsep + env.get("PATH", ""),
            "GITHUB_SHA": "abcdef123456" + "0" * 28,
            "RUNNER_TEMP": str(runner_temp),
            "OS_VERSION": "20.8-carrot-k9",
            "FAKE_GH_STATE": str(state_file),
            "FAKE_GH_LOG": str(log_file),
        }
    )
    env.pop("FAKE_GH_FAIL_UPLOAD", None)
    if fail_upload:
        env["FAKE_GH_FAIL_UPLOAD"] = "1"

    proc = subprocess.run(
        ["bash", "-c", script], env=env, cwd=str(tmp_path),
        capture_output=True, text=True, timeout=60,
    )
    state = json.loads(state_file.read_text(encoding="utf-8"))
    log = log_file.read_text(encoding="utf-8") if log_file.exists() else ""
    return proc, state, log


def test_publish_release_rerun_after_interrupted_upload_publishes_draft(tmp_path, monkeypatch):
    tag = "rust-prebuilt-abcdef123456"

    # First run: create draft -> upload breaks halfway. Release stays a draft.
    proc1, state1, log1 = _run_publish_step(tmp_path, monkeypatch, fail_upload=True)
    assert proc1.returncode != 0
    assert state1[tag]["draft"] is True
    assert "release create %s --draft" % tag in log1
    assert "release edit" not in log1

    # Second run: release exists (as a draft) -> upload --clobber -> must publish.
    proc2, state2, log2 = _run_publish_step(tmp_path, monkeypatch, fail_upload=False)
    assert proc2.returncode == 0, proc2.stderr
    assert ("release upload %s" % tag) in log2 and "--clobber" in log2
    assert ("release edit %s --draft=false" % tag) in log2
    assert state2[tag]["draft"] is False
    assert {"card.zst", "plannerd.zst"} <= set(state2[tag]["assets"])
    # The publish happens only after the upload finished.
    upload_line = log2.index("release upload")
    edit_line = log2.index("release edit")
    assert upload_line < edit_line

    # Third run on the now-public release is a clean no-op success.
    proc3, state3, _log3 = _run_publish_step(tmp_path, monkeypatch, fail_upload=False)
    assert proc3.returncode == 0, proc3.stderr
    assert state3[tag]["draft"] is False


def test_publish_release_fresh_run_creates_draft_uploads_then_publishes(tmp_path, monkeypatch):
    tag = "rust-prebuilt-abcdef123456"
    proc, state, log = _run_publish_step(tmp_path, monkeypatch, fail_upload=False)
    assert proc.returncode == 0, proc.stderr
    assert state[tag]["draft"] is False
    assert log.index("release create") < log.index("release upload") < log.index("release edit")


# --------------------------------------------------------------------------- #
# 2. discord_watch: failed sends keep the old state and retry next run
# --------------------------------------------------------------------------- #
OLD_RUST = "1" * 40
NEW_RUST = "2" * 40
OLD_WIP = "3" * 40
NEW_WIP = "4" * 40


def _doc_with(repos, prebuild=None):
    doc = {"version": 1, "updated_at": "2026-12-20T00:00:00+09:00", "repos": repos}
    if prebuild is not None:
        doc["prebuild"] = prebuild
    return doc


def _fake_branches(overrides):
    """Branch maps for every watched repo, with the given 2020K9 overrides."""
    base = {repo: {} for repo in dw.REPOS + dw.OPTIONAL_REPOS}
    base["2020K9/carrotpilot"] = dict(overrides)
    return base


def _setup_discord(monkeypatch, current_branches, store, post_behavior, runs=None):
    monkeypatch.delenv("DRY_RUN", raising=False)
    monkeypatch.delenv("TEST_NOTIFY", raising=False)

    def fake_list_branches(repo, optional=False):
        return dict(current_branches.get(repo, {}))

    def fake_state_get(path, *args, **kwargs):
        assert path == dw.STATE_FILE
        return copy.deepcopy(store["doc"])

    def fake_state_put(path, obj, message, *args, **kwargs):
        assert path == dw.STATE_FILE
        store["puts"].append(copy.deepcopy(obj))
        store["doc"] = copy.deepcopy(obj)
        return {"ok": True}

    def fake_post(url, embeds, timeout=30):
        store["posts"].append((url, copy.deepcopy(embeds)))
        return post_behavior(len(store["posts"]), url, embeds)

    monkeypatch.setattr(dw, "list_branches", fake_list_branches)
    monkeypatch.setattr(dw, "state_get", fake_state_get)
    monkeypatch.setattr(dw, "state_put", fake_state_put)
    monkeypatch.setattr(dw, "resolve_webhook", lambda target: f"https://discord.test/{target}")
    monkeypatch.setattr(dw, "post_discord_embeds", fake_post)
    monkeypatch.setattr(
        dw, "build_change_embed",
        lambda change: {
            "title": f"{change['repo']} {change['branch']} {change['kind']}",
            "description": f"{(change['old'] or '')[:7]} -> {change['new'][:7]}",
        },
    )
    monkeypatch.setattr(dw, "fetch_prebuild_runs", lambda limit=8: list(runs or []))


def _prebuild_doc(runs, repos=None):
    return _doc_with(
        repos if repos is not None else _fake_branches({"rust": OLD_RUST}),
        {"updated_at": "2026-12-20T00:00:00+09:00", "runs": runs},
    )


def _run(status, emitted, *, conclusion=None, rid=301, sha="a" * 40):
    return {
        "id": rid,
        "run_number": rid,
        "status": status,
        "conclusion": conclusion,
        "head_sha": sha,
        "html_url": f"https://github.com/2020K9/carrotpilot/actions/runs/{rid}",
        "event": "push",
        "created_at": "2026-12-20T01:00:00Z",
        "run_started_at": "2026-12-20T01:00:10Z",
        "updated_at": "2026-12-20T01:10:00Z",
    }


@pytest.mark.parametrize("failure", ["exception", "status"])
def test_discord_watch_all_fail_keeps_state_then_resends(monkeypatch, failure):
    repos = _fake_branches({"rust": OLD_RUST, "carrot-wip": OLD_WIP})
    store = {
        "doc": _prebuild_doc({}, repos=repos),
        "puts": [],
        "posts": [],
    }
    current = _fake_branches({"rust": NEW_RUST, "carrot-wip": NEW_WIP})

    def fail(n, url, embeds):
        if failure == "exception":
            raise RuntimeError("discord down")
        return [500]

    _setup_discord(monkeypatch, current, store, fail)
    rc = dw.main([])
    assert rc == 1
    assert len(store["posts"]) == 2          # both changes were attempted
    assert store["puts"] == []               # neither was recorded
    assert store["doc"]["repos"]["2020K9/carrotpilot"] == {
        "rust": OLD_RUST, "carrot-wip": OLD_WIP,
    }

    # Next run: Discord is back -> both are sent again and recorded.
    store["posts"].clear()
    _setup_discord(monkeypatch, current, store, lambda n, u, e: [204])
    rc = dw.main([])
    assert rc == 0
    assert len(store["posts"]) == 2
    assert len(store["puts"]) == 1
    assert store["doc"]["repos"]["2020K9/carrotpilot"] == {
        "rust": NEW_RUST, "carrot-wip": NEW_WIP,
    }


def test_discord_watch_partial_success_saves_only_delivered_and_retries_the_rest(monkeypatch):
    repos = _fake_branches({"rust": OLD_RUST, "carrot-wip": OLD_WIP})
    store = {
        "doc": _prebuild_doc({}, repos=repos),
        "puts": [],
        "posts": [],
    }
    current = _fake_branches({"rust": NEW_RUST, "carrot-wip": NEW_WIP})

    # Sorted branch order: carrot-wip first (delivered), rust second (fails).
    def first_ok_second_fail(n, url, embeds):
        return [204] if n == 1 else [502]

    _setup_discord(monkeypatch, current, store, first_ok_second_fail)
    rc = dw.main([])
    assert rc == 1
    assert len(store["posts"]) == 2
    assert len(store["puts"]) == 1
    saved = store["doc"]["repos"]["2020K9/carrotpilot"]
    assert saved["carrot-wip"] == NEW_WIP   # delivered -> advanced
    assert saved["rust"] == OLD_RUST        # failed -> kept old SHA

    # Next run: only the failed branch is retried, the delivered one is not resent.
    store["posts"].clear()
    _setup_discord(monkeypatch, current, store, lambda n, u, e: [204])
    rc = dw.main([])
    assert rc == 0
    assert len(store["posts"]) == 1
    title = store["posts"][0][1][0]["title"]
    assert "2020K9/carrotpilot rust updated" in title
    assert "carrot-wip" not in title
    assert store["doc"]["repos"]["2020K9/carrotpilot"] == {
        "rust": NEW_RUST, "carrot-wip": NEW_WIP,
    }
    assert len(store["puts"]) == 2


def test_discord_watch_prebuild_failure_keeps_run_state_then_resends(monkeypatch):
    prev_runs = {
        "300": {
            "notified": "completed", "conclusion": "success",
            "sha": "9" * 40, "updated_at": "2026-12-20T01:10:00Z",
        }
    }
    store = {
        "doc": _prebuild_doc(prev_runs),
        "puts": [],
        "posts": [],
        "prebuild_posts": [],
    }
    current = _fake_branches({"rust": OLD_RUST})
    runs = [_run("completed", None, conclusion="success", rid=301), _run("completed", None, conclusion="success", rid=300, sha="9" * 40)]

    monkeypatch.setattr(dw, "prebuild_commit_subject", lambda sha: "subject")

    def fake_embed(run, phase):
        return {"title": f"prebuild-{run['id']}-{phase}", "description": "x"}

    monkeypatch.setattr(dw, "build_prebuild_embed", fake_embed)

    def fake_deliver(embeds, dry_run=False):
        store["prebuild_posts"].append(copy.deepcopy(embeds))
        return store["deliver_ok"].pop(0)

    monkeypatch.setattr(dw, "deliver_mine_embeds", fake_deliver)

    store["deliver_ok"] = [False]
    _setup_discord(monkeypatch, current, store, lambda n, u, e: [204], runs=runs)
    rc = dw.main([])
    assert rc == 1
    assert len(store["prebuild_posts"]) == 1
    assert store["puts"] == []                      # run 301 not recorded
    assert "301" not in store["doc"]["prebuild"]["runs"]

    # Next run: the same run's notification is attempted again and recorded.
    store["prebuild_posts"].clear()
    store["deliver_ok"] = [True]
    _setup_discord(monkeypatch, current, store, lambda n, u, e: [204], runs=runs)
    rc = dw.main([])
    assert rc == 0
    assert len(store["prebuild_posts"]) == 1
    assert "301" in store["doc"]["prebuild"]["runs"]
    assert store["doc"]["prebuild"]["runs"]["301"]["notified"] == "completed"
    assert len(store["puts"]) == 1


def test_discord_watch_prebuild_partial_success_retries_only_failed_run(monkeypatch):
    prev_runs = {
        "300": {
            "notified": "completed", "conclusion": "success",
            "sha": "9" * 40, "updated_at": "2026-12-20T01:10:00Z",
        }
    }
    store = {
        "doc": _prebuild_doc(prev_runs),
        "puts": [],
        "posts": [],
        "prebuild_posts": [],
        "deliver_ok": [True, False],
    }
    current = _fake_branches({"rust": OLD_RUST})
    runs = [
        _run("completed", None, conclusion="success", rid=302),
        _run("completed", None, conclusion="success", rid=301),
        _run("completed", None, conclusion="success", rid=300, sha="9" * 40),
    ]
    monkeypatch.setattr(dw, "prebuild_commit_subject", lambda sha: "subject")
    monkeypatch.setattr(dw, "build_prebuild_embed",
                        lambda run, phase: {"title": f"prebuild-{run['id']}-{phase}", "description": "x"})

    def fake_deliver(embeds, dry_run=False):
        store["prebuild_posts"].append(copy.deepcopy(embeds))
        return store["deliver_ok"].pop(0)

    monkeypatch.setattr(dw, "deliver_mine_embeds", fake_deliver)
    _setup_discord(monkeypatch, current, store, lambda n, u, e: [204], runs=runs)
    rc = dw.main([])
    assert rc == 1
    saved = store["doc"]["prebuild"]["runs"]
    assert "302" in saved and saved["302"]["notified"] == "completed"  # delivered
    assert "301" not in saved                                         # failed

    store["prebuild_posts"].clear()
    store["deliver_ok"] = [True]
    _setup_discord(monkeypatch, current, store, lambda n, u, e: [204], runs=runs)
    rc = dw.main([])
    assert rc == 0
    assert len(store["prebuild_posts"]) == 1
    assert store["prebuild_posts"][0][0]["title"] == "prebuild-301-success"
    assert "301" in store["doc"]["prebuild"]["runs"]
    assert "302" in store["doc"]["prebuild"]["runs"]


# --------------------------------------------------------------------------- #
# 3. rust_upstream_check: same delivery/state contract
# --------------------------------------------------------------------------- #
KEYS = [f"{repo}#{branch}" for repo, branch in ruc.TARGETS]


def _setup_upstream(monkeypatch, current_shas, store, post_behavior):
    monkeypatch.delenv("DRY_RUN", raising=False)
    monkeypatch.delenv("FORCE", raising=False)
    monkeypatch.setenv("DISCORD_WEBHOOK_RUST", "https://discord.test/rust")

    class Proc:
        def __init__(self, stdout=""):
            self.returncode = 0
            self.stdout = stdout
            self.stderr = ""

    def fake_git(args, cwd=None, check=True, timeout=120):
        if args[:2] == ["rev-parse", "--is-inside-work-tree"]:
            return Proc("true\n")
        if args[:1] == ["rev-parse"]:
            return Proc("f" * 40 + "\n")
        return Proc("")

    def fake_gh_api(endpoint, method=None, body=None, allow_404=False, timeout=60):
        if "/commits?" in endpoint:
            return []
        if "/branches/" in endpoint:
            repo = endpoint.split("repos/", 1)[1].split("/branches/", 1)[0]
            branch = endpoint.split("/branches/", 1)[1]
            return {"commit": {"sha": current_shas[f"{repo}#{branch}"]}}
        raise AssertionError(f"unexpected gh api {endpoint}")

    def fake_state_get(path, *args, **kwargs):
        assert path == ruc.STATE_FILE
        return copy.deepcopy(store["doc"])

    def fake_state_put(path, obj, message, *args, **kwargs):
        assert path == ruc.STATE_FILE
        store["puts"].append(copy.deepcopy(obj))
        store["doc"] = copy.deepcopy(obj)
        return {"ok": True}

    def fake_post(url, embeds, timeout=30):
        store["posts"].append(copy.deepcopy(embeds))
        return post_behavior(len(store["posts"]), url, embeds)

    monkeypatch.setattr(ruc, "git", fake_git)
    monkeypatch.setattr(ruc, "gh_api", fake_gh_api)
    monkeypatch.setattr(ruc, "state_get", fake_state_get)
    monkeypatch.setattr(ruc, "state_put", fake_state_put)
    monkeypatch.setattr(ruc, "post_discord_embeds", fake_post)
    monkeypatch.setattr(ruc, "load_rust_history", lambda pages=3: (set(), set()))
    monkeypatch.setattr(ruc, "compare_range", lambda repo, old, new: {"commits": [{"sha": new}]})
    monkeypatch.setattr(
        ruc, "analyze_branch",
        lambda cwd, rust_head, repo, branch, old, new, commits, picked, subjects, idx: {
            "entries": [{"sha": new, "subject": "s", "category": "clean"}],
            "applied": [],
        },
    )
    monkeypatch.setattr(
        ruc, "build_embeds",
        lambda rust_head, targets, now: [
            {"title": f"report {t['key']}", "description": t["new"]} for t in targets
        ],
    )


@pytest.mark.parametrize("failure", ["exception", "status"])
def test_rust_upstream_all_fail_keeps_state_then_resends(monkeypatch, failure):
    old_shas = {key: f"{i}" * 40 for i, key in enumerate(KEYS)}
    new_shas = dict(old_shas)
    changed = [KEYS[0], KEYS[2]]
    for idx, key in enumerate(changed):
        new_shas[key] = f"{idx + 5}" * 40
    store = {
        "doc": {
            "version": 1,
            "initialized_at": "2026-12-19T00:00:00+09:00",
            "updated_at": "2026-12-19T00:00:00+09:00",
            "upstream": dict(old_shas),
        },
        "puts": [],
        "posts": [],
    }

    def fail(n, url, embeds):
        if failure == "exception":
            raise RuntimeError("discord down")
        return [500]

    _setup_upstream(monkeypatch, new_shas, store, fail)
    rc = ruc.main([])
    assert rc == 1
    assert len(store["posts"]) == 2
    assert store["puts"] == []
    assert store["doc"]["upstream"] == old_shas

    store["posts"].clear()
    _setup_upstream(monkeypatch, new_shas, store, lambda n, u, e: [204])
    rc = ruc.main([])
    assert rc == 0
    assert len(store["posts"]) == 2
    assert len(store["puts"]) == 1
    assert store["doc"]["upstream"] == new_shas


def test_rust_upstream_partial_success_saves_only_delivered_and_retries_the_rest(monkeypatch):
    old_shas = {key: f"{i}" * 40 for i, key in enumerate(KEYS)}
    new_shas = dict(old_shas)
    changed = [KEYS[0], KEYS[2]]
    for idx, key in enumerate(changed):
        new_shas[key] = f"{idx + 5}" * 40
    store = {
        "doc": {
            "version": 1,
            "initialized_at": "2026-12-19T00:00:00+09:00",
            "updated_at": "2026-12-19T00:00:00+09:00",
            "upstream": dict(old_shas),
        },
        "puts": [],
        "posts": [],
    }

    # First changed branch delivered, second fails.
    _setup_upstream(monkeypatch, new_shas, store, lambda n, u, e: [204] if n == 1 else [502])
    rc = ruc.main([])
    assert rc == 1
    assert len(store["posts"]) == 2
    assert len(store["puts"]) == 1
    saved = store["doc"]["upstream"]
    assert saved[changed[0]] == new_shas[changed[0]]   # delivered -> advanced
    assert saved[changed[1]] == old_shas[changed[1]]   # failed -> kept old SHA
    for key in KEYS:
        if key not in changed:
            assert saved[key] == old_shas[key]

    # Next run: only the failed branch is reported again.
    store["posts"].clear()
    _setup_upstream(monkeypatch, new_shas, store, lambda n, u, e: [204])
    rc = ruc.main([])
    assert rc == 0
    assert len(store["posts"]) == 1
    assert store["posts"][0][0]["title"] == f"report {changed[1]}"
    assert store["doc"]["upstream"] == new_shas
    assert len(store["puts"]) == 2
