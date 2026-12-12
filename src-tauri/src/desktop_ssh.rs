//! HTTPS gateway used by Claude Desktop instances that run behind an SSH tunnel or on
//! another machine. Only the gateway URL is stored (no credentials, no conversations).
use std::{fs, time::Duration};

const FILE: &str = "desktop-ssh-url.txt";

fn path() -> std::path::PathBuf {
    crate::config::get_app_config_dir().join(FILE)
}

/// A plain `https://host[:port][/path]` origin: no user info, query or fragment.
pub fn normalize(raw: &str) -> Result<String, &'static str> {
    let raw = raw.trim();
    let url = tauri::Url::parse(raw).map_err(|_| "invalid_url")?;
    if url.scheme() != "https" {
        return Err("not_https");
    }
    if url.host_str().is_none()
        || url.password().is_some()
        || !url.username().is_empty()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid_url");
    }
    Ok(raw.trim_end_matches('/').to_owned())
}

#[tauri::command]
pub fn get_desktop_ssh_gateway() -> Option<String> {
    crate::desktop_restart::ssh_gateway()
}

/// Saves the gateway, or forgets it when `url` is empty.
#[tauri::command]
pub fn set_desktop_ssh_gateway(url: Option<String>) -> Result<(), String> {
    let file = path();
    match url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => match fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        },
        Some(raw) => {
            let url = normalize(raw).map_err(str::to_owned)?;
            crate::config::atomic_write(&file, url.as_bytes()).map_err(|e| e.to_string())
        }
    }
}

fn classify(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        return "timeout";
    }
    let mut text = e.to_string().to_lowercase();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text.push(' ');
        text.push_str(&s.to_string().to_lowercase());
        source = s.source();
    }
    // OS messages are localized, so rely on hyper's fixed prefixes and error kinds instead.
    // A connect error that is neither DNS nor TCP happened after the socket was open: TLS.
    if text.contains("dns error") {
        "dns"
    } else if text.contains("tcp connect error") {
        "refused"
    } else if e.is_connect() || text.contains("certificate") || text.contains("tls") {
        "tls"
    } else {
        "network"
    }
}

/// Asks the gateway's `/health` (never sends credentials or the gateway token).
/// Errors are short codes the UI translates.
pub(crate) async fn probe(base: &str) -> Result<(), &'static str> {
    let url = tauri::Url::parse(base).map_err(|_| "invalid_url")?;
    let host = url.host_str().ok_or("invalid_url")?;
    let origin = match url.port() {
        Some(p) => format!("{}://{host}:{p}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| "network")?;
    let response = client
        .get(format!("{origin}/health"))
        .send()
        .await
        .map_err(|e| classify(&e))?;
    match response.status().as_u16() {
        200..=299 => Ok(()),
        401 | 403 => Err("credentials"),
        404 => Err("not_gateway"),
        _ => Err("server"),
    }
}

#[tauri::command]
pub async fn test_desktop_ssh_gateway(url: String) -> Result<(), String> {
    let url = normalize(&url).map_err(str::to_owned)?;
    probe(&url).await.map_err(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVars;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn serve(status: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn only_plain_https_origins_are_accepted() {
        assert_eq!(
            normalize(" https://gw.example.com:1/x/ "),
            Ok("https://gw.example.com:1/x".into())
        );
        for (bad, why) in [
            ("http://gw.example.com", "not_https"),
            ("ssh://gw.example.com", "not_https"),
            ("https://u:p@gw.example.com", "invalid_url"),
            ("https://u@gw.example.com", "invalid_url"),
            ("https://gw.example.com?x=1", "invalid_url"),
            ("https://gw.example.com#a", "invalid_url"),
            ("gw.example.com", "invalid_url"),
            ("", "invalid_url"),
        ] {
            assert_eq!(normalize(bad), Err(why), "{bad}");
        }
    }

    #[test]
    #[serial_test::serial]
    fn set_get_and_clear_round_trip_without_touching_other_files() {
        let home = tempfile::tempdir().unwrap();
        let _env = EnvVars::new().set("CC_SWITCH_TEST_HOME", home.path());
        assert_eq!(get_desktop_ssh_gateway(), None);
        set_desktop_ssh_gateway(Some("http://insecure.example.com".into())).unwrap_err();
        assert_eq!(
            get_desktop_ssh_gateway(),
            None,
            "a rejected URL is not saved"
        );
        set_desktop_ssh_gateway(Some("https://gw.example.com:15722/".into())).unwrap();
        assert_eq!(
            get_desktop_ssh_gateway().as_deref(),
            Some("https://gw.example.com:15722")
        );
        set_desktop_ssh_gateway(Some("  ".into())).unwrap();
        assert_eq!(get_desktop_ssh_gateway(), None);
        set_desktop_ssh_gateway(None).unwrap(); // clearing twice is fine
    }

    #[tokio::test]
    async fn probe_tells_apart_ok_credentials_missing_route_and_server_errors() {
        assert_eq!(probe(&serve("200 OK").await).await, Ok(()));
        assert_eq!(
            probe(&serve("401 Unauthorized").await).await,
            Err("credentials")
        );
        assert_eq!(
            probe(&serve("403 Forbidden").await).await,
            Err("credentials")
        );
        assert_eq!(
            probe(&serve("404 Not Found").await).await,
            Err("not_gateway")
        );
        assert_eq!(
            probe(&serve("302 Found").await).await,
            Err("server"),
            "redirects are not followed"
        );
        assert_eq!(probe(&serve("502 Bad Gateway").await).await, Err("server"));
    }

    #[tokio::test]
    async fn probe_reports_network_failures() {
        // Closed port: nobody listens any more once the listener is dropped.
        let closed = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        assert_eq!(probe(&closed).await, Err("refused"));
        assert_eq!(probe("http://nonexistent.invalid").await, Err("dns"));
        // TLS to a plain-HTTP server fails in the handshake, not as a refused connection.
        let plain = serve("200 OK").await.replace("http://", "https://");
        assert_eq!(probe(&plain).await, Err("tls"));
        assert_eq!(probe("not a url").await, Err("invalid_url"));
    }
}
