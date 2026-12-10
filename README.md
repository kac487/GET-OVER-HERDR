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

## Install

```bash
herdr plugin install kac487/GET-OVER-HERDR
```

The installer checks prerequisites (`python3`, `ssh`, `rsync`, `git`), maps `prefix+shift+p` automatically if unmapped (leaving existing bindings untouched), and reloads running Herdr sessions. Set `GET_OVER_HERDR_NO_KEYBIND=1` to opt out of editing `config.toml`.

Press `prefix+shift+p` from Local to open the picker:
- **`Enter`** — copy the workspace and its agent sessions to Local (keeps remote alive)
- **`Ctrl-X`** — move to Local (closes the remote workspace after local replay succeeds)
- **`Esc`** — cancel

If you haven't added machines with `herdr machine add <host>`, the popup prompts you for an SSH host directly.

## Supported harnesses

| Harness | Resume command |
|---|---|
| **Antigravity CLI (`agy`)** | `agy --conversation <uuid>` |
| **Claude Code (`claude`)** | `claude --resume <uuid>` |
| **Codex (`codex`)** | `codex resume <uuid>` |
| **OMP (`omp`)** | `omp --resume=<path-or-id>` |
| **Pi (`pi`)** | `pi --session <path-or-id>` |
| **OpenCode (`opencode`)** | `opencode --session <id>` |

## CLI usage

You can also install `get-over-herdr` onto your `PATH` (`uv tool install git+https://github.com/kac487/GET-OVER-HERDR`) and run it directly:

```bash
get-over-herdr                                      # picker across saved Herdr machines
get-over-herdr --host <ssh-host>                    # picker against any SSH host directly
get-over-herdr workspace <host> <ws_id> [--move]    # pull one workspace non-interactively
get-over-herdr session <host> <agent> <session_id>  # pull one agent session standalone
get-over-herdr uninstall                            # remove keybinding + uninstall plugin
```

## Requirements & caveats

- **Requirements:** [Herdr](https://herdr.dev) `>= 0.9.5`, `python3 >= 3.10`, `ssh`, `rsync`, `git` (`fzf` optional; falls back to a numbered picker).
- **Code travels via Git:** local directories must exist and git working trees must be clean on both machines (`--allow-dirty` overrides).
- **Path parity:** `$HOME` and repo paths should match across machines.
- **Avoid diverging UUIDs:** use `Ctrl-X` / `--move` (or close the remote pane) once you take over a thread locally.

## More docs

- [Architecture, live-safe sync internals, installer options & development](docs/architecture.md)
- [Changelog](CHANGELOG.md) · [MIT License](LICENSE)
