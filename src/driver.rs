//! The desktop driver: cua-driver (trycua, MIT) — the open-source driver Hermes Agent and DeepSeek's harness use — run as its own MCP
//! server over stdio, on this computer, in the person's session (item 69.3). It is started without its installer: the installer adds a
//! logon task that asks for administrator rights, edits other agents' settings and leaves its telemetry on. Here its telemetry and its
//! own update check are off, and its files stay in the connector's folder.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

pub struct Driver {
    stdin: Mutex<ChildStdin>,
    pending: Pending,
    next: AtomicU64,
    _child: Mutex<Child>,
    /// Set when the driver's process ended: what it said last, for the answer the agent gets.
    pub ended: Arc<Mutex<Option<String>>>,
}

/// Where the driver is: given on the command line, or `driver/cua-driver[.exe]` beside the connector (its zip carries it there).
pub fn default_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    dir.join("driver").join(if cfg!(windows) {
        "cua-driver.exe"
    } else {
        "cua-driver"
    })
}

impl Driver {
    /// Start `cua-driver mcp` and hold the MCP session open (initialize, then initialized).
    pub async fn start(path: &PathBuf, home: &PathBuf) -> Result<Arc<Driver>, String> {
        if !path.exists() {
            return Err(format!("the desktop driver is not at {} — install the connector again from its zip (it carries the driver in its \"driver\" folder)", path.display()));
        }
        std::fs::create_dir_all(home)
            .map_err(|e| format!("the driver's folder {} cannot be made: {e}", home.display()))?;
        let mut cmd = Command::new(path);
        cmd.arg("mcp")
            // telemetry off (its default is on), no update check of its own (the connector's release pins it), its files in our folder
            .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "false")
            .env("CUA_TELEMETRY_ENABLED", "false")
            .env("DO_NOT_TRACK", "1")
            .env("CUA_DRIVER_RS_UPDATE_CHECK", "false")
            .env("CUA_DRIVER_RS_HOME", home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            // no console window of its own
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("the desktop driver did not start ({}): {e}", path.display()))?;
        let stdin = child.stdin.take().ok_or("the driver gave no input pipe")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("the driver gave no output pipe")?;
        let stderr = child.stderr.take();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let ended = Arc::new(Mutex::new(None));
        // its last words on stderr, kept for the answer when it ends
        let last_err = Arc::new(Mutex::new(String::new()));
        if let Some(e) = stderr {
            let last = last_err.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(e).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    if !l.trim().is_empty() {
                        *last.lock().await = l;
                    }
                }
            });
        }
        {
            let pending = pending.clone();
            let ended = ended.clone();
            let last = last_err.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let Ok(v) = serde_json::from_str::<Value>(&l) else {
                        continue;
                    };
                    let Some(id) = v.get("id").and_then(Value::as_u64) else {
                        continue;
                    };
                    if let Some(tx) = pending.lock().await.remove(&id) {
                        let _ = tx.send(v);
                    }
                }
                let why = last.lock().await.clone();
                *ended.lock().await = Some(if why.is_empty() {
                    "it stopped".into()
                } else {
                    why
                });
                // every call still waiting is answered: the driver is gone
                for (_, tx) in pending.lock().await.drain() {
                    let _ = tx.send(json!({ "error": { "message": "the desktop driver stopped while this call ran" } }));
                }
            });
        }
        let d = Arc::new(Driver {
            stdin: Mutex::new(stdin),
            pending,
            next: AtomicU64::new(1),
            _child: Mutex::new(child),
            ended,
        });
        let init = d
            .request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "whiq-connector", "version": env!("CARGO_PKG_VERSION") } }))
            .await?;
        if init.get("error").is_some() {
            return Err(format!(
                "the desktop driver refused to start its session: {}",
                init["error"]
            ));
        }
        d.notify("notifications/initialized", json!({})).await?;
        Ok(d)
    }

    async fn write(&self, msg: Value) -> Result<(), String> {
        let mut s = serde_json::to_vec(&msg).map_err(|e| e.to_string())?;
        s.push(b'\n');
        let mut w = self.stdin.lock().await;
        w.write_all(&s)
            .await
            .map_err(|e| format!("the desktop driver is not listening: {e}"))?;
        w.flush()
            .await
            .map_err(|e| format!("the desktop driver is not listening: {e}"))
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    /// One JSON-RPC request; its whole answer (result or error).
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if let Some(why) = self.ended.lock().await.clone() {
            return Err(format!("the desktop driver stopped ({why})"));
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        if let Err(e) = self
            .write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await
        {
            self.pending.lock().await.remove(&id);
            return Err(e);
        }
        rx.await
            .map_err(|_| "the desktop driver stopped while this call ran".to_string())
    }

    /// A driver tool's answer: MCP's `result` (content, structuredContent, isError), or the error in words.
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let v = self
            .request("tools/call", json!({ "name": tool, "arguments": args }))
            .await?;
        if let Some(e) = v.get("error") {
            return Err(e
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| e.to_string()));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn is_running(&self) -> bool {
        self.ended.lock().await.is_none()
    }
}
