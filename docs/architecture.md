# Reference & Development

Detailed installer options, full CLI flags, and local development notes for `GET OVER HERDR!`.

## Installer & keybinding details

During `herdr plugin install kac487/GET-OVER-HERDR`, the `[[build]]` hook compiles the release binary (`cargo build --release`) and runs `get-over-herdr install --keybind-only`:
1. Verifies required local tools (`ssh`, `rsync`, `git`) and prints an OS-specific install hint if any are missing (and notes if optional `fzf` isn't installed).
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

## Full CLI reference

```bash
# Interactive picker across all saved Herdr machines
get-over-herdr [--allow-dirty] [--dry-run]

# Interactive picker against any SSH host directly (no `herdr machine add` required)
get-over-herdr --host <ssh-host> [--remote-session <name>] [--allow-dirty] [--dry-run]

# Pull a specific remote workspace (saved machine or raw SSH host)
get-over-herdr workspace <machine-or-ssh-host> <workspace_id> [--remote-session <name>] [--move] [--allow-dirty] [--dry-run]

# Pull a single harness session standalone (no Herdr workspace changes)
get-over-herdr session <ssh-host> <agy|claude|codex|omp|pi|opencode> <session_id> [--cwd <path>] [--dry-run]

# Install or uninstall plugin + keybinding
get-over-herdr install [--key <chord>] [--keybind-only] [--config <path>]
get-over-herdr uninstall [--keybind-only] [--config <path>]
```

## Development

```bash
git clone https://github.com/kac487/GET-OVER-HERDR.git
cd GET-OVER-HERDR

# Build release binary and link locally into Herdr
cargo build --release
herdr plugin link "$PWD"

# Run the test suite and linter
cargo test
cargo clippy --all-targets -- -D warnings
```
