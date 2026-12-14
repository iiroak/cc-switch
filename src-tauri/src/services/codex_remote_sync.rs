//! Mirrors local Codex `auth.json` changes to registered SSH hosts and coordinates
//! restarting both the local Codex Desktop app and the remote `codex app-server`.

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::Mutex as AsyncMutex;

use crate::app_config::AppType;
use crate::config::sorted_json_bytes;
use crate::database::Database;
use crate::mode::current::{provider_for, Purpose};
use crate::provider::Provider;
use crate::proxy::providers::codex_oauth_auth::CodexOAuthManager;
use crate::services::codex_desktop_restart;
use crate::services::provider::codex_direct;
use crate::settings::{self, CodexRemoteHost, CodexRemoteRestartPolicy};

const SSH_TIMEOUT_SECS: u64 = 25;
const REMOTE_KEYRING_EXIT_CODE: i32 = 42;
pub const CODEX_REMOTE_SYNC_EVENT: &str = "codex-remote-sync-result";

static COORDINATOR: OnceLock<CoordinatorState> = OnceLock::new();
static SYNC_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

struct CoordinatorState {
    app_handle: AppHandle,
    db: Arc<Database>,
    oauth_manager: Arc<CodexOAuthManager>,
}

pub fn init_coordinator(
    app_handle: AppHandle,
    db: Arc<Database>,
    oauth_manager: Arc<CodexOAuthManager>,
) {
    let _ = COORDINATOR.set(CoordinatorState {
        app_handle,
        db,
        oauth_manager,
    });
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SshConfigAlias {
    pub alias: String,
    pub host_name: Option<String>,
    pub user: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexRemoteProbeReport {
    pub ok: bool,
    pub host_id: String,
    pub uses_keyring: bool,
    pub app_server_running: bool,
    pub has_auth: bool,
    pub remote_email: Option<String>,
    pub remote_account_id: Option<String>,
    pub remote_auth_mode: Option<String>,
    pub remote_last_refresh: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexRemoteSyncHostResult {
    pub host_id: String,
    pub label: String,
    pub ssh_target: String,
    pub ok: bool,
    pub app_server_running: bool,
    pub restarted_remote: bool,
    pub needs_restart_confirm: bool,
    pub adopted_refresh_token: bool,
    pub remote_email: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexRemoteSyncBatchEvent {
    pub hosts: Vec<CodexRemoteSyncHostResult>,
    pub local_restarted: bool,
    pub local_restart_error: Option<String>,
}

pub fn validate_ssh_target(raw: &str) -> Result<String, String> {
    let target = raw.trim();
    if target.is_empty() || target.len() > 255 {
        return Err("SSH host target must be 1-255 characters".to_string());
    }
    if target.starts_with('-') {
        return Err("SSH host target cannot start with '-'".to_string());
    }
    if target.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("SSH host target cannot contain whitespace or control characters".to_string());
    }
    Ok(target.to_string())
}

pub fn validate_remote_codex_home(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let value = if trimmed.is_empty() {
        "~/.codex"
    } else {
        trimmed
    };
    if value.chars().any(|c| c.is_control()) {
        return Err("Remote CODEX_HOME cannot contain control characters".to_string());
    }
    if value != "/" && value != "~" {
        Ok(value.trim_end_matches('/').to_string())
    } else {
        Ok(value.to_string())
    }
}

fn shell_single_quote(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('\'');
    for ch in input.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub(crate) fn remote_codex_home_expr(raw: &str) -> Result<String, String> {
    let clean = validate_remote_codex_home(raw)?;
    if clean == "~" {
        return Ok("\"$HOME\"".to_string());
    }
    if let Some(rest) = clean.strip_prefix("~/") {
        return Ok(format!("\"$HOME\"/{}", shell_single_quote(rest)));
    }
    Ok(shell_single_quote(&clean))
}

/// Parses `~/.ssh/config` (and any `Include` files relative to `~/.ssh`) into selectable host aliases.
pub fn list_ssh_config_hosts() -> Vec<SshConfigAlias> {
    let ssh_dir = crate::config::get_home_dir().join(".ssh");
    let root_cfg = ssh_dir.join("config");
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    collect_ssh_config_file(&root_cfg, &ssh_dir, &mut visited, &mut out, 0);
    out
}

fn collect_ssh_config_file(
    path: &Path,
    ssh_dir: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<SshConfigAlias>,
    depth: u8,
) {
    if depth > 3 {
        return;
    }
    let Ok(canon) = path.canonicalize() else {
        return;
    };
    if !visited.insert(canon) {
        return;
    }
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    let mut parsed = parse_ssh_config_str(&content);
    for alias in parsed.aliases.drain(..) {
        if !out.iter().any(|existing| existing.alias == alias.alias) {
            out.push(alias);
        }
    }
    for inc in parsed.includes {
        for resolved in expand_ssh_include(ssh_dir, &inc) {
            collect_ssh_config_file(&resolved, ssh_dir, visited, out, depth + 1);
        }
    }
}

fn expand_ssh_include(ssh_dir: &Path, pattern: &str) -> Vec<PathBuf> {
    let pat_path = if let Some(rest) = pattern.strip_prefix("~/") {
        crate::config::get_home_dir().join(rest)
    } else {
        let p = PathBuf::from(pattern);
        if p.is_absolute() {
            p
        } else {
            ssh_dir.join(p)
        }
    };
    let s = pat_path.to_string_lossy();
    if !s.contains('*') && !s.contains('?') {
        return vec![pat_path];
    }
    let Some(parent) = pat_path.parent() else {
        return Vec::new();
    };
    let Some(file_pat) = pat_path.file_name().and_then(|f| f.to_str()) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| simple_wildcard_match(file_pat, name))
        })
        .collect()
}

fn simple_wildcard_match(pattern: &str, text: &str) -> bool {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        text.starts_with(prefix)
            && text.ends_with(suffix)
            && text.len() >= prefix.len() + suffix.len()
    } else {
        pattern == text
    }
}

pub(crate) struct ParsedSshConfig {
    pub(crate) aliases: Vec<SshConfigAlias>,
    pub(crate) includes: Vec<String>,
}

pub(crate) fn parse_ssh_config_str(content: &str) -> ParsedSshConfig {
    let mut aliases: Vec<SshConfigAlias> = Vec::new();
    let mut includes: Vec<String> = Vec::new();
    let mut current_indices: Vec<usize> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let rest: Vec<&str> = parts.collect();
        if rest.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("Include") {
            for item in rest {
                includes.push(item.trim_matches('"').to_string());
            }
            continue;
        }
        if key.eq_ignore_ascii_case("Match") {
            current_indices.clear();
            continue;
        }
        if key.eq_ignore_ascii_case("Host") {
            current_indices.clear();
            for raw_alias in rest {
                let alias = raw_alias.trim_matches('"');
                if alias.is_empty()
                    || alias.contains('*')
                    || alias.contains('?')
                    || alias.starts_with('!')
                {
                    continue;
                }
                if let Some(existing) = aliases.iter().position(|a| a.alias == alias) {
                    current_indices.push(existing);
                } else {
                    aliases.push(SshConfigAlias {
                        alias: alias.to_string(),
                        host_name: None,
                        user: None,
                    });
                    current_indices.push(aliases.len() - 1);
                }
            }
            continue;
        }
        let value = rest.join(" ").trim_matches('"').to_string();
        if key.eq_ignore_ascii_case("HostName") {
            for &idx in &current_indices {
                if aliases[idx].host_name.is_none() {
                    aliases[idx].host_name = Some(value.clone());
                }
            }
        } else if key.eq_ignore_ascii_case("User") {
            for &idx in &current_indices {
                if aliases[idx].user.is_none() {
                    aliases[idx].user = Some(value.clone());
                }
            }
        }
    }
    ParsedSshConfig { aliases, includes }
}

fn decode_jwt_claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .or_else(|_| STANDARD.decode(payload))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

pub(crate) struct AuthMetadata {
    pub email: Option<String>,
    pub account_id: Option<String>,
    pub auth_mode: Option<String>,
    pub last_refresh: Option<String>,
}

pub(crate) fn extract_auth_metadata(auth: &Value) -> AuthMetadata {
    let account_id = auth
        .pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let email = auth
        .pointer("/tokens/id_token")
        .and_then(Value::as_str)
        .and_then(decode_jwt_claims)
        .and_then(|claims| {
            claims
                .get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let auth_mode = auth
        .get("auth_mode")
        .and_then(Value::as_str)
        .map(str::to_string);
    let last_refresh = auth
        .get("last_refresh")
        .and_then(Value::as_str)
        .map(str::to_string);
    AuthMetadata {
        email,
        account_id,
        auth_mode,
        last_refresh,
    }
}

fn ssh_binary() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            let candidate = PathBuf::from(root)
                .join("System32")
                .join("OpenSSH")
                .join("ssh.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("ssh")
}

struct SshOutput {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_ssh_script(ssh_target: &str, script: &str) -> Result<SshOutput, String> {
    run_ssh_script_with_timeout(ssh_target, script, SSH_TIMEOUT_SECS)
}

fn run_ssh_script_with_timeout(
    ssh_target: &str,
    script: &str,
    timeout_secs: u64,
) -> Result<SshOutput, String> {
    let target = validate_ssh_target(ssh_target)?;
    // On Windows/Unix, allow tests to override `ssh` via PATH when `ssh` exists in PATH,
    // preferring PATH over the System32 fallback so mocked `ssh` scripts work in unit tests.
    let bin = if command_in_path("ssh") {
        PathBuf::from("ssh")
    } else {
        ssh_binary()
    };

    let mut cmd = Command::new(bin);
    cmd.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=2",
        "--",
        &target,
        "sh -s",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start ssh: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let normalized = script.replace("\r\n", "\n");
        if let Err(e) = stdin.write_all(normalized.as_bytes()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Failed to write SSH script to stdin: {e}"));
        }
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(format!(
                        "SSH command to '{target}' timed out after {timeout_secs}s"
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for ssh: {e}"));
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(SshOutput {
        exit_code: status.code(),
        stdout,
        stderr,
    })
}

fn command_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        #[cfg(windows)]
        {
            dir.join(format!("{name}.exe")).is_file()
                || dir.join(format!("{name}.cmd")).is_file()
                || dir.join(format!("{name}.bat")).is_file()
        }
        #[cfg(not(windows))]
        {
            dir.join(name).is_file()
        }
    })
}

pub(crate) fn build_probe_script(codex_home: &str) -> Result<String, String> {
    let home_expr = remote_codex_home_expr(codex_home)?;
    Ok(format!(
        r#"set -eu
H={home_expr}
KEYRING=0
if [ -f "$H/config.toml" ] && grep -Eq '^[[:space:]]*cli_auth_credentials_store[[:space:]]*=[[:space:]]*["'\''](keyring|auto)["'\'']' "$H/config.toml"; then
  KEYRING=1
fi
APP_SERVER=0
if pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' >/dev/null 2>&1; then
  APP_SERVER=1
fi
HAS_AUTH=0
if [ -f "$H/auth.json" ]; then
  HAS_AUTH=1
fi
printf 'CCS_PROBE:%s:%s:%s\n' "$KEYRING" "$APP_SERVER" "$HAS_AUTH"
if [ "$HAS_AUTH" = 1 ]; then
  base64 < "$H/auth.json" | tr -d '\r\n'
  printf '\n'
fi
"#
    ))
}

pub(crate) fn build_push_script(
    codex_home: &str,
    auth_bytes: &[u8],
    restart_app_server: bool,
) -> Result<String, String> {
    let home_expr = remote_codex_home_expr(codex_home)?;
    let b64 = STANDARD.encode(auth_bytes);
    let restart_block = if restart_app_server {
        r#"
PIDS=$(pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' || true)
RESTARTED=0
if [ -n "$PIDS" ]; then
  RESTARTED=1
  kill -TERM $PIDS 2>/dev/null || true
  i=0
  while [ $i -lt 25 ] && pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' >/dev/null 2>&1; do
    sleep 0.2
    i=$((i + 1))
  done
  PIDS=$(pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' || true)
  if [ -n "$PIDS" ]; then
    kill -KILL $PIDS 2>/dev/null || true
  fi
fi
pkill -u "$(id -u)" -f 'codex app-server proxy' 2>/dev/null || true
APP_SERVER=0
if pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' >/dev/null 2>&1; then
  APP_SERVER=1
fi
printf 'CCS_PUSH:%s:%s\n' "$APP_SERVER" "$RESTARTED"
"#
    } else {
        r#"
APP_SERVER=0
if pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' >/dev/null 2>&1; then
  APP_SERVER=1
fi
printf 'CCS_PUSH:%s:0\n' "$APP_SERVER"
"#
    };

    Ok(format!(
        r#"set -eu
H={home_expr}
umask 077
mkdir -p "$H"
if [ -f "$H/config.toml" ] && grep -Eq '^[[:space:]]*cli_auth_credentials_store[[:space:]]*=[[:space:]]*["'\''](keyring|auto)["'\'']' "$H/config.toml"; then
  echo "CCS_ERR:KEYRING" >&2
  exit {REMOTE_KEYRING_EXIT_CODE}
fi
[ -f "$H/auth.json" ] && cp "$H/auth.json" "$H/auth.json.ccswitch.bak"
{{ base64 -d 2>/dev/null || base64 -D; }} <<'__CCS_AUTH_B64__' > "$H/auth.json.tmp"
{b64}
__CCS_AUTH_B64__
mv "$H/auth.json.tmp" "$H/auth.json"
chmod 600 "$H/auth.json"
{restart_block}
"#
    ))
}

pub(crate) fn build_restart_script() -> &'static str {
    r#"set -eu
PIDS=$(pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' || true)
RESTARTED=0
if [ -n "$PIDS" ]; then
  RESTARTED=1
  kill -TERM $PIDS 2>/dev/null || true
  i=0
  while [ $i -lt 25 ] && pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' >/dev/null 2>&1; do
    sleep 0.2
    i=$((i + 1))
  done
  PIDS=$(pgrep -u "$(id -u)" -f 'codex.*app-server.*--listen' || true)
  if [ -n "$PIDS" ]; then
    kill -KILL $PIDS 2>/dev/null || true
  fi
fi
pkill -u "$(id -u)" -f 'codex app-server proxy' 2>/dev/null || true
printf 'CCS_RESTART:%s\n' "$RESTARTED"
"#
}

struct RawProbe {
    uses_keyring: bool,
    app_server_running: bool,
    remote_auth: Option<Value>,
}

fn probe_raw(host: &CodexRemoteHost) -> Result<RawProbe, String> {
    let script = build_probe_script(&host.codex_home)?;
    let out = run_ssh_script(&host.ssh_target, &script)?;
    if out.exit_code != Some(0) {
        let msg = out.stderr.trim();
        return Err(if msg.is_empty() {
            format!("SSH probe exited with {:?}", out.exit_code)
        } else {
            msg.to_string()
        });
    }
    let mut lines = out.stdout.lines();
    let header = lines
        .find(|l| l.starts_with("CCS_PROBE:"))
        .ok_or_else(|| "Unexpected SSH probe output".to_string())?;
    let parts: Vec<&str> = header.trim().split(':').collect();
    if parts.len() != 4 {
        return Err("Malformed SSH probe header".to_string());
    }
    let uses_keyring = parts[1] == "1";
    let app_server_running = parts[2] == "1";
    let has_auth = parts[3] == "1";

    let remote_auth = if has_auth {
        let b64 = lines
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<String>();
        if b64.is_empty() {
            None
        } else {
            let bytes = STANDARD
                .decode(&b64)
                .map_err(|e| format!("Failed to decode remote auth.json: {e}"))?;
            serde_json::from_slice::<Value>(&bytes).ok()
        }
    } else {
        None
    };

    Ok(RawProbe {
        uses_keyring,
        app_server_running,
        remote_auth,
    })
}

pub fn probe_host(host: &CodexRemoteHost) -> CodexRemoteProbeReport {
    match probe_raw(host) {
        Ok(raw) => {
            let meta = raw.remote_auth.as_ref().map(extract_auth_metadata);
            CodexRemoteProbeReport {
                ok: !raw.uses_keyring,
                host_id: host.id.clone(),
                uses_keyring: raw.uses_keyring,
                app_server_running: raw.app_server_running,
                has_auth: raw.remote_auth.is_some(),
                remote_email: meta.as_ref().and_then(|m| m.email.clone()),
                remote_account_id: meta.as_ref().and_then(|m| m.account_id.clone()),
                remote_auth_mode: meta.as_ref().and_then(|m| m.auth_mode.clone()),
                remote_last_refresh: meta.and_then(|m| m.last_refresh),
                error: raw.uses_keyring.then(|| {
                    "Remote host stores credentials in keyring; auth.json sync is unsupported"
                        .to_string()
                }),
            }
        }
        Err(err) => CodexRemoteProbeReport {
            ok: false,
            host_id: host.id.clone(),
            uses_keyring: false,
            app_server_running: false,
            has_auth: false,
            remote_email: None,
            remote_account_id: None,
            remote_auth_mode: None,
            remote_last_refresh: None,
            error: Some(err),
        },
    }
}

pub fn restart_remote_host(host: &CodexRemoteHost) -> Result<bool, String> {
    let out = run_ssh_script(&host.ssh_target, build_restart_script())?;
    if out.exit_code != Some(0) {
        let msg = out.stderr.trim();
        return Err(if msg.is_empty() {
            format!("SSH restart exited with {:?}", out.exit_code)
        } else {
            msg.to_string()
        });
    }
    Ok(out
        .stdout
        .lines()
        .find(|l| l.starts_with("CCS_RESTART:"))
        .is_some_and(|l| l.trim().ends_with(":1")))
}

pub(crate) async fn sync_single_host(
    host: &CodexRemoteHost,
    auth_bytes: &[u8],
    policy: &CodexRemoteRestartPolicy,
    oauth_manager: Option<&Arc<CodexOAuthManager>>,
) -> CodexRemoteSyncHostResult {
    let label = if host.label.trim().is_empty() {
        host.ssh_target.clone()
    } else {
        host.label.clone()
    };

    let mut adopted = false;
    if let Some(manager) = oauth_manager {
        if let Ok(raw) = probe_raw(host) {
            if raw.uses_keyring {
                return CodexRemoteSyncHostResult {
                    host_id: host.id.clone(),
                    label,
                    ssh_target: host.ssh_target.clone(),
                    ok: false,
                    app_server_running: raw.app_server_running,
                    restarted_remote: false,
                    needs_restart_confirm: false,
                    adopted_refresh_token: false,
                    remote_email: None,
                    error: Some(
                        "Remote host uses keyring auth store; auth.json sync is unsupported"
                            .to_string(),
                    ),
                };
            }
            if let Some(remote_auth) = raw.remote_auth.as_ref() {
                if let Ok(Some(_)) = manager.adopt_remote_auth_if_matching(remote_auth).await {
                    adopted = true;
                }
            }
        }
    }

    push_bytes_to_host(host, auth_bytes, policy, adopted)
}

fn push_bytes_to_host(
    host: &CodexRemoteHost,
    auth_bytes: &[u8],
    policy: &CodexRemoteRestartPolicy,
    adopted: bool,
) -> CodexRemoteSyncHostResult {
    let label = if host.label.trim().is_empty() {
        host.ssh_target.clone()
    } else {
        host.label.clone()
    };
    let restart_now = matches!(policy, CodexRemoteRestartPolicy::Auto);
    let script = match build_push_script(&host.codex_home, auth_bytes, restart_now) {
        Ok(s) => s,
        Err(e) => {
            return CodexRemoteSyncHostResult {
                host_id: host.id.clone(),
                label,
                ssh_target: host.ssh_target.clone(),
                ok: false,
                app_server_running: false,
                restarted_remote: false,
                needs_restart_confirm: false,
                adopted_refresh_token: adopted,
                remote_email: None,
                error: Some(e),
            };
        }
    };

    let out = match run_ssh_script(&host.ssh_target, &script) {
        Ok(o) => o,
        Err(e) => {
            return CodexRemoteSyncHostResult {
                host_id: host.id.clone(),
                label,
                ssh_target: host.ssh_target.clone(),
                ok: false,
                app_server_running: false,
                restarted_remote: false,
                needs_restart_confirm: false,
                adopted_refresh_token: adopted,
                remote_email: None,
                error: Some(e),
            };
        }
    };

    if out.exit_code == Some(REMOTE_KEYRING_EXIT_CODE) {
        return CodexRemoteSyncHostResult {
            host_id: host.id.clone(),
            label,
            ssh_target: host.ssh_target.clone(),
            ok: false,
            app_server_running: false,
            restarted_remote: false,
            needs_restart_confirm: false,
            adopted_refresh_token: adopted,
            remote_email: None,
            error: Some(
                "Remote host uses keyring auth store; auth.json sync is unsupported".to_string(),
            ),
        };
    }

    if out.exit_code != Some(0) {
        let msg = out.stderr.trim();
        return CodexRemoteSyncHostResult {
            host_id: host.id.clone(),
            label,
            ssh_target: host.ssh_target.clone(),
            ok: false,
            app_server_running: false,
            restarted_remote: false,
            needs_restart_confirm: false,
            adopted_refresh_token: adopted,
            remote_email: None,
            error: Some(if msg.is_empty() {
                format!("SSH push exited with {:?}", out.exit_code)
            } else {
                msg.to_string()
            }),
        };
    }

    let push_line = out
        .stdout
        .lines()
        .find(|l| l.starts_with("CCS_PUSH:"))
        .unwrap_or("CCS_PUSH:0:0");
    let parts: Vec<&str> = push_line.trim().split(':').collect();
    let app_server_running = parts.get(1).copied() == Some("1");
    let restarted_remote = parts.get(2).copied() == Some("1");
    let needs_restart_confirm =
        matches!(policy, CodexRemoteRestartPolicy::Ask) && app_server_running;

    let remote_email = serde_json::from_slice::<Value>(auth_bytes)
        .ok()
        .and_then(|v| extract_auth_metadata(&v).email);

    CodexRemoteSyncHostResult {
        host_id: host.id.clone(),
        label,
        ssh_target: host.ssh_target.clone(),
        ok: true,
        app_server_running,
        restarted_remote,
        needs_restart_confirm,
        adopted_refresh_token: adopted,
        remote_email,
        error: None,
    }
}

fn parse_rfc3339_ms(value: Option<&str>) -> Option<i64> {
    value
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.timestamp_millis())
}

/// Decides whether `local_auth` needs to be pushed over `remote_auth`.
/// Avoids unnecessary pushes/restarts when the remote host already holds the exact same
/// account and an equal or newer `last_refresh`.
pub(crate) fn should_push_auth(remote_auth: Option<&Value>, local_auth: &Value) -> bool {
    let Some(remote) = remote_auth else {
        return true;
    };
    let local_api_key = local_auth
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let remote_api_key = remote
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if local_api_key != remote_api_key {
        return true;
    }

    let local_acct = local_auth
        .pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let remote_acct = remote
        .pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if local_acct != remote_acct {
        return true;
    }

    let local_rt = local_auth
        .pointer("/tokens/refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let remote_rt = remote
        .pointer("/tokens/refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if local_rt == remote_rt {
        return false;
    }

    match (
        parse_rfc3339_ms(local_auth.get("last_refresh").and_then(Value::as_str)),
        parse_rfc3339_ms(remote.get("last_refresh").and_then(Value::as_str)),
    ) {
        (Some(l_ms), Some(r_ms)) => l_ms > r_ms,
        (Some(_), None) => true,
        _ => false,
    }
}

fn resolve_active_remote_provider(db: &Database) -> Option<Provider> {
    let remote = settings::codex_remote_sync();
    let direct_id = provider_for(db, &AppType::Codex, Purpose::Direct)
        .ok()
        .flatten();
    let target_id = if remote.ssh_only {
        remote.remote_provider_id.or(direct_id)
    } else {
        direct_id
    }?;
    db.get_provider_by_id(&target_id, &AppType::Codex)
        .ok()
        .flatten()
}

/// Ensures enabled SSH hosts have a valid, up-to-date `auth.json` at app startup so
/// rotating tokens on startup or leaving a stale token on the host never leaves SSH unauthenticated.
pub(crate) async fn sync_on_startup() {
    let remote = settings::codex_remote_sync();
    if !remote.enabled {
        return;
    }
    let active_hosts: Vec<CodexRemoteHost> =
        remote.hosts.into_iter().filter(|h| h.enabled).collect();
    if active_hosts.is_empty() {
        return;
    }
    let Some(coord) = COORDINATOR.get() else {
        return;
    };
    let db = coord.db.clone();
    let manager = coord.oauth_manager.clone();
    let app_handle = coord.app_handle.clone();

    let resolved = tauri::async_runtime::spawn_blocking(move || {
        let provider = resolve_active_remote_provider(&db)?;
        codex_direct::resolve_auth_bytes_for_provider(&manager, &provider).ok()
    })
    .await
    .ok()
    .flatten();

    let Some(auth_bytes) = resolved else {
        return;
    };
    let Ok(local_auth) = serde_json::from_slice::<Value>(&auth_bytes) else {
        return;
    };

    let _guard = SYNC_LOCK.lock().await;
    let mut results = Vec::new();
    for host in &active_hosts {
        let label = if host.label.trim().is_empty() {
            host.ssh_target.clone()
        } else {
            host.label.clone()
        };
        match probe_raw(host) {
            Ok(raw) => {
                if raw.uses_keyring {
                    results.push(CodexRemoteSyncHostResult {
                        host_id: host.id.clone(),
                        label,
                        ssh_target: host.ssh_target.clone(),
                        ok: false,
                        app_server_running: raw.app_server_running,
                        restarted_remote: false,
                        needs_restart_confirm: false,
                        adopted_refresh_token: false,
                        remote_email: None,
                        error: Some(
                            "Remote host uses keyring auth store; auth.json sync is unsupported"
                                .to_string(),
                        ),
                    });
                    continue;
                }
                let mut adopted = false;
                if let Some(remote_auth) = raw.remote_auth.as_ref() {
                    if let Ok(Some(_)) = coord
                        .oauth_manager
                        .adopt_remote_auth_if_matching(remote_auth)
                        .await
                    {
                        adopted = true;
                    }
                }
                if !should_push_auth(raw.remote_auth.as_ref(), &local_auth) {
                    log::info!(
                        "[CodexRemoteSync] Startup check: host {} already up to date (adopted={adopted})",
                        host.ssh_target
                    );
                    continue;
                }
                let res = push_bytes_to_host(host, &auth_bytes, &remote.restart_policy, adopted);
                log::info!(
                    "[CodexRemoteSync] Startup sync for {} (ok={}, restarted_remote={})",
                    host.ssh_target,
                    res.ok,
                    res.restarted_remote
                );
                results.push(res);
            }
            Err(err) => {
                log::warn!(
                    "[CodexRemoteSync] Startup probe failed for {}: {err}",
                    host.ssh_target
                );
            }
        }
    }

    if !results.is_empty() {
        let payload = CodexRemoteSyncBatchEvent {
            hosts: results,
            local_restarted: false,
            local_restart_error: None,
        };
        let _ = app_handle.emit(CODEX_REMOTE_SYNC_EVENT, payload);
    }
}

/// Pushes a refreshed managed OAuth `auth.json` to SSH hosts whenever `CodexOAuthManager`
/// rotates tokens for the account currently active on SSH.
pub(crate) fn trigger_on_managed_account_refresh(account_id: &str, refreshed_auth: &Value) {
    let remote = settings::codex_remote_sync();
    if !remote.enabled {
        return;
    }
    let active_hosts: Vec<CodexRemoteHost> =
        remote.hosts.into_iter().filter(|h| h.enabled).collect();
    if active_hosts.is_empty() {
        return;
    }
    let Some(coord) = COORDINATOR.get() else {
        return;
    };
    let db = coord.db.clone();
    let app_handle = coord.app_handle.clone();
    let account_id = account_id.to_string();
    let refreshed_auth = refreshed_auth.clone();
    let policy = remote.restart_policy;

    tauri::async_runtime::spawn(async move {
        let matches_active_remote = tauri::async_runtime::spawn_blocking(move || {
            resolve_active_remote_provider(&db)
                .and_then(|p| codex_direct::managed_account(&p))
                .is_some_and(|id| id == account_id)
        })
        .await
        .unwrap_or(false);

        if !matches_active_remote {
            return;
        }
        let Ok(auth_bytes) = sorted_json_bytes(&refreshed_auth) else {
            return;
        };

        let _guard = SYNC_LOCK.lock().await;
        let mut results = Vec::new();
        for host in &active_hosts {
            match probe_raw(host) {
                Ok(raw) if !raw.uses_keyring => {
                    if !should_push_auth(raw.remote_auth.as_ref(), &refreshed_auth) {
                        continue;
                    }
                    let res = push_bytes_to_host(host, &auth_bytes, &policy, false);
                    log::info!(
                        "[CodexRemoteSync] Pushed refreshed token to {} (ok={}, restarted_remote={})",
                        host.ssh_target,
                        res.ok,
                        res.restarted_remote
                    );
                    results.push(res);
                }
                _ => {}
            }
        }
        if !results.is_empty() {
            let payload = CodexRemoteSyncBatchEvent {
                hosts: results,
                local_restarted: false,
                local_restart_error: None,
            };
            let _ = app_handle.emit(CODEX_REMOTE_SYNC_EVENT, payload);
        }
    });
}

const USAGE_SSH_TIMEOUT_SECS: u64 = 60;
const USAGE_ARCHIVE_DAYS: u32 = 30;
const USAGE_FETCH_BATCH_SIZE: usize = 30;
static USAGE_MIRROR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RemoteSessionEntry {
    pub(crate) size: u64,
    pub(crate) mtime: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteSessionFile {
    pub rel_path: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchItem {
    pub rel_path: String,
    pub offset: u64,
    pub mtime: i64,
}

pub(crate) fn remote_codex_sessions_root() -> PathBuf {
    crate::config::get_app_config_dir().join("remote-codex-sessions")
}

pub(crate) fn safe_host_dir_name(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "host".to_string()
    } else {
        cleaned
    }
}

pub(crate) fn validate_remote_rel_path(raw: &str) -> Option<String> {
    let clean = raw.trim();
    if clean.is_empty()
        || clean.starts_with('/')
        || clean.contains('\\')
        || clean.contains("..")
        || clean.chars().any(|c| c.is_control())
    {
        return None;
    }
    if !(clean.starts_with("sessions/") || clean.starts_with("archived_sessions/")) {
        return None;
    }
    if !(clean.ends_with(".jsonl") || clean.ends_with(".jsonl.zst")) {
        return None;
    }
    Some(clean.to_string())
}

pub(crate) fn build_usage_list_script(codex_home: &str) -> Result<String, String> {
    let home_expr = remote_codex_home_expr(codex_home)?;
    Ok(format!(
        r#"set -eu
H={home_expr}
printf 'CCS_HOME:%s\n' "$H"
emit_dir() {{
  dir="$1"; shift
  [ -d "$dir" ] || return 0
  if stat -c '%s %Y %n' "$dir" >/dev/null 2>&1; then
    find "$dir" -type f \( -name '*.jsonl' -o -name '*.jsonl.zst' \) "$@" -exec stat -c '%s	%Y	%n' {{}} + 2>/dev/null || true
  else
    find "$dir" -type f \( -name '*.jsonl' -o -name '*.jsonl.zst' \) "$@" -exec stat -f '%z	%m	%N' {{}} + 2>/dev/null || true
  fi
}}
emit_dir "$H/sessions"
emit_dir "$H/archived_sessions" -mtime -{USAGE_ARCHIVE_DAYS}
"#
    ))
}

pub(crate) fn parse_usage_list_output(stdout: &str) -> Vec<RemoteSessionFile> {
    let mut lines = stdout.lines();
    let home_prefix = lines
        .find_map(|l| l.strip_prefix("CCS_HOME:"))
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .unwrap_or_default();

    let mut files = Vec::new();
    for line in stdout.lines() {
        if line.starts_with("CCS_HOME:") {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(size_s), Some(mtime_s), Some(raw_path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(size), Ok(mtime)) = (size_s.trim().parse::<u64>(), mtime_s.trim().parse::<i64>())
        else {
            continue;
        };
        let trimmed_path = raw_path.trim();
        let rel = if !home_prefix.is_empty() {
            trimmed_path
                .strip_prefix(&format!("{home_prefix}/"))
                .unwrap_or(trimmed_path)
        } else {
            trimmed_path
        };
        if let Some(valid) = validate_remote_rel_path(rel) {
            files.push(RemoteSessionFile {
                rel_path: valid,
                size,
                mtime,
            });
        }
    }
    files
}

fn local_mirror_file_path(mirror_dir: &Path, rel_path: &str) -> PathBuf {
    let mut path = mirror_dir.to_path_buf();
    for segment in rel_path.split('/') {
        path.push(segment);
    }
    path
}

pub(crate) fn plan_usage_fetch(
    mirror_dir: &Path,
    manifest: &HashMap<String, RemoteSessionEntry>,
    remote_files: &[RemoteSessionFile],
) -> Vec<FetchItem> {
    let mut items = Vec::new();
    for rf in remote_files {
        let local_path = local_mirror_file_path(mirror_dir, &rf.rel_path);
        let local_len = std::fs::metadata(&local_path).ok().map(|m| m.len());
        let same_manifest = manifest
            .get(&rf.rel_path)
            .is_some_and(|e| e.size == rf.size && e.mtime == rf.mtime);
        if same_manifest && local_len == Some(rf.size) {
            continue;
        }
        let offset = match local_len {
            Some(len) if rf.rel_path.ends_with(".jsonl") && len > 0 && rf.size > len => len,
            _ => 0,
        };
        items.push(FetchItem {
            rel_path: rf.rel_path.clone(),
            offset,
            mtime: rf.mtime,
        });
    }
    items
}

pub(crate) fn build_usage_fetch_script(
    codex_home: &str,
    items: &[FetchItem],
) -> Result<String, String> {
    let home_expr = remote_codex_home_expr(codex_home)?;
    let mut script = format!("set -eu\nH={home_expr}\n");
    for item in items {
        let valid = validate_remote_rel_path(&item.rel_path)
            .ok_or_else(|| format!("Invalid remote session path: {}", item.rel_path))?;
        let path_expr = format!("\"$H\"/{}", shell_single_quote(&valid));
        let tag = STANDARD.encode(valid.as_bytes());
        let append_flag = if item.offset > 0 { 1 } else { 0 };
        let start_byte = item.offset.saturating_add(1);
        script.push_str(&format!(
            "printf 'CCS_FILE:%s:%s\\n' '{tag}' '{append_flag}'\n\
             if [ -f {path_expr} ]; then\n\
               tail -c +{start_byte} {path_expr} | base64 | tr -d '\\r\\n'\n\
             fi\n\
             printf '\\nCCS_END\\n'\n"
        ));
    }
    Ok(script)
}

fn apply_usage_fetch_output(
    mirror_dir: &Path,
    stdout: &str,
    expected_mtimes: &HashMap<String, i64>,
    manifest: &mut HashMap<String, RemoteSessionEntry>,
) -> Result<(), String> {
    let mut lines = stdout.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(rest) = line.strip_prefix("CCS_FILE:") else {
            continue;
        };
        let Some((tag, flag)) = rest.split_once(':') else {
            continue;
        };
        let rel_bytes = STANDARD
            .decode(tag.trim())
            .map_err(|e| format!("Failed decoding path tag: {e}"))?;
        let rel_raw =
            String::from_utf8(rel_bytes).map_err(|e| format!("Invalid UTF-8 path tag: {e}"))?;
        let Some(rel_path) = validate_remote_rel_path(&rel_raw) else {
            continue;
        };
        let append = flag.trim() == "1";

        let mut b64 = String::new();
        for data_line in lines.by_ref() {
            if data_line.trim() == "CCS_END" {
                break;
            }
            b64.push_str(data_line.trim());
        }
        let bytes = if b64.is_empty() {
            Vec::new()
        } else {
            STANDARD
                .decode(&b64)
                .map_err(|e| format!("Failed decoding session bytes for {rel_path}: {e}"))?
        };

        let target = local_mirror_file_path(mirror_dir, &rel_path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if append && target.is_file() {
            if !bytes.is_empty() {
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&target)
                    .map_err(|e| e.to_string())?;
                f.write_all(&bytes).map_err(|e| e.to_string())?;
            }
        } else {
            crate::config::atomic_write(&target, &bytes).map_err(|e| e.to_string())?;
        }
        let actual_size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
        let mtime = expected_mtimes.get(&rel_path).copied().unwrap_or(0);
        manifest.insert(
            rel_path,
            RemoteSessionEntry {
                size: actual_size,
                mtime,
            },
        );
    }
    Ok(())
}

fn sync_usage_mirror_for_host(host: &CodexRemoteHost) -> Result<PathBuf, String> {
    let mirror_dir = remote_codex_sessions_root().join(safe_host_dir_name(&host.id));
    std::fs::create_dir_all(&mirror_dir).map_err(|e| e.to_string())?;
    let manifest_path = mirror_dir.join("manifest.json");
    let mut manifest: HashMap<String, RemoteSessionEntry> = std::fs::read(&manifest_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();

    let list_script = build_usage_list_script(&host.codex_home)?;
    let list_out = run_ssh_script_with_timeout(&host.ssh_target, &list_script, SSH_TIMEOUT_SECS)?;
    if list_out.exit_code != Some(0) {
        let msg = list_out.stderr.trim();
        return Err(if msg.is_empty() {
            format!("SSH session list exited with {:?}", list_out.exit_code)
        } else {
            msg.to_string()
        });
    }

    let remote_files = parse_usage_list_output(&list_out.stdout);
    let remote_set: HashSet<&str> = remote_files.iter().map(|f| f.rel_path.as_str()).collect();
    let stale: Vec<String> = manifest
        .keys()
        .filter(|k| !remote_set.contains(k.as_str()))
        .cloned()
        .collect();
    let had_stale = !stale.is_empty();
    for old_rel in stale {
        manifest.remove(&old_rel);
        let _ = std::fs::remove_file(local_mirror_file_path(&mirror_dir, &old_rel));
    }

    let fetch_items = plan_usage_fetch(&mirror_dir, &manifest, &remote_files);
    if !fetch_items.is_empty() {
        let expected_mtimes: HashMap<String, i64> = remote_files
            .iter()
            .map(|f| (f.rel_path.clone(), f.mtime))
            .collect();
        for chunk in fetch_items.chunks(USAGE_FETCH_BATCH_SIZE) {
            let fetch_script = build_usage_fetch_script(&host.codex_home, chunk)?;
            let fetch_out = run_ssh_script_with_timeout(
                &host.ssh_target,
                &fetch_script,
                USAGE_SSH_TIMEOUT_SECS,
            )?;
            if fetch_out.exit_code != Some(0) {
                let msg = fetch_out.stderr.trim();
                return Err(if msg.is_empty() {
                    format!("SSH session fetch exited with {:?}", fetch_out.exit_code)
                } else {
                    msg.to_string()
                });
            }
            apply_usage_fetch_output(
                &mirror_dir,
                &fetch_out.stdout,
                &expected_mtimes,
                &mut manifest,
            )?;
        }
    }
    if had_stale || !fetch_items.is_empty() {
        if let Err(e) = crate::config::write_json_file(&manifest_path, &manifest) {
            log::warn!("[CodexRemoteUsage] Failed saving manifest: {e}");
        }
    }

    Ok(mirror_dir)
}

/// Incrementally mirrors remote `~/.codex/sessions` logs from enabled SSH hosts
/// and returns the local mirror directories to scan alongside `~/.codex`.
pub(crate) fn sync_remote_usage_mirrors() -> Vec<PathBuf> {
    let remote = settings::codex_remote_sync();
    if !remote.enabled || !remote.sync_usage {
        return Vec::new();
    }
    let active_hosts: Vec<CodexRemoteHost> =
        remote.hosts.into_iter().filter(|h| h.enabled).collect();
    if active_hosts.is_empty() {
        return Vec::new();
    }

    let _guard = USAGE_MIRROR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut dirs = Vec::with_capacity(active_hosts.len());
    for host in &active_hosts {
        let fallback_dir = remote_codex_sessions_root().join(safe_host_dir_name(&host.id));
        match sync_usage_mirror_for_host(host) {
            Ok(dir) => dirs.push(dir),
            Err(err) => {
                log::warn!(
                    "[CodexRemoteUsage] Failed mirroring sessions from {}: {err}",
                    host.ssh_target
                );
                if fallback_dir.is_dir() {
                    dirs.push(fallback_dir);
                }
            }
        }
    }
    dirs
}

/// Called after `codex_direct::run_with_edits` commits changes to local `~/.codex/*`.
/// Runs asynchronously in the background so local provider switching stays instantaneous.
pub(crate) fn trigger_after_codex_change(live_changed: bool, auth_bytes: Option<Vec<u8>>) {
    if !live_changed {
        return;
    }
    let auto_restart = settings::auto_restart_codex_desktop();
    let remote = settings::codex_remote_sync();
    // When `ssh_only` is active, SSH hosts are updated explicitly via `trigger_ssh_only_push`,
    // so local config edits or non-ssh switches won't overwrite the remote account.
    let active_hosts: Vec<CodexRemoteHost> =
        if remote.enabled && !remote.ssh_only && auth_bytes.is_some() {
            remote.hosts.into_iter().filter(|h| h.enabled).collect()
        } else {
            Vec::new()
        };

    if !auto_restart && active_hosts.is_empty() {
        return;
    }

    spawn_sync_task(
        auto_restart,
        active_hosts,
        remote.restart_policy,
        auth_bytes,
    );
}

/// Pushes a selected provider's `auth.json` bytes exclusively to enabled SSH hosts
/// without touching local `~/.codex/*` or restarting the local Codex Desktop window.
pub(crate) fn trigger_ssh_only_push(auth_bytes: Vec<u8>) {
    let remote = settings::codex_remote_sync();
    if !remote.enabled {
        return;
    }
    let active_hosts: Vec<CodexRemoteHost> =
        remote.hosts.into_iter().filter(|h| h.enabled).collect();
    if active_hosts.is_empty() {
        return;
    }
    spawn_sync_task(false, active_hosts, remote.restart_policy, Some(auth_bytes));
}

fn spawn_sync_task(
    auto_restart: bool,
    active_hosts: Vec<CodexRemoteHost>,
    policy: CodexRemoteRestartPolicy,
    auth_bytes: Option<Vec<u8>>,
) {
    let Some(coord) = COORDINATOR.get() else {
        return;
    };
    let app_handle = coord.app_handle.clone();
    let oauth_manager = coord.oauth_manager.clone();

    tauri::async_runtime::spawn(async move {
        let _guard = SYNC_LOCK.lock().await;
        let relaunch_target = if auto_restart {
            codex_desktop_restart::close_if_running()
        } else {
            None
        };

        let mut host_results = Vec::with_capacity(active_hosts.len());
        if let Some(bytes) = auth_bytes.as_deref() {
            for host in &active_hosts {
                let res = sync_single_host(host, bytes, &policy, Some(&oauth_manager)).await;
                if !res.ok {
                    log::warn!(
                        "[CodexRemoteSync] Failed syncing host {}: {:?}",
                        host.ssh_target,
                        res.error
                    );
                } else {
                    log::info!(
                        "[CodexRemoteSync] Synced host {} (restarted_remote={}, needs_confirm={})",
                        host.ssh_target,
                        res.restarted_remote,
                        res.needs_restart_confirm
                    );
                }
                host_results.push(res);
            }
        }

        let mut local_restarted = false;
        let mut local_restart_error = None;
        if let Some(target) = relaunch_target {
            match codex_desktop_restart::relaunch(&target) {
                Ok(()) => local_restarted = true,
                Err(e) => {
                    log::warn!("[CodexDesktopRestart] {e}");
                    local_restart_error = Some(e);
                }
            }
        }

        if !host_results.is_empty() || local_restart_error.is_some() {
            let payload = CodexRemoteSyncBatchEvent {
                hosts: host_results,
                local_restarted,
                local_restart_error,
            };
            if let Err(e) = app_handle.emit(CODEX_REMOTE_SYNC_EVENT, payload) {
                log::warn!("[CodexRemoteSync] Failed emitting event: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVars;
    use serial_test::serial;

    #[test]
    fn validates_ssh_targets_and_rejects_option_injection() {
        assert_eq!(validate_ssh_target(" workspace ").unwrap(), "workspace");
        assert_eq!(
            validate_ssh_target("kaori@10.10.10.10").unwrap(),
            "kaori@10.10.10.10"
        );
        assert!(validate_ssh_target("").is_err());
        assert!(validate_ssh_target("-oProxyCommand=id").is_err());
        assert!(validate_ssh_target("host with space").is_err());
        assert!(validate_ssh_target("host\nwhoami").is_err());
    }

    #[test]
    fn builds_safe_remote_codex_home_expressions() {
        assert_eq!(remote_codex_home_expr("").unwrap(), "\"$HOME\"/'.codex'");
        assert_eq!(remote_codex_home_expr("~").unwrap(), "\"$HOME\"");
        assert_eq!(
            remote_codex_home_expr("~/.codex/").unwrap(),
            "\"$HOME\"/'.codex'"
        );
        assert_eq!(
            remote_codex_home_expr("/opt/codex home").unwrap(),
            "'/opt/codex home'"
        );
        assert!(remote_codex_home_expr("/bad\npath").is_err());
    }

    #[test]
    fn parses_ssh_config_aliases_and_skips_wildcards() {
        let cfg = r#"
# global default
Host *
    ServerAliveInterval 60

Host workspace ws-alias
    HostName 10.10.10.10
    User kaori

Host *.prod !bastion
    User deploy

Host "ubuntukaori"
    HostName 200.35.159.102
    Port 2222
    User kaori
"#;
        let parsed = parse_ssh_config_str(cfg);
        assert_eq!(parsed.aliases.len(), 3);
        assert_eq!(parsed.aliases[0].alias, "workspace");
        assert_eq!(parsed.aliases[0].host_name.as_deref(), Some("10.10.10.10"));
        assert_eq!(parsed.aliases[0].user.as_deref(), Some("kaori"));
        assert_eq!(parsed.aliases[1].alias, "ws-alias");
        assert_eq!(parsed.aliases[2].alias, "ubuntukaori");
    }

    #[test]
    fn extracts_email_and_account_id_without_leaking_tokens() {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"u1","email":"kaori@example.com"}"#);
        let jwt = format!("{header}.{payload}.");
        let auth = serde_json::json!({
            "auth_mode": "chatgpt",
            "last_refresh": "2026-12-14T03:33:30Z",
            "tokens": {
                "account_id": "acct-123",
                "id_token": jwt,
                "refresh_token": "secret-rt",
                "access_token": "secret-at"
            }
        });
        let meta = extract_auth_metadata(&auth);
        assert_eq!(meta.email.as_deref(), Some("kaori@example.com"));
        assert_eq!(meta.account_id.as_deref(), Some("acct-123"));
        assert_eq!(meta.auth_mode.as_deref(), Some("chatgpt"));
        assert_eq!(meta.last_refresh.as_deref(), Some("2026-12-14T03:33:30Z"));
    }

    #[test]
    fn push_script_writes_auth_before_stopping_app_server() {
        let script = build_push_script("~/.codex", br#"{"auth_mode":"chatgpt"}"#, true).unwrap();
        let mv_pos = script
            .find("mv \"$H/auth.json.tmp\" \"$H/auth.json\"")
            .unwrap();
        let kill_pos = script.find("kill -TERM").unwrap();
        let proxy_pos = script.find("codex app-server proxy").unwrap();
        assert!(
            mv_pos < kill_pos,
            "must write auth.json before stopping app-server"
        );
        assert!(kill_pos < proxy_pos, "must stop app-server before proxy");
    }

    #[test]
    fn should_push_auth_detects_missing_different_account_and_newer_refresh() {
        let local = serde_json::json!({
            "last_refresh": "2026-12-14T05:00:00Z",
            "tokens": { "account_id": "acct-a", "refresh_token": "rt-new" }
        });
        assert!(should_push_auth(None, &local));

        let same = local.clone();
        assert!(!should_push_auth(Some(&same), &local));

        let other_acct = serde_json::json!({
            "last_refresh": "2026-12-14T06:00:00Z",
            "tokens": { "account_id": "acct-b", "refresh_token": "rt-b" }
        });
        assert!(should_push_auth(Some(&other_acct), &local));

        let older_remote = serde_json::json!({
            "last_refresh": "2026-12-14T04:00:00Z",
            "tokens": { "account_id": "acct-a", "refresh_token": "rt-old" }
        });
        assert!(should_push_auth(Some(&older_remote), &local));

        let newer_remote = serde_json::json!({
            "last_refresh": "2026-12-14T06:00:00Z",
            "tokens": { "account_id": "acct-a", "refresh_token": "rt-newer" }
        });
        assert!(!should_push_auth(Some(&newer_remote), &local));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[serial]
    async fn probe_and_push_handle_mocked_ssh_keyring_and_success() {
        let dir = tempfile::tempdir().unwrap();
        let mock_cmd = dir.path().join("ssh.cmd");
        let log_file = dir.path().join("stdin.txt");
        let script_body = format!(
            "@echo off\r\nmore > \"{}\"\r\nfindstr /C:\"CCS_PROBE\" \"{}\" >nul\r\nif %errorlevel%==0 (\r\n  echo CCS_PROBE:0:1:0\r\n  exit /b 0\r\n)\r\necho CCS_PUSH:1:1\r\nexit /b 0\r\n",
            log_file.display(),
            log_file.display()
        );
        std::fs::write(&mock_cmd, script_body).unwrap();
        let orig_path = std::env::var_os("PATH").unwrap_or_default();
        let mut new_path = std::ffi::OsString::from(dir.path().as_os_str());
        new_path.push(";");
        new_path.push(orig_path);
        let _env = EnvVars::new().set("PATH", new_path);

        let host = CodexRemoteHost {
            id: "h1".to_string(),
            label: "workspace".to_string(),
            ssh_target: "workspace".to_string(),
            codex_home: "~/.codex".to_string(),
            enabled: true,
        };
        let report = probe_host(&host);
        assert!(report.ok, "{report:?}");
        assert!(report.app_server_running);
        assert!(!report.uses_keyring);

        let res = sync_single_host(
            &host,
            br#"{"auth_mode":"chatgpt"}"#,
            &CodexRemoteRestartPolicy::Auto,
            None,
        )
        .await;
        assert!(res.ok, "{res:?}");
        assert!(res.restarted_remote);
        assert!(!res.needs_restart_confirm);
    }

    #[test]
    fn validates_remote_session_paths_and_plans_incremental_append() {
        assert_eq!(
            validate_remote_rel_path("sessions/2026/12/14/rollout-1.jsonl").as_deref(),
            Some("sessions/2026/12/14/rollout-1.jsonl")
        );
        assert_eq!(
            validate_remote_rel_path("archived_sessions/r.jsonl.zst").as_deref(),
            Some("archived_sessions/r.jsonl.zst")
        );
        assert!(validate_remote_rel_path("../secret.jsonl").is_none());
        assert!(validate_remote_rel_path("/abs/sessions/r.jsonl").is_none());
        assert!(validate_remote_rel_path("sessions/auth.json").is_none());

        let parsed = parse_usage_list_output(
            "CCS_HOME:/home/kaori/.codex\n\
             120\t1700000000\t/home/kaori/.codex/sessions/2026/12/14/a.jsonl\n\
             50\t1700000001\t/home/kaori/.codex/sessions/bad/../../x.jsonl\n",
        );
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].rel_path, "sessions/2026/12/14/a.jsonl");
        assert_eq!(parsed[0].size, 120);

        let mirror = tempfile::tempdir().unwrap();
        let target = mirror.path().join("sessions/2026/12/14/a.jsonl");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"{\"a\":1}\n").unwrap();

        let mut manifest = HashMap::new();
        manifest.insert(
            "sessions/2026/12/14/a.jsonl".to_string(),
            RemoteSessionEntry {
                size: 8,
                mtime: 1699999999,
            },
        );
        let plan = plan_usage_fetch(mirror.path(), &manifest, &parsed);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].offset, 8);

        let tag = STANDARD.encode("sessions/2026/12/14/a.jsonl");
        let delta = STANDARD.encode("{\"b\":2}\n");
        let out = format!("CCS_FILE:{tag}:1\n{delta}\nCCS_END\n");
        let mut expected_mtimes = HashMap::new();
        expected_mtimes.insert("sessions/2026/12/14/a.jsonl".to_string(), 1700000000);
        apply_usage_fetch_output(mirror.path(), &out, &expected_mtimes, &mut manifest).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "{\"a\":1}\n{\"b\":2}\n"
        );
        assert_eq!(manifest["sessions/2026/12/14/a.jsonl"].size, 16);
    }
}
