//! Live-safe harness session sync (`agy`, `claude`, `codex`, `omp`, `pi`, `opencode`).
//!
//! Every handler transfers a single session without stopping Herdr or quitting running agents:
//! - File-based harnesses (`claude`, `codex`, `omp`, `pi`): `rsync -auz` matching session files.
//! - `agy`: online SQLite `.backup()` on the remote host to capture live WAL turns safely.
//! - `opencode`: `opencode session export` -> `opencode session import` (never overwrites `opencode.db`).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use clap::ValueEnum;
use serde::Deserialize;

use crate::transport::{RemoteScript, Transport};

/// Supported AI coding agent harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lowercase")]
pub enum Agent {
    Agy,
    Claude,
    Codex,
    Omp,
    Pi,
    Opencode,
}

impl Agent {
    /// Parse a harness name string (as reported by Herdr snapshots) into an `Agent`.
    pub fn from_name(name: &str) -> Result<Self> {
        match name {
            "agy" => Ok(Self::Agy),
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "omp" => Ok(Self::Omp),
            "pi" => Ok(Self::Pi),
            "opencode" => Ok(Self::Opencode),
            other => bail!("Unsupported agent: {other}"),
        }
    }

    /// Canonical lowercase harness identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Omp => "omp",
            Self::Pi => "pi",
            Self::Opencode => "opencode",
        }
    }
}

struct FileHarnessSpec {
    rel_base: &'static str,
    required_patterns: &'static [&'static str],
    optional_sidecars: &'static [(&'static str, &'static str)],
}

fn file_harness_spec(agent: Agent) -> Option<FileHarnessSpec> {
    match agent {
        Agent::Claude => Some(FileHarnessSpec {
            rel_base: ".claude/projects",
            required_patterns: &["*/{id}.jsonl", "*/{id}"],
            optional_sidecars: &[(".claude/file-history", "{id}"), (".claude/tasks", "{id}")],
        }),
        Agent::Codex => Some(FileHarnessSpec {
            rel_base: ".codex/sessions",
            required_patterns: &["**/*{id}*.jsonl*"],
            optional_sidecars: &[],
        }),
        Agent::Omp => Some(FileHarnessSpec {
            rel_base: ".omp/agent/sessions",
            required_patterns: &["**/*{id}*"],
            optional_sidecars: &[(".omp/agent", "blobs")],
        }),
        Agent::Pi => Some(FileHarnessSpec {
            rel_base: ".pi/agent/sessions",
            required_patterns: &["**/*{id}*"],
            optional_sidecars: &[],
        }),
        Agent::Agy | Agent::Opencode => None,
    }
}

/// Build the shell command to resume `session_id` in `agent`.
///
/// Running inside the user's shell preserves aliases (e.g. `--dangerously-skip-permissions`).
pub fn resume_command(agent: Agent, session_id: &str) -> String {
    let quoted = shell_words::quote(session_id);
    match agent {
        Agent::Agy => format!("agy --conversation {quoted}"),
        Agent::Claude => format!("claude --resume {quoted}"),
        Agent::Codex => format!("codex resume {quoted}"),
        Agent::Omp => format!("omp --resume={quoted}"),
        Agent::Pi => format!("pi --session {quoted}"),
        Agent::Opencode => format!("opencode --session {quoted}"),
    }
}

/// Build the shell resume command from a string agent name (errors if unsupported).
pub fn resume_command_by_name(agent: &str, session_id: &str) -> Result<String> {
    Ok(resume_command(Agent::from_name(agent)?, session_id))
}

#[derive(Debug, Deserialize)]
struct GlobMatch {
    rel: String,
    is_dir: bool,
}

#[derive(Debug, Default, Deserialize)]
struct AgyBackupInfo {
    #[serde(default)]
    stage_dir: Option<String>,
    #[serde(default)]
    uuids: Vec<String>,
    #[serde(default)]
    brains: Vec<String>,
    #[serde(default)]
    annotations: Vec<String>,
    #[serde(default)]
    error: Option<String>,
}

/// RAII cleanup guard ensuring a remote temp directory is always removed on exit.
struct RemoteStageCleanup<'a> {
    ssh: &'a dyn Transport,
    stage_dir: String,
}

impl Drop for RemoteStageCleanup<'_> {
    fn drop(&mut self) {
        let cmd = format!("rm -rf {}", shell_words::quote(&self.stage_dir));
        let _ = self.ssh.run(&cmd, None, false);
    }
}

fn pull_globs(
    ssh: &dyn Transport,
    local_home: &Path,
    rel_base: &str,
    patterns: &[String],
    dry_run: bool,
    required: bool,
) -> Result<usize> {
    let base_arg = format!("~/{rel_base}");
    let mut args: Vec<&str> = Vec::with_capacity(patterns.len() + 1);
    args.push(&base_arg);
    for p in patterns {
        args.push(p.as_str());
    }

    let result = ssh.run_script(RemoteScript::GlobFiles, &args, true)?;
    let matches: Vec<GlobMatch> = serde_json::from_slice(&result.stdout)?;

    if matches.is_empty() && required {
        bail!("No remote session files matched under ~/{rel_base}: {patterns:?}");
    }

    let remote_root = format!("{}/{rel_base}", ssh.remote_home()?);
    let local_root = local_home.join(rel_base);
    for m in &matches {
        ssh.rsync_pull(
            &format!("{remote_root}/{}", m.rel),
            &local_root.join(&m.rel),
            m.is_dir,
            dry_run,
        )?;
    }
    Ok(matches.len())
}

fn pull_agy(
    ssh: &dyn Transport,
    local_home: &Path,
    session_id: &str,
    dry_run: bool,
) -> Result<String> {
    if dry_run {
        return Ok(format!(
            "agy {session_id} (live sqlite backup + brain + annotations)"
        ));
    }

    let result = ssh.run_script(RemoteScript::AgyBackup, &[session_id], false)?;
    let info: AgyBackupInfo = if result.stdout.is_empty() {
        AgyBackupInfo::default()
    } else {
        serde_json::from_slice(&result.stdout).unwrap_or_default()
    };

    let stage_dir = match (&info.error, info.stage_dir.as_deref()) {
        (Some(err), _) => bail!("Remote agy backup failed: {err}"),
        (None, Some(dir)) if !dir.is_empty() => dir.to_string(),
        _ => {
            let stderr = String::from_utf8_lossy(&result.stderr).trim().to_string();
            bail!("Remote agy backup failed: {stderr}");
        }
    };

    let _cleanup = RemoteStageCleanup {
        ssh,
        stage_dir: stage_dir.clone(),
    };

    let remote_base = format!("{}/.gemini/antigravity-cli", ssh.remote_home()?);
    let local_base = local_home.join(".gemini/antigravity-cli");

    for conv_id in &info.uuids {
        let local_db = local_base
            .join("conversations")
            .join(format!("{conv_id}.db"));
        // Clear stale local WAL/SHM sidecars before replacing the DB with a fresh backup.
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", local_db.display()));
            if sidecar.exists() {
                let _ = std::fs::remove_file(&sidecar);
            }
        }
        ssh.rsync_pull(
            &format!("{stage_dir}/{conv_id}.db"),
            &local_db,
            false,
            false,
        )?;
    }

    for conv_id in &info.brains {
        ssh.rsync_pull(
            &format!("{remote_base}/brain/{conv_id}"),
            &local_base.join("brain").join(conv_id),
            true,
            false,
        )?;
    }

    for conv_id in &info.annotations {
        ssh.rsync_pull(
            &format!("{remote_base}/annotations/{conv_id}.pbtxt"),
            &local_base
                .join("annotations")
                .join(format!("{conv_id}.pbtxt")),
            false,
            false,
        )?;
    }

    let subagent_count = info.uuids.len().saturating_sub(1);
    let extra = if subagent_count > 0 {
        format!(" (+{subagent_count} subagents)")
    } else {
        String::new()
    };
    Ok(format!("agy {session_id}{extra}"))
}

fn pull_opencode(
    ssh: &dyn Transport,
    session_id: &str,
    cwd: &str,
    dry_run: bool,
) -> Result<String> {
    if dry_run {
        return Ok(format!("opencode session export {session_id} -> import"));
    }

    let export_cmd = format!(
        "opencode session export --standalone {}",
        shell_words::quote(session_id)
    );
    let exported = ssh.run(&export_cmd, None, false)?;
    if exported.status_code != 0 || String::from_utf8_lossy(&exported.stdout).trim().is_empty() {
        let stderr = String::from_utf8_lossy(&exported.stderr).trim().to_string();
        bail!("Remote opencode export failed: {stderr}");
    }

    let tmp_dir = tempfile::Builder::new()
        .prefix("herdr-opencode-")
        .tempdir()
        .context("failed to create temp dir for opencode export")?;
    let export_file = tmp_dir.path().join(format!("{session_id}.json"));
    std::fs::write(&export_file, &exported.stdout)?;

    let mut import_cmd = Command::new("opencode");
    import_cmd.args(["session", "import", "--standalone"]);
    if !cwd.is_empty() {
        import_cmd.args(["--directory", cwd]);
    }
    import_cmd.arg(&export_file);

    let imported = import_cmd
        .output()
        .context("failed to execute local `opencode`")?;
    if !imported.status.success() {
        let stderr = String::from_utf8_lossy(&imported.stderr).trim().to_string();
        bail!("Local opencode import failed: {stderr}");
    }

    Ok(format!("opencode {session_id} (export -> import)"))
}

fn pull_file_harness(
    ssh: &dyn Transport,
    local_home: &Path,
    agent: Agent,
    session_id: &str,
    dry_run: bool,
) -> Result<String> {
    let spec = file_harness_spec(agent)
        .ok_or_else(|| anyhow!("Not a file-based harness: {}", agent.as_str()))?;
    let remote_prefix = format!("{}/{}/", ssh.remote_home()?, spec.rel_base);

    let item_count = if let Some(rel_path) = session_id.strip_prefix(&remote_prefix) {
        let local_base = local_home.join(spec.rel_base);
        ssh.rsync_pull(session_id, &local_base.join(rel_path), false, dry_run)?;

        // omp keeps an optional sibling directory (`<stem>/`) next to `<stem>.jsonl`.
        if let Some(companion_dir) = rel_path.strip_suffix(".jsonl") {
            pull_globs(
                ssh,
                local_home,
                spec.rel_base,
                &[companion_dir.to_string()],
                dry_run,
                false,
            )?;
        }
        1
    } else {
        let patterns: Vec<String> = spec
            .required_patterns
            .iter()
            .map(|p| p.replace("{id}", session_id))
            .collect();
        pull_globs(ssh, local_home, spec.rel_base, &patterns, dry_run, true)?
    };

    for (sidecar_base, sidecar_pattern) in spec.optional_sidecars {
        let pattern = sidecar_pattern.replace("{id}", session_id);
        pull_globs(ssh, local_home, sidecar_base, &[pattern], dry_run, false)?;
    }

    Ok(format!(
        "{} {session_id} ({item_count} item(s))",
        agent.as_str()
    ))
}

/// Pull one harness session from a remote host into `local_home`.
pub fn pull_session_into(
    ssh: &dyn Transport,
    agent: Agent,
    session_id: &str,
    cwd: &str,
    local_home: &Path,
    dry_run: bool,
) -> Result<(String, String)> {
    let cmd = resume_command(agent, session_id);
    let summary = match agent {
        Agent::Agy => pull_agy(ssh, local_home, session_id, dry_run)?,
        Agent::Opencode => pull_opencode(ssh, session_id, cwd, dry_run)?,
        Agent::Claude | Agent::Codex | Agent::Omp | Agent::Pi => {
            pull_file_harness(ssh, local_home, agent, session_id, dry_run)?
        }
    };
    Ok((cmd, summary))
}

/// Pull one harness session from a remote host into the current user's local storage.
pub fn pull_session(
    ssh: &dyn Transport,
    agent: Agent,
    session_id: &str,
    cwd: &str,
    dry_run: bool,
) -> Result<(String, String)> {
    let local_home = dirs::home_dir().ok_or_else(|| anyhow!("could not determine $HOME"))?;
    pull_session_into(ssh, agent, session_id, cwd, &local_home, dry_run)
}
