"""Helper (runs locally or over SSH): report any dirty git working trees among the given paths.

Non-git directories (such as `/tmp` scratch directories) are skipped cleanly.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys


def main(argv: list[str]) -> int:
    """Inspect each unique git repo/worktree containing `argv` paths and print dirty ones as JSON.

    Args:
        argv: One or more directory paths to check.

    Returns:
        Exit code `0` after printing a JSON array of `{"path", "status"}` dicts.
    """
    checked_roots: set[str] = set()
    dirty_repos: list[dict[str, str]] = []

    for directory in argv:
        if not os.path.isdir(directory):
            continue

        top_proc = subprocess.run(
            ["git", "-C", directory, "rev-parse", "--show-toplevel"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        if top_proc.returncode != 0:
            continue

        repo_top = top_proc.stdout.strip()
        if repo_top in checked_roots:
            continue
        checked_roots.add(repo_top)

        status_output = subprocess.run(
            ["git", "-C", repo_top, "status", "--porcelain"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        ).stdout.strip()
        if status_output:
            dirty_repos.append({"path": repo_top, "status": status_output})

    print(json.dumps(dirty_repos))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
