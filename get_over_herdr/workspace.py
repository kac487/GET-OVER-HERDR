"""Herdr API-native workspace discovery, git cleanliness checks, and layout replay.

Drives Herdr strictly through its public CLI and socket RPCs instead of touching `session.json`:
- `herdr --machine <label> api snapshot` fetches all workspaces, tabs, panes, and agents in one call.
- `layout.export` / `layout.apply` over Herdr's Unix socket replicates exact BSP split trees atomically.
- `herdr worktree open` attaches worktree provenance so pulled worktrees nest under their parent repo.
"""

from __future__ import annotations

import json
import os
import shlex
import socket
import subprocess
import time

from . import remote_script_path


def herdr_cli(*args: str, machine: str | None = None) -> dict | list:
    """Invoke the `herdr` CLI (optionally forwarded via `--machine`) and parse JSON output.

    Args:
        *args: Subcommand and flags passed to `herdr`.
        machine: Optional saved Herdr machine label or profile ID.

    Returns:
        Parsed JSON response (`dict` or `list`), or `{}` for commands with empty stdout
        such as `pane run` and `workspace close`.

    Raises:
        RuntimeError: If `herdr` exits with a non-zero status code.
    """
    herdr_bin = os.environ.get("HERDR_BIN_PATH") or "herdr"
    cmd = [herdr_bin]
    if machine:
        cmd += ["--machine", machine]
    cmd += list(args)

    result = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        err = result.stderr.strip() or result.stdout.strip()
        raise RuntimeError(f"{' '.join(cmd)}: {err}")

    return json.loads(result.stdout) if result.stdout.strip() else {}


def _local_rpc(method: str, params: dict) -> dict:
    """Send a single JSON-RPC request to the local Herdr server Unix socket.

    Args:
        method: Herdr socket API method name (e.g. `"layout.apply"`).
        params: JSON-serializable `params` payload for the method.

    Returns:
        The `result` object from Herdr's JSON-RPC response.

    Raises:
        RuntimeError: If Herdr returns a JSON-RPC `error` payload.
    """
    socket_path = (
        os.environ.get("HERDR_SOCKET_PATH")
        or herdr_cli("status", "server", "--json")["socket"]
    )
    request = {"id": "get-over-herdr", "method": method, "params": params}

    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.connect(socket_path)
        conn.sendall((json.dumps(request) + "\n").encode())
        response = json.loads(conn.makefile("r").readline())

    if "error" in response:
        raise RuntimeError(f"Herdr {method} failed: {response['error']}")
    return response["result"]


def list_machines() -> list[dict]:
    """Return all enabled SSH machine profiles saved in Herdr.

    Returns:
        List of profile dicts (`id`, `label`, `target`, `session`, `enabled`, `saved`).
    """
    return [
        {**machine, "saved": True}
        for machine in herdr_cli("machine", "list", "--json")
        if machine.get("enabled", True)
    ]


def resolve_machine(selector: str, *, remote_session: str = "default") -> dict:
    """Resolve `selector` to a saved Herdr machine profile, or fall back to an ad-hoc SSH target.

    Args:
        selector: Saved machine label/ID/target, or any raw SSH host (`workbox`, `ssh://...`).
        remote_session: Remote Herdr session name used when `selector` is an ad-hoc SSH host.

    Returns:
        Machine dict containing `label`, `target`, `session`, and `saved` (`bool`).
    """
    for machine in list_machines():
        if selector in (machine["label"], machine["id"], machine["target"]):
            return machine
    return {
        "label": selector,
        "target": selector,
        "session": remote_session or "default",
        "saved": False,
    }


def remote_snapshot(machine_label: str) -> dict:
    """Fetch a saved machine's full live session snapshot in one API call.

    Args:
        machine_label: Saved Herdr machine label or profile ID.

    Returns:
        Snapshot dict containing `workspaces`, `tabs`, `panes`, `agents`, and `layouts`.
    """
    return herdr_cli("api", "snapshot", machine=machine_label)["result"]["snapshot"]


def remote_snapshot_ssh(ssh: dict, remote_session: str = "default") -> dict:
    """Fetch a live session snapshot over plain SSH (works without `herdr machine add`).

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        remote_session: Remote Herdr session name (usually `"default"`).

    Returns:
        Snapshot dict containing `workspaces`, `tabs`, `panes`, `agents`, and `layouts`.

    Raises:
        RuntimeError: If `herdr api snapshot` fails on the remote host.
    """
    sess = shlex.quote(remote_session or "default")
    res = ssh["run"](f"herdr --session {sess} api snapshot", check=False)
    if res.returncode != 0 or not res.stdout.strip():
        err = res.stderr.decode("utf-8", "replace").strip() or res.stdout.decode("utf-8", "replace").strip()
        raise RuntimeError(f"Remote `herdr api snapshot` failed: {err}")
    return json.loads(res.stdout)["result"]["snapshot"]


def close_remote_workspace(machine: dict, workspace_id: str, ssh: dict | None = None) -> None:
    """Close `workspace_id` on a saved Herdr machine or ad-hoc SSH host.

    Args:
        machine: Machine dict from `list_machines()` or `resolve_machine()`.
        workspace_id: Remote workspace ID to close.
        ssh: Open transport dict from `ssh_mux()` (used when `machine["saved"]` is False).
    """
    if machine.get("saved", True):
        herdr_cli("workspace", "close", workspace_id, machine=machine["label"])
        return
    if ssh is None:
        raise RuntimeError("SSH transport required to close a workspace on an unsaved host")
    sess = shlex.quote(machine.get("session") or "default")
    res = ssh["run"](f"herdr --session {sess} workspace close {shlex.quote(workspace_id)}", check=False)
    if res.returncode != 0:
        err = res.stderr.decode("utf-8", "replace").strip() or res.stdout.decode("utf-8", "replace").strip()
        raise RuntimeError(f"Remote `herdr workspace close` failed: {err}")


def export_tab_layouts(
    ssh: dict, remote_session: str, tab_ids: list[str]
) -> dict[str, dict]:
    """Export each remote tab's declarative BSP layout tree via `layout.export`.

    Args:
        ssh: Transport dict yielded by `ssh_mux()`.
        remote_session: Herdr session name on the remote host (usually `"default"`).
        tab_ids: List of remote tab IDs to export.

    Returns:
        Mapping of `{remote_tab_id: root_layout_node}`.
    """
    result = ssh["run_script"](
        "export_layout.py", remote_session or "default", *tab_ids
    )
    return json.loads(result.stdout) if result.stdout.strip() else {}


def dirty_git_dirs(cwds: list[str], ssh: dict | None = None) -> list[dict]:
    """Check git working-tree cleanliness for all git repos referenced by `cwds`.

    Args:
        cwds: Pane working directories to inspect (non-git directories are ignored).
        ssh: If provided, run the check on the remote host; otherwise run locally.

    Returns:
        List of `{"path": repo_top, "status": porcelain_output}` dicts for dirty trees.
    """
    unique_dirs = sorted({cwd for cwd in cwds if cwd})
    if not unique_dirs:
        return []

    if ssh is None:
        result = subprocess.run(
            ["python3", "-B", remote_script_path("check_git_clean.py"), *unique_dirs],
            capture_output=True,
            text=True,
            check=True,
        )
        return json.loads(result.stdout)

    result = ssh["run_script"]("check_git_clean.py", *unique_dirs)
    return json.loads(result.stdout)


def _layout_leaves(node: dict) -> list[dict]:
    """Collect pane leaf nodes from a BSP layout tree in deterministic pre-order.

    Because `layout.apply` preserves tree shape, zipping leaves from the exported tree
    and the applied tree maps each remote `pane_id` to its new local `pane_id`.

    Args:
        node: Root or internal `LayoutNode` (`pane` or `split`).

    Returns:
        Ordered list of leaf `pane` dicts.
    """
    if node.get("type") == "pane":
        return [node]
    return _layout_leaves(node["first"]) + _layout_leaves(node["second"])


def _strip_pane_ids(node: dict) -> dict:
    """Return a copy of an exported layout tree with remote `pane_id`s stripped.

    Args:
        node: Exported `LayoutNode` from `layout.export`.

    Returns:
        Sanitized `LayoutNode` ready to pass to `layout.apply`.
    """
    if node.get("type") == "pane":
        return {
            key: val
            for key, val in node.items()
            if key in ("type", "cwd", "label") and val is not None
        }
    return {
        "type": "split",
        "direction": node["direction"],
        "ratio": node["ratio"],
        "first": _strip_pane_ids(node["first"]),
        "second": _strip_pane_ids(node["second"]),
    }


def _detect_worktree(workspace: dict, cwd: str) -> tuple[str, str] | None:
    """Determine whether `workspace` belongs to a git worktree so Herdr nests it properly.

    Prefers Herdr's remote `worktree` metadata; falls back to `git rev-parse` locally so
    linked worktrees still nest under their parent repo even if ungrouped remotely.

    Args:
        workspace: Workspace metadata dict from `remote_snapshot()`.
        cwd: Local working directory of the workspace's first pane.

    Returns:
        Tuple `(repo_root, checkout_path)` if a git worktree is detected, else `None`.
    """
    wt = workspace.get("worktree") or {}
    if (
        wt.get("repo_root")
        and wt.get("checkout_path")
        and os.path.isdir(wt["repo_root"])
    ):
        return wt["repo_root"], wt["checkout_path"]

    proc = subprocess.run(
        [
            "git",
            "-C",
            cwd,
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        check=False,
    )
    lines = proc.stdout.splitlines()
    if proc.returncode == 0 and len(lines) == 2 and lines[0].endswith("/.git"):
        repo_root = os.path.dirname(lines[0])
        toplevel = lines[1]
        if repo_root != toplevel:
            return repo_root, toplevel
    return None


def replay_workspace(
    workspace: dict,
    tabs: list[dict],
    layouts_by_tab: dict[str, dict],
    resume_cmds: dict[str, str],
) -> str:
    """Recreate `workspace`, its tabs, split layouts, and resumed agents locally via Herdr's API.

    Args:
        workspace: Remote workspace metadata dict from `remote_snapshot()`.
        tabs: Ordered list of remote tab dicts belonging to `workspace`.
        layouts_by_tab: Mapping `{remote_tab_id: exported_root_node}` from `export_tab_layouts()`.
        resume_cmds: Mapping `{remote_pane_id: shell_resume_command}` for agent panes.

    Returns:
        The newly created (or reused) local `workspace_id`.
    """
    first_leaf = _layout_leaves(layouts_by_tab[tabs[0]["tab_id"]])[0]

    # Use `worktree open` for git worktrees so Herdr attaches worktree metadata and nests it
    # under the parent repo in the sidebar; `workspace create` alone creates an ungrouped item.
    worktree = _detect_worktree(workspace, first_leaf["cwd"])
    if worktree:
        repo_root, checkout_path = worktree
        create_args = [
            "worktree",
            "open",
            "--cwd",
            repo_root,
            "--path",
            checkout_path,
            "--focus",
        ]
    else:
        create_args = ["workspace", "create", "--cwd", first_leaf["cwd"], "--focus"]

    if workspace.get("label"):
        create_args += ["--label", workspace["label"]]

    created = herdr_cli(*create_args)["result"]
    local_ws_id = created["workspace"]["workspace_id"]
    initial_tab_id = created["tab"]["tab_id"]
    already_open = bool(created.get("already_open"))

    # Replay every tab declaratively with `layout.apply` and map remote -> local pane IDs.
    remote_to_local_pane: dict[str, str] = {}
    for idx, tab in enumerate(tabs):
        remote_root = layouts_by_tab[tab["tab_id"]]
        params: dict = {
            "root": _strip_pane_ids(remote_root),
            "focus": idx == 0,
        }
        if tab.get("label"):
            params["tab_label"] = tab["label"]

        # Replace the empty starter tab on a newly created workspace; if the worktree workspace
        # was already open locally, append new tabs instead of clobbering its existing first tab.
        if idx == 0 and not already_open:
            params["tab_id"] = initial_tab_id
        else:
            params["workspace_id"] = local_ws_id

        applied_root = _local_rpc("layout.apply", params)["layout"]["root"]
        for old_leaf, new_leaf in zip(
            _layout_leaves(remote_root), _layout_leaves(applied_root)
        ):
            remote_to_local_pane[old_leaf["pane_id"]] = new_leaf["pane_id"]

    # Wait briefly for fresh interactive shells to initialize before queueing resume commands.
    if resume_cmds:
        time.sleep(0.35)
        for remote_pane_id, cmd in resume_cmds.items():
            local_pane_id = remote_to_local_pane.get(remote_pane_id)
            if local_pane_id:
                herdr_cli("pane", "run", local_pane_id, cmd)

    return local_ws_id
