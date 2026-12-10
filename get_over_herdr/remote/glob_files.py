"""Remote helper: glob matching files under a base directory and print JSON metadata."""

from __future__ import annotations

import glob
import json
import os
import sys


def main(argv: list[str]) -> int:
    """Resolve recursive glob patterns under `argv[0]` and emit JSON match records.

    Args:
        argv: `[base_dir, pattern1, pattern2, ...]` where `base_dir` may start with `~`.

    Returns:
        Exit code `0` after printing a JSON array of `{"rel", "is_dir"}` entries.
    """
    base_dir = os.path.expanduser(argv[0])
    patterns = argv[1:]

    matches = []
    for pattern in patterns:
        for path in glob.glob(os.path.join(base_dir, pattern), recursive=True):
            matches.append({
                "rel": os.path.relpath(path, base_dir),
                "is_dir": os.path.isdir(path),
            })

    print(json.dumps(matches))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
