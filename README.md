# GET OVER HERDR!

![GET OVER HERDR!](assets/get-over-herdr-info.webp)

A [Herdr](https://herdr.dev) plugin for pulling remote workspaces—tabs, split layouts, git worktrees, and live AI coding agent sessions—from any SSH machine onto Local without stopping Herdr.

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

That's it—the installer checks prerequisites (`python3`, `ssh`, `rsync`, `git`), binds `prefix+shift+p` if unmapped, and reloads Herdr.

Press `prefix+shift+p` from Local to open the picker:
- **`Enter`** — copy workspace and agent sessions to Local
- **`Ctrl-X`** — move to Local and close the remote workspace
- **`Esc`** — cancel

*(If you haven't added machines via `herdr machine add <host>`, the popup prompts you for an SSH host directly.)*

## Supported harnesses

`agy` (Antigravity CLI) · `claude` (Claude Code) · `codex` · `omp` · `pi` · `opencode`

## Requirements & notes

- [Herdr](https://herdr.dev) `>= 0.9.5`, `python3 >= 3.10`, `ssh`, `rsync`, `git` (`fzf` optional)
- Code travels via Git—local directories must exist and git working trees must be clean on both machines
- `$HOME` and repo paths should match across machines

## More docs

- [Architecture, CLI usage, installer options, uninstall & development](docs/architecture.md)
- [Changelog](CHANGELOG.md) · [MIT License](LICENSE)
