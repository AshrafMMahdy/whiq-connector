//! The chat's "Open the connector" (the platform's "Link your computer" card): a `whiq-connector://link?platform=<address>` link the
//! installer registers for this user. It hands the connector the platform's address so nobody types it; the person still confirms it in
//! the window ("Link this computer to …?") and types the code the connector then shows on the card — a link alone never links.
//! When the connector already runs, the link reaches the running one through a named pipe of this user's session (Windows).

/// The platform's address a `whiq-connector://link?platform=…` link names, as an origin ("https://host[:port]").
pub fn platform_of(link: &str) -> Result<String, String> {
    let u = url::Url::parse(link.trim())
        .map_err(|e| format!("the link is not one the connector reads ({e})"))?;
    if !u.scheme().eq_ignore_ascii_case("whiq-connector") {
        return Err(format!(
            "the link is not a connector link (it starts with \"{}:\")",
            u.scheme()
        ));
    }
    // whiq-connector://link?… names "link" as its host; whiq-connector:link?… as its path
    let what = u
        .host_str()
        .map(str::to_string)
        .unwrap_or_else(|| u.path().trim_matches('/').to_string());
    if what != "link" {
        return Err(format!(
            "the connector knows no \"{what}\" link: only whiq-connector://link?platform=…"
        ));
    }
    let p = u
        .query_pairs()
        .find(|(k, _)| k == "platform")
        .map(|(_, v)| v.into_owned())
        .ok_or("the link names no platform (?platform=…)")?;
    origin_of(&p)
}

/// An http(s) address as its origin, or why it is not one.
pub fn origin_of(address: &str) -> Result<String, String> {
    let u = url::Url::parse(address.trim())
        .map_err(|e| format!("\"{address}\" is not a web address ({e})"))?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err(format!(
            "\"{address}\" is not a platform's address (an http or https address)"
        ));
    }
    Ok(u.origin().ascii_serialization())
}

/// Whether two addresses name the same platform (same scheme, host and port).
pub fn same_platform(a: &str, b: &str) -> bool {
    matches!((origin_of(a), origin_of(b)), (Ok(x), Ok(y)) if x == y)
}

#[cfg(windows)]
mod pipe {
    use crate::state::{Cmd, Shared};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
    use tokio::sync::mpsc::UnboundedSender;

    /// One pipe per signed-in user and Windows session (the connector runs once per session).
    fn name() -> String {
        let mut session: u32 = 0;
        // SAFETY: the current process's id and a valid out pointer.
        unsafe {
            windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(
                std::process::id(),
                &mut session,
            )
        };
        let user: String = std::env::var("USERNAME")
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        format!(r"\\.\pipe\WhiteHatIQConnector-{session}-{user}")
    }

    /// The running connector: each link the chat hands over reaches it here (its window then asks the person).
    pub async fn serve(tx: UnboundedSender<Cmd>, shared: Shared) {
        let name = name();
        let mut server = match ServerOptions::new().first_pipe_instance(true).create(&name) {
            Ok(s) => s,
            Err(e) => {
                shared.update(|v| v.problem = format!("\"Open the connector\" in the chat cannot reach this connector ({e}): link it here with the platform's address instead."));
                return;
            }
        };
        loop {
            if let Err(e) = server.connect().await {
                shared.update(|v| v.problem = format!("\"Open the connector\" in the chat stopped reaching this connector ({e}): close it and open it again."));
                return;
            }
            let conn = server;
            server = match ServerOptions::new().create(&name) {
                Ok(s) => s,
                Err(e) => {
                    shared.update(|v| v.problem = format!("\"Open the connector\" in the chat stopped reaching this connector ({e}): close it and open it again."));
                    return;
                }
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut line = String::new();
                if BufReader::new(conn).read_line(&mut line).await.is_ok() {
                    if let Some(p) = line.trim().strip_prefix("offer ") {
                        let _ = tx.send(Cmd::Offer(p.to_string()));
                    }
                }
            });
        }
    }

    /// A second start, from the chat's link: the platform's address goes to the running connector, which may come to the front.
    pub fn forward(platform: &str) -> Result<(), String> {
        // SAFETY: plain call; lets the running connector take the foreground this process was given by the browser.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY,
            )
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async {
            let mut c = ClientOptions::new()
                .open(name())
                .map_err(|e| e.to_string())?;
            c.write_all(format!("offer {platform}\n").as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            c.flush().await.map_err(|e| e.to_string())
        })
    }
}

#[cfg(windows)]
pub use pipe::{forward, serve};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_chats_link() {
        assert_eq!(
            platform_of("whiq-connector://link?platform=https%3A%2F%2Fapp.example.com").unwrap(),
            "https://app.example.com"
        );
        assert_eq!(
            platform_of("WHIQ-CONNECTOR://link?platform=http://localhost:5900/").unwrap(),
            "http://localhost:5900"
        );
        assert_eq!(
            platform_of("whiq-connector:link?platform=https://a.b/chat/x").unwrap(),
            "https://a.b"
        );
        assert!(platform_of("whiq-connector://unlink?platform=https://a.b")
            .unwrap_err()
            .contains("no \"unlink\" link"));
        assert!(platform_of("whiq-connector://link")
            .unwrap_err()
            .contains("names no platform"));
        assert!(platform_of("whiq-connector://link?platform=file:///c:/x")
            .unwrap_err()
            .contains("not a platform's address"));
        assert!(platform_of("https://a.b")
            .unwrap_err()
            .contains("not a connector link"));
        assert!(same_platform("https://a.b/", "https://a.b"));
        assert!(!same_platform("https://a.b", "http://a.b"));
        assert!(!same_platform("", "https://a.b"));
    }
}
