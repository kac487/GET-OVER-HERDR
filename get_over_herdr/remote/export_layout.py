"""Remote helper: export each tab's BSP layout tree via Herdr's Unix socket (`layout.export`).

Herdr's Unix socket handles one JSON-RPC request per connection, so each tab opens a fresh socket.
"""

from __future__ import annotations

import json
import socket
import subprocess
import sys


def main(argv: list[str]) -> int:
    """Export `layout.export` root trees for the given tabs and print `{tab_id: root}` JSON.

    Args:
        argv: `[session_name, tab_id1, tab_id2, ...]` where `session_name` is usually `"default"`.

    Returns:
        Exit code `0` on success.
    """
    session_name = argv[0]
    tab_ids = argv[1:]

    status_raw = subprocess.check_output(
        ["herdr", "--session", session_name, "status", "server", "--json"],
        text=True,
    )
    socket_path = json.loads(status_raw)["socket"]

    exported = {}
    for idx, tab_id in enumerate(tab_ids):
        request = {"id": str(idx), "method": "layout.export", "params": {"tab_id": tab_id}}
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
            conn.connect(socket_path)
            conn.sendall((json.dumps(request) + "\n").encode())
            response = json.loads(conn.makefile("r").readline())
        exported[tab_id] = response["result"]["layout"]["root"]

    print(json.dumps(exported))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
