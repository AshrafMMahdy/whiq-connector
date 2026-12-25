//! Which app a call acts in, and whether the person allowed it (item 69.3). The platform asks the person first (its card in the chat:
//! this chat, or always); the connector checks again here, on the computer, before the driver acts — the person's own computer decides
//! what the agent may touch, whatever reaches it.

use serde_json::Value;
use std::collections::HashMap;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// The driver tools the connector runs, and whether each acts in an app (then it names the app by `pid`, or by an `element_token`
/// from a window read before). Every other driver tool is refused: the desktop as a whole, scripts, recordings, the driver's settings
/// and its browser tools (the agent has the browser extension for the person's own browser).
pub fn kind(tool: &str) -> Option<Kind> {
    Some(match tool {
        "list_apps" | "list_windows" | "get_guide" => Kind::Free,
        "launch_app" => Kind::Launch,
        "get_window_state" | "zoom" | "click" | "double_click" | "right_click" | "type_text"
        | "press_key" | "hotkey" | "scroll" | "drag" | "set_value" | "bring_to_front" => {
            Kind::InApp
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Free,
    Launch,
    InApp,
}

/// An app as the connector names it: its executable's file name in lower case ("excel.exe"), and its name as the system shows it.
#[derive(Clone, Debug)]
pub struct App {
    pub key: String,
    pub name: String,
}

#[derive(Default)]
pub struct Gate {
    /// A window read's snapshot id ("s1a2b3c4d") → the process it read, so an element_token is placed in its app.
    snapshots: HashMap<String, u32>,
    sys: Option<System>,
}

/// The executable's file name, lower case, from a path ("C:\\Program Files\\…\\EXCEL.EXE" → "excel.exe").
pub fn key_of_path(p: &str) -> String {
    p.rsplit(['/', '\\'])
        .next()
        .unwrap_or(p)
        .trim()
        .to_lowercase()
}

/// The program a launch command line starts, as `key_of_path` names it — read by the command line's own rule, never cut at the first
/// space: a quoted program is the text up to its closing quote; an unquoted Windows one ends at its ".exe" (C:\Program Files\… has
/// spaces in it); a packaged app (shell:appsFolder\Family!App) or a Linux command ends at its first space.
pub fn key_of_command(cmd: &str) -> String {
    let c = cmd.trim();
    let program = if let Some(rest) = c.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else if let Some(i) = c.to_ascii_lowercase().find(".exe") {
        &c[..i + 4]
    } else {
        c.split_whitespace().next().unwrap_or(c)
    };
    key_of_path(program)
}

impl Gate {
    /// The app a process belongs to, from the system's process table.
    pub fn app_of_pid(&mut self, pid: u32) -> Option<App> {
        let sys = self.sys.get_or_insert_with(System::new);
        let p = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[p]),
            true,
            ProcessRefreshKind::new().with_exe(sysinfo::UpdateKind::Always),
        );
        let proc_ = sys.process(p)?;
        let key = proc_
            .exe()
            .and_then(|e| e.file_name())
            .map(|f| f.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| proc_.name().to_string_lossy().to_lowercase());
        Some(App {
            key,
            name: proc_.name().to_string_lossy().to_string(),
        })
    }

    /// The process a call acts in: its `pid`, or the process of the window its `element_token` came from.
    pub fn pid_of(&self, args: &Value) -> Result<u32, String> {
        let pid = args.get("pid").and_then(Value::as_u64).map(|p| p as u32);
        let from_token = args
            .get("element_token")
            .and_then(Value::as_str)
            .and_then(|t| t.split(':').next())
            .map(|snap| self.snapshots.get(snap).copied().ok_or_else(|| "this element_token is from a window read this connector does not know (read the window again with look, then use a token from that read)".to_string()));
        match (pid, from_token) {
            // a token this connector cannot place is refused whatever else is given: it would act where nobody checked
            (_, Some(Err(e))) => Err(e),
            (Some(p), Some(Ok(tp))) if p != tp => Err(format!("the element_token is from another app's window (process {tp}) than the pid given ({p}): read the window you act in, then use its tokens")),
            (Some(p), _) => Ok(p),
            (None, Some(r)) => r,
            (None, None) => Err("name the app: `pid` (from apps or windows), or an `element_token` from a window read with look".into()),
        }
    }

    /// Remember which process a window read was of (its snapshot id is in the driver's answer: its structured part, or its text).
    pub fn note_read(&mut self, pid: u32, result: &Value) {
        if let Some(s) = snapshot_in(result) {
            self.snapshots.insert(s, pid);
        }
    }
}

/// A snapshot id ("s" + 8 hex digits).
fn is_snapshot(s: &str) -> bool {
    s.len() == 9 && s.starts_with('s') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// The snapshot id of a window read: a `snapshot_id` field anywhere in the answer, or the word after "snapshot_id" in its text.
fn snapshot_in(v: &Value) -> Option<String> {
    match v {
        Value::Object(m) => {
            if let Some(Value::String(s)) = m.get("snapshot_id") {
                if is_snapshot(s) {
                    return Some(s.clone());
                }
            }
            m.values().find_map(snapshot_in)
        }
        Value::Array(a) => a.iter().find_map(snapshot_in),
        Value::String(t) => t.match_indices("snapshot_id").find_map(|(i, k)| {
            let after = t[i + k.len()..].trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
            let word: String = after
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            is_snapshot(&word).then_some(word)
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_command_line_names_the_program_it_starts() {
        assert_eq!(
            key_of_command("\"C:\\Program Files\\Microsoft Office\\root\\Office16\\EXCEL.EXE\" /x"),
            "excel.exe"
        );
        assert_eq!(
            key_of_command("C:\\Program Files\\Bentley\\MicroStation.exe -wsUSTN"),
            "microstation.exe"
        );
        assert_eq!(key_of_command("cmd.exe /c C:\\x\\excel.exe"), "cmd.exe");
        assert_eq!(
            key_of_command("shell:appsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            "microsoft.windowsnotepad_8wekyb3d8bbwe!app"
        );
        assert_eq!(key_of_command("/usr/bin/xterm -geometry 80x20"), "xterm");
    }

    #[test]
    fn an_unknown_token_is_refused_even_with_a_pid() {
        let g = Gate::default();
        assert!(g
            .pid_of(&json!({ "element_token": "s0000beef:1", "pid": 7 }))
            .is_err());
    }

    #[test]
    fn a_path_becomes_its_file_name() {
        assert_eq!(
            key_of_path("C:\\Program Files\\Microsoft Office\\EXCEL.EXE"),
            "excel.exe"
        );
        assert_eq!(key_of_path("/usr/bin/xterm"), "xterm");
    }

    #[test]
    fn a_token_is_placed_in_the_app_it_was_read_from() {
        let mut g = Gate::default();
        g.note_read(
            42,
            &json!({ "structuredContent": { "snapshot_id": "s1a2b3c4d", "window": 7 } }),
        );
        g.note_read(50, &json!({ "content": [{ "type": "text", "text": "Window 3 · snapshot_id: s00000abc · 12 elements" }] }));
        assert_eq!(g.pid_of(&json!({ "element_token": "s00000abc:2" })), Ok(50));
        assert_eq!(g.pid_of(&json!({ "element_token": "s1a2b3c4d:5" })), Ok(42));
        assert!(g
            .pid_of(&json!({ "element_token": "s1a2b3c4d:5", "pid": 43 }))
            .unwrap_err()
            .contains("another app"));
        assert!(g
            .pid_of(&json!({ "element_token": "sffffffff:1" }))
            .unwrap_err()
            .contains("does not know"));
        assert!(g
            .pid_of(&json!({ "x": 1, "y": 2 }))
            .unwrap_err()
            .contains("name the app"));
        assert_eq!(g.pid_of(&json!({ "pid": 9, "x": 1 })), Ok(9));
    }

    #[test]
    fn only_the_offered_tools_run() {
        assert_eq!(kind("click"), Some(Kind::InApp));
        assert_eq!(kind("list_apps"), Some(Kind::Free));
        assert_eq!(kind("run_script"), None);
        assert_eq!(kind("get_desktop_state"), None);
        assert_eq!(kind("browser_click"), None);
    }
}
