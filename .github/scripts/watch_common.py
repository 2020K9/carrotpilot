"""Shared helpers for the carrotpilot GitHub Actions watch workflows.

The scripts run inside GitHub Actions with the workflow token (GH_TOKEN) and
the GitHub CLI (`gh`, preinstalled on the runners) so no third-party Python
packages are needed. State is kept as JSON files on the `ci-state` branch so
that the watched branches (especially `rust`) never get state commits.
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


def post_discord(webhook_url, embed, timeout=30):
    """POST one embed to a Discord webhook. Returns the HTTP status (204 on success)."""
    payload = json.dumps(
        {"embeds": [embed], "allowed_mentions": {"parse": []}}
    ).encode("utf-8")
    last_error = None
    for attempt in range(4):
        request = urllib.request.Request(
            webhook_url,
            data=payload,
            method="POST",
            headers={
                "Content-Type": "application/json",
                "User-Agent": "carrotpilot-gha-watch/1.0",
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
