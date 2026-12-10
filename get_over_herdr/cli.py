"""CLI and interactive `fzf` popup entrypoint for `get-over-herdr`."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys

from . import __version__, ssh_mux
from .install import DEFAULT_KEY, run_install, run_uninstall
from .sessions import pull_session
from .workspace import (
    close_remote_workspace,
    dirty_git_dirs,
    export_tab_layouts,
    list_machines,
    remote_snapshot,
    remote_snapshot_ssh,
    replay_workspace,
    resolve_machine,
)

SUPPORTED_AGENTS = ("agy", "claude", "codex", "omp", "pi", "opencode")


def _short_path(path: str) -> str:
    """Replace the local `$HOME` prefix with `~` for compact display.

    Args:
        path: Filesystem path string.

    Returns:
        Shortened path string.
    """
    home = os.path.expanduser("~")
    if path.startswith(home + "/"):
        return "~" + path[len(home):]
    return path


def _format_dirty_error(side_label: str, dirty_repos: list[dict]) -> str:
    """Format a human-readable error listing dirty git working trees and status previews.

    Args:
        side_label: `"local"` or the remote machine label.
        dirty_repos: List of `{"path", "status"}` dicts returned by `dirty_git_dirs()`.

    Returns:
        Multi-line error message suitable for display in a terminal or Herdr popup.
    """
    lines = [f"Working tree is not clean on {side_label} (commit or stash changes, or pass --allow-dirty):"]
    for repo in dirty_repos:
        status_lines = repo["status"].splitlines()
        preview = "\n".join(f"    {line}" for line in status_lines[:8])
        if len(status_lines) > 8:
            preview += f"\n    ... (+{len(status_lines) - 8} more)"
        lines.append(f"  - {_short_path(repo['path'])}\n{preview}")
    return "\n".join(lines)


def _pull_workspace(
    machine: dict,
    snapshot: dict,
    workspace_id: str,
    *,
    move: bool,
    dry_run: bool,
    allow_dirty: bool = False,
) -> None:
    """Validate directories and git cleanliness, sync sessions, and replay a remote workspace locally.

    Args:
        machine: Saved Herdr machine profile dict (`label`, `target`, `session`).
        snapshot: Remote session snapshot from `remote_snapshot()`.
        workspace_id: Remote workspace ID (e.g. `"w48"`).
        move: If True, close the remote workspace after the local replay succeeds.
        dry_run: If True, preview synced sessions and layout without mutating local state.
        allow_dirty: If True, skip git working-tree cleanliness checks on both hosts.

    Raises:
        RuntimeError: If the workspace is missing, local dirs don't exist, or git trees are dirty.
    """
    workspace = next(
        (ws for ws in snapshot["workspaces"] if ws["workspace_id"] == workspace_id),
        None,
    )
    if workspace is None:
        raise RuntimeError(f"Workspace {workspace_id!r} not found on {machine['label']}")

    tabs = [tab for tab in snapshot["tabs"] if tab["workspace_id"] == workspace_id]
    panes = [pane for pane in snapshot["panes"] if pane["workspace_id"] == workspace_id]
    pane_cwds = [pane["cwd"] for pane in panes if pane.get("cwd")]
    ws_label = workspace.get("label") or workspace_id

    # Guard 1: every pane directory must already exist locally before syncing anything.
    missing_dirs = sorted({cwd for cwd in pane_cwds if not os.path.isdir(cwd)})
    if missing_dirs:
        worktree = workspace.get("worktree") or {}
        if worktree.get("is_linked_worktree"):
            hint = f"Check out worktree (repo: {_short_path(worktree['repo_root'])})"
        else:
            hint = "Create/clone locally"
        formatted_dirs = "\n".join(f"  - {path}" for path in missing_dirs)
        raise RuntimeError(
            f"Missing local directories for [{machine['label']}] {ws_label}:\n"
            f"{formatted_dirs}\n"
            f"{hint}, then re-run get-over-herdr."
        )

    # Guard 2: local git working trees must be clean (fast, no network).
    if not allow_dirty:
        local_dirty = dirty_git_dirs(pane_cwds)
        if local_dirty:
            raise RuntimeError(_format_dirty_error("local", local_dirty))

    resume_cmds: dict[str, str] = {}
    with ssh_mux(machine["target"]) as ssh:
        # Verify remote host has `python3` and `rsync` before attempting transfers.
        remote_check = ssh["run"](
            "for tool in python3 rsync; do command -v \"$tool\" >/dev/null 2>&1 || echo \"$tool\"; done",
            check=False,
        )
        missing_remote = remote_check.stdout.decode().split()
        if missing_remote:
            raise RuntimeError(
                f"Remote machine '{machine['label']}' is missing required tool(s): {', '.join(missing_remote)}"
            )

        local_home = os.path.expanduser("~")
        remote_home = ssh["remote_home"]()
        if local_home != remote_home:
            print(
                f"Warning: $HOME differs (local={local_home}, {machine['label']}={remote_home}); "
                "sessions with embedded paths may need a matching symlink.",
                file=sys.stderr,
            )

        # Guard 3: remote git working trees must be clean so the resumed agent matches git HEAD.
        if not allow_dirty:
            remote_dirty = dirty_git_dirs(pane_cwds, ssh=ssh)
            if remote_dirty:
                raise RuntimeError(_format_dirty_error(machine["label"], remote_dirty))

        # Layer 1: sync every active agent session in this workspace.
        for pane in panes:
            session = pane.get("agent_session") or {}
            agent = session.get("agent")
            session_id = session.get("value")
            if agent and session_id:
                cmd, summary = pull_session(
                    ssh,
                    agent,
                    session_id,
                    pane.get("cwd", ""),
                    dry_run=dry_run,
                )
                resume_cmds[pane["pane_id"]] = cmd
                tag = "[dry-run] " if dry_run else ""
                print(f"  {tag}synced {summary}")

        # Export exact split layouts for each tab while the SSH mux socket is open.
        if dry_run:
            layouts = {}
        else:
            remote_session = machine.get("session", "default")
            layouts = export_tab_layouts(ssh, remote_session, [tab["tab_id"] for tab in tabs])

        if dry_run:
            print(f"[dry-run] would replay '{ws_label}' ({len(tabs)}t/{len(panes)}p, {len(resume_cmds)} agent(s))")
            return

        # Layer 2: replay workspace, tabs, split geometry, and resumed agents locally.
        local_ws_id = replay_workspace(workspace, tabs, layouts, resume_cmds)
        print(f"Created local workspace {local_ws_id} '{ws_label}' ({len(tabs)}t/{len(panes)}p, {len(resume_cmds)} agent(s)).")

        # Only close the remote workspace after the local replay has succeeded.
        if move:
            close_remote_workspace(machine, workspace_id, ssh=ssh)
            print(f"Closed remote workspace {workspace_id} on {machine['label']}.")


def _pick_interactive(
    *,
    dry_run: bool,
    allow_dirty: bool = False,
    host: str | None = None,
    remote_session: str = "default",
) -> None:
    """List remote workspaces in a picker (all saved machines, or one `--host`) and pull selection.

    Uses `fzf` when available, falling back to a numbered terminal prompt otherwise.

    Args:
        dry_run: If True, preview the pull without modifying local state.
        allow_dirty: If True, bypass git clean-tree enforcement.
        host: Optional SSH host or saved machine label to query directly (no `herdr machine add` needed).
        remote_session: Remote Herdr session name when querying an unsaved `--host`.

    Raises:
        RuntimeError: If no machines are configured or none have reachable workspaces.
    """
    if host:
        machines = [resolve_machine(host, remote_session=remote_session)]
    else:
        machines = list_machines()
        if not machines:
            print("No saved Herdr machines (tip: `herdr machine add <host>` saves machines permanently).")
            try:
                typed_host = input("SSH host to pull from (empty to cancel): ").strip()
            except EOFError:
                typed_host = ""
            if not typed_host:
                return
            machines = [resolve_machine(typed_host, remote_session=remote_session)]

    choices = []
    skipped_machines = 0
    for machine in machines:
        try:
            if machine.get("saved", True):
                snapshot = remote_snapshot(machine["label"])
            else:
                with ssh_mux(machine["target"]) as ssh:
                    snapshot = remote_snapshot_ssh(ssh, machine.get("session", "default"))
        except RuntimeError:
            skipped_machines += 1
            continue

        for ws in snapshot["workspaces"]:
            worktree = ws.get("worktree") or {}
            label = ws.get("label") or ws["workspace_id"]
            tag = f"({ws.get('tab_count', 1)}t/{ws.get('pane_count', 1)}p, {ws.get('agent_status', '')})"
            checkout = _short_path(worktree.get("checkout_path", ""))
            display = f"[{machine['label']}]  {label:<30}  {tag:<20}  {checkout}"
            choices.append((display, machine, snapshot, ws["workspace_id"]))

    if not choices:
        raise RuntimeError(f"No reachable remote workspaces ({skipped_machines} machine(s) unreachable).")

    if shutil.which("fzf"):
        header = "Enter: copy to Local  |  Ctrl-X: move (copy + close remote)  |  Esc: cancel"
        if skipped_machines:
            header += f"  ({skipped_machines} offline skipped)"

        fzf_input = "\n".join(f"{idx}\t{row[0]}" for idx, row in enumerate(choices))
        fzf = subprocess.run(
            [
                "fzf",
                "--with-nth=2..",
                "--delimiter=\t",
                "--layout=reverse",
                "--border",
                f"--header={header}",
                "--expect=ctrl-x",
            ],
            input=fzf_input,
            stdout=subprocess.PIPE,
            text=True,
            check=False,
        )

        output_lines = fzf.stdout.splitlines()
        if fzf.returncode != 0 or len(output_lines) < 2:
            return

        pressed_key = output_lines[0].strip()
        selected_idx = int(output_lines[1].split("\t", 1)[0])
        move = pressed_key == "ctrl-x"
    else:
        for idx, row in enumerate(choices, 1):
            print(f"  {idx:2d}) {row[0]}")
        raw = input("Select workspace number (empty to cancel): ").strip()
        if not raw:
            return
        selected_idx = int(raw) - 1
        if not (0 <= selected_idx < len(choices)):
            raise RuntimeError(f"Selection out of range: {raw}")
        move = False

    _, machine, snapshot, workspace_id = choices[selected_idx]
    _pull_workspace(
        machine,
        snapshot,
        workspace_id,
        move=move,
        dry_run=dry_run,
        allow_dirty=allow_dirty,
    )


def _build_parser() -> argparse.ArgumentParser:
    """Construct the CLI argument parser for `get-over-herdr` and its subcommands.

    Returns:
        Configured `argparse.ArgumentParser`.
    """
    parser = argparse.ArgumentParser(
        prog="get-over-herdr",
        description="GET OVER HERE! Pull remote Herdr workspaces and harness sessions to Local.",
    )
    parser.add_argument("--version", action="version", version=f"%(prog)s {__version__}")
    parser.add_argument("--popup", action="store_true", help="Pause on error before closing a Herdr popup")
    parser.add_argument("--host", default=None, help="Query a specific SSH host directly (no `herdr machine add` required)")
    parser.add_argument("--remote-session", default="default", help="Remote Herdr session name for unsaved SSH hosts (default: default)")
    parser.add_argument("--allow-dirty", action="store_true", help="Allow pulling even with uncommitted git changes")
    parser.add_argument("-n", "--dry-run", action="store_true", help="Preview without syncing or creating panes")

    subparsers = parser.add_subparsers(dest="command")

    ws_parser = subparsers.add_parser("workspace", help="Pull one remote workspace")
    ws_parser.add_argument("machine", help="Saved Herdr machine label/ID or any raw SSH host")
    ws_parser.add_argument("workspace_id", help="Remote workspace ID (e.g. w48)")
    ws_parser.add_argument("--remote-session", default="default", help="Remote Herdr session name if host is not saved in Herdr")
    ws_parser.add_argument("--move", action="store_true", help="Close remote workspace after pulling locally")
    ws_parser.add_argument("--allow-dirty", action="store_true", help="Allow pulling with uncommitted git changes")
    ws_parser.add_argument("-n", "--dry-run", action="store_true", help="Preview only")

    sess_parser = subparsers.add_parser("session", help="Pull one harness session standalone")
    sess_parser.add_argument("host", help="SSH host or ssh:// target")
    sess_parser.add_argument("agent", choices=SUPPORTED_AGENTS, help="Coding agent harness")
    sess_parser.add_argument("session_id", help="Native session UUID or file path")
    sess_parser.add_argument("--cwd", default="", help="Optional working directory (used by opencode import)")
    sess_parser.add_argument("-n", "--dry-run", action="store_true", help="Preview only")

    inst_parser = subparsers.add_parser(
        "install",
        help="Install the Herdr plugin and bind the default shortcut if unmapped",
    )
    inst_parser.add_argument(
        "--key",
        default=DEFAULT_KEY,
        help=f"Keybinding chord to add if unmapped (default: {DEFAULT_KEY})",
    )
    inst_parser.add_argument("--config", default=None, help="Path to Herdr config.toml (default: $HERDR_CONFIG_PATH or ~/.config/herdr/config.toml)")
    inst_parser.add_argument("--keybind-only", action="store_true", help="Only configure config.toml (skip `herdr plugin install`)")

    uninst_parser = subparsers.add_parser(
        "uninstall",
        help="Remove the get-over-herdr keybinding from config.toml and uninstall the Herdr plugin",
    )
    uninst_parser.add_argument("--config", default=None, help="Path to Herdr config.toml (default: $HERDR_CONFIG_PATH or ~/.config/herdr/config.toml)")
    uninst_parser.add_argument("--keybind-only", action="store_true", help="Only remove the config.toml keybinding (keep plugin installed)")

    return parser


def main(argv: list[str]) -> int:
    """CLI entrypoint for `get-over-herdr`.

    Args:
        argv: Command-line arguments (excluding program name).

    Returns:
        Process exit code (`0` on success, `1` on error, `130` on interrupt).
    """
    args = _build_parser().parse_args(argv)
    try:
        if args.command == "workspace":
            machine = resolve_machine(args.machine, remote_session=args.remote_session)
            if machine.get("saved", True):
                snapshot = remote_snapshot(machine["label"])
            else:
                with ssh_mux(machine["target"]) as ssh:
                    snapshot = remote_snapshot_ssh(ssh, machine.get("session", "default"))
            _pull_workspace(
                machine,
                snapshot,
                args.workspace_id,
                move=args.move,
                dry_run=args.dry_run,
                allow_dirty=args.allow_dirty,
            )
        elif args.command == "session":
            with ssh_mux(args.host) as ssh:
                cmd, summary = pull_session(ssh, args.agent, args.session_id, args.cwd, dry_run=args.dry_run)
            print(f"Synced {summary}\nResume: {cmd}")
        elif args.command == "install":
            return run_install(
                key=args.key,
                config_path=args.config,
                keybind_only=args.keybind_only,
            )
        elif args.command == "uninstall":
            return run_uninstall(
                config_path=args.config,
                keybind_only=args.keybind_only,
            )
        else:
            _pick_interactive(
                dry_run=args.dry_run,
                allow_dirty=args.allow_dirty,
                host=args.host,
                remote_session=args.remote_session,
            )
        return 0

    except (RuntimeError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"\nError: {exc}", file=sys.stderr)
        # In a Herdr popup, the modal closes immediately on exit; pause so errors stay readable.
        if args.popup:
            try:
                input("\nPress Enter to close...")
            except EOFError:
                pass
        return 1
    except KeyboardInterrupt:
        return 130


def entrypoint() -> None:
    """Console-script entrypoint referenced by `pyproject.toml`."""
    raise SystemExit(main(sys.argv[1:]))
