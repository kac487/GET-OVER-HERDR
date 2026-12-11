//! CLI and interactive `fzf` popup entrypoint for `get-over-herdr`.

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anstyle::{AnsiColor, Style};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};

use crate::install::{DEFAULT_KEY, DEFAULT_REPO, run_install, run_uninstall};
use crate::sessions::{Agent, pull_session};
use crate::transport::{SshMux, Transport};
use crate::workspace::{
    DirtyRepo, Machine, Snapshot, close_remote_workspace, dirty_git_dirs, export_tab_layouts,
    list_machines, remote_snapshot, remote_snapshot_ssh, replay_workspace, resolve_machine,
};

#[derive(Debug, Parser)]
#[command(
    name = "get-over-herdr",
    version,
    about = "GET OVER HERE! Pull remote Herdr workspaces and harness sessions to Local."
)]
struct Cli {
    /// Pause on error before closing a Herdr popup
    #[arg(long)]
    popup: bool,

    /// Query a specific SSH host directly (no `herdr machine add` required)
    #[arg(long)]
    host: Option<String>,

    /// Remote Herdr session name for unsaved SSH hosts
    #[arg(long, default_value = "default")]
    remote_session: String,

    /// Allow pulling even with uncommitted git changes
    #[arg(long)]
    allow_dirty: bool,

    /// Preview without syncing or creating panes
    #[arg(short = 'n', long)]
    dry_run: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Pull one remote workspace
    Workspace {
        /// Saved Herdr machine label/ID or any raw SSH host
        machine: String,
        /// Remote workspace ID (e.g. w48)
        workspace_id: String,
        /// Remote Herdr session name if host is not saved in Herdr
        #[arg(long, default_value = "default")]
        remote_session: String,
        /// Close remote workspace after pulling locally
        #[arg(long = "move")]
        move_ws: bool,
        /// Allow pulling with uncommitted git changes
        #[arg(long)]
        allow_dirty: bool,
        /// Preview only
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Pull one harness session standalone
    Session {
        /// SSH host or ssh:// target
        host: String,
        /// Coding agent harness
        agent: Agent,
        /// Native session UUID or file path
        session_id: String,
        /// Optional working directory (used by opencode import)
        #[arg(long, default_value = "")]
        cwd: String,
        /// Preview only
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Install the Herdr plugin and bind the default shortcut if unmapped
    Install {
        /// Keybinding chord to add if unmapped
        #[arg(long, default_value = DEFAULT_KEY)]
        key: String,
        /// Path to Herdr config.toml (default: $HERDR_CONFIG_PATH or ~/.config/herdr/config.toml)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Only configure config.toml (skip `herdr plugin install`)
        #[arg(long)]
        keybind_only: bool,
    },
    /// Remove the get-over-herdr keybinding from config.toml and uninstall the Herdr plugin
    Uninstall {
        /// Path to Herdr config.toml (default: $HERDR_CONFIG_PATH or ~/.config/herdr/config.toml)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Only remove the config.toml keybinding (keep plugin installed)
        #[arg(long)]
        keybind_only: bool,
    },
}

/// Render the Scorpion chain-kunai + `GET OVER HERDR!` ASCII banner for the popup modal.
pub fn modal_banner(use_color: bool) -> String {
    let style = |color: AnsiColor, bold: bool| -> Style {
        if !use_color {
            return Style::new();
        }
        let s = Style::new().fg_color(Some(color.into()));
        if bold { s.bold() } else { s }
    };

    let y = style(AnsiColor::BrightYellow, true);
    let o = style(AnsiColor::Yellow, true);
    let r = style(AnsiColor::BrightRed, true);
    let d = style(AnsiColor::BrightBlack, false);
    let s = style(AnsiColor::White, false);
    let w = style(AnsiColor::BrightWhite, true);

    let pad = " ".repeat(39);
    [
        format!("  {y}█▀▀ █▀▀ ▀█▀  █▀█ █ █ █▀▀ █▀█  {r}█ █ █▀▀ █▀█ █▀▄ █▀█ █{r:#}"),
        format!("  {o}█▄█ ██▄  █   █▄█ ▀▄▀ ██▄ █▀▄  {r}█▀█ ██▄ █▀▄ █▄▀ █▀▄ ▄{r:#}"),
        format!("{pad}{w}╱▀▀╲_{w:#}"),
        format!("  {d}─○═○═○═○═○═○═○═○═○═○═○═○═○═○═{s}(○){o}╞≡≡≡╡{w}══════▶{r}»{r:#}"),
        format!("{pad}{w}╲▄▄╱‾{w:#}"),
    ]
    .join("\n")
}

fn use_color() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

fn short_path(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy();
        let prefix = format!("{home_str}/");
        if let Some(rest) = path.strip_prefix(&prefix) {
            return format!("~/{rest}");
        }
    }
    path.to_string()
}

fn format_dirty_error(side_label: &str, dirty_repos: &[DirtyRepo]) -> String {
    let mut lines = vec![format!(
        "Working tree is not clean on {side_label} (commit or stash changes, or pass --allow-dirty):"
    )];
    for repo in dirty_repos {
        let status_lines: Vec<&str> = repo.status.lines().collect();
        let mut preview: String = status_lines
            .iter()
            .take(8)
            .map(|l| format!("    {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        if status_lines.len() > 8 {
            preview.push_str(&format!("\n    ... (+{} more)", status_lines.len() - 8));
        }
        lines.push(format!("  - {}\n{preview}", short_path(&repo.path)));
    }
    lines.join("\n")
}

fn pull_workspace(
    machine: &Machine,
    snapshot: &Snapshot,
    workspace_id: &str,
    move_ws: bool,
    dry_run: bool,
    allow_dirty: bool,
) -> Result<()> {
    let workspace = snapshot
        .workspaces
        .iter()
        .find(|ws| ws.workspace_id == workspace_id)
        .ok_or_else(|| anyhow!("Workspace '{workspace_id}' not found on {}", machine.label))?;

    let tabs: Vec<_> = snapshot
        .tabs
        .iter()
        .filter(|t| t.workspace_id == workspace_id)
        .collect();
    let panes: Vec<_> = snapshot
        .panes
        .iter()
        .filter(|p| p.workspace_id == workspace_id)
        .collect();
    let pane_cwds: Vec<String> = panes
        .iter()
        .filter_map(|p| p.cwd.as_deref())
        .filter(|c| !c.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let ws_label = workspace
        .label
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(workspace_id);

    // Guard 1: every pane directory must already exist locally before syncing anything.
    let missing_dirs: Vec<String> = pane_cwds
        .iter()
        .filter(|cwd| !Path::new(cwd).is_dir())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !missing_dirs.is_empty() {
        let hint = match workspace.worktree.as_ref() {
            Some(wt) if wt.is_linked_worktree => {
                let root = wt.repo_root.as_deref().unwrap_or("");
                format!("Check out worktree (repo: {})", short_path(root))
            }
            _ => "Create/clone locally".to_string(),
        };
        let formatted_dirs = missing_dirs
            .iter()
            .map(|p| format!("  - {p}"))
            .collect::<Vec<_>>()
            .join("\n");
        bail!(
            "Missing local directories for [{}] {ws_label}:\n\
             {formatted_dirs}\n\
             {hint}, then re-run get-over-herdr.",
            machine.label
        );
    }

    // Guard 2: local git working trees must be clean (fast, no network).
    if !allow_dirty {
        let local_dirty = dirty_git_dirs(&pane_cwds, None)?;
        if !local_dirty.is_empty() {
            bail!("{}", format_dirty_error("local", &local_dirty));
        }
    }

    let ssh = SshMux::new(&machine.target);

    // Verify remote host has `python3` and `rsync` before attempting transfers.
    let remote_check = ssh.run(
        r#"for tool in python3 rsync; do command -v "$tool" >/dev/null 2>&1 || echo "$tool"; done"#,
        None,
        false,
    )?;
    let missing_remote: Vec<String> = String::from_utf8_lossy(&remote_check.stdout)
        .split_whitespace()
        .map(ToOwned::to_owned)
        .collect();
    if !missing_remote.is_empty() {
        bail!(
            "Remote machine '{}' is missing required tool(s): {}",
            machine.label,
            missing_remote.join(", ")
        );
    }

    let local_home = dirs::home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let remote_home = ssh.remote_home()?;
    if local_home != remote_home {
        eprintln!(
            "Warning: $HOME differs (local={local_home}, {}={remote_home}); \
             sessions with embedded paths may need a matching symlink.",
            machine.label
        );
    }

    // Guard 3: remote git working trees must be clean so the resumed agent matches git HEAD.
    if !allow_dirty {
        let remote_dirty = dirty_git_dirs(&pane_cwds, Some(&ssh))?;
        if !remote_dirty.is_empty() {
            bail!("{}", format_dirty_error(&machine.label, &remote_dirty));
        }
    }

    // Layer 1: sync every active agent session in this workspace.
    let mut resume_cmds: HashMap<String, String> = HashMap::new();
    for pane in &panes {
        if let Some(ref session) = pane.agent_session
            && let (Some(agent_name), Some(session_id)) = (&session.agent, &session.value)
            && !agent_name.is_empty()
            && !session_id.is_empty()
        {
            let agent = Agent::from_name(agent_name)?;
            let cwd = pane.cwd.as_deref().unwrap_or("");
            let (cmd, summary) = pull_session(&ssh, agent, session_id, cwd, dry_run)?;
            resume_cmds.insert(pane.pane_id.clone(), cmd);
            let tag = if dry_run { "[dry-run] " } else { "" };
            println!("  {tag}synced {summary}");
        }
    }

    if dry_run {
        println!(
            "[dry-run] would replay '{ws_label}' ({}t/{}p, {} agent(s))",
            tabs.len(),
            panes.len(),
            resume_cmds.len()
        );
        return Ok(());
    }

    // Export exact split layouts for each tab while the SSH mux socket is open.
    let tab_ids: Vec<String> = tabs.iter().map(|t| t.tab_id.clone()).collect();
    let layouts = export_tab_layouts(&ssh, &machine.session, &tab_ids)?;

    // Layer 2: replay workspace, tabs, split geometry, and resumed agents locally.
    let local_ws_id = replay_workspace(workspace, &tabs, &layouts, &resume_cmds)?;
    println!(
        "Created local workspace {local_ws_id} '{ws_label}' ({}t/{}p, {} agent(s)).",
        tabs.len(),
        panes.len(),
        resume_cmds.len()
    );

    // Only close the remote workspace after the local replay has succeeded.
    if move_ws {
        close_remote_workspace(machine, workspace_id, Some(&ssh))?;
        println!(
            "Closed remote workspace {workspace_id} on {}.",
            machine.label
        );
    }

    Ok(())
}

fn prompt_line(prompt: &str) -> String {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut buf = String::new();
    match io::stdin().read_line(&mut buf) {
        Ok(0) | Err(_) => String::new(),
        Ok(_) => buf.trim().to_string(),
    }
}

fn fetch_snapshot(machine: &Machine) -> Result<Snapshot> {
    if machine.saved {
        remote_snapshot(&machine.label)
    } else {
        let ssh = SshMux::new(&machine.target);
        remote_snapshot_ssh(&ssh, &machine.session)
    }
}

fn pick_interactive(
    dry_run: bool,
    allow_dirty: bool,
    host: Option<&str>,
    remote_session: &str,
    popup: bool,
) -> Result<()> {
    let color = use_color();
    let banner = modal_banner(color);
    let mut banner_printed = false;
    if popup {
        println!("{banner}\n");
        banner_printed = true;
    }

    let machines = if let Some(h) = host {
        vec![resolve_machine(h, remote_session)?]
    } else {
        let saved = list_machines()?;
        if saved.is_empty() {
            if !banner_printed {
                println!("{banner}\n");
                banner_printed = true;
            }
            println!(
                "No saved Herdr machines (tip: `herdr machine add <host>` saves machines permanently)."
            );
            let typed_host = prompt_line("SSH host to pull from (empty to cancel): ");
            if typed_host.is_empty() {
                return Ok(());
            }
            vec![resolve_machine(&typed_host, remote_session)?]
        } else {
            saved
        }
    };

    struct Choice {
        display: String,
        machine: Machine,
        snapshot: Snapshot,
        workspace_id: String,
    }

    let mut choices: Vec<Choice> = Vec::new();
    let mut skipped_machines = 0usize;

    for machine in machines {
        let snapshot = match fetch_snapshot(&machine) {
            Ok(snap) => snap,
            Err(_) => {
                skipped_machines += 1;
                continue;
            }
        };

        for ws in &snapshot.workspaces {
            let label = ws
                .label
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&ws.workspace_id);
            let agent_status = ws.agent_status.as_deref().unwrap_or("");
            let tag = format!("({}t/{}p, {agent_status})", ws.tab_count, ws.pane_count);
            let checkout = short_path(
                ws.worktree
                    .as_ref()
                    .and_then(|w| w.checkout_path.as_deref())
                    .unwrap_or(""),
            );
            let display = format!("[{}]  {label:<30}  {tag:<20}  {checkout}", machine.label);
            choices.push(Choice {
                display,
                machine: machine.clone(),
                snapshot: snapshot.clone(),
                workspace_id: ws.workspace_id.clone(),
            });
        }
    }

    if choices.is_empty() {
        bail!("No reachable remote workspaces ({skipped_machines} machine(s) unreachable).");
    }

    let (selected_idx, move_ws) = if which::which("fzf").is_ok() {
        let mut controls =
            "Enter: copy to Local  |  Ctrl-X: move (copy + close remote)  |  Esc: cancel"
                .to_string();
        if skipped_machines > 0 {
            controls.push_str(&format!("  ({skipped_machines} offline skipped)"));
        }
        let header = format!("{banner}\n{controls}");

        let fzf_input: String = choices
            .iter()
            .enumerate()
            .map(|(idx, c)| format!("{idx}\t{}", c.display))
            .collect::<Vec<_>>()
            .join("\n");

        let mut child = Command::new("fzf")
            .args([
                "--ansi",
                "--with-nth=2..",
                "--delimiter=\t",
                "--layout=reverse",
                "--border",
                "--header-first",
                &format!("--header={header}"),
                "--expect=ctrl-x",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("failed to spawn fzf")?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(fzf_input.as_bytes());
        }

        let output = child.wait_with_output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        if !output.status.success() || lines.len() < 2 {
            return Ok(());
        }

        let pressed_key = lines[0].trim();
        let idx_str = lines[1].split('\t').next().unwrap_or("");
        let idx: usize = idx_str
            .parse()
            .with_context(|| format!("invalid fzf selection index: {idx_str}"))?;
        (idx, pressed_key == "ctrl-x")
    } else {
        if !banner_printed {
            println!("{banner}\n");
        }
        for (idx, choice) in choices.iter().enumerate() {
            println!("  {:2}) {}", idx + 1, choice.display);
        }
        let raw = prompt_line("Select workspace number (empty to cancel): ");
        if raw.is_empty() {
            return Ok(());
        }
        let one_based: usize = raw
            .parse()
            .map_err(|_| anyhow!("Selection out of range: {raw}"))?;
        if one_based == 0 || one_based > choices.len() {
            bail!("Selection out of range: {raw}");
        }
        (one_based - 1, false)
    };

    let selected = &choices[selected_idx];
    pull_workspace(
        &selected.machine,
        &selected.snapshot,
        &selected.workspace_id,
        move_ws,
        dry_run,
        allow_dirty,
    )
}

/// Run the CLI and return the process exit code.
pub fn run() -> i32 {
    let cli = Cli::parse();
    let popup = cli.popup;

    let result: Result<i32> = match cli.command {
        Some(Commands::Workspace {
            machine,
            workspace_id,
            remote_session,
            move_ws,
            allow_dirty,
            dry_run,
        }) => (|| {
            let resolved = resolve_machine(&machine, &remote_session)?;
            let snapshot = fetch_snapshot(&resolved)?;
            pull_workspace(
                &resolved,
                &snapshot,
                &workspace_id,
                move_ws,
                dry_run,
                allow_dirty,
            )?;
            Ok(0)
        })(),
        Some(Commands::Session {
            host,
            agent,
            session_id,
            cwd,
            dry_run,
        }) => (|| {
            let ssh = SshMux::new(&host);
            let (cmd, summary) = pull_session(&ssh, agent, &session_id, &cwd, dry_run)?;
            println!("Synced {summary}\nResume: {cmd}");
            Ok(0)
        })(),
        Some(Commands::Install {
            key,
            config,
            keybind_only,
        }) => Ok(run_install(
            &key,
            config.as_deref(),
            keybind_only,
            DEFAULT_REPO,
        )),
        Some(Commands::Uninstall {
            config,
            keybind_only,
        }) => Ok(run_uninstall(
            config.as_deref(),
            keybind_only,
            "get-over-herdr",
        )),
        None => pick_interactive(
            cli.dry_run,
            cli.allow_dirty,
            cli.host.as_deref(),
            &cli.remote_session,
            popup,
        )
        .map(|()| 0),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("\nError: {err:#}");
            // In a Herdr popup, the modal closes immediately on exit; pause so errors stay readable.
            if popup {
                let _ = prompt_line("\nPress Enter to close...");
            }
            1
        }
    }
}
