# Architecture & Reference

Technical details for `GET OVER HERDR!`: how sessions and layouts transfer safely, CLI usage, installer/uninstaller flags, and local development.

## Why it works this way

Naive cross-machine syncing breaks in two ways:
- Syncing Herdr's `session.json` across running servers causes autosave clobber and couples to internal schema versions.
- Syncing live harness directories (`~/.gemini/antigravity-cli`, `~/.local/share/opencode`) with Syncthing or raw `rsync` corrupts active SQLite WAL databases.

`get-over-herdr` avoids both by driving **Herdr's public API** (`api snapshot`, `layout.export`, `layout.apply`, `worktree open`) and transferring only the targeted workspace's active sessions over a single SSH `ControlMaster` connection while Herdr stays running.

## Per-harness live-safe sync

| Harness | Transfer mechanism | Resume command |
|---|---|---|
| **Antigravity CLI (`agy`)** | Remote `sqlite3.Connection.backup()` (+ `conversation_parents` descendants), `brain/`, `annotations/` | `agy --conversation <uuid>` |
| **Claude Code (`claude`)** | `rsync -auz` of `.jsonl`, subagent dir, `file-history/`, `tasks/` | `claude --resume <uuid>` |
| **Codex (`codex`)** | `rsync -auz` of rollout `.jsonl` | `codex resume <uuid>` |
| **OMP (`omp`)** | `rsync -auz` of `.jsonl`, companion dir, `blobs/` | `omp --resume=<path-or-id>` |
| **Pi (`pi`)** | `rsync -auz` of `.jsonl` | `pi --session <path-or-id>` |
| **OpenCode (`opencode`)** | `opencode session export --standalone` -> `opencode session import --standalone` | `opencode --session <id>` |

Plain shell panes, dev servers, and port-forwards reopen as fresh shells in their saved `cwd`.

## Installer & keybinding details

During `herdr plugin install kac487/GET-OVER-HERDR`, the `[[build]]` hook runs `get-over-herdr install --keybind-only`:
1. Verifies required tools (`python3 >= 3.10`, `ssh`, `rsync`, `git`) and prints an OS-specific install hint if any are missing (and notes if optional `fzf` isn't installed).
2. Appends `prefix+shift+p` -> `get-over-herdr.pull` to `~/.config/herdr/config.toml` (honoring `$HERDR_CONFIG_PATH`) and reloads running Herdr sessions—**only if** neither `get-over-herdr.pull` nor `prefix+shift+p` is already bound in `[keys]` or `[[keys.command]]`.
3. If `prefix+shift+p` is already taken or `config.toml` is read-only, leaves your config untouched and prints the manual snippet instead.

```bash
# Opt out of touching config.toml (e.g. Nix or dotfile-managed configs)
GET_OVER_HERDR_NO_KEYBIND=1 herdr plugin install kac487/GET-OVER-HERDR

# Bind a custom key chord
get-over-herdr install --keybind-only --key "prefix+alt+p"
```

Manual `config.toml` snippet:

```toml
[[keys.command]]
key = "prefix+shift+p"
type = "plugin_action"
command = "get-over-herdr.pull"
description = "GET OVER HERDR! Pull remote workspace to Local"
```

## Standalone CLI install & usage

```bash
uv tool install git+https://github.com/kac487/GET-OVER-HERDR
# or: pipx install git+https://github.com/kac487/GET-OVER-HERDR
```

```bash
# Interactive picker across all saved Herdr machines
get-over-herdr

# Interactive picker against any SSH host directly (no `herdr machine add` required)
get-over-herdr --host <ssh-host> [--remote-session <name>]

# Pull a specific remote workspace (saved machine or raw SSH host)
get-over-herdr workspace <machine-or-ssh-host> <workspace_id> [--move] [--allow-dirty] [--dry-run]

# Pull a single harness session standalone (no Herdr workspace changes)
get-over-herdr session <ssh-host> <agy|claude|codex|omp|pi|opencode> <session_id> [--cwd <path>] [--dry-run]

# Install or uninstall plugin + keybinding
get-over-herdr install [--key <chord>] [--keybind-only] [--config <path>]
get-over-herdr uninstall [--keybind-only] [--config <path>]
```

## Uninstall

```bash
# If installed as a CLI (removes config.toml keybinding + uninstalls Herdr plugin)
get-over-herdr uninstall
uv tool uninstall get-over-herdr   # if installed via uv

# If installed only via `herdr plugin install`
herdr plugin uninstall get-over-herdr
```

*(When uninstalling directly via `herdr plugin uninstall`, also remove the `get-over-herdr.pull` block from `~/.config/herdr/config.toml`.)*

## Safety & caveats

- **Avoid prompting the same session UUID on two machines.** Use `Ctrl-X` / `--move` (or close the remote agent pane) once you take over a session locally so conversation history doesn't fork.
- **Dirty working trees.** Both local and remote git trees are checked via `git status --porcelain` before transferring anything; pass `--allow-dirty` to override.
- **Path parity.** Harnesses embed absolute workspace paths in session records (`claude` project folders, `agy` steps, `pi` session paths). Keep `$HOME` and repo paths aligned across machines (or add a symlink).

## Development

```bash
git clone https://github.com/kac487/GET-OVER-HERDR.git
cd GET-OVER-HERDR

# Link locally into Herdr
herdr plugin link "$PWD"

# Run the stdlib test suite (zero external deps)
python3 -B -W error::ResourceWarning -m unittest discover -s tests -v
```
