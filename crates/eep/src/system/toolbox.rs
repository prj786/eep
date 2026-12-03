//! The IDEs JetBrains Toolbox installs. Toolbox writes a launcher entry for
//! each (`jetbrains-rustrover-<uuid>.desktop`, `Name=RustRover 2026.2.4`)
//! and keeps what it installed in its own state file. eep reads that file
//! so the IDE's card says what Toolbox says — `RustRover`, version
//! `2026.2.4`, `from = "toolbox"` — and follows when Toolbox updates it.
//! Toolbox installs, updates and uninstalls them; the card's Trash hides
//! one, as for every found app.

use std::path::{Path, PathBuf};

use eep_core::desktop;
use serde::Deserialize;

/// What Toolbox says it installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub version: String,
    /// Where it is: an entry whose program is in here is this tool's.
    pub location: PathBuf,
}

#[derive(Deserialize)]
struct State {
    #[serde(default)]
    tools: Vec<StateTool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateTool {
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    display_version: String,
    #[serde(default)]
    install_location: String,
}

/// The largest state file read (Toolbox's is a few KB).
const MAX_STATE: u64 = 1024 * 1024;

/// The tools in Toolbox's state file (`$XDG_DATA_HOME/JetBrains/Toolbox/
/// state.json`); none when there is no Toolbox, or it says nothing usable.
pub fn tools(state: &Path) -> Vec<Tool> {
    let Some(text) = std::fs::metadata(state)
        .ok()
        .filter(|m| m.is_file() && m.len() <= MAX_STATE)
        .and_then(|_| std::fs::read_to_string(state).ok())
    else {
        return Vec::new();
    };
    parse(&text)
}

pub fn parse(text: &str) -> Vec<Tool> {
    let Ok(s) = serde_json::from_str::<State>(text) else {
        return Vec::new();
    };
    let plain =
        |v: &str| !v.trim().is_empty() && v.len() <= 200 && !v.chars().any(char::is_control);
    s.tools
        .into_iter()
        .filter(|t| plain(&t.display_name) && t.install_location.starts_with('/'))
        .map(|t| Tool {
            name: t.display_name.trim().to_owned(),
            version: if plain(&t.display_version) {
                t.display_version.trim().to_owned()
            } else {
                String::new()
            },
            location: PathBuf::from(t.install_location),
        })
        // never "/" or "/home": a tool's own folder
        .filter(|t| t.location.components().count() > 2)
        .collect()
}

/// The tool a launcher entry starts: its program is inside the tool's folder.
pub fn tool_for<'a>(entry_text: &str, tools: &'a [Tool]) -> Option<&'a Tool> {
    let exec = desktop::get(entry_text, "Desktop Entry", "Exec")?;
    let program = desktop::split_exec(&exec)?.program;
    let program = Path::new(&program);
    tools.iter().find(|t| program.starts_with(&t.location))
}
