//! The link to the platform (item 69.3): pair once with a typed code, then hold one connection; serve the agent's calls on the channels
//! the platform opens through it, each checked against the apps the person allowed, run by the desktop driver; Stop ends them all.

use crate::config::{self, AllowedApp, Config};
use crate::driver::Driver;
use crate::gate::{self, Gate, Kind};
use crate::handoff;
use crate::net;
use crate::state::{Cmd, Shared};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message;

// AGREED LIMIT (owner, 2026-12-19): 20 s — the connector's ping to the platform over its link — why: a company proxy or the hosting's
// load balancer closes a WebSocket that carries nothing for a while (owner: "I don't mind them") — necessary because an idle link is
// otherwise dropped.
const PING_EVERY: Duration = Duration::from_secs(20);
// AGREED LIMIT (owner, 2026-12-19): 30 s — how soon a dropped link is dialled again ("Reconnect now" in the window does it at once) —
// why: no tight loop against a platform that is down or restarting — arbitrary by agreement.
const RECONNECT_AFTER: Duration = Duration::from_secs(30);

pub struct Opts {
    pub config_path: PathBuf,
    pub driver_path: PathBuf,
    pub driver_home: PathBuf,
    /// Open the platform's page in the default browser when a code is shown (off for tests).
    pub open_browser: bool,
    /// Print what happens, one line each (no window: tests and a service-less run).
    pub print: bool,
}

struct Ctx {
    opts: Opts,
    shared: Shared,
    cfg: Mutex<Config>,
    gate: Mutex<Gate>,
    driver: Mutex<Option<Arc<Driver>>>,
}

fn say(ctx: &Ctx, line: &str) {
    if ctx.opts.print {
        println!("{line}");
    }
}

async fn save(ctx: &Ctx) {
    let c = ctx.cfg.lock().await.clone();
    if let Err(e) = config::save(&ctx.opts.config_path, &c) {
        ctx.shared.update(|v| v.problem = format!("The connector's settings could not be saved ({}): {e}", ctx.opts.config_path.display()));
    }
    ctx.shared.update(|v| {
        v.always = c.always.clone();
        v.start_with_windows = c.start_with_windows;
        v.platform = c.platform.clone();
        v.email = c.email.clone();
        v.linked = !c.token.is_empty();
    });
}

/// The driver, started at the first call (and again after it stopped).
async fn driver(ctx: &Ctx) -> Result<Arc<Driver>, String> {
    let mut d = ctx.driver.lock().await;
    if let Some(cur) = d.as_ref() {
        if cur.is_running().await {
            return Ok(cur.clone());
        }
    }
    let fresh = Driver::start(&ctx.opts.driver_path, &ctx.opts.driver_home).await?;
    *d = Some(fresh.clone());
    Ok(fresh)
}

/// What `open_app` may be given: the app as `apps` lists it, and the driver's session label. Anything else (`path`, `aumid`, `urls`,
/// `additional_arguments`, …) would let the driver start something other than the app the person is asked about.
const LAUNCH_ARGS: [&str; 4] = ["launch_path", "name", "bundle_id", "session"];

/// The app a launch names — an installed app the driver lists, matched by its `launch_path` (exactly), or by `name` or `bundle_id` —
/// and the arguments the driver is given for it: that app's own `launch_path`, nothing the agent wrote.
async fn launch_target(ctx: &Ctx, args: &Value) -> Result<(gate::App, Value), String> {
    if let Some(o) = args.as_object() {
        if let Some(k) = o.keys().find(|k| !LAUNCH_ARGS.contains(&k.as_str())) {
            return Err(format!("open_app takes the app as apps lists it (`launch_path`, `name` or `bundle_id`) and nothing else: `{k}` is not taken — the connector opens only an installed app the person allows, as it is installed. To open a file, open the app, then use its own Open command"));
        }
    }
    let want_path = args.get("launch_path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty());
    let want_name = args.get("name").and_then(Value::as_str).map(str::to_lowercase);
    let want_id = args.get("bundle_id").and_then(Value::as_str).map(str::to_lowercase);
    if want_path.is_none() && want_name.is_none() && want_id.is_none() {
        return Err("name the app to open: `launch_path`, `name` or `bundle_id`, as apps lists it".into());
    }
    let listed = driver(ctx).await?.call("list_apps", json!({})).await?;
    let apps = listed.pointer("/structuredContent/apps").and_then(Value::as_array).cloned().unwrap_or_default();
    let hit = apps.iter().find(|a| {
        let p = a.get("launch_path").and_then(Value::as_str).map(str::trim);
        let n = a.get("name").and_then(Value::as_str).map(str::to_lowercase);
        let b = a.get("bundle_id").and_then(Value::as_str).map(str::to_lowercase);
        match want_path {
            Some(w) => p == Some(w),
            None => (want_name.is_some() && n == want_name) || (want_id.is_some() && b == want_id),
        }
    });
    let Some(a) = hit else {
        return Err(if want_path.is_some() {
            "this launch_path is not one apps lists: give an app's launch_path exactly as apps returned it, or its name".into()
        } else {
            "no installed app has that name or id: list them with apps, and give its launch_path".into()
        });
    };
    let path = a.get("launch_path").and_then(Value::as_str).unwrap_or_default();
    let name = a.get("name").and_then(Value::as_str).unwrap_or(path).to_string();
    if path.is_empty() {
        return Err(format!("{name} has no launch path the connector can check: open it yourself on the computer, or ask the person to"));
    }
    let mut send = json!({ "launch_path": path });
    if let Some(s) = args.get("session") {
        send["session"] = s.clone();
    }
    Ok((gate::App { key: gate::key_of_command(path), name }, send))
}

/// The window list without the titles of apps the person has not allowed (owner, 2026-12-19: a title can be an email's subject or a
/// document's name — it is the person's until they allow that app). The windows stay listed, with their app, pid and id, so the agent
/// can ask for the app it needs; its titles show once it is allowed. The driver's own text is rebuilt from what is kept.
///
/// WHIQ (ledger point 142): hidden at the source, in every part of the answer — the driver's older list (`_legacy_windows`) and any other
/// object that names a window's title (a `title` or `window_title` beside its `pid`) lose the title the same way, and any other text of the
/// answer that repeats a hidden title has it taken out; before, `_legacy_windows` carried every title to the agent's model.
async fn hide_titles(ctx: &Ctx, mut result: Value, grants: &[String]) -> Value {
    let always: Vec<String> = ctx.cfg.lock().await.always.iter().map(|a| a.app.clone()).collect();
    let mut g = ctx.gate.lock().await;
    let mut seen: std::collections::HashMap<u32, bool> = std::collections::HashMap::new();
    let mut allowed_pid = |pid: Option<u32>| -> bool {
        let Some(p) = pid else { return false };
        *seen.entry(p).or_insert_with(|| g.app_of_pid(p).is_some_and(|a| always.contains(&a.key) || grants.contains(&a.key)))
    };
    let mut gone: Vec<String> = Vec::new();
    if let Some(sc) = result.get_mut("structuredContent") {
        hide_window_titles(sc, &mut allowed_pid, &mut gone);
        scrub_titles(sc, &gone);
    }
    drop(allowed_pid);
    // an answer with no window list of its own (list_apps) keeps its own text, with the hidden titles taken out of it, and says
    // first what was hidden, why, and how to see it (as the window list does)
    if result.pointer("/structuredContent/windows").is_none() {
        if let Some(c) = result.get_mut("content") {
            scrub_titles(c, &gone);
        }
        say_hidden(&mut result, gone.len());
        return result;
    }
    let mut lines = Vec::new();
    let mut hidden = 0usize;
    if let Some(windows) = result.pointer_mut("/structuredContent/windows").and_then(Value::as_array_mut) {
        for w in windows.iter_mut() {
            let pid = w.get("pid").and_then(Value::as_u64).map(|p| p as u32);
            let app = pid.and_then(|p| g.app_of_pid(p));
            let allowed = w.get("title_hidden").and_then(Value::as_bool) != Some(true);
            let shown_app = w.get("app_name").and_then(Value::as_str).map(str::to_string).or_else(|| app.as_ref().map(|a| a.name.clone())).unwrap_or_default();
            if !allowed {
                hidden += 1;
            }
            let title = w.get("title").and_then(Value::as_str).unwrap_or_default();
            lines.push(format!(
                "  window_id={} pid={} app={} {}",
                w.get("window_id").map(Value::to_string).unwrap_or_default(),
                pid.map(|p| p.to_string()).unwrap_or_default(),
                shown_app,
                if allowed { format!("\"{title}\"") } else { "(title hidden until the person allows this app)".to_string() }
            ));
        }
    }
    let head = if hidden > 0 {
        format!("{} windows. The titles of {hidden} are hidden: the person has not allowed their app on this computer. Ask for the app you need (look at one of its windows: the person is asked), then list the windows again.", lines.len())
    } else {
        format!("{} windows.", lines.len())
    };
    result["content"] = json!([{ "type": "text", "text": format!("{head}\n{}", lines.join("\n")) }]);
    result
}

/// Every object of `v` that names a window's title — a `title` or `window_title` beside its `pid` (any list: `windows`, the driver's older
/// `_legacy_windows`, a window nested in an app) — loses the title when its app is not allowed (a window with no `pid` cannot be told
/// allowed, so it loses it too), and is marked `title_hidden`. The titles taken out are gathered in `gone`.
fn hide_window_titles(v: &mut Value, allowed: &mut dyn FnMut(Option<u32>) -> bool, gone: &mut Vec<String>) {
    match v {
        Value::Array(items) => items.iter_mut().for_each(|x| hide_window_titles(x, allowed, gone)),
        Value::Object(o) => {
            let keys: Vec<&str> = ["title", "window_title"].into_iter().filter(|k| o.get(*k).is_some_and(Value::is_string)).collect();
            // a list of an app's window titles as plain strings ({"name": "Outlook", "pid": 10, "windows": ["RE: …"]})
            let lists: Vec<&str> = ["windows", "titles", "window_titles"]
                .into_iter()
                .filter(|k| o.get(*k).and_then(Value::as_array).is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string)))
                .collect();
            // a window, or an app with its windows: named by a process or window id, or by its app alone (then no process proves it
            // allowed, and its titles are hidden)
            let owned = ["pid", "window_id", "hwnd", "handle", "app_name", "app", "process", "bundle_id"].iter().any(|k| o.contains_key(*k));
            if owned && !(keys.is_empty() && lists.is_empty()) && !allowed(o.get("pid").and_then(Value::as_u64).map(|p| p as u32)) {
                for k in keys {
                    if let Some(t) = o.get(k).and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                        gone.push(t.to_string());
                    }
                    o.insert(k.to_string(), json!(""));
                }
                for k in lists {
                    if let Some(a) = o.get_mut(k).and_then(Value::as_array_mut) {
                        for t in a.iter_mut() {
                            if let Some(s) = t.as_str().filter(|s| !s.trim().is_empty()) {
                                gone.push(s.to_string());
                            }
                            *t = json!("");
                        }
                    }
                }
                o.insert("title_hidden".into(), json!(true));
            }
            for (_, x) in o.iter_mut() {
                hide_window_titles(x, allowed, gone);
            }
        }
        _ => {}
    }
}

/// An answer whose titles were hidden says so first: how many, why, and how to see them.
fn say_hidden(result: &mut Value, n: usize) {
    if n == 0 {
        return;
    }
    let why = format!(
        "The titles of {n} windows are hidden: the person has not allowed their app on this computer. Ask for the app you need (look at one of its windows: the person is asked), then list again."
    );
    match result.get_mut("content").and_then(Value::as_array_mut) {
        Some(items) => items.insert(0, json!({ "type": "text", "text": why })),
        None => result["content"] = json!([{ "type": "text", "text": why }]),
    }
}

/// Any other text of the answer that repeats a hidden title (a field that copies it, a summary line) has it taken out. An allowed
/// window's own title and an app's name are left as they are: a hidden title inside them ("Inbox" in "Inbox - Outlook") is theirs.
fn scrub_titles(v: &mut Value, gone: &[String]) {
    match v {
        Value::String(t) => {
            for g in gone {
                if t.contains(g.as_str()) {
                    *t = t.replace(g.as_str(), "(title hidden)");
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|x| scrub_titles(x, gone)),
        Value::Object(o) => {
            let shown = o.get("title_hidden").and_then(Value::as_bool) != Some(true);
            for (k, x) in o.iter_mut() {
                let own = (matches!(k.as_str(), "app_name" | "app" | "name" | "process" | "bundle_id") && x.is_string())
                    || (shown && matches!(k.as_str(), "title" | "window_title") && x.is_string())
                    || (shown
                        && matches!(k.as_str(), "windows" | "titles" | "window_titles")
                        && x.as_array().is_some_and(|a| a.iter().all(Value::is_string)));
                if !own {
                    scrub_titles(x, gone);
                }
            }
        }
        _ => {}
    }
}

fn refusal(code: &str, error: String, app: Option<&gate::App>) -> Value {
    json!({ "ok": false, "code": code, "error": error, "app": app.map(|a| a.key.clone()), "name": app.map(|a| a.name.clone()) })
}

/// One call of the agent: the gate, then the driver.
async fn handle(ctx: &Ctx, m: &Value) -> Value {
    let op = m.get("op").and_then(Value::as_str).unwrap_or_default();
    match op {
        // the platform asks first which app a call would act in and whether the person always allows it here (its card asks if not)
        "app" => {
            let tool = m.get("tool").and_then(Value::as_str).unwrap_or_default();
            let params = m.get("params").cloned().unwrap_or_else(|| json!({}));
            let Some(kind) = gate::kind(tool) else {
                return refusal("not_offered", format!("\"{tool}\" is not one of the connector's actions"), None);
            };
            let app = match kind {
                Kind::Free => return json!({ "ok": true, "app": null }),
                Kind::Launch => match launch_target(ctx, &params).await {
                    Ok((a, _)) => a,
                    Err(e) => return refusal("bad_request", e, None),
                },
                Kind::InApp => {
                    let mut g = ctx.gate.lock().await;
                    let pid = match g.pid_of(&params) {
                        Ok(p) => p,
                        Err(e) => return refusal("bad_request", e, None),
                    };
                    match g.app_of_pid(pid) {
                        Some(a) => a,
                        None => return refusal("no_such_process", format!("no app runs as process {pid} on this computer now: list the apps again"), None),
                    }
                }
            };
            let always = ctx.cfg.lock().await.always.iter().any(|a| a.app == app.key);
            json!({ "ok": true, "app": app.key, "name": app.name, "always": always })
        }
        // a driver tool's own description and arguments (the agent's "help")
        "describe" => {
            let tool = m.get("tool").and_then(Value::as_str).unwrap_or_default();
            if gate::kind(tool).is_none() {
                return refusal("not_offered", format!("\"{tool}\" is not one of the connector's actions"), None);
            }
            let d = match driver(ctx).await {
                Ok(d) => d,
                Err(e) => return refusal("driver", e, None),
            };
            match d.request("tools/list", json!({})).await {
                Ok(v) => {
                    let hit = v.pointer("/result/tools").and_then(Value::as_array).and_then(|t| t.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(tool)).cloned());
                    match hit {
                        Some(t) => json!({ "ok": true, "description": t.get("description"), "inputSchema": t.get("inputSchema") }),
                        None => refusal("driver", format!("this computer's driver has no \"{tool}\""), None),
                    }
                }
                Err(e) => refusal("driver", e, None),
            }
        }
        // the person chose "Always allow" in the chat: kept on this computer, listed in the connector's window to remove
        "always" => {
            let key = m.get("app").and_then(Value::as_str).unwrap_or_default().to_lowercase();
            let name = m.get("name").and_then(Value::as_str).unwrap_or(&key).to_string();
            if key.is_empty() {
                return refusal("bad_request", "no app".into(), None);
            }
            {
                let mut c = ctx.cfg.lock().await;
                if !c.always.iter().any(|a| a.app == key) {
                    c.always.push(AllowedApp { app: key, name, since: now() });
                }
            }
            save(ctx).await;
            json!({ "ok": true })
        }
        "call" => {
            let tool = m.get("tool").and_then(Value::as_str).unwrap_or_default();
            let mut args = m.get("args").cloned().unwrap_or_else(|| json!({}));
            let grants: Vec<String> = m.get("grants").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_lowercase).collect()).unwrap_or_default();
            let Some(kind) = gate::kind(tool) else {
                return refusal("not_offered", format!("\"{tool}\" is not one of the connector's actions"), None);
            };
            let (app, pid) = match kind {
                Kind::Free => (None, None),
                Kind::Launch => match launch_target(ctx, &args).await {
                    // the driver opens the checked app, from its own launch_path, and nothing the call added
                    Ok((a, send)) => {
                        args = send;
                        (Some(a), None)
                    }
                    Err(e) => return refusal("bad_request", e, None),
                },
                Kind::InApp => {
                    let mut g = ctx.gate.lock().await;
                    let pid = match g.pid_of(&args) {
                        Ok(p) => p,
                        Err(e) => return refusal("bad_request", e, None),
                    };
                    match g.app_of_pid(pid) {
                        Some(a) => (Some(a), Some(pid)),
                        None => return refusal("no_such_process", format!("no app runs as process {pid} on this computer now: list the apps again"), None),
                    }
                }
            };
            if let Some(a) = &app {
                let always = ctx.cfg.lock().await.always.iter().any(|x| x.app == a.key);
                if !always && !grants.contains(&a.key) {
                    return refusal("not_allowed", format!("{} ({}) is not allowed on this computer: the person allows it in the chat (this chat, or always)", a.name, a.key), Some(a));
                }
                let n = a.name.clone();
                ctx.shared.update(|v| v.acting_in = n);
            }
            let d = match driver(ctx).await {
                Ok(d) => d,
                Err(e) => return refusal("driver", e, None),
            };
            match d.call(tool, args).await {
                Ok(mut result) => {
                    // (point 142: list_apps too — a listing of apps can carry their windows, and so their titles)
                    if tool == "list_windows" || tool == "list_apps" {
                        result = hide_titles(ctx, result, &grants).await;
                    }
                    if tool == "get_window_state" {
                        if let Some(p) = pid {
                            ctx.gate.lock().await.note_read(p, &result);
                        }
                    }
                    json!({ "ok": true, "result": result, "app": app.as_ref().map(|a| a.key.clone()), "name": app.as_ref().map(|a| a.name.clone()) })
                }
                Err(e) => refusal("driver", e, app.as_ref()),
            }
        }
        _ => refusal("bad_request", format!("unknown op \"{op}\""), None),
    }
}

/// Now, as RFC 3339 in UTC ("2026-12-18T09:30:00Z"): days to a civil date by Howard Hinnant's algorithm (no date library).
fn now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(windows)]
fn set_start_with_windows(on: bool) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
    // a profile with no start-up list yet (a new or a cleaned one) gets it, as every Windows app's first entry makes it
    let opened = if on {
        hkcu.create_subkey_with_flags(RUN, KEY_SET_VALUE).map(|(k, _)| k)
    } else {
        match hkcu.open_subkey_with_flags(RUN, KEY_SET_VALUE) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()), // no list: nothing to take out
            r => r,
        }
    };
    let run = opened.map_err(|e| format!("Windows' start-up list cannot be changed: {e}"))?;
    if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        run.set_value("WhiteHatIQConnector", &format!("\"{}\" --minimized", exe.display())).map_err(|e| format!("Windows' start-up list cannot be changed: {e}"))
    } else {
        match run.delete_value("WhiteHatIQConnector") {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Windows' start-up list cannot be changed: {e}")),
        }
    }
}

#[cfg(not(windows))]
fn set_start_with_windows(_on: bool) -> Result<(), String> {
    Err("starting with the computer is offered on Windows only".into())
}

enum After {
    /// wait, then connect again
    Retry,
    /// connect again now (a new platform, or the person asked)
    Now,
    /// not linked and not linking: wait for the person to link
    Idle,
}

/// `cfg`: the settings as main read them (with a link a local install handed over, kept even when it could not be saved).
pub async fn run(opts: Opts, shared: Shared, mut cmds: mpsc::UnboundedReceiver<Cmd>, cfg: config::Config) {
    let ctx = Arc::new(Ctx { opts, shared, cfg: Mutex::new(cfg), gate: Mutex::new(Gate::default()), driver: Mutex::new(None) });
    save(&ctx).await;
    let mut linking = false;
    loop {
        let (platform, token) = {
            let c = ctx.cfg.lock().await;
            (c.platform.clone(), c.token.clone())
        };
        let after = if platform.is_empty() || (token.is_empty() && !linking) {
            ctx.shared.update(|v| {
                v.status = "Not linked".into();
                v.connected = false;
                v.code = None;
            });
            say(&ctx, "STATUS not linked");
            After::Idle
        } else {
            session(&ctx, &platform, &token, &mut cmds, &mut linking).await
        };
        match after {
            After::Now => continue,
            After::Retry => {
                let wait = tokio::time::sleep(RECONNECT_AFTER);
                tokio::pin!(wait);
                loop {
                    tokio::select! {
                        _ = &mut wait => break,
                        c = cmds.recv() => match c {
                            None => return,
                            Some(Cmd::ReconnectNow) => break,
                            Some(c) => if local_cmd(&ctx, c, &mut linking).await { break },
                        },
                    }
                }
            }
            After::Idle => loop {
                match cmds.recv().await {
                    None => return,
                    Some(c) => if local_cmd(&ctx, c, &mut linking).await { break },
                }
            },
        }
    }
}

/// Start linking to `p` (a new pairing code); `in_chat`: the code is typed on the chat's card, so no page is opened for it.
async fn link_to(ctx: &Ctx, p: &str, in_chat: bool, linking: &mut bool) {
    {
        let mut cfg = ctx.cfg.lock().await;
        cfg.platform = p.trim().trim_end_matches('/').to_string();
        cfg.token.clear();
        cfg.email.clear();
    }
    save(ctx).await;
    ctx.shared.update(|v| { v.code_in_chat = in_chat; v.offer = None; });
    *linking = true;
}

/// The chat's "Open the connector" handed over a platform (item 69.4). Its own platform, linked: nothing to ask (the window comes forward,
/// and a computer not connected now dials at once — true). Another, or none yet: the window asks the person "Link this computer to …?".
async fn offer(ctx: &Ctx, p: &str, connected: bool) -> bool {
    let p = match handoff::origin_of(p) {
        Ok(p) => p,
        Err(e) => { ctx.shared.update(|v| v.problem = format!("The chat's link was not used: {e}.")); return false; }
    };
    let (cur, linked) = { let c = ctx.cfg.lock().await; (c.platform.clone(), !c.token.is_empty()) };
    let pairing_here = ctx.shared.get().code.is_some() && handoff::same_platform(&cur, &p);
    ctx.shared.update(|v| { v.raise += 1; v.problem.clear(); });
    if handoff::same_platform(&cur, &p) && linked {
        say(ctx, &format!("ALREADY {p}"));
        return !connected;
    }
    if pairing_here {
        // its code is already shown: typed on the chat's card
        ctx.shared.update(|v| v.code_in_chat = true);
        say(ctx, &format!("PAIRING {p}"));
        return false;
    }
    say(ctx, &format!("OFFER {p}"));
    ctx.shared.update(|v| v.offer = Some(p));
    false
}

/// A command while not connected; true when the link should be made (again) now.
async fn local_cmd(ctx: &Ctx, c: Cmd, linking: &mut bool) -> bool {
    match c {
        Cmd::Link(p) => {
            link_to(ctx, &p, false, linking).await;
            true
        }
        Cmd::Offer(p) => offer(ctx, &p, false).await,
        Cmd::AcceptOffer(seen) => match ctx.shared.get().offer {
            Some(p) if p == seen => { link_to(ctx, &p, true, linking).await; true }
            _ => false,
        },
        Cmd::DeclineOffer => {
            ctx.shared.update(|v| v.offer = None);
            false
        }
        Cmd::CancelLink => {
            *linking = false;
            ctx.shared.update(|v| v.code = None);
            false
        }
        Cmd::RemoveAlways(app) => {
            ctx.cfg.lock().await.always.retain(|a| a.app != app);
            save(ctx).await;
            false
        }
        Cmd::StartWithWindows(on) => {
            match set_start_with_windows(on) {
                Ok(()) => {
                    ctx.cfg.lock().await.start_with_windows = on;
                    save(ctx).await;
                }
                Err(e) => ctx.shared.update(|v| v.problem = e),
            }
            false
        }
        Cmd::Unlink => {
            {
                let mut cfg = ctx.cfg.lock().await;
                cfg.token.clear();
                cfg.email.clear();
            }
            save(ctx).await;
            false
        }
        Cmd::ReconnectNow => true,
        Cmd::OpenCodePage => {
            let page = ctx.shared.get().code_page;
            if !page.is_empty() {
                let _ = open::that_detached(page);
            }
            false
        }
        Cmd::Stop | Cmd::Choose => false,
    }
}

/// One connection, until it ends.
async fn session(ctx: &Arc<Ctx>, platform: &str, token: &str, cmds: &mut mpsc::UnboundedReceiver<Cmd>, linking: &mut bool) -> After {
    ctx.shared.update(|v| {
        v.status = format!("Connecting to {platform}…");
        v.problem.clear();
    });
    let ws = match net::connect(platform).await {
        Ok(ws) => ws,
        Err(e) => {
            say(ctx, &format!("STATUS cannot connect: {e}"));
            ctx.shared.update(|v| {
                v.status = format!("Cannot reach the platform — trying again shortly. {e}");
                v.connected = false;
            });
            return After::Retry;
        }
    };
    let (mut tx, mut rx) = ws.split();
    let first = if token.is_empty() { json!({ "type": "pair" }) } else { json!({ "type": "hello", "token": token, "origin": platform }) };
    if tx.send(Message::Text(first.to_string())).await.is_err() {
        return After::Retry;
    }
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    loop {
        tokio::select! {
            _ = ping.tick() => { let _ = tx.send(Message::Text(json!({ "type": "ping" }).to_string())).await; }
            Some(out) = out_rx.recv() => { let _ = tx.send(Message::Text(out.to_string())).await; }
            c = cmds.recv() => match c {
                None => return After::Idle,
                Some(Cmd::Stop) => {
                    let _ = tx.send(Message::Text(json!({ "event": "stopped" }).to_string())).await;
                    say(ctx, "STOPPED");
                    ctx.shared.update(|v| { v.working.clear(); v.acting_in.clear(); });
                }
                Some(Cmd::Choose) => {
                    let _ = tx.send(Message::Text(json!({ "type": "choose" }).to_string())).await;
                    ctx.shared.update(|v| v.ask = false);
                }
                Some(Cmd::Unlink) => {
                    let _ = tx.send(Message::Text(json!({ "type": "unlink" }).to_string())).await;
                    let _ = tx.close().await;
                    local_cmd(ctx, Cmd::Unlink, linking).await;
                    ctx.shared.update(|v| { v.working.clear(); v.connected = false; });
                    say(ctx, "UNLINKED");
                    return After::Idle;
                }
                Some(Cmd::Link(p)) => { let _ = tx.close().await; local_cmd(ctx, Cmd::Link(p), linking).await; return After::Now; }
                Some(Cmd::Offer(p)) => { offer(ctx, &p, ctx.shared.get().connected).await; }
                Some(Cmd::AcceptOffer(seen)) => {
                    let Some(p) = ctx.shared.get().offer.filter(|p| *p == seen) else { continue };
                    // linked to another platform: that link is removed there too (it would list a computer that never comes back)
                    if !token.is_empty() && !handoff::same_platform(platform, &p) {
                        let _ = tx.send(Message::Text(json!({ "type": "unlink" }).to_string())).await;
                        say(ctx, "UNLINKED");
                    }
                    let _ = tx.close().await;
                    link_to(ctx, &p, true, linking).await;
                    ctx.shared.update(|v| { v.working.clear(); v.connected = false; });
                    return After::Now;
                }
                Some(Cmd::CancelLink) => { let _ = tx.close().await; local_cmd(ctx, Cmd::CancelLink, linking).await; return After::Idle; }
                Some(Cmd::ReconnectNow) => { let _ = tx.close().await; return After::Now; }
                Some(other) => { local_cmd(ctx, other, linking).await; }
            },
            msg = rx.next() => {
                let msg = match msg {
                    None => return gone(ctx, None).await,
                    Some(Err(e)) => { say(ctx, &format!("STATUS connection lost: {e}")); return gone(ctx, None).await; }
                    Some(Ok(m)) => m,
                };
                match msg {
                    Message::Close(f) => {
                        let code = f.as_ref().map(|f| u16::from(f.code));
                        return gone(ctx, code).await;
                    }
                    Message::Text(t) => {
                        let Ok(m) = serde_json::from_str::<Value>(&t) else { continue };
                        if let Some(ch) = m.get("ch").and_then(Value::as_str).map(str::to_string) {
                            match m.get("op").and_then(Value::as_str) {
                                Some("open") => {
                                    ctx.shared.update(|v| { v.working.insert(ch.clone()); });
                                    say(ctx, "WORKING");
                                }
                                Some("release") => {
                                    ctx.shared.update(|v| { v.working.remove(&ch); if v.working.is_empty() { v.acting_in.clear(); } });
                                    say(ctx, "RELEASED");
                                }
                                _ => {
                                    let id = m.get("id").cloned().unwrap_or(Value::Null);
                                    let (ctx2, out) = (ctx.clone(), out_tx.clone());
                                    tokio::spawn(async move {
                                        let mut answer = handle(&ctx2, &m).await;
                                        if let Some(o) = answer.as_object_mut() {
                                            o.insert("ch".into(), json!(ch));
                                            o.insert("id".into(), id);
                                        }
                                        let _ = out.send(answer);
                                    });
                                }
                            }
                            continue;
                        }
                        match m.get("type").and_then(Value::as_str) {
                            Some("pair") => {
                                let code = m.get("code").and_then(Value::as_str).unwrap_or_default().to_string();
                                let page = format!("{}{}", platform.trim_end_matches('/'), m.get("path").and_then(Value::as_str).unwrap_or("/desktop-link"));
                                say(ctx, &format!("PAIR {code}"));
                                let in_chat = ctx.shared.get().code_in_chat;
                                ctx.shared.update(|v| { v.code = Some(code); v.code_page = page.clone(); v.status = if in_chat { "Type the code in your chat".into() } else { "Type the code on the platform's page".into() }; });
                                // from the chat's card the code is typed there; from the window's own Link, on the platform's page
                                if ctx.opts.open_browser && !in_chat { let _ = open::that_detached(page); }
                            }
                            Some("linked") => {
                                let token = m.get("token").and_then(Value::as_str).unwrap_or_default().to_string();
                                let email = m.get("email").and_then(Value::as_str).unwrap_or_default().to_string();
                                {
                                    let mut c = ctx.cfg.lock().await;
                                    c.token = token.clone();
                                    c.email = email.clone();
                                }
                                *linking = false;
                                save(ctx).await;
                                ctx.shared.update(|v| { v.code = None; v.code_in_chat = false; });
                                say(ctx, &format!("LINKED {email}"));
                                let _ = tx.send(Message::Text(json!({ "type": "hello", "token": token, "origin": platform }).to_string())).await;
                            }
                            Some("welcome") => {
                                say(ctx, "CONNECTED");
                                ctx.shared.update(|v| { v.connected = true; v.status = "Connected".into(); });
                            }
                            Some("ask") => ctx.shared.update(|v| v.ask = true),
                            Some("computers") => {
                                let chosen_other = m.get("chosen").and_then(Value::as_str) == Some("other");
                                ctx.shared.update(|v| { if chosen_other { v.ask = false; } });
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The connection ended: what that means, by the platform's close code.
async fn gone(ctx: &Ctx, code: Option<u16>) -> After {
    ctx.shared.update(|v| {
        v.connected = false;
        v.working.clear();
        v.acting_in.clear();
    });
    match code {
        Some(4001) | Some(4003) => {
            {
                let mut c = ctx.cfg.lock().await;
                c.token.clear();
                c.email.clear();
            }
            save(ctx).await;   // a save that fails is said in the window
            say(ctx, "STATUS link removed");
            ctx.shared.update(|v| {
                v.linked = false;
                v.status = "Not linked".into();
                v.problem = "This computer's link was removed on the platform (or the platform no longer knows it): link it again to let agents use it.".into();
            });
            After::Idle
        }
        Some(4002) => {
            say(ctx, "STATUS replaced");
            ctx.shared.update(|v| {
                v.status = "Connected from another place".into();
                v.problem = "This computer's link connected again from another connector (is the connector running twice?). Press Reconnect now to take it back here.".into();
            });
            After::Idle
        }
        _ => {
            ctx.shared.update(|v| v.status = "Connection lost — trying again shortly".into());
            After::Retry
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WHIQ (point 142): the titles of a window whose app is not allowed are taken out of every part of the answer — the window list,
    /// the driver's older `_legacy_windows`, any field that repeats one — and an allowed app's stay.
    #[test]
    fn hidden_titles_leave_every_part_of_the_answer() {
        let mut sc = json!({
            "windows": [
                {"window_id": 1, "pid": 10, "app_name": "Outlook", "title": "RE: salary review - Inbox"},
                {"window_id": 2, "pid": 20, "app_name": "Excel", "title": "budget.xlsx"}
            ],
            "_legacy_windows": [
                {"hwnd": 111, "pid": 10, "title": "RE: salary review - Inbox", "class": "rctrl_renwnd32"},
                {"hwnd": 222, "pid": 20, "title": "budget.xlsx"},
                {"hwnd": 333, "title": "a window the driver gives no process for"}
            ],
            "foreground": "RE: salary review - Inbox",
            "apps": [{"name": "Outlook", "pid": 10, "windows": [{"pid": 10, "window_title": "RE: salary review - Inbox"}]}]
        });
        let mut allowed = |pid: Option<u32>| pid == Some(20);
        let mut gone = Vec::new();
        hide_window_titles(&mut sc, &mut allowed, &mut gone);
        scrub_titles(&mut sc, &gone);
        let text = sc.to_string();
        assert!(
            !text.contains("salary") && !text.contains("no process for"),
            "{text}"
        );
        assert_eq!(
            sc["windows"][1]["title"], "budget.xlsx",
            "an allowed app's title stays"
        );
        assert_eq!(sc["_legacy_windows"][1]["title"], "budget.xlsx");
        assert_eq!(sc["windows"][0]["title_hidden"], true);
        assert_eq!(sc["_legacy_windows"][0]["title_hidden"], true);
        assert_eq!(
            sc["_legacy_windows"][0]["class"], "rctrl_renwnd32",
            "the rest of the row is kept"
        );
        assert_eq!(sc["foreground"], "(title hidden)");
        assert_eq!(sc["apps"][0]["windows"][0]["window_title"], "");
        assert_eq!(
            sc["apps"][0]["name"], "Outlook",
            "an app's name is not a title"
        );
    }

    /// WHIQ (point 142, review): titles given as plain strings, and a window named by its app alone, are hidden too; an allowed
    /// window's own title that contains a hidden one keeps it.
    #[test]
    fn plain_string_titles_and_app_only_windows_are_hidden() {
        let mut sc = json!({
            "apps": [
                {"name": "Outlook", "pid": 10, "windows": ["Inbox", "RE: salary review"]},
                {"app_name": "Chrome", "title": "Bank statement - Chrome"},
                {"name": "Excel", "pid": 20, "windows": ["Inbox tracker.xlsx"]}
            ],
            "summary": "3 apps; focused: RE: salary review"
        });
        let mut allowed = |pid: Option<u32>| pid == Some(20);
        let mut gone = Vec::new();
        hide_window_titles(&mut sc, &mut allowed, &mut gone);
        scrub_titles(&mut sc, &gone);
        let text = sc.to_string();
        assert!(!text.contains("salary") && !text.contains("Bank statement"), "{text}");
        assert_eq!(sc["apps"][0]["windows"], json!(["", ""]));
        assert_eq!(sc["apps"][0]["title_hidden"], true);
        assert_eq!(sc["apps"][1]["title"], "", "no process proves Chrome allowed: its title is hidden");
        assert_eq!(sc["apps"][2]["windows"][0], "Inbox tracker.xlsx", "an allowed app's titles stay, a hidden one inside them too");
        assert_eq!(sc["apps"][0]["name"], "Outlook");
        assert_eq!(sc["summary"], "3 apps; focused: (title hidden)");
        // the answer says first what was hidden, why, and how to see it
        let mut answer = json!({"content": [{"type": "text", "text": "3 apps"}], "structuredContent": sc});
        say_hidden(&mut answer, gone.len());
        assert!(answer["content"][0]["text"].as_str().unwrap().starts_with("The titles of 3 windows are hidden: the person has not allowed their app"), "{answer}");
        assert_eq!(answer["content"][1]["text"], "3 apps");
    }
}
