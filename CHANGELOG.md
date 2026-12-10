# Changelog

## 0.1.0 - 2026-12-09

- Initial release of **GET OVER HERDR!** as a Herdr plugin (`herdr-plugin.toml`) and installable Python package (`pyproject.toml`).
- Multi-machine `fzf` popup picker (with numbered fallback) backed by `herdr --machine <label> api snapshot`.
- Declarative tab & split replay via Herdr's `layout.export` -> `layout.apply` socket API, plus `herdr worktree open` sidebar nesting.
- Live-safe session sync for `agy`, `claude`, `codex`, `omp`, `pi`, and `opencode`.
- Fail-fast local directory and bidirectional git clean-tree guards (`--allow-dirty` override).
- Automatic conflict-safe `prefix+shift+p` keybinding installer (`[[build]]` hook + `get-over-herdr install`, with `GET_OVER_HERDR_NO_KEYBIND=1` opt-out).
