//! Idempotent Herdr plugin and keybinding installer for `get-over-herdr`.
//!
//! Maps `prefix+shift+p` to `get-over-herdr.pull` in Herdr's `config.toml` only when:
//! - `GET_OVER_HERDR_NO_KEYBIND` is not set to a truthy value (`1`, `true`, `yes`),
//! - `get-over-herdr.pull` is not already bound in `config.toml`, and
//! - the target keybinding is not already used by another `[keys]` or `[[keys.command]]` entry.
//!
//! Existing comments and formatting in `config.toml` are preserved via `toml_edit`.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Value};

use crate::workspace::herdr_bin;

pub const DEFAULT_KEY: &str = "prefix+shift+p";
pub const DEFAULT_COMMAND: &str = "get-over-herdr.pull";
pub const DEFAULT_DESCRIPTION: &str = "GET OVER HERDR! Pull remote workspace to Local";
pub const DEFAULT_REPO: &str = "kac487/GET-OVER-HERDR";

pub const REQUIRED_TOOLS: &[&str] = &["ssh", "rsync", "git"];
pub const OPTIONAL_TOOLS: &[&str] = &["fzf"];

/// Outcome of an `ensure_keybinding` or `remove_keybinding` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeybindStatus {
    Added,
    AlreadyBound,
    KeyConflict,
    OptedOut,
    Unwritable,
    Removed,
    NotFound,
}

/// Return a platform-appropriate package-manager hint for installing `packages`.
pub fn install_hint(packages: &[String]) -> String {
    let pkgs = packages.join(" ");
    if cfg!(target_os = "macos") {
        return format!("brew install {pkgs}");
    }
    for (mgr, prefix) in [
        ("apt-get", "sudo apt install -y"),
        ("dnf", "sudo dnf install -y"),
        ("pacman", "sudo pacman -S"),
        ("apk", "sudo apk add"),
    ] {
        if which::which(mgr).is_ok() {
            return format!("{prefix} {pkgs}");
        }
    }
    format!("install via your package manager: {pkgs}")
}

/// Verify required and optional runtime prerequisites exist on `PATH` using a custom lookup function.
pub fn check_prereqs_with<F>(mut has_tool: F) -> (Vec<String>, Vec<String>)
where
    F: FnMut(&str) -> bool,
{
    let missing_required = REQUIRED_TOOLS
        .iter()
        .filter(|&&tool| !has_tool(tool))
        .map(|&t| t.to_string())
        .collect();
    let missing_optional = OPTIONAL_TOOLS
        .iter()
        .filter(|&&tool| !has_tool(tool))
        .map(|&t| t.to_string())
        .collect();
    (missing_required, missing_optional)
}

/// Verify required and optional runtime prerequisites exist on `PATH`.
pub fn check_prereqs() -> (Vec<String>, Vec<String>) {
    check_prereqs_with(|tool| which::which(tool).is_ok())
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    if path == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    PathBuf::from(path)
}

/// Resolve Herdr's `config.toml` path, honoring `override_path` and `HERDR_CONFIG_PATH`.
pub fn resolve_config_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return expand_tilde(&p.to_string_lossy());
    }
    if let Ok(env_path) = std::env::var("HERDR_CONFIG_PATH")
        && !env_path.is_empty()
    {
        return expand_tilde(&env_path);
    }
    expand_tilde("~/.config/herdr/config.toml")
}

fn collect_binding_value(item: &Item, bound_keys: &mut HashSet<String>) {
    if let Some(val) = item.as_value() {
        match val {
            Value::String(s) => {
                let trimmed = s.value().trim();
                if !trimmed.is_empty() {
                    bound_keys.insert(trimmed.to_lowercase());
                }
            }
            Value::Array(arr) => {
                for elem in arr.iter() {
                    if let Value::String(s) = elem {
                        let trimmed = s.value().trim();
                        if !trimmed.is_empty() {
                            bound_keys.insert(trimmed.to_lowercase());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_keys_and_commands(doc: &DocumentMut) -> (HashSet<String>, HashSet<String>) {
    let mut bound_keys = HashSet::new();
    let mut bound_commands = HashSet::new();

    if let Some(keys_table) = doc.get("keys").and_then(Item::as_table_like) {
        for (name, item) in keys_table.iter() {
            if name == "command" {
                if let Some(arr) = item.as_array_of_tables() {
                    for entry in arr.iter() {
                        if let Some(key_item) = entry.get("key") {
                            collect_binding_value(key_item, &mut bound_keys);
                        }
                        if let Some(cmd) = entry.get("command").and_then(Item::as_str) {
                            let trimmed = cmd.trim();
                            if !trimmed.is_empty() {
                                bound_commands.insert(trimmed.to_string());
                            }
                        }
                    }
                }
            } else if name != "indexed" {
                collect_binding_value(item, &mut bound_keys);
            }
        }
    }

    (bound_keys, bound_commands)
}

fn format_keybind_block(key: &str, command: &str, description: &str) -> String {
    format!(
        "\n[[keys.command]]\n\
         key = {key:?}\n\
         type = \"plugin_action\"\n\
         command = {command:?}\n\
         description = {description:?}\n"
    )
}

fn env_no_keybind() -> bool {
    std::env::var("GET_OVER_HERDR_NO_KEYBIND")
        .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Append a `[[keys.command]]` binding to Herdr's `config.toml` if unmapped.
///
/// Never overwrites existing bindings and never raises on read-only configs (e.g. Nix)
/// so `herdr plugin install`'s `[[build]]` hook cannot abort installation.
pub fn ensure_keybinding_with_opts(
    config_path: Option<&Path>,
    key: &str,
    command: &str,
    description: &str,
    no_keybind: bool,
) -> (KeybindStatus, String) {
    if no_keybind {
        return (
            KeybindStatus::OptedOut,
            "Skipped keybinding setup (GET_OVER_HERDR_NO_KEYBIND is set).".to_string(),
        );
    }

    let path = resolve_config_path(config_path);
    let mut existing = String::new();
    if path.is_file() {
        existing = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(exc) => {
                return (
                    KeybindStatus::Unwritable,
                    format!(
                        "Could not read {} ({exc}); add the keybinding manually.",
                        path.display()
                    ),
                );
            }
        };

        let doc = match existing.parse::<DocumentMut>() {
            Ok(d) => d,
            Err(exc) => {
                return (
                    KeybindStatus::Unwritable,
                    format!(
                        "Could not parse {} ({exc}); add the keybinding manually.",
                        path.display()
                    ),
                );
            }
        };

        let (bound_keys, bound_commands) = extract_keys_and_commands(&doc);
        if bound_commands.contains(command) {
            return (
                KeybindStatus::AlreadyBound,
                format!("Action `{command}` is already bound in {}.", path.display()),
            );
        }

        if bound_keys.contains(&key.trim().to_lowercase()) {
            let snippet = format_keybind_block("<your-key>", command, description);
            return (
                KeybindStatus::KeyConflict,
                format!(
                    "Key `{key}` is already bound in {}; left untouched.\n\
                     To bind another key, add to {}:\n\n{}",
                    path.display(),
                    path.display(),
                    snippet.trim()
                ),
            );
        }
    }

    let block = format_keybind_block(key, command, description);
    let to_write = if existing.is_empty() {
        block.trim_start_matches('\n').to_string()
    } else if existing.ends_with('\n') {
        block.clone()
    } else {
        format!("\n{block}")
    };

    let write_res = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut handle = OpenOptions::new().create(true).append(true).open(&path)?;
        handle.write_all(to_write.as_bytes())
    })();

    if let Err(exc) = write_res {
        return (
            KeybindStatus::Unwritable,
            format!(
                "Could not write {} ({exc}). Add manually:\n\n{}",
                path.display(),
                block.trim()
            ),
        );
    }

    (
        KeybindStatus::Added,
        format!("Bound `{key}` -> `{command}` in {}.", path.display()),
    )
}

/// Convenience wrapper reading `GET_OVER_HERDR_NO_KEYBIND` from the environment.
pub fn ensure_keybinding(config_path: Option<&Path>, key: &str) -> (KeybindStatus, String) {
    ensure_keybinding_with_opts(
        config_path,
        key,
        DEFAULT_COMMAND,
        DEFAULT_DESCRIPTION,
        env_no_keybind(),
    )
}

/// Remove any `[[keys.command]]` block bound to `command` from Herdr's `config.toml`.
///
/// Uses `toml_edit` so all other keybindings, sections, and comments stay intact.
pub fn remove_keybinding(config_path: Option<&Path>, command: &str) -> (KeybindStatus, String) {
    let path = resolve_config_path(config_path);
    if !path.is_file() {
        return (
            KeybindStatus::NotFound,
            format!("No config file at {}.", path.display()),
        );
    }

    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(exc) => {
            return (
                KeybindStatus::Unwritable,
                format!(
                    "Could not read {} ({exc}); remove the keybinding manually.",
                    path.display()
                ),
            );
        }
    };

    let mut doc = match raw.parse::<DocumentMut>() {
        Ok(d) => d,
        Err(exc) => {
            return (
                KeybindStatus::Unwritable,
                format!(
                    "Could not parse {} ({exc}); remove the keybinding manually.",
                    path.display()
                ),
            );
        }
    };

    let mut removed_count = 0usize;
    let mut drop_command_key = false;
    let mut drop_keys_table = false;

    if let Some(keys_table) = doc.get_mut("keys").and_then(Item::as_table_mut) {
        if let Some(arr) = keys_table
            .get_mut("command")
            .and_then(Item::as_array_of_tables_mut)
        {
            let before = arr.len();
            arr.retain(|entry| {
                entry
                    .get("command")
                    .and_then(Item::as_str)
                    .map(|c| c.trim() != command)
                    .unwrap_or(true)
            });
            removed_count = before - arr.len();
            if arr.is_empty() {
                drop_command_key = true;
            }
        }
        if drop_command_key {
            keys_table.remove("command");
            if keys_table.is_empty() && keys_table.is_implicit() {
                drop_keys_table = true;
            }
        }
    }
    if drop_keys_table {
        doc.remove("keys");
    }

    if removed_count == 0 {
        return (
            KeybindStatus::NotFound,
            format!("No `{command}` keybinding found in {}.", path.display()),
        );
    }

    if let Err(exc) = std::fs::write(&path, doc.to_string()) {
        return (
            KeybindStatus::Unwritable,
            format!(
                "Could not write {} ({exc}); remove the `{command}` block manually.",
                path.display()
            ),
        );
    }

    (
        KeybindStatus::Removed,
        format!("Removed `{command}` keybinding from {}.", path.display()),
    )
}

#[derive(Deserialize)]
struct SessionListResponse {
    #[serde(default)]
    sessions: Vec<SessionEntry>,
}

#[derive(Deserialize)]
struct SessionEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    running: bool,
}

/// Ask every running Herdr session to reload `config.toml` (best-effort, never fails).
pub fn reload_herdr_config() -> bool {
    let bin = herdr_bin();
    let sessions = Command::new(&bin)
        .args(["session", "list", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<SessionListResponse>(&out.stdout).ok())
        .map(|resp| resp.sessions)
        .unwrap_or_default();

    let mut running_names: Vec<String> = sessions
        .into_iter()
        .filter(|s| s.running && !s.name.is_empty())
        .map(|s| s.name)
        .collect();
    if running_names.is_empty() {
        running_names.push("default".to_string());
    }

    let mut reloaded = false;
    for name in running_names {
        let mut cmd = Command::new(&bin);
        if name == "default" {
            cmd.args(["server", "reload-config"]);
        } else {
            cmd.args(["--session", &name, "server", "reload-config"]);
        }
        if let Ok(status) = cmd.stdout(Stdio::null()).stderr(Stdio::null()).status() {
            reloaded = reloaded || status.success();
        }
    }
    reloaded
}

/// Verify prerequisites, install the Herdr plugin (unless `keybind_only`), and map keybinding.
pub fn run_install(key: &str, config_path: Option<&Path>, keybind_only: bool, repo: &str) -> i32 {
    let (missing_req, missing_opt) = check_prereqs();
    if !missing_req.is_empty() {
        eprintln!(
            "Missing required prerequisite(s): {}",
            missing_req.join(", ")
        );
        eprintln!("Install with: {}", install_hint(&missing_req));
        return 1;
    }
    if !missing_opt.is_empty() {
        println!(
            "Note: optional tool(s) not found ({}); falling back to numbered picker. Install with: {}",
            missing_opt.join(", "),
            install_hint(&missing_opt)
        );
    }

    if !keybind_only {
        let bin = herdr_bin();
        let listed = Command::new(&bin)
            .args(["plugin", "list"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if !listed.contains("- get-over-herdr ") {
            match Command::new(&bin)
                .args(["plugin", "install", repo])
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => return status.code().unwrap_or(1),
                Err(err) => {
                    eprintln!("Failed to run `{bin} plugin install`: {err}");
                    return 1;
                }
            }
        }
    }

    let (status, message) = ensure_keybinding(config_path, key);
    println!("{message}");

    if status == KeybindStatus::Added && reload_herdr_config() {
        println!("Reloaded Herdr config.");
    }
    0
}

/// Remove the `get-over-herdr` keybinding from `config.toml` and uninstall the Herdr plugin.
pub fn run_uninstall(config_path: Option<&Path>, keybind_only: bool, plugin_id: &str) -> i32 {
    let (status, message) = remove_keybinding(config_path, DEFAULT_COMMAND);
    println!("{message}");

    if status == KeybindStatus::Removed && reload_herdr_config() {
        println!("Reloaded Herdr config.");
    }

    if !keybind_only {
        let bin = herdr_bin();
        let listed = Command::new(&bin)
            .args(["plugin", "list"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if listed.contains(&format!("- {plugin_id} ")) {
            match Command::new(&bin)
                .args(["plugin", "uninstall", plugin_id])
                .status()
            {
                Ok(status) if status.success() => {}
                Ok(status) => return status.code().unwrap_or(1),
                Err(err) => {
                    eprintln!("Failed to run `{bin} plugin uninstall`: {err}");
                    return 1;
                }
            }
        } else {
            println!("Plugin `{plugin_id}` is not installed in Herdr.");
        }
    }

    0
}
