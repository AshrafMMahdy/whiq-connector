//! The connector's one connection: a WebSocket OUT to the platform (as the browser extension's), so nothing has to reach this computer.
//! TLS uses the system's own certificate store (Windows: SChannel), so a company that inspects TLS with its own root works as the
//! browser does. A proxy is taken from HTTPS_PROXY / HTTP_PROXY, else (Windows) from the user's Internet settings; a proxy that needs
//! a sign-in, and a proxy configuration script (PAC), are said in words — the connector does not sign in to a proxy.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{client_async_tls_with_config, MaybeTlsStream, WebSocketStream};
use url::Url;

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The link's WebSocket address for a platform address ("https://x" → "wss://x/api/desktop-link/ws").
pub fn ws_url(platform: &str) -> Result<Url, String> {
    let mut u = Url::parse(platform.trim()).map_err(|_| format!("\"{platform}\" is not an address — type it as you open White Hat IQ in the browser, e.g. https://app.example.com"))?;
    let scheme = match u.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(format!("\"{other}:\" is not a web address — type it as you open White Hat IQ in the browser (https://…)")),
    };
    u.set_scheme(scheme)
        .map_err(|_| "this address cannot be used".to_string())?;
    u.set_path("/api/desktop-link/ws");
    u.set_query(None);
    u.set_fragment(None);
    Ok(u)
}

/// The proxy to use for `target`, if any: "host:port".
fn proxy_for(target: &Url) -> Result<Option<String>, String> {
    let host = target.host_str().unwrap_or_default();
    if host == "localhost" || host == "127.0.0.1" || host == "::1" {
        return Ok(None);
    }
    for var in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                let p = Url::parse(v.trim()).ok().and_then(|u| {
                    Some(format!("{}:{}", u.host_str()?, u.port_or_known_default()?))
                });
                return Ok(Some(p.unwrap_or_else(|| v.trim().to_string())));
            }
        }
    }
    windows_proxy(host)
}

#[cfg(windows)]
fn windows_proxy(host: &str) -> Result<Option<String>, String> {
    use winreg::enums::HKEY_CURRENT_USER;
    let Ok(key) = winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
    else {
        return Ok(None);
    };
    let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
    let server: String = key.get_value("ProxyServer").unwrap_or_default();
    let bypass: String = key.get_value("ProxyOverride").unwrap_or_default();
    let pac: String = key.get_value("AutoConfigURL").unwrap_or_default();
    if enabled != 0 && !server.trim().is_empty() {
        if bypass.split(';').any(|b| bypass_matches(b.trim(), host)) {
            return Ok(None);
        }
        // "host:port", or per scheme "http=h:p;https=h:p"
        let pick = server
            .split(';')
            .find_map(|p| p.strip_prefix("https="))
            .or_else(|| server.split(';').find_map(|p| p.strip_prefix("http=")))
            .unwrap_or(server.as_str());
        return Ok(Some(pick.trim().to_string()));
    }
    if !pac.trim().is_empty() {
        // a proxy configuration script: tried direct; if that fails, the caller says so
        return Ok(None);
    }
    Ok(None)
}

#[cfg(windows)]
fn bypass_matches(rule: &str, host: &str) -> bool {
    if rule.is_empty() {
        return false;
    }
    if rule == "<local>" {
        return !host.contains('.');
    }
    let r = rule.to_lowercase();
    let h = host.to_lowercase();
    match r.strip_prefix("*.") {
        Some(suffix) => h.ends_with(&format!(".{suffix}")) || h == suffix,
        None => h == r,
    }
}

#[cfg(not(windows))]
fn windows_proxy(_host: &str) -> Result<Option<String>, String> {
    Ok(None)
}

/// Whether this Windows user's settings name a proxy configuration script (for the words when a direct connection fails).
pub fn pac_in_use() -> bool {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        if let Ok(key) = winreg::RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
        {
            let pac: String = key.get_value("AutoConfigURL").unwrap_or_default();
            return !pac.trim().is_empty();
        }
    }
    false
}

/// A TCP connection to `host:port`, through the proxy when there is one (HTTP CONNECT).
async fn tcp_to(target: &Url) -> Result<TcpStream, String> {
    let host = target
        .host_str()
        .ok_or("the address has no host")?
        .to_string();
    let port = target
        .port_or_known_default()
        .ok_or("the address has no port")?;
    match proxy_for(target)? {
        None => TcpStream::connect((host.as_str(), port)).await.map_err(|e| {
            let pac = if pac_in_use() { " This computer's network settings use a proxy configuration script, which the connector does not read: ask IT to let it reach this address directly, or to set the proxy for it." } else { "" };
            format!("{host}:{port} could not be reached ({e}).{pac}")
        }),
        Some(proxy) => {
            let mut s = TcpStream::connect(proxy.as_str()).await.map_err(|e| format!("the proxy {proxy} (this computer's network settings) could not be reached: {e}"))?;
            let req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: {}\r\n\r\n", user_agent());
            s.write_all(req.as_bytes()).await.map_err(|e| format!("the proxy {proxy} closed the connection: {e}"))?;
            // the proxy's answer, up to its blank line
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                let n = s.read(&mut byte).await.map_err(|e| format!("the proxy {proxy} closed the connection: {e}"))?;
                if n == 0 {
                    return Err(format!("the proxy {proxy} closed the connection before answering"));
                }
                head.push(byte[0]);
            }
            let status = String::from_utf8_lossy(&head);
            let code = status.split_whitespace().nth(1).unwrap_or("");
            match code {
                "200" => Ok(s),
                "407" => Err(format!("the proxy {proxy} asks for a sign-in, which the connector does not give: ask IT to let it reach {host} without one")),
                _ => Err(format!("the proxy {proxy} refused to reach {host}:{port} ({})", status.lines().next().unwrap_or("").trim())),
            }
        }
    }
}

/// "WhiteHatIQ-Connector/<version> (<computer name>)" — the platform names the linked computer by it.
pub fn user_agent() -> String {
    format!(
        "WhiteHatIQ-Connector/{} ({})",
        env!("CARGO_PKG_VERSION"),
        gethostname::gethostname().to_string_lossy()
    )
}

pub async fn connect(platform: &str) -> Result<Ws, String> {
    let url = ws_url(platform)?;
    let tcp = tcp_to(&url).await?;
    let mut req = url
        .as_str()
        .into_client_request()
        .map_err(|e| e.to_string())?;
    if let Ok(v) = HeaderValue::from_str(&user_agent()) {
        req.headers_mut().insert("user-agent", v);
    }
    let (ws, _resp) = client_async_tls_with_config(req, tcp, None, None).await.map_err(|e| match e {
        tokio_tungstenite::tungstenite::Error::Http(r) if r.status() == 404 => format!("{platform} has no connector link (it may be an older or public platform): check the address"),
        tokio_tungstenite::tungstenite::Error::Tls(t) => format!("the secure connection to {platform} failed ({t}): if your company inspects secure traffic, its certificate must be trusted on this computer"),
        other => format!("{platform} did not take the connection: {other}"),
    })?;
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_link_address_follows_the_platform_address() {
        assert_eq!(
            ws_url("https://app.example.com/").unwrap().as_str(),
            "wss://app.example.com/api/desktop-link/ws"
        );
        assert_eq!(
            ws_url("http://localhost:5900/chat?x=1").unwrap().as_str(),
            "ws://localhost:5900/api/desktop-link/ws"
        );
        assert!(ws_url("ftp://x").unwrap_err().contains("not a web address"));
        assert!(ws_url("app.example.com")
            .unwrap_err()
            .contains("not an address"));
    }
}
