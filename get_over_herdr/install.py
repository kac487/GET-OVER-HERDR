"""Idempotent Herdr plugin and keybinding installer for `get-over-herdr`.

Maps `prefix+shift+p` to `get-over-herdr.pull` in Herdr's `config.toml` only when:
- `GET_OVER_HERDR_NO_KEYBIND` is not set to a truthy value (`1`, `true`, `yes`),
- `get-over-herdr.pull` is not already bound in `config.toml`, and
- the target keybinding is not already used by another `[keys]` or `[[keys.command]]` entry.

Existing comments and formatting in `config.toml` are preserved by appending rather than rewriting.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys

DEFAULT_KEY = "prefix+shift+p"
DEFAULT_COMMAND = "get-over-herdr.pull"
DEFAULT_DESCRIPTION = "GET OVER HERDR! Pull remote workspace to Local"
DEFAULT_REPO = "kac487/GET-OVER-HERDR"

REQUIRED_TOOLS = ("ssh", "rsync", "git")
OPTIONAL_TOOLS = ("fzf",)


def _install_hint(packages: list[str]) -> str:
    """Return a platform-appropriate package-manager hint for installing `packages`.

    Args:
        packages: Missing binary/package names (e.g. `["rsync", "fzf"]`).

    Returns:
        Suggested shell command string for macOS or Linux.
    """
    pkgs = " ".join(packages)
    if sys.platform == "darwin":
        return f"brew install {pkgs}"
    for mgr, prefix in (
        ("apt-get", "sudo apt install -y"),
        ("dnf", "sudo dnf install -y"),
        ("pacman", "sudo pacman -S"),
        ("apk", "sudo apk add"),
    ):
        if shutil.which(mgr):
            return f"{prefix} {pkgs}"
    return f"install via your package manager: {pkgs}"


def check_prereqs(*, which=shutil.which) -> tuple[list[str], list[str]]:
    """Verify required and optional runtime prerequisites exist on `PATH`.

    Args:
        which: Lookup callable (defaults to `shutil.which`; injectable for tests).

    Returns:
        Tuple `(missing_required, missing_optional)` of missing tool/runtime names.
    """
    missing_required: list[str] = []
    if sys.version_info < (3, 10):
        missing_required.append("python3>=3.10")
    for tool in REQUIRED_TOOLS:
        if not which(tool):
            missing_required.append(tool)

    missing_optional = [tool for tool in OPTIONAL_TOOLS if not which(tool)]
    return missing_required, missing_optional


def resolve_config_path(override: str | None = None) -> str:
    """Resolve Herdr's `config.toml` path, honoring `override` and `HERDR_CONFIG_PATH`.

    Args:
        override: Explicit path from `--config`, if provided.

    Returns:
        Expanded filesystem path to Herdr's `config.toml`.
    """
    if override:
        return os.path.expanduser(override)
    env_path = os.environ.get("HERDR_CONFIG_PATH")
    if env_path:
        return os.path.expanduser(env_path)
    return os.path.expanduser("~/.config/herdr/config.toml")


def _extract_keys_and_commands(raw_toml: str) -> tuple[set[str], set[str]]:
    """Extract all currently bound key chords (lowercased) and `[[keys.command]]` commands.

    Uses stdlib `tomllib` on Python 3.11+, with a line-based fallback for Python 3.10.

    Args:
        raw_toml: Contents of Herdr's `config.toml`.

    Returns:
        Tuple `(bound_keys_lower, bound_commands)`.
    """
    bound_keys: set[str] = set()
    bound_commands: set[str] = set()

    def _collect_binding(value: object) -> None:
        if isinstance(value, str) and value.strip():
            bound_keys.add(value.strip().lower())
        elif isinstance(value, list):
            for item in value:
                if isinstance(item, str) and item.strip():
                    bound_keys.add(item.strip().lower())

    if sys.version_info >= (3, 11):
        import tomllib

        data = tomllib.loads(raw_toml)
        keys_section = data.get("keys")
        if isinstance(keys_section, dict):
            for name, value in keys_section.items():
                if name == "command" and isinstance(value, list):
                    for entry in value:
                        if not isinstance(entry, dict):
                            continue
                        _collect_binding(entry.get("key"))
                        cmd = entry.get("command")
                        if isinstance(cmd, str) and cmd.strip():
                            bound_commands.add(cmd.strip())
                elif name != "indexed":
                    _collect_binding(value)
        return bound_keys, bound_commands

    # Python 3.10 fallback: scan active (uncommented) key/command assignments.
    in_keys_section = False
    in_command_table = False
    for raw_line in raw_toml.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("["):
            in_command_table = line == "[[keys.command]]"
            in_keys_section = line == "[keys]"
            continue
        if in_command_table:
            cmd_match = re.match(r'^command\s*=\s*["\']([^"\']+)["\']', line)
            if cmd_match:
                bound_commands.add(cmd_match.group(1).strip())
            key_match = re.match(r'^key\s*=\s*(.+)$', line)
            if key_match:
                for token in re.findall(r'["\']([^"\']+)["\']', key_match.group(1)):
                    bound_keys.add(token.strip().lower())
        elif in_keys_section:
            val_match = re.match(r'^[A-Za-z0-9_]+\s*=\s*(.+)$', line)
            if val_match:
                for token in re.findall(r'["\']([^"\']+)["\']', val_match.group(1)):
                    bound_keys.add(token.strip().lower())

    return bound_keys, bound_commands


def _format_keybind_block(key: str, command: str, description: str) -> str:
    """Render the TOML `[[keys.command]]` snippet appended to Herdr's `config.toml`.

    Args:
        key: Herdr keybinding chord (e.g. `"prefix+shift+p"`).
        command: Qualified plugin action ID (e.g. `"get-over-herdr.pull"`).
        description: Human-readable label shown in Herdr's `prefix+?` help panel.

    Returns:
        Formatted TOML block string.
    """
    return (
        "\n[[keys.command]]\n"
        f'key = "{key}"\n'
        'type = "plugin_action"\n'
        f'command = "{command}"\n'
        f'description = "{description}"\n'
    )


def ensure_keybinding(
    config_path: str | None = None,
    *,
    key: str = DEFAULT_KEY,
    command: str = DEFAULT_COMMAND,
    description: str = DEFAULT_DESCRIPTION,
) -> tuple[str, str]:
    """Append a `[[keys.command]]` binding to Herdr's `config.toml` if unmapped.

    Never overwrites existing bindings and never raises on read-only configs (e.g. Nix)
    so `herdr plugin install`'s `[[build]]` hook cannot abort installation.

    Args:
        config_path: Optional override path to `config.toml`.
        key: Desired Herdr key chord (default `"prefix+shift+p"`).
        command: Qualified Herdr plugin action ID (default `"get-over-herdr.pull"`).
        description: Help-panel description for the binding.

    Returns:
        Tuple `(status, message)` where `status` is one of:
        `"added"`, `"already_bound"`, `"key_conflict"`, `"opted_out"`, or `"unwritable"`.
    """
    if os.environ.get("GET_OVER_HERDR_NO_KEYBIND", "").strip().lower() in ("1", "true", "yes"):
        return "opted_out", "Skipped keybinding setup (GET_OVER_HERDR_NO_KEYBIND is set)."

    path = resolve_config_path(config_path)
    existing = ""
    if os.path.isfile(path):
        try:
            with open(path, encoding="utf-8") as handle:
                existing = handle.read()
        except OSError as exc:
            return "unwritable", f"Could not read {path} ({exc}); add the keybinding manually."

        try:
            bound_keys, bound_commands = _extract_keys_and_commands(existing)
        except Exception as exc:
            return "unwritable", f"Could not parse {path} ({exc}); add the keybinding manually."

        if command in bound_commands:
            return "already_bound", f"Action `{command}` is already bound in {path}."

        if key.strip().lower() in bound_keys:
            snippet = _format_keybind_block("<your-key>", command, description).strip()
            return (
                "key_conflict",
                f"Key `{key}` is already bound in {path}; left untouched.\n"
                f"To bind another key, add to {path}:\n\n{snippet}",
            )

    block = _format_keybind_block(key, command, description)
    prefix = "" if not existing or existing.endswith("\n") else "\n"
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(prefix + block.lstrip("\n") if not existing else prefix + block)
    except OSError as exc:
        snippet = block.strip()
        return (
            "unwritable",
            f"Could not write {path} ({exc}). Add manually:\n\n{snippet}",
        )

    return "added", f"Bound `{key}` -> `{command}` in {path}."


def remove_keybinding(
    config_path: str | None = None,
    *,
    command: str = DEFAULT_COMMAND,
) -> tuple[str, str]:
    """Remove any `[[keys.command]]` block bound to `command` from Herdr's `config.toml`.

    Preserves all other keybindings, sections, and comments untouched.

    Args:
        config_path: Optional override path to `config.toml`.
        command: Qualified Herdr plugin action ID to remove (default `"get-over-herdr.pull"`).

    Returns:
        Tuple `(status, message)` where `status` is `"removed"`, `"not_found"`, or `"unwritable"`.
    """
    path = resolve_config_path(config_path)
    if not os.path.isfile(path):
        return "not_found", f"No config file at {path}."

    try:
        with open(path, encoding="utf-8") as handle:
            lines = handle.readlines()
    except OSError as exc:
        return "unwritable", f"Could not read {path} ({exc}); remove the keybinding manually."

    cmd_pattern = re.compile(rf'^\s*command\s*=\s*["\']{re.escape(command)}["\']\s*(?:#.*)?$')

    kept: list[str] = []
    removed_count = 0
    idx = 0
    while idx < len(lines):
        stripped = lines[idx].split("#", 1)[0].strip()
        if stripped == "[[keys.command]]":
            # Collect lines until the next TOML table header or EOF.
            end = idx + 1
            while end < len(lines) and not lines[end].split("#", 1)[0].strip().startswith("["):
                end += 1
            block = lines[idx:end]
            if any(cmd_pattern.match(line) for line in block):
                removed_count += 1
                # Drop a single blank separator line right before the removed block if present.
                if kept and kept[-1].strip() == "":
                    kept.pop()
                idx = end
                continue
            kept.extend(block)
            idx = end
            continue
        kept.append(lines[idx])
        idx += 1

    if removed_count == 0:
        return "not_found", f"No `{command}` keybinding found in {path}."

    try:
        with open(path, "w", encoding="utf-8") as handle:
            handle.writelines(kept)
    except OSError as exc:
        return "unwritable", f"Could not write {path} ({exc}); remove the `{command}` block manually."

    return "removed", f"Removed `{command}` keybinding from {path}."


def reload_herdr_config() -> bool:
    """Ask every running Herdr session to reload `config.toml` (best-effort, never raises).

    Returns:
        True if at least one running Herdr server reloaded cleanly, False otherwise.
    """
    herdr_bin = os.environ.get("HERDR_BIN_PATH") or "herdr"
    reloaded = False
    try:
        listed = subprocess.run(
            [herdr_bin, "session", "list", "--json"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            check=False,
        )
        sessions = json.loads(listed.stdout).get("sessions", []) if listed.returncode == 0 else []
    except (OSError, ValueError):
        sessions = []

    running_names = [s["name"] for s in sessions if s.get("running") and s.get("name")]
    if not running_names:
        running_names = ["default"]

    for name in running_names:
        cmd = [herdr_bin, "server", "reload-config"] if name == "default" else [herdr_bin, "--session", name, "server", "reload-config"]
        try:
            res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
            reloaded = reloaded or (res.returncode == 0)
        except OSError:
            pass
    return reloaded


def run_install(
    *,
    key: str = DEFAULT_KEY,
    config_path: str | None = None,
    keybind_only: bool = False,
    repo: str = DEFAULT_REPO,
) -> int:
    """Verify prerequisites, install the Herdr plugin (unless `keybind_only`), and map keybinding.

    Args:
        key: Desired Herdr keybinding chord (default `"prefix+shift+p"`).
        config_path: Optional path to Herdr's `config.toml`.
        keybind_only: If True, skip `herdr plugin install` (used by `[[build]]` hook).
        repo: GitHub `owner/repo` passed to `herdr plugin install`.

    Returns:
        Process exit code (`0` on success, `1` if required prerequisites are missing or install fails).
    """
    missing_req, missing_opt = check_prereqs()
    if missing_req:
        print(f"Missing required prerequisite(s): {', '.join(missing_req)}", file=sys.stderr)
        print(f"Install with: {_install_hint(missing_req)}", file=sys.stderr)
        return 1
    if missing_opt:
        print(
            f"Note: optional tool(s) not found ({', '.join(missing_opt)}); "
            f"falling back to numbered picker. Install with: {_install_hint(missing_opt)}"
        )

    if not keybind_only:
        herdr_bin = os.environ.get("HERDR_BIN_PATH") or "herdr"
        list_res = subprocess.run(
            [herdr_bin, "plugin", "list"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            check=False,
        )
        if "- get-over-herdr " not in (list_res.stdout or ""):
            inst = subprocess.run([herdr_bin, "plugin", "install", repo], check=False)
            if inst.returncode != 0:
                return inst.returncode

    status, message = ensure_keybinding(config_path, key=key)
    print(message)

    if status == "added" and reload_herdr_config():
        print("Reloaded Herdr config.")
    return 0


def run_uninstall(
    *,
    config_path: str | None = None,
    keybind_only: bool = False,
    plugin_id: str = "get-over-herdr",
) -> int:
    """Remove the `get-over-herdr` keybinding from `config.toml` and uninstall the Herdr plugin.

    Args:
        config_path: Optional path to Herdr's `config.toml`.
        keybind_only: If True, only remove the `config.toml` keybinding (skip `herdr plugin uninstall`).
        plugin_id: Herdr plugin ID to uninstall (default `"get-over-herdr"`).

    Returns:
        Process exit code (`0` on success, non-zero if `herdr plugin uninstall` fails).
    """
    status, message = remove_keybinding(config_path)
    print(message)

    if status == "removed" and reload_herdr_config():
        print("Reloaded Herdr config.")

    if not keybind_only:
        herdr_bin = os.environ.get("HERDR_BIN_PATH") or "herdr"
        list_res = subprocess.run(
            [herdr_bin, "plugin", "list"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            check=False,
        )
        if f"- {plugin_id} " in (list_res.stdout or ""):
            uninst = subprocess.run([herdr_bin, "plugin", "uninstall", plugin_id], check=False)
            if uninst.returncode != 0:
                return uninst.returncode
        else:
            print(f"Plugin `{plugin_id}` is not installed in Herdr.")

    return 0
