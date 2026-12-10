"""Unit and sandbox tests for `get_over_herdr` (Python stdlib only)."""

from __future__ import annotations

import json
import os
import shlex
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest

from get_over_herdr import parse_target, remote_script_path
from get_over_herdr.install import check_prereqs, ensure_keybinding, remove_keybinding
from get_over_herdr.sessions import pull_session, resume_command
from get_over_herdr import workspace as ws_mod
from get_over_herdr.workspace import _detect_worktree, _layout_leaves, _strip_pane_ids, dirty_git_dirs, remote_snapshot_ssh, resolve_machine


def _make_loopback_ssh(remote_home: str) -> dict:
    """Create a local-execution SSH transport stub pointing at `remote_home`."""
    remote_env = os.environ.copy()
    remote_env["HOME"] = remote_home

    def run(cmd: str, *, input_bytes: bytes | None = None, check: bool = True):
        return subprocess.run(
            ["sh", "-c", cmd],
            input=input_bytes,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=remote_env,
            check=check,
        )

    def run_script(name: str, *args: str, check: bool = True):
        with open(remote_script_path(name), "rb") as handle:
            data = handle.read()
        quoted = " ".join(shlex.quote(arg) for arg in args)
        cmd = f"{shlex.quote(sys.executable)} -B - {quoted}" if quoted else f"{shlex.quote(sys.executable)} -B -"
        return run(cmd, input_bytes=data, check=check)

    def rsync_pull(remote_path: str, local_path: str, *, is_dir: bool = False, dry_run: bool = False) -> None:
        if dry_run:
            return
        os.makedirs(local_path if is_dir else os.path.dirname(local_path), exist_ok=True)
        if is_dir:
            shutil.copytree(remote_path, local_path, dirs_exist_ok=True)
        else:
            shutil.copy2(remote_path, local_path)

    return {
        "run": run,
        "run_script": run_script,
        "remote_home": lambda: remote_home,
        "rsync_pull": rsync_pull,
    }


class TestTransportAndResume(unittest.TestCase):
    def test_parse_target_variants(self) -> None:
        self.assertEqual(parse_target("yoshi"), ("yoshi", None))
        self.assertEqual(parse_target("alice@yoshi"), ("alice@yoshi", None))
        self.assertEqual(parse_target("ssh://alice@100.64.0.1:2222"), ("alice@100.64.0.1", "2222"))
        self.assertEqual(parse_target("ssh://workbox"), ("workbox", None))

    def test_resume_commands_all_harnesses(self) -> None:
        self.assertEqual(resume_command("agy", "abc-123"), "agy --conversation abc-123")
        self.assertEqual(resume_command("claude", "abc-123"), "claude --resume abc-123")
        self.assertEqual(resume_command("codex", "abc-123"), "codex resume abc-123")
        self.assertEqual(resume_command("omp", "/tmp/a b.jsonl"), "omp --resume='/tmp/a b.jsonl'")
        self.assertEqual(resume_command("pi", "abc-123"), "pi --session abc-123")
        self.assertEqual(resume_command("opencode", "ses_123"), "opencode --session ses_123")
        with self.assertRaises(RuntimeError):
            resume_command("unknown-agent", "abc")

    def test_resolve_machine_falls_back_to_adhoc_ssh(self) -> None:
        orig_list = ws_mod.list_machines
        ws_mod.list_machines = lambda: [
            {"id": "p1", "label": "yoshi", "target": "yoshi", "session": "default", "enabled": True, "saved": True}
        ]
        try:
            saved = resolve_machine("yoshi")
            self.assertTrue(saved["saved"])
            adhoc = resolve_machine("ssh://alice@workbox:2222", remote_session="agents")
            self.assertFalse(adhoc["saved"])
            self.assertEqual(adhoc["target"], "ssh://alice@workbox:2222")
            self.assertEqual(adhoc["session"], "agents")
        finally:
            ws_mod.list_machines = orig_list

    def test_remote_snapshot_ssh_parses_payload(self) -> None:
        payload = json.dumps({"result": {"snapshot": {"workspaces": [{"workspace_id": "w1"}]}}}).encode()
        fake_ssh = {
            "run": lambda cmd, check=True: subprocess.CompletedProcess(cmd, 0, stdout=payload, stderr=b"")
        }
        snap = remote_snapshot_ssh(fake_ssh, "default")
        self.assertEqual(snap["workspaces"][0]["workspace_id"], "w1")


class TestLayoutHelpers(unittest.TestCase):
    def test_leaves_and_strip_pane_ids_preserve_order(self) -> None:
        tree = {
            "type": "split",
            "direction": "right",
            "ratio": 0.5,
            "first": {"type": "pane", "pane_id": "w1:p1", "cwd": "/repo", "label": "agent"},
            "second": {
                "type": "split",
                "direction": "down",
                "ratio": 0.4,
                "first": {"type": "pane", "pane_id": "w1:p2", "cwd": "/repo"},
                "second": {"type": "pane", "pane_id": "w1:p3", "cwd": "/repo/sub"},
            },
        }
        self.assertEqual([leaf["pane_id"] for leaf in _layout_leaves(tree)], ["w1:p1", "w1:p2", "w1:p3"])

        stripped = _strip_pane_ids(tree)
        stripped_leaves = _layout_leaves(stripped)
        self.assertEqual([leaf["cwd"] for leaf in stripped_leaves], ["/repo", "/repo", "/repo/sub"])
        self.assertTrue(all("pane_id" not in leaf for leaf in stripped_leaves))
        self.assertEqual(stripped_leaves[0]["label"], "agent")


class TestGitAndWorktreeHelpers(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="goh-git-")

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _init_repo(self, path: str) -> None:
        os.makedirs(path, exist_ok=True)
        subprocess.run(["git", "-C", path, "init", "-q"], check=True)
        subprocess.run(["git", "-C", path, "config", "user.email", "test@example.com"], check=True)
        subprocess.run(["git", "-C", path, "config", "user.name", "Test"], check=True)
        with open(os.path.join(path, "README.md"), "w") as handle:
            handle.write("hello\n")
        subprocess.run(["git", "-C", path, "add", "README.md"], check=True)
        subprocess.run(["git", "-C", path, "commit", "-q", "-m", "init"], check=True)

    def test_dirty_git_dirs_local_and_remote(self) -> None:
        repo = os.path.join(self.tmp, "repo")
        plain = os.path.join(self.tmp, "plain")
        self._init_repo(repo)
        os.makedirs(plain)

        self.assertEqual(dirty_git_dirs([repo, plain]), [])

        with open(os.path.join(repo, "wip.txt"), "w") as handle:
            handle.write("dirty\n")

        local_dirty = dirty_git_dirs([repo, plain])
        self.assertEqual(len(local_dirty), 1)
        self.assertIn("wip.txt", local_dirty[0]["status"])

        ssh = _make_loopback_ssh(self.tmp)
        remote_dirty = dirty_git_dirs([repo, plain], ssh=ssh)
        self.assertEqual(remote_dirty, local_dirty)

    def test_detect_worktree_fallback_via_git(self) -> None:
        repo = os.path.realpath(os.path.join(self.tmp, "app"))
        wt = os.path.realpath(os.path.join(self.tmp, "app.feat-demo"))
        self._init_repo(repo)
        subprocess.run(["git", "-C", repo, "worktree", "add", "-q", "-b", "feat/demo", wt], check=True)

        nested = os.path.join(wt, "sub")
        os.makedirs(nested)
        detected = _detect_worktree({}, nested)
        self.assertEqual(detected, (repo, wt))
        self.assertIsNone(_detect_worktree({}, repo))


class TestSessionSync(unittest.TestCase):
    def setUp(self) -> None:
        self.remote_home = tempfile.mkdtemp(prefix="goh-remote-")
        self.local_home = tempfile.mkdtemp(prefix="goh-local-")
        self.orig_home = os.environ.get("HOME")
        os.environ["HOME"] = self.local_home
        self.ssh = _make_loopback_ssh(self.remote_home)

    def tearDown(self) -> None:
        if self.orig_home is None:
            os.environ.pop("HOME", None)
        else:
            os.environ["HOME"] = self.orig_home
        shutil.rmtree(self.remote_home, ignore_errors=True)
        shutil.rmtree(self.local_home, ignore_errors=True)

    def test_pull_agy_with_live_wal_and_subagent(self) -> None:
        agy_dir = os.path.join(self.remote_home, ".gemini", "antigravity-cli")
        conv_dir = os.path.join(agy_dir, "conversations")
        os.makedirs(conv_dir)
        os.makedirs(os.path.join(agy_dir, "brain", "parent-uuid"))
        os.makedirs(os.path.join(agy_dir, "annotations"))

        with open(os.path.join(agy_dir, "brain", "parent-uuid", "note.md"), "w") as handle:
            handle.write("artifact\n")
        with open(os.path.join(agy_dir, "annotations", "parent-uuid.pbtxt"), "w") as handle:
            handle.write("tag: ok\n")

        # Build WAL-mode parent and child conversation DBs, keeping parent open mid-WAL.
        summary_conn = sqlite3.connect(os.path.join(agy_dir, "conversation_summaries.db"))
        summary_conn.execute("CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT)")
        summary_conn.execute("INSERT INTO conversation_parents VALUES ('child-uuid', 'parent-uuid')")
        summary_conn.commit()
        summary_conn.close()

        parent_conn = sqlite3.connect(os.path.join(conv_dir, "parent-uuid.db"))
        parent_conn.execute("PRAGMA journal_mode=WAL")
        parent_conn.execute("CREATE TABLE steps (idx INTEGER PRIMARY KEY, text TEXT)")
        parent_conn.execute("INSERT INTO steps VALUES (0, 'live wal turn')")
        parent_conn.commit()

        child_conn = sqlite3.connect(os.path.join(conv_dir, "child-uuid.db"))
        child_conn.execute("CREATE TABLE steps (idx INTEGER PRIMARY KEY, text TEXT)")
        child_conn.execute("INSERT INTO steps VALUES (0, 'subagent turn')")
        child_conn.commit()
        child_conn.close()

        try:
            cmd, summary = pull_session(self.ssh, "agy", "parent-uuid")
        finally:
            parent_conn.close()

        self.assertEqual(cmd, "agy --conversation parent-uuid")
        self.assertIn("+1 subagents", summary)

        pulled_parent = os.path.join(self.local_home, ".gemini", "antigravity-cli", "conversations", "parent-uuid.db")
        pulled_child = os.path.join(self.local_home, ".gemini", "antigravity-cli", "conversations", "child-uuid.db")
        self.assertTrue(os.path.isfile(pulled_parent))
        self.assertTrue(os.path.isfile(pulled_child))

        verify = sqlite3.connect(pulled_parent)
        self.assertEqual(verify.execute("PRAGMA integrity_check").fetchone()[0], "ok")
        self.assertEqual(verify.execute("SELECT text FROM steps WHERE idx = 0").fetchone()[0], "live wal turn")
        verify.close()

        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".gemini", "antigravity-cli", "brain", "parent-uuid", "note.md")))
        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".gemini", "antigravity-cli", "annotations", "parent-uuid.pbtxt")))

    def test_pull_file_harnesses_uuid_and_full_path(self) -> None:
        # Claude Code (UUID)
        claude_file = os.path.join(self.remote_home, ".claude", "projects", "-tmp-app", "c-uuid.jsonl")
        os.makedirs(os.path.dirname(claude_file))
        with open(claude_file, "w") as handle:
            handle.write("{}\n")
        cmd, _ = pull_session(self.ssh, "claude", "c-uuid")
        self.assertEqual(cmd, "claude --resume c-uuid")
        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".claude", "projects", "-tmp-app", "c-uuid.jsonl")))

        # Codex (UUID)
        codex_file = os.path.join(self.remote_home, ".codex", "sessions", "2026", "12", "rollout-x-uuid.jsonl")
        os.makedirs(os.path.dirname(codex_file))
        with open(codex_file, "w") as handle:
            handle.write("{}\n")
        cmd, _ = pull_session(self.ssh, "codex", "x-uuid")
        self.assertEqual(cmd, "codex resume x-uuid")
        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".codex", "sessions", "2026", "12", "rollout-x-uuid.jsonl")))

        # OMP (full .jsonl path + companion sibling dir)
        omp_dir = os.path.join(self.remote_home, ".omp", "agent", "sessions", "-app")
        omp_file = os.path.join(omp_dir, "2026_omp1.jsonl")
        os.makedirs(os.path.join(omp_dir, "2026_omp1"))
        with open(omp_file, "w") as handle:
            handle.write("{}\n")
        with open(os.path.join(omp_dir, "2026_omp1", "out.txt"), "w") as handle:
            handle.write("attached\n")
        cmd, _ = pull_session(self.ssh, "omp", omp_file)
        self.assertEqual(cmd, f"omp --resume={omp_file}")
        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".omp", "agent", "sessions", "-app", "2026_omp1.jsonl")))
        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".omp", "agent", "sessions", "-app", "2026_omp1", "out.txt")))

        # Pi (full .jsonl path)
        pi_file = os.path.join(self.remote_home, ".pi", "agent", "sessions", "--app--", "2026_pi1.jsonl")
        os.makedirs(os.path.dirname(pi_file))
        with open(pi_file, "w") as handle:
            handle.write("{}\n")
        cmd, _ = pull_session(self.ssh, "pi", pi_file)
        self.assertEqual(cmd, f"pi --session {pi_file}")
        self.assertTrue(os.path.isfile(os.path.join(self.local_home, ".pi", "agent", "sessions", "--app--", "2026_pi1.jsonl")))


class TestKeybindInstaller(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.mkdtemp(prefix="goh-install-")
        self.cfg = os.path.join(self.tmp, "config.toml")
        self.orig_optout = os.environ.pop("GET_OVER_HERDR_NO_KEYBIND", None)

    def tearDown(self) -> None:
        if self.orig_optout is not None:
            os.environ["GET_OVER_HERDR_NO_KEYBIND"] = self.orig_optout
        else:
            os.environ.pop("GET_OVER_HERDR_NO_KEYBIND", None)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _read_cfg(self) -> str:
        with open(self.cfg, encoding="utf-8") as handle:
            return handle.read()

    def test_creates_missing_config_and_is_idempotent(self) -> None:
        status, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status, "added")
        content = self._read_cfg()
        self.assertIn('key = "prefix+shift+p"', content)
        self.assertIn('command = "get-over-herdr.pull"', content)

        # Running a second time must be a no-op.
        status2, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status2, "already_bound")
        self.assertEqual(self._read_cfg(), content)

    def test_preserves_existing_comments_on_append(self) -> None:
        initial = "# user comment\n[theme]\nname = \"one-dark\"\n"
        with open(self.cfg, "w", encoding="utf-8") as handle:
            handle.write(initial)

        status, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status, "added")
        updated = self._read_cfg()
        self.assertTrue(updated.startswith(initial))
        self.assertIn('command = "get-over-herdr.pull"', updated)

    def test_skips_when_action_already_bound_to_custom_key(self) -> None:
        initial = (
            "[[keys.command]]\n"
            'key = "prefix+alt+x"\n'
            'type = "plugin_action"\n'
            'command = "get-over-herdr.pull"\n'
        )
        with open(self.cfg, "w", encoding="utf-8") as handle:
            handle.write(initial)

        status, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status, "already_bound")
        self.assertEqual(self._read_cfg(), initial)

    def test_skips_on_key_conflict_in_keys_or_command(self) -> None:
        # Conflict in [keys] (case-insensitive, list value)
        with open(self.cfg, "w", encoding="utf-8") as handle:
            handle.write('[keys]\ncustom = ["prefix+x", "Prefix+Shift+P"]\n')
        status, msg = ensure_keybinding(self.cfg)
        self.assertEqual(status, "key_conflict")
        self.assertIn("already bound", msg)

        # Conflict in [[keys.command]]
        with open(self.cfg, "w", encoding="utf-8") as handle:
            handle.write('[[keys.command]]\nkey = "prefix+shift+p"\ntype = "shell"\ncommand = "echo hi"\n')
        status, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status, "key_conflict")

    def test_respects_opt_out_env_var(self) -> None:
        os.environ["GET_OVER_HERDR_NO_KEYBIND"] = "1"
        status, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status, "opted_out")
        self.assertFalse(os.path.exists(self.cfg))

    def test_read_only_config_does_not_raise(self) -> None:
        with open(self.cfg, "w", encoding="utf-8") as handle:
            handle.write('[theme]\nname = "one-dark"\n')
        os.chmod(self.cfg, 0o444)
        try:
            status, _ = ensure_keybinding(self.cfg)
            self.assertEqual(status, "unwritable")
        finally:
            os.chmod(self.cfg, 0o644)

    def test_check_prereqs_detects_missing_required_and_optional(self) -> None:
        # All present
        req, opt = check_prereqs(which=lambda name: f"/usr/bin/{name}")
        self.assertEqual((req, opt), ([], []))

        # Missing rsync (required) and fzf (optional)
        req, opt = check_prereqs(which=lambda name: None if name in ("rsync", "fzf") else f"/usr/bin/{name}")
        self.assertEqual(req, ["rsync"])
        self.assertEqual(opt, ["fzf"])

    def test_remove_keybinding_preserves_other_blocks_and_is_idempotent(self) -> None:
        initial = (
            "# top comment\n"
            "[theme]\n"
            'name = "one-dark"\n'
            "\n"
            "[[keys.command]]\n"
            'key = "prefix+shift+g"\n'
            'type = "plugin_action"\n'
            'command = "worktrunk.open"\n'
            'description = "Worktree"\n'
        )
        with open(self.cfg, "w", encoding="utf-8") as handle:
            handle.write(initial)

        status, _ = ensure_keybinding(self.cfg)
        self.assertEqual(status, "added")

        rm_status, _ = remove_keybinding(self.cfg)
        self.assertEqual(rm_status, "removed")
        self.assertEqual(self._read_cfg(), initial)

        # Second call is a clean no-op.
        rm_status2, _ = remove_keybinding(self.cfg)
        self.assertEqual(rm_status2, "not_found")


if __name__ == "__main__":
    unittest.main()
