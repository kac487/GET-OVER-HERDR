//! Herdr API-native workspace discovery, git cleanliness checks, and layout replay.
//!
//! Drives Herdr strictly through its public CLI and socket RPCs instead of touching `session.json`:
//! - `herdr --machine <label> api snapshot` fetches all workspaces, tabs, panes, and agents in one call.
//! - `layout.export` / `layout.apply` over Herdr's Unix socket replicates exact BSP split trees atomically.
//! - `herdr worktree open` attaches worktree provenance so pulled worktrees nest under their parent repo.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::transport::{RemoteScript, Transport};

fn default_true() -> bool {
    true
}

fn default_session() -> String {
    "default".to_string()
}

fn default_one() -> usize {
    1
}

/// Saved or ad-hoc SSH machine profile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machine {
    #[serde(default)]
    pub id: String,
    pub label: String,
    pub target: String,
    #[serde(default = "default_session")]
    pub session: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub saved: bool,
}

/// Live Herdr session snapshot returned by `herdr api snapshot`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub workspaces: Vec<Workspace>,
    #[serde(default)]
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub panes: Vec<Pane>,
}

/// Workspace entry inside a Herdr snapshot.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Workspace {
    pub workspace_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default = "default_one")]
    pub tab_count: usize,
    #[serde(default = "default_one")]
    pub pane_count: usize,
    #[serde(default)]
    pub agent_status: Option<String>,
    #[serde(default)]
    pub worktree: Option<Worktree>,
}

/// Git worktree provenance attached to a Herdr workspace.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Worktree {
    #[serde(default)]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub checkout_path: Option<String>,
    #[serde(default)]
    pub is_linked_worktree: bool,
}

/// Tab entry inside a Herdr snapshot.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Tab {
    pub tab_id: String,
    pub workspace_id: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// Pane entry inside a Herdr snapshot.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Pane {
    pub pane_id: String,
    pub workspace_id: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub agent_session: Option<AgentSession>,
}

/// Active AI coding agent session reported on a pane.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentSession {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
}

/// Declarative BSP layout tree node returned by `layout.export` and accepted by `layout.apply`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum LayoutNode {
    Pane {
        #[serde(skip_serializing_if = "Option::is_none")]
        pane_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Split {
        direction: String,
        ratio: f64,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

/// Extracted leaf metadata from a `LayoutNode::Pane`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutLeaf {
    pub pane_id: Option<String>,
    pub cwd: Option<String>,
    pub label: Option<String>,
}

impl LayoutNode {
    /// Collect pane leaf nodes from a BSP layout tree in deterministic pre-order.
    ///
    /// Because `layout.apply` preserves tree shape, zipping leaves from the exported tree
    /// and the applied tree maps each remote `pane_id` to its new local `pane_id`.
    pub fn leaves(&self) -> Vec<LayoutLeaf> {
        match self {
            Self::Pane {
                pane_id,
                cwd,
                label,
            } => vec![LayoutLeaf {
                pane_id: pane_id.clone(),
                cwd: cwd.clone(),
                label: label.clone(),
            }],
            Self::Split { first, second, .. } => {
                let mut out = first.leaves();
                out.extend(second.leaves());
                out
            }
        }
    }

    /// Return a copy of an exported layout tree with remote `pane_id`s stripped.
    pub fn strip_pane_ids(&self) -> Self {
        match self {
            Self::Pane { cwd, label, .. } => Self::Pane {
                pane_id: None,
                cwd: cwd.clone(),
                label: label.clone(),
            },
            Self::Split {
                direction,
                ratio,
                first,
                second,
            } => Self::Split {
                direction: direction.clone(),
                ratio: *ratio,
                first: Box::new(first.strip_pane_ids()),
                second: Box::new(second.strip_pane_ids()),
            },
        }
    }
}

/// A git repository with uncommitted working-tree changes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirtyRepo {
    pub path: String,
    pub status: String,
}

/// Resolve the `herdr` binary path, honoring `$HERDR_BIN_PATH`.
pub fn herdr_bin() -> String {
    std::env::var("HERDR_BIN_PATH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "herdr".to_string())
}

/// Invoke the `herdr` CLI (optionally forwarded via `--machine`) and parse JSON output.
pub fn herdr_cli(args: &[&str], machine: Option<&str>) -> Result<Value> {
    let bin = herdr_bin();
    let mut full_args: Vec<&str> = Vec::new();
    if let Some(m) = machine {
        full_args.push("--machine");
        full_args.push(m);
    }
    full_args.extend_from_slice(args);

    let output = Command::new(&bin)
        .args(&full_args)
        .output()
        .with_context(|| format!("failed to run `{bin}`"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let err = if !stderr.is_empty() { stderr } else { stdout };
        bail!("{bin} {}: {err}", full_args.join(" "));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    if stdout.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&stdout).context("failed to parse JSON from herdr CLI")
}

/// Send a single JSON-RPC request to the local Herdr server Unix socket.
fn local_rpc(method: &str, params: Value) -> Result<Value> {
    let socket_path = match std::env::var("HERDR_SOCKET_PATH")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(path) => path,
        None => {
            let status = herdr_cli(&["status", "server", "--json"], None)?;
            status["socket"]
                .as_str()
                .ok_or_else(|| anyhow!("Herdr server status missing `socket` path"))?
                .to_string()
        }
    };

    let request = json!({
        "id": "get-over-herdr",
        "method": method,
        "params": params,
    });

    let mut stream = UnixStream::connect(&socket_path)
        .with_context(|| format!("failed to connect to Herdr socket {socket_path}"))?;
    let payload = format!("{}\n", serde_json::to_string(&request)?);
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;

    let response: Value =
        serde_json::from_str(&line).context("invalid JSON-RPC response from Herdr")?;
    if let Some(err) = response.get("error") {
        bail!("Herdr {method} failed: {err}");
    }
    Ok(response["result"].clone())
}

/// Return all enabled SSH machine profiles saved in Herdr.
pub fn list_machines() -> Result<Vec<Machine>> {
    let raw = herdr_cli(&["machine", "list", "--json"], None)?;
    let machines: Vec<Machine> = serde_json::from_value(raw)?;
    Ok(machines
        .into_iter()
        .filter(|m| m.enabled)
        .map(|mut m| {
            m.saved = true;
            m
        })
        .collect())
}

/// Resolve `selector` against a known list of saved machines, falling back to an ad-hoc SSH target.
pub fn resolve_machine_from(machines: &[Machine], selector: &str, remote_session: &str) -> Machine {
    for machine in machines {
        if selector == machine.label || selector == machine.id || selector == machine.target {
            return machine.clone();
        }
    }
    Machine {
        id: String::new(),
        label: selector.to_string(),
        target: selector.to_string(),
        session: if remote_session.is_empty() {
            "default".to_string()
        } else {
            remote_session.to_string()
        },
        enabled: true,
        saved: false,
    }
}

/// Resolve `selector` to a saved Herdr machine profile, or fall back to an ad-hoc SSH target.
pub fn resolve_machine(selector: &str, remote_session: &str) -> Result<Machine> {
    let machines = list_machines()?;
    Ok(resolve_machine_from(&machines, selector, remote_session))
}

/// Fetch a saved machine's full live session snapshot in one API call.
pub fn remote_snapshot(machine_label: &str) -> Result<Snapshot> {
    let val = herdr_cli(&["api", "snapshot"], Some(machine_label))?;
    serde_json::from_value(val["result"]["snapshot"].clone())
        .context("failed to parse Herdr snapshot")
}

/// Fetch a live session snapshot over plain SSH (works without `herdr machine add`).
pub fn remote_snapshot_ssh(ssh: &dyn Transport, remote_session: &str) -> Result<Snapshot> {
    let sess = if remote_session.is_empty() {
        "default"
    } else {
        remote_session
    };
    let cmd = format!("herdr --session {} api snapshot", shell_words::quote(sess));
    let res = ssh.run(&cmd, None, false)?;
    let stdout = String::from_utf8_lossy(&res.stdout);
    if res.status_code != 0 || stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&res.stderr).trim().to_string();
        let err = if !stderr.is_empty() {
            stderr
        } else {
            stdout.trim().to_string()
        };
        bail!("Remote `herdr api snapshot` failed: {err}");
    }
    let val: Value = serde_json::from_str(&stdout)?;
    serde_json::from_value(val["result"]["snapshot"].clone())
        .context("failed to parse remote Herdr snapshot")
}

/// Close `workspace_id` on a saved Herdr machine or ad-hoc SSH host.
pub fn close_remote_workspace(
    machine: &Machine,
    workspace_id: &str,
    ssh: Option<&dyn Transport>,
) -> Result<()> {
    if machine.saved {
        herdr_cli(&["workspace", "close", workspace_id], Some(&machine.label))?;
        return Ok(());
    }
    let ssh = ssh
        .ok_or_else(|| anyhow!("SSH transport required to close a workspace on an unsaved host"))?;
    let sess = if machine.session.is_empty() {
        "default"
    } else {
        &machine.session
    };
    let cmd = format!(
        "herdr --session {} workspace close {}",
        shell_words::quote(sess),
        shell_words::quote(workspace_id),
    );
    let res = ssh.run(&cmd, None, false)?;
    if res.status_code != 0 {
        let stderr = String::from_utf8_lossy(&res.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&res.stdout).trim().to_string();
        let err = if !stderr.is_empty() { stderr } else { stdout };
        bail!("Remote `herdr workspace close` failed: {err}");
    }
    Ok(())
}

/// Export each remote tab's declarative BSP layout tree via `layout.export`.
pub fn export_tab_layouts(
    ssh: &dyn Transport,
    remote_session: &str,
    tab_ids: &[String],
) -> Result<HashMap<String, LayoutNode>> {
    let sess = if remote_session.is_empty() {
        "default"
    } else {
        remote_session
    };
    let mut args: Vec<&str> = Vec::with_capacity(tab_ids.len() + 1);
    args.push(sess);
    for id in tab_ids {
        args.push(id.as_str());
    }

    let result = ssh.run_script(RemoteScript::ExportLayout, &args, true)?;
    let stdout = String::from_utf8_lossy(&result.stdout);
    if stdout.trim().is_empty() {
        return Ok(HashMap::new());
    }
    serde_json::from_str(&stdout).context("failed to parse exported tab layouts")
}

/// Check git working-tree cleanliness for all git repos referenced by `cwds`.
///
/// Non-git directories are skipped cleanly. Runs `git` natively when local (`ssh` is `None`).
pub fn dirty_git_dirs(cwds: &[String], ssh: Option<&dyn Transport>) -> Result<Vec<DirtyRepo>> {
    let unique_dirs: Vec<String> = cwds
        .iter()
        .filter(|c| !c.is_empty())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique_dirs.is_empty() {
        return Ok(Vec::new());
    }

    if let Some(ssh) = ssh {
        let arg_refs: Vec<&str> = unique_dirs.iter().map(String::as_str).collect();
        let result = ssh.run_script(RemoteScript::CheckGitClean, &arg_refs, true)?;
        let dirty: Vec<DirtyRepo> = serde_json::from_slice(&result.stdout)?;
        return Ok(dirty);
    }

    let mut checked_roots = HashSet::new();
    let mut dirty_repos = Vec::new();
    for dir in &unique_dirs {
        if !Path::new(dir).is_dir() {
            continue;
        }
        let top = Command::new("git")
            .args(["-C", dir, "rev-parse", "--show-toplevel"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .context("failed to execute git rev-parse")?;
        if !top.status.success() {
            continue;
        }
        let repo_top = String::from_utf8_lossy(&top.stdout).trim().to_string();
        if !checked_roots.insert(repo_top.clone()) {
            continue;
        }

        let status = Command::new("git")
            .args(["-C", &repo_top, "status", "--porcelain"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .context("failed to execute git status")?;
        let status_output = String::from_utf8_lossy(&status.stdout).trim().to_string();
        if !status_output.is_empty() {
            dirty_repos.push(DirtyRepo {
                path: repo_top,
                status: status_output,
            });
        }
    }

    Ok(dirty_repos)
}

/// Determine whether `workspace` belongs to a git worktree so Herdr nests it properly.
///
/// Prefers Herdr's remote `worktree` metadata; falls back to `git rev-parse` locally so
/// linked worktrees still nest under their parent repo even if ungrouped remotely.
pub fn detect_worktree(workspace: &Workspace, cwd: &str) -> Option<(String, String)> {
    if let Some(ref wt) = workspace.worktree
        && let (Some(repo_root), Some(checkout_path)) = (&wt.repo_root, &wt.checkout_path)
        && !repo_root.is_empty()
        && !checkout_path.is_empty()
        && Path::new(repo_root).is_dir()
    {
        return Some((repo_root.clone(), checkout_path.clone()));
    }

    let proc = Command::new("git")
        .args([
            "-C",
            cwd,
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !proc.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&proc.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    if lines.len() == 2 && lines[0].ends_with("/.git") {
        let repo_root = Path::new(lines[0]).parent()?.to_string_lossy().into_owned();
        let toplevel = lines[1].to_string();
        if repo_root != toplevel {
            return Some((repo_root, toplevel));
        }
    }
    None
}

/// Recreate `workspace`, its tabs, split layouts, and resumed agents locally via Herdr's API.
pub fn replay_workspace(
    workspace: &Workspace,
    tabs: &[&Tab],
    layouts_by_tab: &HashMap<String, LayoutNode>,
    resume_cmds: &HashMap<String, String>,
) -> Result<String> {
    let first_tab = tabs
        .first()
        .ok_or_else(|| anyhow!("workspace has no tabs to replay"))?;
    let first_root = layouts_by_tab
        .get(&first_tab.tab_id)
        .ok_or_else(|| anyhow!("missing exported layout for tab {}", first_tab.tab_id))?;
    let first_leaf = first_root
        .leaves()
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("exported layout for tab {} has no panes", first_tab.tab_id))?;
    let first_cwd = first_leaf.cwd.as_deref().unwrap_or("");

    // Use `worktree open` for git worktrees so Herdr attaches worktree metadata and nests it
    // under the parent repo in the sidebar; `workspace create` alone creates an ungrouped item.
    let mut create_args: Vec<String> =
        if let Some((repo_root, checkout_path)) = detect_worktree(workspace, first_cwd) {
            vec![
                "worktree".into(),
                "open".into(),
                "--cwd".into(),
                repo_root,
                "--path".into(),
                checkout_path,
                "--focus".into(),
            ]
        } else {
            vec![
                "workspace".into(),
                "create".into(),
                "--cwd".into(),
                first_cwd.into(),
                "--focus".into(),
            ]
        };

    if let Some(ref label) = workspace.label
        && !label.is_empty()
    {
        create_args.push("--label".into());
        create_args.push(label.clone());
    }

    let arg_refs: Vec<&str> = create_args.iter().map(String::as_str).collect();
    let created = herdr_cli(&arg_refs, None)?["result"].clone();
    let local_ws_id = created["workspace"]["workspace_id"]
        .as_str()
        .ok_or_else(|| anyhow!("Herdr response missing workspace_id"))?
        .to_string();
    let initial_tab_id = created["tab"]["tab_id"]
        .as_str()
        .ok_or_else(|| anyhow!("Herdr response missing tab_id"))?
        .to_string();
    let already_open = created["already_open"].as_bool().unwrap_or(false);

    // Replay every tab declaratively with `layout.apply` and map remote -> local pane IDs.
    let mut remote_to_local_pane: HashMap<String, String> = HashMap::new();
    for (idx, tab) in tabs.iter().enumerate() {
        let remote_root = layouts_by_tab
            .get(&tab.tab_id)
            .ok_or_else(|| anyhow!("missing exported layout for tab {}", tab.tab_id))?;

        let mut params = serde_json::Map::new();
        params.insert(
            "root".into(),
            serde_json::to_value(remote_root.strip_pane_ids())?,
        );
        params.insert("focus".into(), Value::Bool(idx == 0));

        if let Some(ref label) = tab.label
            && !label.is_empty()
        {
            params.insert("tab_label".into(), Value::String(label.clone()));
        }

        // Replace the empty starter tab on a newly created workspace; if the worktree workspace
        // was already open locally, append new tabs instead of clobbering its existing first tab.
        if idx == 0 && !already_open {
            params.insert("tab_id".into(), Value::String(initial_tab_id.clone()));
        } else {
            params.insert("workspace_id".into(), Value::String(local_ws_id.clone()));
        }

        let applied = local_rpc("layout.apply", Value::Object(params))?;
        let applied_root: LayoutNode = serde_json::from_value(applied["layout"]["root"].clone())?;

        for (old_leaf, new_leaf) in remote_root.leaves().into_iter().zip(applied_root.leaves()) {
            if let (Some(old_id), Some(new_id)) = (old_leaf.pane_id, new_leaf.pane_id) {
                remote_to_local_pane.insert(old_id, new_id);
            }
        }
    }

    // Wait briefly for fresh interactive shells to initialize before queueing resume commands.
    if !resume_cmds.is_empty() {
        thread::sleep(Duration::from_millis(350));
        for (remote_pane_id, cmd) in resume_cmds {
            if let Some(local_pane_id) = remote_to_local_pane.get(remote_pane_id) {
                herdr_cli(&["pane", "run", local_pane_id, cmd], None)?;
            }
        }
    }

    Ok(local_ws_id)
}
