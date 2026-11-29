#!/usr/bin/env python3
"""
Generate GitHub Release Notes from Git commits between tags.

Outputs Markdown in GitHub's "What's Changed" format:
  * <commit subject> by @<author> in <commit_url>
"""

import argparse
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

NOISE_PREFIXES = (
    "bump version to ",
    "chore: reset release notes",
    "chore: release ",
)
NOREPLY_RE = re.compile(r"^(?:\d+\+)?([^@]+)@users\.noreply\.github\.com$", re.I)


def run_git(args: list[str], allow_error: bool = False) -> str:
    result = subprocess.run(
        ["git", *args],
        text=True,
        capture_output=True,
        encoding="utf-8",
        check=False,
    )
    if result.returncode != 0 and not allow_error:
        detail = (result.stderr or result.stdout or "").strip()
        raise RuntimeError(f"git {' '.join(args)} failed: {detail}")
    return result.stdout.strip()


def resolve_repo(explicit_repo: str | None) -> str:
    if explicit_repo:
        return explicit_repo.strip()
    env_repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
    if env_repo:
        return env_repo
    remote = run_git(["remote", "get-url", "origin"], allow_error=True)
    match = re.search(r"github\.com[:/]+([^/]+)/([^/]+?)(?:\.git)?/?$", remote)
    if not match:
        raise RuntimeError(f"Could not determine GitHub repository from '{remote}'.")
    return f"{match.group(1)}/{match.group(2)}"


def resolve_tag(explicit_tag: str | None) -> str:
    if explicit_tag:
        return explicit_tag.strip()
    env_tag = os.environ.get("GITHUB_REF_NAME", "").strip()
    if env_tag:
        return env_tag
    tag = run_git(["describe", "--tags", "--exact-match", "HEAD"], allow_error=True)
    if not tag:
        raise RuntimeError("Could not determine target tag. Pass --tag <tag>.")
    return tag


def find_previous_tag(current_tag: str) -> str | None:
    prev = run_git(
        ["describe", "--tags", "--abbrev=0", "--match", "v*", f"{current_tag}^"],
        allow_error=True,
    )
    if prev and prev != current_tag:
        return prev

    tags_raw = run_git(
        ["tag", "--merged", current_tag, "--list", "v*", "--sort=-v:refname"],
        allow_error=True,
    )
    for line in tags_raw.splitlines():
        candidate = line.strip()
        if candidate and candidate != current_tag:
            return candidate
    return None


def github_get_json(url: str, token: str | None) -> dict | None:
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "PCLink-Release-Notes-Generator",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            if resp.status == 200:
                return json.loads(resp.read().decode("utf-8"))
    except (urllib.error.URLError, urllib.error.HTTPError, json.JSONDecodeError):
        return None
    return None


def fetch_compare_logins(
    repo: str, prev_tag: str, current_tag: str, token: str | None
) -> dict[str, str]:
    """Fetch commit SHA -> GitHub login map in one compare request."""
    url = f"https://api.github.com/repos/{repo}/compare/{prev_tag}...{current_tag}"
    data = github_get_json(url, token)
    if not isinstance(data, dict):
        return {}
    logins: dict[str, str] = {}
    for commit in data.get("commits") or []:
        sha = commit.get("sha")
        author = commit.get("author") or {}
        login = author.get("login")
        if sha and login:
            logins[sha] = login
    return logins


def fetch_commit_login(repo: str, sha: str, token: str | None) -> str | None:
    url = f"https://api.github.com/repos/{repo}/commits/{sha}"
    data = github_get_json(url, token)
    if isinstance(data, dict):
        author = data.get("author") or {}
        return author.get("login")
    return None


def sanitize_git_author(name: str) -> str:
    cleaned = re.sub(r"\s+", "_", name.strip())
    cleaned = re.sub(r"[^\w.-]", "", cleaned)
    return cleaned or "unknown"


def resolve_author_mention(
    repo: str,
    sha: str,
    author_name: str,
    author_email: str,
    token: str | None,
    compare_logins: dict[str, str],
    email_cache: dict[str, str],
) -> str:
    if sha in compare_logins:
        return f"@{compare_logins[sha]}"

    cache_key = author_email.lower().strip()
    if cache_key and cache_key in email_cache:
        return f"@{email_cache[cache_key]}"

    noreply_match = NOREPLY_RE.match(author_email.strip())
    if noreply_match:
        login = noreply_match.group(1)
        if cache_key:
            email_cache[cache_key] = login
        return f"@{login}"

    if token:
        login = fetch_commit_login(repo, sha, token)
        if login:
            if cache_key:
                email_cache[cache_key] = login
            return f"@{login}"

    fallback = sanitize_git_author(author_name)
    if cache_key:
        email_cache[cache_key] = fallback
    return f"@{fallback}"


def generate_notes(repo: str, current_tag: str, token: str | None) -> str:
    prev_tag = find_previous_tag(current_tag)
    rev_range = f"{prev_tag}..{current_tag}" if prev_tag else current_tag

    raw_log = run_git(
        [
            "log",
            "--no-merges",
            "--format=%H%x09%an%x09%ae%x09%s",
            rev_range,
        ]
    )

    compare_logins = (
        fetch_compare_logins(repo, prev_tag, current_tag, token) if prev_tag else {}
    )
    email_cache: dict[str, str] = {}
    bullets: list[str] = []

    for line in raw_log.splitlines():
        parts = line.split("\t", 3)
        if len(parts) != 4:
            continue
        sha, author_name, author_email, subject = (p.strip() for p in parts)
        if not subject:
            continue
        if subject.lower().startswith(NOISE_PREFIXES):
            continue

        mention = resolve_author_mention(
            repo=repo,
            sha=sha,
            author_name=author_name,
            author_email=author_email,
            token=token,
            compare_logins=compare_logins,
            email_cache=email_cache,
        )
        commit_url = f"https://github.com/{repo}/commit/{sha}"
        bullets.append(f"* {subject} by {mention} in {commit_url}")

    sections = ["## What's Changed"]
    if bullets:
        sections.append("\n".join(bullets))
    else:
        sections.append("* No changes recorded.")

    if prev_tag:
        sections.append(
            f"**Full Changelog**: https://github.com/{repo}/compare/{prev_tag}...{current_tag}"
        )

    return "\n\n".join(sections) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate GitHub release notes from git commits."
    )
    parser.add_argument("--tag", help="Target release tag (e.g. v5.1.0).")
    parser.add_argument("--repo", help="GitHub owner/repo slug.")
    parser.add_argument(
        "--output",
        default="RELEASE_NOTES.md",
        help="Output Markdown file path (default: RELEASE_NOTES.md).",
    )
    args = parser.parse_args()

    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    tag = resolve_tag(args.tag)
    repo = resolve_repo(args.repo)
    notes = generate_notes(repo, tag, token)

    output_path = Path(args.output)
    output_path.write_text(notes, encoding="utf-8")
    print(f"[OK] Generated release notes for {tag} -> {output_path}")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(f"[ERROR] {exc}", file=sys.stderr)
        sys.exit(1)
