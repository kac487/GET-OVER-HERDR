"""Remote helper: online-safe SQLite backup of an `agy` conversation and its subagent descendants.

Uses Python's `sqlite3.Connection.backup()` so live WAL turns are captured cleanly without
stopping Herdr or exiting `agy`. Note: `agy` discovers copied `conversations/<uuid>.db` files
natively without needing `conversation_summaries.db` merged.
"""

from __future__ import annotations

import json
import os
import sqlite3
import sys
import tempfile


def _find_descendant_uuids(summary_db: str, root_uuid: str) -> list[str]:
    """Walk `conversation_parents` breadth-first to collect `root_uuid` and child subagents.

    Args:
        summary_db: Path to `~/.gemini/antigravity-cli/conversation_summaries.db`.
        root_uuid: Parent conversation UUID to start traversal from.

    Returns:
        Ordered list of unique conversation UUIDs starting with `root_uuid`.
    """
    uuids = [root_uuid]
    seen = {root_uuid}
    if not os.path.isfile(summary_db):
        return uuids

    conn = sqlite3.connect(f"file:{summary_db}?mode=ro", uri=True)
    try:
        queue = [root_uuid]
        while queue:
            parent_id = queue.pop(0)
            rows = conn.execute(
                "SELECT conversation_id FROM conversation_parents WHERE parent_id = ?",
                (parent_id,),
            )
            for (child_id,) in rows:
                if child_id not in seen:
                    seen.add(child_id)
                    uuids.append(child_id)
                    queue.append(child_id)
    except sqlite3.OperationalError:
        pass
    finally:
        conn.close()
    return uuids


def main(argv: list[str]) -> int:
    """Create consistent SQLite backups in a temp staging dir and emit a JSON manifest.

    Args:
        argv: `[root_uuid]` — conversation UUID to back up.

    Returns:
        `0` on success (printing `stage_dir`, `uuids`, `brains`, `annotations`), or `2` if missing.
    """
    root_uuid = argv[0]
    agy_dir = os.path.expanduser("~/.gemini/antigravity-cli")
    conv_dir = os.path.join(agy_dir, "conversations")
    summary_db = os.path.join(agy_dir, "conversation_summaries.db")

    if not os.path.isfile(os.path.join(conv_dir, f"{root_uuid}.db")):
        print(json.dumps({"error": f"conversation DB not found: {root_uuid}.db"}))
        return 2

    uuids = _find_descendant_uuids(summary_db, root_uuid)

    # Stage consistent SQLite snapshots in a temp dir for rsync to pull safely.
    stage_dir = tempfile.mkdtemp(prefix="herdr-agy-")
    backed_up = []
    for conv_id in uuids:
        src_db = os.path.join(conv_dir, f"{conv_id}.db")
        if not os.path.isfile(src_db):
            continue
        dst_db = os.path.join(stage_dir, f"{conv_id}.db")
        src_conn = sqlite3.connect(src_db)
        dst_conn = sqlite3.connect(dst_db)
        try:
            src_conn.backup(dst_conn)
        finally:
            dst_conn.close()
            src_conn.close()
        backed_up.append(conv_id)

    print(json.dumps({
        "stage_dir": stage_dir,
        "uuids": backed_up,
        "brains": [u for u in uuids if os.path.isdir(os.path.join(agy_dir, "brain", u))],
        "annotations": [u for u in uuids if os.path.isfile(os.path.join(agy_dir, "annotations", f"{u}.pbtxt"))],
    }))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
