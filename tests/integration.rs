//! Unit and loopback integration tests for `get-over-herdr`.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, bail};
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;

use get_over_herdr::install::{
    DEFAULT_COMMAND, DEFAULT_DESCRIPTION, DEFAULT_KEY, KeybindStatus, check_prereqs_with,
    ensure_keybinding_with_opts, remove_keybinding,
};
use get_over_herdr::sessions::{Agent, pull_session_into, resume_command, resume_command_by_name};
use get_over_herdr::transport::{CommandOutput, Transport, parse_target};
use get_over_herdr::workspace::{
    LayoutNode, Machine, Workspace, detect_worktree, dirty_git_dirs, remote_snapshot_ssh,
    resolve_machine_from,
};

struct LoopbackTransport {
    remote_home: PathBuf,
}

impl LoopbackTransport {
    fn new(remote_home: &Path) -> Self {
        Self {
            remote_home: remote_home.to_path_buf(),
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

impl Transport for LoopbackTransport {
    fn run(&self, remote_cmd: &str, input: Option<&[u8]>, check: bool) -> Result<CommandOutput> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", remote_cmd])
            .env("HOME", &self.remote_home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        let mut child = cmd.spawn()?;
        if let Some(bytes) = input
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(bytes)?;
        }
        let out = child.wait_with_output()?;
        let code = out.status.code().unwrap_or(-1);
        if check && !out.status.success() {
            bail!(
                "loopback cmd failed ({code}): {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Ok(CommandOutput {
            status_code: code,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn remote_home(&self) -> Result<String> {
        Ok(self.remote_home.to_string_lossy().into_owned())
    }

    fn rsync_pull(
        &self,
        remote_path: &str,
        local_path: &Path,
        is_dir: bool,
        dry_run: bool,
    ) -> Result<()> {
        if dry_run {
            return Ok(());
        }
        if is_dir {
            copy_dir_recursive(Path::new(remote_path), local_path)?;
        } else {
            if let Some(parent) = local_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(remote_path, local_path)?;
        }
        Ok(())
    }
}

struct StubSnapshotTransport {
    payload: Vec<u8>,
}

impl Transport for StubSnapshotTransport {
    fn run(&self, _remote_cmd: &str, _input: Option<&[u8]>, _check: bool) -> Result<CommandOutput> {
        Ok(CommandOutput {
            status_code: 0,
            stdout: self.payload.clone(),
            stderr: Vec::new(),
        })
    }

    fn remote_home(&self) -> Result<String> {
        Ok("/tmp".into())
    }

    fn rsync_pull(&self, _: &str, _: &Path, _: bool, _: bool) -> Result<()> {
        Ok(())
    }
}

fn init_git_repo(path: &Path) {
    fs::create_dir_all(path).unwrap();
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    fs::write(path.join("README.md"), "hello\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "init"]);
}

#[test]
fn parse_target_variants() {
    assert_eq!(parse_target("yoshi"), ("yoshi".into(), None));
    assert_eq!(parse_target("alice@yoshi"), ("alice@yoshi".into(), None));
    assert_eq!(
        parse_target("ssh://alice@100.64.0.1:2222"),
        ("alice@100.64.0.1".into(), Some("2222".into()))
    );
    assert_eq!(parse_target("ssh://workbox"), ("workbox".into(), None));
}

#[test]
fn resume_commands_all_harnesses() {
    assert_eq!(
        resume_command(Agent::Agy, "abc-123"),
        "agy --conversation abc-123"
    );
    assert_eq!(
        resume_command(Agent::Claude, "abc-123"),
        "claude --resume abc-123"
    );
    assert_eq!(
        resume_command(Agent::Codex, "abc-123"),
        "codex resume abc-123"
    );
    assert_eq!(
        resume_command(Agent::Omp, "/tmp/a b.jsonl"),
        "omp --resume='/tmp/a b.jsonl'"
    );
    assert_eq!(resume_command(Agent::Pi, "abc-123"), "pi --session abc-123");
    assert_eq!(
        resume_command(Agent::Opencode, "ses_123"),
        "opencode --session ses_123"
    );
    assert!(resume_command_by_name("unknown-agent", "abc").is_err());
}

#[test]
fn resolve_machine_falls_back_to_adhoc_ssh() {
    let saved_list = vec![Machine {
        id: "p1".into(),
        label: "yoshi".into(),
        target: "yoshi".into(),
        session: "default".into(),
        enabled: true,
        saved: true,
    }];

    let saved = resolve_machine_from(&saved_list, "yoshi", "default");
    assert!(saved.saved);

    let adhoc = resolve_machine_from(&saved_list, "ssh://alice@workbox:2222", "agents");
    assert!(!adhoc.saved);
    assert_eq!(adhoc.target, "ssh://alice@workbox:2222");
    assert_eq!(adhoc.session, "agents");
}

#[test]
fn remote_snapshot_ssh_parses_payload() {
    let payload = serde_json::to_vec(&json!({
        "result": {
            "snapshot": {
                "workspaces": [{ "workspace_id": "w1" }]
            }
        }
    }))
    .unwrap();
    let stub = StubSnapshotTransport { payload };
    let snap = remote_snapshot_ssh(&stub, "default").unwrap();
    assert_eq!(snap.workspaces[0].workspace_id, "w1");
}

#[test]
fn leaves_and_strip_pane_ids_preserve_order() {
    let tree = LayoutNode::Split {
        direction: "right".into(),
        ratio: 0.5,
        first: Box::new(LayoutNode::Pane {
            pane_id: Some("w1:p1".into()),
            cwd: Some("/repo".into()),
            label: Some("agent".into()),
        }),
        second: Box::new(LayoutNode::Split {
            direction: "down".into(),
            ratio: 0.4,
            first: Box::new(LayoutNode::Pane {
                pane_id: Some("w1:p2".into()),
                cwd: Some("/repo".into()),
                label: None,
            }),
            second: Box::new(LayoutNode::Pane {
                pane_id: Some("w1:p3".into()),
                cwd: Some("/repo/sub".into()),
                label: None,
            }),
        }),
    };

    let pane_ids: Vec<_> = tree
        .leaves()
        .into_iter()
        .map(|l| l.pane_id.unwrap())
        .collect();
    assert_eq!(pane_ids, vec!["w1:p1", "w1:p2", "w1:p3"]);

    let stripped = tree.strip_pane_ids();
    let stripped_leaves = stripped.leaves();
    let cwds: Vec<_> = stripped_leaves
        .iter()
        .map(|l| l.cwd.as_deref().unwrap())
        .collect();
    assert_eq!(cwds, vec!["/repo", "/repo", "/repo/sub"]);
    assert!(stripped_leaves.iter().all(|l| l.pane_id.is_none()));
    assert_eq!(stripped_leaves[0].label.as_deref(), Some("agent"));
}

#[test]
fn dirty_git_dirs_local_and_remote() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let plain = tmp.path().join("plain");
    init_git_repo(&repo);
    fs::create_dir_all(&plain).unwrap();

    let dirs = vec![
        repo.to_string_lossy().into_owned(),
        plain.to_string_lossy().into_owned(),
    ];
    assert_eq!(dirty_git_dirs(&dirs, None).unwrap(), vec![]);

    fs::write(repo.join("wip.txt"), "dirty\n").unwrap();

    let local_dirty = dirty_git_dirs(&dirs, None).unwrap();
    assert_eq!(local_dirty.len(), 1);
    assert!(local_dirty[0].status.contains("wip.txt"));

    let ssh = LoopbackTransport::new(tmp.path());
    let remote_dirty = dirty_git_dirs(&dirs, Some(&ssh)).unwrap();
    assert_eq!(remote_dirty, local_dirty);
}

#[test]
fn detect_worktree_fallback_via_git() {
    let tmp = TempDir::new().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let repo = base.join("app");
    let wt = base.join("app.feat-demo");
    init_git_repo(&repo);

    let status = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["worktree", "add", "-q", "-b", "feat/demo"])
        .arg(&wt)
        .status()
        .unwrap();
    assert!(status.success());

    let nested = wt.join("sub");
    fs::create_dir_all(&nested).unwrap();

    let empty_ws = Workspace::default();
    let detected = detect_worktree(&empty_ws, nested.to_str().unwrap());
    assert_eq!(
        detected,
        Some((
            repo.to_string_lossy().into_owned(),
            wt.to_string_lossy().into_owned()
        ))
    );
    assert_eq!(detect_worktree(&empty_ws, repo.to_str().unwrap()), None);
}

#[test]
fn pull_agy_with_live_wal_and_subagent() {
    let remote_home = TempDir::new().unwrap();
    let local_home = TempDir::new().unwrap();
    let ssh = LoopbackTransport::new(remote_home.path());

    let agy_dir = remote_home.path().join(".gemini/antigravity-cli");
    let conv_dir = agy_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();
    fs::create_dir_all(agy_dir.join("brain/parent-uuid")).unwrap();
    fs::create_dir_all(agy_dir.join("annotations")).unwrap();

    fs::write(agy_dir.join("brain/parent-uuid/note.md"), "artifact\n").unwrap();
    fs::write(agy_dir.join("annotations/parent-uuid.pbtxt"), "tag: ok\n").unwrap();

    // Build WAL-mode parent and child conversation DBs, keeping parent open mid-WAL.
    {
        let summary_conn = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
        summary_conn
            .execute_batch(
                "CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT);
                 INSERT INTO conversation_parents VALUES ('child-uuid', 'parent-uuid');",
            )
            .unwrap();
    }

    let parent_conn = Connection::open(conv_dir.join("parent-uuid.db")).unwrap();
    parent_conn
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, text TEXT);
             INSERT INTO steps VALUES (0, 'live wal turn');",
        )
        .unwrap();

    {
        let child_conn = Connection::open(conv_dir.join("child-uuid.db")).unwrap();
        child_conn
            .execute_batch(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, text TEXT);
                 INSERT INTO steps VALUES (0, 'subagent turn');",
            )
            .unwrap();
    }

    let (cmd, summary) = pull_session_into(
        &ssh,
        Agent::Agy,
        "parent-uuid",
        "",
        local_home.path(),
        false,
    )
    .unwrap();
    drop(parent_conn);

    assert_eq!(cmd, "agy --conversation parent-uuid");
    assert!(summary.contains("+1 subagents"));

    let pulled_parent = local_home
        .path()
        .join(".gemini/antigravity-cli/conversations/parent-uuid.db");
    let pulled_child = local_home
        .path()
        .join(".gemini/antigravity-cli/conversations/child-uuid.db");
    assert!(pulled_parent.is_file());
    assert!(pulled_child.is_file());

    let verify = Connection::open(&pulled_parent).unwrap();
    let integrity: String = verify
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let step_text: String = verify
        .query_row("SELECT text FROM steps WHERE idx = 0", [], |r| r.get(0))
        .unwrap();
    assert_eq!(step_text, "live wal turn");

    assert!(
        local_home
            .path()
            .join(".gemini/antigravity-cli/brain/parent-uuid/note.md")
            .is_file()
    );
    assert!(
        local_home
            .path()
            .join(".gemini/antigravity-cli/annotations/parent-uuid.pbtxt")
            .is_file()
    );
}

#[test]
fn pull_file_harnesses_uuid_and_full_path() {
    let remote_home = TempDir::new().unwrap();
    let local_home = TempDir::new().unwrap();
    let ssh = LoopbackTransport::new(remote_home.path());

    // Claude Code (UUID)
    let claude_file = remote_home
        .path()
        .join(".claude/projects/-tmp-app/c-uuid.jsonl");
    fs::create_dir_all(claude_file.parent().unwrap()).unwrap();
    fs::write(&claude_file, "{}\n").unwrap();
    let (cmd, _) =
        pull_session_into(&ssh, Agent::Claude, "c-uuid", "", local_home.path(), false).unwrap();
    assert_eq!(cmd, "claude --resume c-uuid");
    assert!(
        local_home
            .path()
            .join(".claude/projects/-tmp-app/c-uuid.jsonl")
            .is_file()
    );

    // Codex (UUID)
    let codex_file = remote_home
        .path()
        .join(".codex/sessions/2026/12/rollout-x-uuid.jsonl");
    fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
    fs::write(&codex_file, "{}\n").unwrap();
    let (cmd, _) =
        pull_session_into(&ssh, Agent::Codex, "x-uuid", "", local_home.path(), false).unwrap();
    assert_eq!(cmd, "codex resume x-uuid");
    assert!(
        local_home
            .path()
            .join(".codex/sessions/2026/12/rollout-x-uuid.jsonl")
            .is_file()
    );

    // OMP (full .jsonl path + companion sibling dir)
    let omp_dir = remote_home.path().join(".omp/agent/sessions/-app");
    let omp_file = omp_dir.join("2026_omp1.jsonl");
    fs::create_dir_all(omp_dir.join("2026_omp1")).unwrap();
    fs::write(&omp_file, "{}\n").unwrap();
    fs::write(omp_dir.join("2026_omp1/out.txt"), "attached\n").unwrap();
    let omp_str = omp_file.to_string_lossy().into_owned();
    let (cmd, _) =
        pull_session_into(&ssh, Agent::Omp, &omp_str, "", local_home.path(), false).unwrap();
    assert_eq!(cmd, format!("omp --resume={omp_str}"));
    assert!(
        local_home
            .path()
            .join(".omp/agent/sessions/-app/2026_omp1.jsonl")
            .is_file()
    );
    assert!(
        local_home
            .path()
            .join(".omp/agent/sessions/-app/2026_omp1/out.txt")
            .is_file()
    );

    // Pi (full .jsonl path)
    let pi_file = remote_home
        .path()
        .join(".pi/agent/sessions/--app--/2026_pi1.jsonl");
    fs::create_dir_all(pi_file.parent().unwrap()).unwrap();
    fs::write(&pi_file, "{}\n").unwrap();
    let pi_str = pi_file.to_string_lossy().into_owned();
    let (cmd, _) =
        pull_session_into(&ssh, Agent::Pi, &pi_str, "", local_home.path(), false).unwrap();
    assert_eq!(cmd, format!("pi --session {pi_str}"));
    assert!(
        local_home
            .path()
            .join(".pi/agent/sessions/--app--/2026_pi1.jsonl")
            .is_file()
    );
}

#[test]
fn creates_missing_config_and_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::Added);
    let content = fs::read_to_string(&cfg).unwrap();
    assert!(content.contains(r#"key = "prefix+shift+p""#));
    assert!(content.contains(r#"command = "get-over-herdr.pull""#));

    // Running a second time must be a no-op.
    let (status2, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status2, KeybindStatus::AlreadyBound);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), content);
}

#[test]
fn preserves_existing_comments_on_append() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let initial = "# user comment\n[theme]\nname = \"one-dark\"\n";
    fs::write(&cfg, initial).unwrap();

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::Added);
    let updated = fs::read_to_string(&cfg).unwrap();
    assert!(updated.starts_with(initial));
    assert!(updated.contains(r#"command = "get-over-herdr.pull""#));
}

#[test]
fn skips_when_action_already_bound_to_custom_key() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let initial = "[[keys.command]]\nkey = \"prefix+alt+x\"\ntype = \"plugin_action\"\ncommand = \"get-over-herdr.pull\"\n";
    fs::write(&cfg, initial).unwrap();

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::AlreadyBound);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), initial);
}

#[test]
fn skips_on_key_conflict_in_keys_or_command() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");

    // Conflict in [keys] (case-insensitive, list value)
    fs::write(
        &cfg,
        "[keys]\ncustom = [\"prefix+x\", \"Prefix+Shift+P\"]\n",
    )
    .unwrap();
    let (status, msg) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::KeyConflict);
    assert!(msg.contains("already bound"));

    // Conflict in [[keys.command]]
    fs::write(
        &cfg,
        "[[keys.command]]\nkey = \"prefix+shift+p\"\ntype = \"shell\"\ncommand = \"echo hi\"\n",
    )
    .unwrap();
    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::KeyConflict);
}

#[test]
fn respects_opt_out_flag() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        true,
    );
    assert_eq!(status, KeybindStatus::OptedOut);
    assert!(!cfg.exists());
}

#[test]
fn read_only_config_does_not_panic() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    fs::write(&cfg, "[theme]\nname = \"one-dark\"\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o444)).unwrap();

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(status, KeybindStatus::Unwritable);
}

#[test]
fn check_prereqs_detects_missing_required_and_optional() {
    let (req, opt) = check_prereqs_with(|_| true);
    assert!(req.is_empty());
    assert!(opt.is_empty());

    let (req, opt) = check_prereqs_with(|name| name != "rsync" && name != "fzf");
    assert_eq!(req, vec!["rsync"]);
    assert_eq!(opt, vec!["fzf"]);
}

#[test]
fn remove_keybinding_preserves_other_blocks_and_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let initial = "# top comment\n\
[theme]\n\
name = \"one-dark\"\n\
\n\
[[keys.command]]\n\
key = \"prefix+shift+g\"\n\
type = \"plugin_action\"\n\
command = \"worktrunk.open\"\n\
description = \"Worktree\"\n";
    fs::write(&cfg, initial).unwrap();

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::Added);

    let (rm_status, _) = remove_keybinding(Some(&cfg), DEFAULT_COMMAND);
    assert_eq!(rm_status, KeybindStatus::Removed);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), initial);

    // Second call is a clean no-op.
    let (rm_status2, _) = remove_keybinding(Some(&cfg), DEFAULT_COMMAND);
    assert_eq!(rm_status2, KeybindStatus::NotFound);
}

#[test]
fn remove_sole_keybinding_leaves_no_empty_keys_header() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let initial = "# header\n[theme]\nname = \"one-dark\"\n";
    fs::write(&cfg, initial).unwrap();

    let (status, _) = ensure_keybinding_with_opts(
        Some(&cfg),
        DEFAULT_KEY,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        false,
    );
    assert_eq!(status, KeybindStatus::Added);

    let (rm_status, _) = remove_keybinding(Some(&cfg), DEFAULT_COMMAND);
    assert_eq!(rm_status, KeybindStatus::Removed);
    let after = fs::read_to_string(&cfg).unwrap();
    assert!(!after.contains("[keys]"));
    assert!(!after.contains("[[keys.command]]"));
    assert!(after.contains("# header"));
    assert!(after.contains("name = \"one-dark\""));
}

#[test]
fn modal_banner_respects_color_and_stays_compact() {
    let plain = get_over_herdr::cli::modal_banner(false);
    assert!(!plain.contains('\x1b'));
    let lines: Vec<&str> = plain.lines().collect();
    assert_eq!(lines.len(), 5);
    assert!(lines.iter().all(|l| l.chars().count() <= 60));

    let colored = get_over_herdr::cli::modal_banner(true);
    assert!(colored.contains("\x1b["));
    assert_eq!(colored.lines().count(), 5);
}
