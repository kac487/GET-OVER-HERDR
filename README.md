# GET OVER HERDR!

![GET OVER HERDR!](assets/get-over-herdr-info.webp)

A [Herdr](https://herdr.dev) plugin and CLI for yanking remote workspaces—tabs, exact split layouts, git worktree grouping, and live AI coding agent sessions—from any saved SSH machine onto Local.

## Why this plugin

Herdr's multi-machine sidebar (`herdr machine add <host>`) lets you control remote machines from one window while you're online. When you need to take a task **local** (going offline, switching laptops, or using local compute), moving work across machines normally means losing your workspace layout and restarting every agent from scratch.

Naive approaches break quickly:
- Syncing `session.json` across running servers causes autosave clobber and schema coupling.
- Syncing live harness directories (`~/.gemini/antigravity-cli`, `~/.local/share/opencode`) with Syncthing or raw `rsync` corrupts active SQLite WAL databases.

**GET OVER HERDR!** avoids both by driving **Herdr's public API** (`api snapshot`, `layout.export`, `layout.apply`, `worktree open`) and pulling **only the targeted session(s)** safely while Herdr and your agents stay running.

## How it works

```mermaid
flowchart TD
    Start["get-over-herdr (prefix+shift+p popup or --host)"]
    Discover["1. Discover remote workspaces\nherdr --machine api snapshot or SSH api snapshot"]
    Guards["2. Preflight guards (fail fast)\nVerify local pane dirs exist\nVerify local + remote git trees are clean"]
    Sync["3. Live-safe session sync (single SSH ControlMaster)"]
    Agy["agy: online sqlite3.backup() + subagents\nbrain/ + annotations/"]
    OC["opencode: session export -> session import\n(never overwrites opencode.db)"]
    Files["claude / codex / omp / pi:\nrsync -auz matching session files"]
    Replay["4. Native Herdr workspace replay\nworktree open (or workspace create)\nlayout.export -> layout.apply per tab\npane run queues agent resume commands"]
    Move{"Move mode?\n(Ctrl-X / --move)"}
    Close["Close remote workspace"]
    Done["Focus local workspace"]

    Start --> Discover --> Guards --> Sync
    Sync --> Agy --> Replay
    Sync --> OC --> Replay
    Sync --> Files --> Replay
    Replay --> Move
    Move -- Yes --> Close --> Done
    Move -- No --> Done
```

## Supported harnesses

| Harness | Live-safe transfer | Resume command |
|---|---|---|
| **Antigravity CLI (`agy`)** | Remote `sqlite3.Connection.backup()` (+ `conversation_parents` descendants), `brain/`, `annotations/` | `agy --conversation <uuid>` |
| **Claude Code (`claude`)** | `rsync -auz` of `.jsonl`, subagent dir, `file-history/`, `tasks/` | `claude --resume <uuid>` |
| **Codex (`codex`)** | `rsync -auz` of rollout `.jsonl` | `codex resume <uuid>` |
| **OMP (`omp`)** | `rsync -auz` of `.jsonl`, companion dir, `blobs/` | `omp --resume=<path-or-id>` |
| **Pi (`pi`)** | `rsync -auz` of `.jsonl` | `pi --session <path-or-id>` |
| **OpenCode (`opencode`)** | `opencode session export --standalone` -> `opencode session import --standalone` | `opencode --session <id>` |

## Requirements

- [Herdr](https://herdr.dev) `>= 0.9.5` (works with saved machines from `herdr machine add <host>` *or* any SSH host directly via `--host`)
- `python3 >= 3.10`, `ssh`, `rsync`, `git` (zero third-party Python dependencies)
- `fzf` (optional; falls back to a numbered terminal picker if absent)
- Matching `$HOME` and project directory paths across machines (or a symlink)

## Installation

### As a Herdr plugin (one command)

```bash
herdr plugin install kac487/GET-OVER-HERDR
```

That's it—press `prefix+shift+p` from Local to open the picker:
- **`Enter`** — copy the workspace and its agent sessions to Local (keeps remote alive)
- **`Ctrl-X`** — move to Local (closes the remote workspace after local replay succeeds)
- **`Esc`** — cancel

**What the installer does automatically:** during `herdr plugin install`, the `[[build]]` hook runs `get-over-herdr install --keybind-only`, which:
1. Checks required prerequisites (`python3 >= 3.10`, `ssh`, `rsync`, `git`) and prints an OS-specific install command if any are missing (and notes if optional `fzf` isn't installed).
2. Appends `prefix+shift+p` -> `get-over-herdr.pull` to `~/.config/herdr/config.toml` (honoring `$HERDR_CONFIG_PATH`) and reloads any running Herdr sessions—**only if** neither `get-over-herdr.pull` nor `prefix+shift+p` is already bound in `[keys]` or `[[keys.command]]`.

If `prefix+shift+p` is already taken (or `config.toml` is read-only), install leaves your config untouched and prints a snippet so you can bind another key.

**Customizing or opting out:**
```bash
# Opt out of touching config.toml (e.g. Nix or dotfile-managed configs)
GET_OVER_HERDR_NO_KEYBIND=1 herdr plugin install kac487/GET-OVER-HERDR

# Bind a different key chord at any time
get-over-herdr install --keybind-only --key "prefix+alt+p"
```

<details>
<summary>Manual <code>config.toml</code> snippet</summary>

```toml
[[keys.command]]
key = "prefix+shift+p"
type = "plugin_action"
command = "get-over-herdr.pull"
description = "GET OVER HERDR! Pull remote workspace to Local"
```

</details>

### As a standalone CLI (optional)

Install `get-over-herdr` onto your `PATH` with `uv` or `pipx`:

```bash
uv tool install git+https://github.com/kac487/GET-OVER-HERDR
# or: pipx install git+https://github.com/kac487/GET-OVER-HERDR
```

Then run `get-over-herdr install` to install the Herdr plugin and map `prefix+shift+p` in one step.

### Uninstall

```bash
# If installed as a CLI (removes keybinding from config.toml + uninstalls Herdr plugin)
get-over-herdr uninstall
uv tool uninstall get-over-herdr   # if installed via uv

# If installed only via `herdr plugin install`
herdr plugin uninstall get-over-herdr
```
*(If uninstalling directly via `herdr plugin uninstall`, remove the `get-over-herdr.pull` block from `~/.config/herdr/config.toml` as well.)*

## CLI usage

```bash
# Interactive picker across all saved Herdr machines
get-over-herdr

# Interactive picker against any SSH host directly (no `herdr machine add` required)
get-over-herdr --host <ssh-host> [--remote-session <name>]

# Install plugin + bind default keybinding if unmapped (supports --key, --keybind-only, --config)
get-over-herdr install

# Remove keybinding from config.toml + uninstall the Herdr plugin (supports --keybind-only, --config)
get-over-herdr uninstall

# Pull a specific remote workspace from a saved machine OR any raw SSH host
get-over-herdr workspace <machine-or-ssh-host> <workspace_id> [--move] [--allow-dirty] [--dry-run]

# Pull a single harness session standalone (no Herdr workspace changes)
get-over-herdr session <ssh-host> <agy|claude|codex|omp|pi|opencode> <session_id> [--cwd <path>] [--dry-run]
```

## Safety & caveats

- **Code travels via Git, not `get-over-herdr`.** Push/pull your branch and check out any worktrees locally first. `get-over-herdr` refuses to run if local directories are missing or if either side has uncommitted git changes (pass `--allow-dirty` to override).
- **Avoid prompting the same session UUID on two machines.** Use `Ctrl-X` / `--move` (or close the remote agent pane) once you take over a session locally so the conversation history doesn't fork.
- **Path parity.** Most coding harnesses embed absolute workspace paths in session records (`claude` project directories, `agy` steps, `pi` session paths). Keep `$HOME` and repo paths aligned across machines.
- **Non-agent processes.** Plain shell panes, dev servers, and port-forwards reopen as fresh shells in their saved `cwd`.

## Development

```bash
git clone https://github.com/kac487/GET-OVER-HERDR.git
cd GET-OVER-HERDR

# Link locally into Herdr without pushing
herdr plugin link "$PWD"

# Run the stdlib test suite (no external deps)
python3 -B -W error::ResourceWarning -m unittest discover -s tests -v
```

## License

[MIT](LICENSE)
