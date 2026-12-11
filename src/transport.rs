//! Thin SSH ControlMaster and `rsync` transport helpers for `get-over-herdr`.
//!
//! All SSH commands and `rsync` transfers for a pull share one temporary ControlMaster
//! socket so authentication happens at most once per operation.

use std::cell::OnceCell;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use url::Url;

static NEXT_MUX_ID: AtomicU64 = AtomicU64::new(0);

/// Remote Python helper scripts embedded directly into the binary so `get-over-herdr`
/// has zero runtime data-file dependencies and needs nothing pre-installed on remote hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteScript {
    AgyBackup,
    CheckGitClean,
    ExportLayout,
    GlobFiles,
}

impl RemoteScript {
    /// Return the embedded Python source for this remote helper script.
    pub fn source(self) -> &'static str {
        match self {
            Self::AgyBackup => include_str!("../scripts/remote/agy_backup.py"),
            Self::CheckGitClean => include_str!("../scripts/remote/check_git_clean.py"),
            Self::ExportLayout => include_str!("../scripts/remote/export_layout.py"),
            Self::GlobFiles => include_str!("../scripts/remote/glob_files.py"),
        }
    }
}

/// Captured output from a remote command execution.
#[derive(Debug, Clone)]
pub struct CommandOutput {
    pub status_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Transport abstraction used for SSH execution and `rsync` transfers (mockable in tests).
pub trait Transport {
    /// Run a shell command on the remote host.
    fn run(&self, remote_cmd: &str, input: Option<&[u8]>, check: bool) -> Result<CommandOutput>;

    /// Stream an embedded remote helper script into `python3 -B -` on the remote host.
    fn run_script(
        &self,
        script: RemoteScript,
        args: &[&str],
        check: bool,
    ) -> Result<CommandOutput> {
        let quoted: Vec<String> = args
            .iter()
            .map(|a| shell_words::quote(a).into_owned())
            .collect();
        let remote_cmd = if quoted.is_empty() {
            "python3 -B -".to_string()
        } else {
            format!("python3 -B - {}", quoted.join(" "))
        };
        self.run(&remote_cmd, Some(script.source().as_bytes()), check)
    }

    /// Fetch and cache the remote user's `$HOME` directory path.
    fn remote_home(&self) -> Result<String>;

    /// Pull a remote file or directory locally using `rsync -auz`.
    fn rsync_pull(
        &self,
        remote_path: &str,
        local_path: &Path,
        is_dir: bool,
        dry_run: bool,
    ) -> Result<()>;
}

/// Normalize a Herdr machine target into `(rsync_host, port)`.
///
/// Herdr profiles store targets as either a plain SSH alias (`workbox`, `user@host`)
/// or an `ssh://user@host:port` URI. `rsync` does not accept `ssh://` URLs directly.
pub fn parse_target(raw_target: &str) -> (String, Option<String>) {
    if raw_target.starts_with("ssh://")
        && let Ok(parsed) = Url::parse(raw_target)
    {
        let mut host = parsed.host_str().unwrap_or(raw_target).to_string();
        if !parsed.username().is_empty() {
            host = format!("{}@{host}", parsed.username());
        }
        let port = parsed.port().map(|p| p.to_string());
        return (host, port);
    }
    (raw_target.to_string(), None)
}

/// Multiplexed SSH ControlMaster session that cleans up its control socket on drop.
pub struct SshMux {
    host: String,
    port: Option<String>,
    control_path: String,
    rsync_rsh: String,
    cached_home: OnceCell<String>,
}

impl SshMux {
    /// Prepare a multiplexed SSH transport targeting `target`.
    pub fn new(target: &str) -> Self {
        let (host, port) = parse_target(target);
        let seq = NEXT_MUX_ID.fetch_add(1, Ordering::Relaxed);
        // Keep the Unix socket path short so it stays well under the ~104-byte OS path limit.
        let control_path = format!("/tmp/goh-{}-{seq}.sock", std::process::id());

        let mut rsync_rsh = format!("ssh -o ControlPath={}", shell_words::quote(&control_path));
        if let Some(ref p) = port {
            rsync_rsh.push_str(&format!(" -p {}", shell_words::quote(p)));
        }

        Self {
            host,
            port,
            control_path,
            rsync_rsh,
            cached_home: OnceCell::new(),
        }
    }

    fn base_ssh_command(&self) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-o",
            "ControlMaster=auto",
            "-o",
            &format!("ControlPath={}", self.control_path),
            "-o",
            "ControlPersist=60",
        ]);
        if let Some(ref port) = self.port {
            cmd.args(["-p", port]);
        }
        cmd.arg(&self.host);
        cmd
    }
}

impl Transport for SshMux {
    fn run(&self, remote_cmd: &str, input: Option<&[u8]>, check: bool) -> Result<CommandOutput> {
        let mut cmd = self.base_ssh_command();
        cmd.arg(remote_cmd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if input.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn ssh to {}", self.host))?;

        if let Some(bytes) = input
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(bytes)?;
        }

        let output = child.wait_with_output()?;
        let status_code = output.status.code().unwrap_or(-1);
        if check && !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!("ssh {} failed (exit {status_code}): {stderr}", self.host);
        }

        Ok(CommandOutput {
            status_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn remote_home(&self) -> Result<String> {
        if let Some(home) = self.cached_home.get() {
            return Ok(home.clone());
        }
        let result = self.run(r#"printf "%s" "$HOME""#, None, true)?;
        let home = String::from_utf8_lossy(&result.stdout).trim().to_string();
        let _ = self.cached_home.set(home.clone());
        Ok(home)
    }

    fn rsync_pull(
        &self,
        remote_path: &str,
        local_path: &Path,
        is_dir: bool,
        dry_run: bool,
    ) -> Result<()> {
        let dir_to_create = if is_dir {
            Some(local_path)
        } else {
            local_path.parent()
        };
        if let Some(dir) = dir_to_create {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create directory {}", dir.display()))?;
        }

        let src = if is_dir {
            format!("{}:{}/", self.host, remote_path.trim_end_matches('/'))
        } else {
            format!("{}:{remote_path}", self.host)
        };

        let local_str = local_path.to_string_lossy();
        let dst = if is_dir {
            format!("{}/", local_str.trim_end_matches('/'))
        } else {
            local_str.into_owned()
        };

        let mut cmd = Command::new("rsync");
        cmd.args(["-auz", "-e", &self.rsync_rsh]);
        if dry_run {
            cmd.args(["--dry-run", "--itemize-changes"]);
        }
        cmd.args([&src, &dst]);

        let status = cmd.status().context("failed to execute rsync")?;
        if !status.success() {
            bail!("rsync failed ({src} -> {dst}) with status {status}");
        }
        Ok(())
    }
}

impl Drop for SshMux {
    fn drop(&mut self) {
        // Gracefully close the ControlMaster process and remove the socket file.
        let _ = Command::new("ssh")
            .args([
                "-o",
                &format!("ControlPath={}", self.control_path),
                "-O",
                "exit",
                &self.host,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = std::fs::remove_file(&self.control_path);
    }
}
