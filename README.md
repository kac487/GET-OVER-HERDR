# GET OVER HERDR!

![GET OVER HERDR!](assets/get-over-herdr-info.webp)

A [Herdr](https://herdr.dev) plugin and CLI for pulling remote workspaces—tabs, exact split layouts, git worktrees, and live AI coding agent sessions—from any SSH machine onto Local without stopping Herdr or losing context.

```mermaid
flowchart LR
    Pick["1. Pick workspace\n(saved machine or SSH)"]
    Guard["2. Preflight\n(local dirs + clean git)"]
    Sync["3. Sync sessions\n(agy / opencode / JSONL)"]
    Replay["4. Replay locally\n(layout.apply + resume)"]
    Close["5. Close remote\n(Ctrl-X / --move)"]

    Pick --> Guard --> Sync --> Replay
    Replay -. optional .-> Close
```

## Why it works this way

Naive cross-machine syncing breaks in two ways:
- Syncing Herdr's `session.json` across running servers causes autosave clobber and couples to internal schema versions.
- Syncing live harness directories (`~/.gemini/antigravity-cli`, `~/.local/share/opencode`) with Syncthing or raw `rsync` corrupts active SQLite WAL databases.

`get-over-herdr` avoids both by driving **Herdr's public API** (`api snapshot`, `layout.export`, `layout.apply`, `worktree open`) and transferring only the targeted workspace's active sessions over a single SSH `ControlMaster` connection while Herdr stays running.

## Install

```bash
herdr plugin install kac487/GET-OVER-HERDR
```

The installer builds the Rust binary, checks prerequisites (`ssh`, `rsync`, `git`), maps `prefix+shift+p` automatically if unmapped (leaving existing bindings untouched), and reloads running Herdr sessions. Set `GET_OVER_HERDR_NO_KEYBIND=1` to opt out of editing `config.toml`.

Press `prefix+shift+p` from Local to open the picker:
- **`Enter`** — copy the workspace and its agent sessions to Local (keeps remote alive)
- **`Ctrl-X`** — move to Local (closes the remote workspace after local replay succeeds)
- **`Esc`** — cancel

If you haven't added machines with `herdr machine add <host>`, the popup prompts you for an SSH host directly.

## Supported agent harnesses

| Harness | Live-safe sync | Resume command |
|---|---|---|
| **Antigravity CLI (`agy`)** | Remote `sqlite3.Connection.backup()` (+ `conversation_parents` descendants), `brain/`, `annotations/` | `agy --conversation <uuid>` |
| **Claude Code (`claude`)** | `rsync -auz` of `.jsonl`, subagent dir, `file-history/`, `tasks/` | `claude --resume <uuid>` |
| **Codex (`codex`)** | `rsync -auz` of rollout `.jsonl` | `codex resume <uuid>` |
| **OMP (`omp`)** | `rsync -auz` of `.jsonl`, companion dir, `blobs/` | `omp --resume=<path-or-id>` |
| **Pi (`pi`)** | `rsync -auz` of `.jsonl` | `pi --session <path-or-id>` |
| **OpenCode (`opencode`)** | `opencode session export --standalone` -> `opencode session import --standalone` | `opencode --session <id>` |

Plain shell panes, dev servers, and port-forwards reopen as fresh shells in their saved `cwd`.

## CLI usage

You can also install `get-over-herdr` onto your `PATH` (`cargo install --git https://github.com/kac487/GET-OVER-HERDR`) and run it directly:

```bash
get-over-herdr                                      # picker across saved Herdr machines
get-over-herdr --host <ssh-host>                    # picker against any SSH host directly
get-over-herdr workspace <host> <ws_id> [--move]    # pull one workspace non-interactively
get-over-herdr session <host> <agent> <session_id>  # pull one agent session standalone
```

## Requirements & caveats

- **Requirements:** [Herdr](https://herdr.dev) `>= 0.9.5`, `cargo` (to build from source), `ssh`, `rsync`, `git` (`fzf` optional; falls back to a numbered picker). Remote hosts need `python3` and `rsync`.
- **Code travels via Git:** local directories must exist and git working trees must be clean on both machines (`--allow-dirty` overrides).
- **Path parity:** `$HOME` and repo paths should match across machines.
- **Avoid diverging UUIDs:** use `Ctrl-X` / `--move` (or close the remote pane) once you take over a thread locally.

## Uninstall

```bash
# If installed as a CLI (removes config.toml keybinding + uninstalls Herdr plugin)
get-over-herdr uninstall
cargo uninstall get-over-herdr     # if installed via cargo

# If installed only via `herdr plugin install`
herdr plugin uninstall get-over-herdr
```

*(When uninstalling directly via `herdr plugin uninstall`, also remove the `get-over-herdr.pull` block from `~/.config/herdr/config.toml`.)*

## More docs

- [Installer options, CLI reference & development](docs/architecture.md)
- [Changelog](CHANGELOG.md) · [MIT License](LICENSE)
