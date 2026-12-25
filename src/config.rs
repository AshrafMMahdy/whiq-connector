//! What the connector keeps on this computer: the platform it is linked to, its link token, and the apps the person always allows
//! (item 69.3 — kept on the computer itself, as Codex keeps its "Always allow" apps in its own config: the computer's owner decides
//! what runs on it, and removes an app in the connector's window).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AllowedApp {
    /// The app's executable file name, lower case ("excel.exe"): what identifies it.
    pub app: String,
    /// The name the person sees ("Microsoft Excel").
    pub name: String,
    /// When it was allowed (RFC 3339).
    pub since: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    /// The platform's address, as the person typed it ("https://app.example.com", "http://localhost:5900").
    #[serde(default)]
    pub platform: String,
    /// The link's token (id.secret), given by the platform when the person typed the code and pressed Allow. Empty: not linked.
    #[serde(default)]
    pub token: String,
    /// Who linked it (the platform says, at linking).
    #[serde(default)]
    pub email: String,
    /// The apps the person allowed "always" for this computer.
    #[serde(default)]
    pub always: Vec<AllowedApp>,
    /// Windows: start with Windows (the user's own Run entry, no administrator rights).
    #[serde(default)]
    pub start_with_windows: bool,
}

/// The connector's folder: %APPDATA%\WhiteHatIQ\Connector on Windows, ~/.config/whiq-connector elsewhere. None when this account
/// has no settings folder at all (no APPDATA / HOME): said by the caller, never replaced by another folder.
pub fn home() -> Option<PathBuf> {
    let base = dirs::config_dir()?;
    Some(if cfg!(windows) {
        base.join("WhiteHatIQ").join("Connector")
    } else {
        base.join("whiq-connector")
    })
}

/// The settings, and a sentence for the person when the file was there but could not be used: it is kept beside, renamed (never
/// overwritten), and the connector starts unlinked. No file yet (the first start) is simply no settings.
pub fn load(path: &Path) -> (Config, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Config::default(), None),
        Err(e) => return (Config::default(), Some(format!("The connector's settings ({}) could not be read: {e}. It starts unlinked: link it again.", path.display()))),
    };
    match serde_json::from_str(&text) {
        Ok(c) => (c, None),
        Err(e) => {
            let kept = path.with_extension(format!("unreadable-{}.json", std::process::id()));
            let moved = std::fs::rename(path, &kept).is_ok();
            (Config::default(), Some(format!(
                "The connector's settings ({}) were damaged ({e}){}. It starts unlinked, with no always-allowed apps: link it again.",
                path.display(),
                if moved { format!(" and were kept as {}", kept.display()) } else { String::new() }
            )))
        }
    }
}

/// Written whole, then moved over the old file, so a crash never leaves half a file.
pub fn save(path: &Path, c: &Config) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(c).unwrap_or_default())?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_settings_file_is_kept_aside_and_said() {
        let dir = std::env::temp_dir().join(format!("whiq-connector-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.json");
        assert_eq!(
            load(&p).1,
            None,
            "no file yet: the first start, nothing to say"
        );
        std::fs::write(&p, "{ not json").unwrap();
        let (c, note) = load(&p);
        assert!(c.token.is_empty() && c.always.is_empty());
        let note = note.expect("a damaged file is said");
        assert!(
            note.contains("damaged") && note.contains("kept as"),
            "{note}"
        );
        assert!(
            !p.exists(),
            "the damaged file was moved aside, not left to be overwritten"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "it is kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
