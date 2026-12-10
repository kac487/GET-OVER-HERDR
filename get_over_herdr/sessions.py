"""Live-safe harness session sync (agy, claude, codex, omp, pi, opencode).

Every handler transfers a single session without stopping Herdr or quitting running agents:
- File-based harnesses (`claude`, `codex`, `omp`, `pi`): `rsync -auz` matching session files.
- `agy`: online SQLite `.backup()` on the remote host to capture live WAL turns safely.
- `opencode`: `opencode session export` -> `opencode session import` (never overwrites `opencode.db`).
"""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import tempfile

# Resume commands queued into newly created interactive panes via `herdr pane run`.
# Running inside the user's shell preserves aliases (e.g. --dangerously-skip-permissions).
RESUME_COMMANDS = {
    "agy": "agy --conversation {id}",
    "claude": "claude --resume {id}",
    "codex": "codex resume {id}",
    "omp": "omp --resume={id}",
    "pi": "pi --session {id}",
    "opencode": "opencode --session {id}",
}

# Table-driven definitions for file-based harnesses:
#   agent -> (home_relative_base, required_glob_patterns, optional_sidecar_globs)
FILE_HARNESSES = {
    "claude": (
        ".claude/projects",
        ["*/{id}.jsonl", "*/{id}"],
        [
            (".claude/file-history", "{id}"),
            (".claude/tasks", "{id}"),
        ],
    ),
    "codex": (
        ".codex/sessions",
        ["**/*{id}*.jsonl*"],
        [],
    ),
    "omp": (
        ".omp/agent/sessions",
        ["**/*{id}*"],
        [(".omp/agent", "blobs")],
    ),
    "pi": (
        ".pi/agent/sessions",
        ["**/*{id}*"],
        [],
    ),
}


def resume_command(agent: str, session_id: str) -> str:
    """Build the shell command to resume `session_id` in `agent`.

    Args:
        agent: Harness kind (`agy`, `claude`, `codex`, `omp`, `pi`, `opencode`).
        session_id: Native session UUID or session file path reported by Herdr.

    Returns:
        Shell-quoted resume command string.

    Raises:
        RuntimeError: If `agent` is not a supported harness.
    """
    if agent not in RESUME_COMMANDS:
        raise RuntimeError(f"Unsupported agent: {agent}")
    return RESUME_COMMANDS[agent].format(id=shlex.quote(session_id))


def _pull_globs(
    ssh: dict,
    rel_base: str,
    patterns: list[str],
    *,
    dry_run: bool,
    required: bool = True,
) -> int:
    """Locate remote files matching `patterns` under `~/<rel_base>` and rsync them locally.

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        rel_base: Directory relative to `$HOME` (e.g. `".claude/projects"`).
        patterns: Glob patterns evaluated recursively under `~/<rel_base>`.
        dry_run: If True, preview rsync operations without modifying local files.
        required: If True, raise when no remote paths match.

    Returns:
        Number of matched files/directories synced.

    Raises:
        RuntimeError: If `required` is True and no remote files match.
    """
    result = ssh["run_script"]("glob_files.py", f"~/{rel_base}", *patterns)
    matches = json.loads(result.stdout)

    if not matches and required:
        raise RuntimeError(
            f"No remote session files matched under ~/{rel_base}: {patterns}"
        )

    remote_root = f"{ssh['remote_home']()}/{rel_base}"
    local_root = os.path.expanduser(f"~/{rel_base}")
    for match in matches:
        rel_path = match["rel"]
        ssh["rsync_pull"](
            f"{remote_root}/{rel_path}",
            os.path.join(local_root, rel_path),
            is_dir=match["is_dir"],
            dry_run=dry_run,
        )
    return len(matches)


def _pull_agy(ssh: dict, session_id: str, *, dry_run: bool) -> str:
    """Hot-backup and pull an `agy` conversation DB along with subagents, brain, and annotations.

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        session_id: Antigravity conversation UUID.
        dry_run: If True, skip remote backup and file transfer.

    Returns:
        Human-readable sync summary string.

    Raises:
        RuntimeError: If the remote SQLite backup fails or the conversation DB is missing.
    """
    if dry_run:
        return f"agy {session_id} (live sqlite backup + brain + annotations)"

    result = ssh["run_script"]("agy_backup.py", session_id, check=False)
    info = json.loads(result.stdout or "{}")
    if "error" in info or not info.get("stage_dir"):
        err_msg = info.get("error") or result.stderr.decode().strip()
        raise RuntimeError(f"Remote agy backup failed: {err_msg}")

    remote_base = f"{ssh['remote_home']()}/.gemini/antigravity-cli"
    local_base = os.path.expanduser("~/.gemini/antigravity-cli")
    stage_dir = info["stage_dir"]

    try:
        for conv_id in info["uuids"]:
            local_db = os.path.join(local_base, "conversations", f"{conv_id}.db")
            # Clear stale local WAL/SHM sidecars before replacing the DB with a fresh backup.
            for suffix in ("-wal", "-shm"):
                if os.path.exists(local_db + suffix):
                    os.unlink(local_db + suffix)
            ssh["rsync_pull"](f"{stage_dir}/{conv_id}.db", local_db)

        for conv_id in info["brains"]:
            ssh["rsync_pull"](
                f"{remote_base}/brain/{conv_id}",
                os.path.join(local_base, "brain", conv_id),
                is_dir=True,
            )

        for conv_id in info["annotations"]:
            ssh["rsync_pull"](
                f"{remote_base}/annotations/{conv_id}.pbtxt",
                os.path.join(local_base, "annotations", f"{conv_id}.pbtxt"),
            )
    finally:
        ssh["run"](f"rm -rf {shlex.quote(stage_dir)}", check=False)

    subagent_count = len(info["uuids"]) - 1
    extra = f" (+{subagent_count} subagents)" if subagent_count > 0 else ""
    return f"agy {session_id}{extra}"


def _pull_opencode(ssh: dict, session_id: str, cwd: str, *, dry_run: bool) -> str:
    """Export one OpenCode session remotely and import it into the local OpenCode database.

    Uses `opencode session export --standalone` / `import --standalone` so the monolithic
    `opencode.db` is never overwritten and OpenCode's background daemon is not required.

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        session_id: OpenCode session ID (e.g. `ses_...`).
        cwd: Local project directory to associate with the imported session.
        dry_run: If True, skip export and import.

    Returns:
        Human-readable sync summary string.

    Raises:
        RuntimeError: If remote export or local import exits non-zero.
    """
    if dry_run:
        return f"opencode session export {session_id} -> import"

    exported = ssh["run"](
        f"opencode session export --standalone {shlex.quote(session_id)}",
        check=False,
    )
    if exported.returncode != 0 or not exported.stdout.strip():
        raise RuntimeError(
            f"Remote opencode export failed: {exported.stderr.decode().strip()}"
        )

    with tempfile.TemporaryDirectory(prefix="herdr-opencode-") as tmp_dir:
        export_file = os.path.join(tmp_dir, f"{session_id}.json")
        with open(export_file, "wb") as handle:
            handle.write(exported.stdout)

        import_cmd = ["opencode", "session", "import", "--standalone"]
        if cwd:
            import_cmd += ["--directory", cwd]
        import_cmd.append(export_file)

        imported = subprocess.run(import_cmd, capture_output=True, check=False)
        if imported.returncode != 0:
            raise RuntimeError(
                f"Local opencode import failed: {imported.stderr.decode().strip()}"
            )

    return f"opencode {session_id} (export -> import)"


def _pull_file_harness(ssh: dict, agent: str, session_id: str, *, dry_run: bool) -> str:
    """Pull a file-based harness session (`claude`, `codex`, `omp`, or `pi`).

    Handles both bare UUIDs and full `.jsonl` session paths (which Herdr's `omp` and `pi`
    integrations report via `agent_session_path`).

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        agent: Harness key in `FILE_HARNESSES`.
        session_id: Session UUID or absolute path under the remote harness directory.
        dry_run: If True, preview rsync operations only.

    Returns:
        Human-readable sync summary string.
    """
    rel_base, required_patterns, optional_sidecars = FILE_HARNESSES[agent]
    remote_prefix = f"{ssh['remote_home']()}/{rel_base}/"

    if session_id.startswith(remote_prefix):
        rel_path = session_id[len(remote_prefix) :]
        local_base = os.path.expanduser(f"~/{rel_base}")
        ssh["rsync_pull"](
            session_id, os.path.join(local_base, rel_path), dry_run=dry_run
        )

        # omp keeps an optional sibling directory (`<stem>/`) next to `<stem>.jsonl`.
        if rel_path.endswith(".jsonl"):
            companion_dir = rel_path[: -len(".jsonl")]
            _pull_globs(ssh, rel_base, [companion_dir], dry_run=dry_run, required=False)
        item_count = 1
    else:
        patterns = [pattern.format(id=session_id) for pattern in required_patterns]
        item_count = _pull_globs(ssh, rel_base, patterns, dry_run=dry_run)

    for sidecar_base, sidecar_pattern in optional_sidecars:
        _pull_globs(
            ssh,
            sidecar_base,
            [sidecar_pattern.format(id=session_id)],
            dry_run=dry_run,
            required=False,
        )

    return f"{agent} {session_id} ({item_count} item(s))"


def pull_session(
    ssh: dict,
    agent: str,
    session_id: str,
    cwd: str = "",
    *,
    dry_run: bool = False,
) -> tuple[str, str]:
    """Pull one harness session from a remote host into local storage.

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        agent: Harness kind (`agy`, `claude`, `codex`, `omp`, `pi`, `opencode`).
        session_id: Native session UUID or session file path.
        cwd: Working directory of the pane (passed to `opencode session import --directory`).
        dry_run: If True, preview the transfer without modifying local files.

    Returns:
        Tuple of `(resume_cmd, summary)` where `resume_cmd` can be passed to `herdr pane run`.

    Raises:
        RuntimeError: If `agent` is unsupported or the transfer fails.
    """
    cmd = resume_command(agent, session_id)

    if agent == "agy":
        return cmd, _pull_agy(ssh, session_id, dry_run=dry_run)
    if agent == "opencode":
        return cmd, _pull_opencode(ssh, session_id, cwd, dry_run=dry_run)
    if agent in FILE_HARNESSES:
        return cmd, _pull_file_harness(ssh, agent, session_id, dry_run=dry_run)

    raise RuntimeError(f"Unsupported agent: {agent}")
