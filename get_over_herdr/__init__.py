"""Thin SSH ControlMaster and rsync transport helpers for `get-over-herdr`.

All SSH commands and `rsync` transfers for a pull share one temporary ControlMaster
socket so authentication happens at most once per operation.
"""

from __future__ import annotations

import contextlib
import os
import shlex
import subprocess
from urllib.parse import urlparse

__version__ = "0.1.0"

REMOTE_SCRIPTS_DIR = os.path.join(os.path.dirname(os.path.realpath(__file__)), "remote")


def remote_script_path(script_name: str) -> str:
    """Resolve the absolute path to a helper script under `get_over_herdr/remote/`.

    Args:
        script_name: Filename inside `get_over_herdr/remote/` (e.g. `"agy_backup.py"`).

    Returns:
        Absolute filesystem path to the helper script.
    """
    return os.path.join(REMOTE_SCRIPTS_DIR, script_name)


def parse_target(raw_target: str) -> tuple[str, str | None]:
    """Normalize a Herdr machine target into `(rsync_host, port)`.

    Herdr profiles store targets as either a plain SSH alias (`workbox`, `user@host`)
    or an `ssh://user@host:port` URI. `rsync` does not accept `ssh://` URLs directly.

    Args:
        raw_target: Target string from `herdr machine list --json` or CLI input.

    Returns:
        Tuple of `(host_spec, port_or_none)` suitable for both `ssh` and `rsync`.
    """
    if raw_target.startswith("ssh://"):
        parsed = urlparse(raw_target)
        host = parsed.hostname or raw_target
        if parsed.username:
            host = f"{parsed.username}@{host}"
        port = str(parsed.port) if parsed.port else None
        return host, port
    return raw_target, None


@contextlib.contextmanager
def ssh_mux(target: str):
    """Open a multiplexed SSH ControlMaster session and clean it up on exit.

    Args:
        target: SSH host alias, `user@host`, or `ssh://user@host:port` target.

    Yields:
        Dict of transport callables:
            - `run(remote_cmd, *, input_bytes=None, check=True)`: execute a command over SSH.
            - `run_script(script_name, *args, check=True)`: stream a `remote/` Python file over SSH.
            - `remote_home()`: lazily fetch and cache the remote user's `$HOME`.
            - `rsync_pull(remote_path, local_path, *, is_dir=False, dry_run=False)`: pull files/dirs.
    """
    host, port = parse_target(target)

    # Keep the Unix socket path short so it stays well under the ~104-byte OS path limit.
    control_path = f"/tmp/goh-{os.getpid()}.sock"
    port_args = ["-p", port] if port else []

    ssh_base = [
        "ssh",
        "-o", "ControlMaster=auto",
        "-o", f"ControlPath={control_path}",
        "-o", "ControlPersist=60",
        *port_args,
        host,
    ]
    rsync_rsh = f"ssh -o ControlPath={shlex.quote(control_path)}"
    if port:
        rsync_rsh += f" -p {shlex.quote(port)}"

    cached_home: str | None = None

    def run(
        remote_cmd: str,
        *,
        input_bytes: bytes | None = None,
        check: bool = True,
    ) -> subprocess.CompletedProcess[bytes]:
        """Run a shell command on the remote host over the shared ControlMaster socket.

        Args:
            remote_cmd: Command string passed to the remote login shell.
            input_bytes: Optional stdin payload.
            check: If True, raise `CalledProcessError` on non-zero exit status.

        Returns:
            CompletedProcess with captured `stdout` and `stderr` bytes.
        """
        return subprocess.run(
            [*ssh_base, remote_cmd],
            input=input_bytes,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=check,
        )

    def run_script(
        script_name: str,
        *args: str,
        check: bool = True,
    ) -> subprocess.CompletedProcess[bytes]:
        """Stream a local helper script from `get_over_herdr/remote/` into `python3 -B -` remotely.

        Args:
            script_name: Filename under `get_over_herdr/remote/`.
            *args: Positional CLI arguments forwarded to the remote script.
            check: If True, raise `CalledProcessError` on non-zero exit status.

        Returns:
            CompletedProcess with captured `stdout` and `stderr` bytes.
        """
        with open(remote_script_path(script_name), "rb") as handle:
            script_bytes = handle.read()
        quoted_args = " ".join(shlex.quote(arg) for arg in args)
        remote_cmd = f"python3 -B - {quoted_args}" if quoted_args else "python3 -B -"
        return run(remote_cmd, input_bytes=script_bytes, check=check)

    def remote_home() -> str:
        """Fetch and cache the remote user's `$HOME` directory path.

        Returns:
            Absolute path of `$HOME` on the remote host.
        """
        nonlocal cached_home
        if cached_home is None:
            result = run('printf "%s" "$HOME"')
            cached_home = result.stdout.decode().strip()
        return cached_home

    def rsync_pull(
        remote_path: str,
        local_path: str,
        *,
        is_dir: bool = False,
        dry_run: bool = False,
    ) -> None:
        """Pull a remote file or directory locally using `rsync -auz` over the mux socket.

        Uses `-u` (skip files newer on receiver) without `--delete` so pulling across
        multiple machines unions per-UUID session files without wiping local history.

        Args:
            remote_path: Absolute path on the remote host.
            local_path: Destination path on the local host.
            is_dir: Whether `remote_path` is a directory (adds trailing slashes).
            dry_run: If True, run `rsync --dry-run --itemize-changes` without writing.
        """
        os.makedirs(local_path if is_dir else os.path.dirname(local_path), exist_ok=True)
        src = f"{host}:{remote_path.rstrip('/') + '/' if is_dir else remote_path}"
        dst = local_path.rstrip("/") + "/" if is_dir else local_path

        cmd = ["rsync", "-auz", "-e", rsync_rsh]
        if dry_run:
            cmd += ["--dry-run", "--itemize-changes"]
        cmd += [src, dst]
        subprocess.run(cmd, check=True)

    try:
        yield {
            "run": run,
            "run_script": run_script,
            "remote_home": remote_home,
            "rsync_pull": rsync_pull,
        }
    finally:
        # Gracefully close the ControlMaster master process and remove the socket file.
        subprocess.run(
            ["ssh", "-o", f"ControlPath={control_path}", "-O", "exit", host],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if os.path.exists(control_path):
            os.unlink(control_path)
