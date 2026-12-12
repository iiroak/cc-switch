use std::{fs, thread, time::Duration};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn route(codex: bool) -> Option<(String, String, String)> {
    let path = crate::config::get_app_config_dir().join("live-state.json");
    let state: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let app = state
        .get("apps")?
        .get(if codex { "codex" } else { "claude-desktop" })?;
    Some((
        app.get("mode")?.as_str()?.to_owned(),
        app["proxy_route"].as_str().unwrap_or_default().to_owned(),
        if codex {
            crate::settings::get_settings().current_provider_codex
        } else {
            crate::settings::get_settings().current_provider_claude_desktop
        }
        .unwrap_or_default(),
    ))
}

fn primary(codex: bool, root: Option<&std::path::Path>) -> Option<(Pid, u64)> {
    let mut s = System::new();
    s.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let ids: Vec<_> = s
        .processes()
        .iter()
        .filter(|(_, p)| {
            if codex {
                p.name().eq_ignore_ascii_case("Codex.exe")
                    || p.name().eq_ignore_ascii_case("ChatGPT.exe")
            } else {
                p.name().eq_ignore_ascii_case("Claude.exe")
            }
        })
        .map(|(id, _)| *id)
        .collect();
    if ids.is_empty() {
        return None;
    }
    s.refresh_processes_specifics(
        ProcessesToUpdate::Some(&ids),
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always),
    );
    let session = s.process(sysinfo::get_current_pid().ok()?)?.session_id()?;
    let mut matches = ids.iter().filter_map(|id| {
        let p = s.process(*id)?;
        let path = p.exe()?.to_string_lossy().to_ascii_lowercase();
        let is_target = if codex {
            path.contains(r"\windowsapps\openai.codex_")
                && (path.ends_with(r"__2p2nqsd0c76g0\app\codex.exe")
                    || path.ends_with(r"__2p2nqsd0c76g0\app\chatgpt.exe"))
        } else {
            path.contains(r"\windowsapps\claude_")
                && path.ends_with(r"__pzs8sxrjxfjjc\app\claude.exe")
        };
        let dir = p
            .cmd()
            .iter()
            .find_map(|arg| arg.to_str()?.strip_prefix("--user-data-dir="));
        let correct = match root {
            None => dir.is_none(),
            Some(base) => dir.is_some_and(|v| {
                let path = std::path::Path::new(v);
                path == base.join("Claude") || path == base.join("Claude-3p")
            }),
        };
        if !correct
            || !is_target
            || p.session_id() != Some(session)
            || p.cmd().is_empty()
            || p.cmd().iter().any(|x| {
                let arg = x.to_string_lossy().to_ascii_lowercase();
                arg.starts_with("--type") || arg == "--user-data-dir"
            })
        {
            return None;
        }
        Some((*id, p.start_time()))
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, OnceLock},
};
use tauri::Emitter;
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static CHANGES: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Default::default);
type Target = (Pid, u64);
type Prompt = (u64, Target, bool);
static PROMPTS: LazyLock<Mutex<HashMap<String, Prompt>>> = LazyLock::new(Default::default);
pub fn init(handle: tauri::AppHandle) {
    let _ = APP.set(handle);
}
pub fn current(app: &str) -> Option<(String, String, String)> {
    if !matches!(app, "claude-desktop" | "codex") || APP.get().is_none() {
        return None;
    }
    route(app == "codex")
}
fn target(id: &str) -> Option<Target> {
    match id {
        "claude-desktop" => primary(false, None),
        "codex" => primary(true, None),
        _ => {
            let p = crate::desktop_profiles::desktop_profiles()
                .ok()?
                .into_iter()
                .find(|p| p.id == id)?;
            primary(false, Some(&p.root))
        }
    }
}
pub fn changed(id: String, manual: bool) {
    let Some(handle) = APP.get().cloned() else {
        return;
    };
    let seq = {
        let mut state = CHANGES.lock().unwrap();
        let seq = state.entry(id.clone()).or_default();
        *seq += 1;
        *seq
    };
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(800));
        if CHANGES.lock().unwrap().get(&id) != Some(&seq) {
            return;
        }
        let prefs = crate::settings::get_settings();
        let mut policy = if id == "codex" {
            if prefs.ask_restart_codex_desktop {
                "ask"
            } else {
                "never"
            }
        } else if prefs.ask_restart_claude_desktop {
            "ask"
        } else {
            "never"
        }
        .to_string();
        let mut name = if id == "codex" {
            "Codex (ChatGPT)"
        } else {
            "Claude Desktop"
        }
        .to_string();
        if let Some(p) = crate::desktop_profiles::desktop_profiles()
            .unwrap_or_default()
            .into_iter()
            .find(|p| p.id == id)
        {
            name = p.name;
            if !p.options.restart.is_empty() {
                policy = p.options.restart;
            }
        }
        if manual {
            policy = "ask".into();
        }
        if policy == "never" {
            return;
        }
        let Some(process) = target(&id) else { return };
        PROMPTS
            .lock()
            .unwrap()
            .insert(id.clone(), (seq, process, false));
        let _ = handle.emit(
            "desktop-restart-request",
            serde_json::json!({"id":id,"seq":seq,"name":name,"automatic":policy=="auto"}),
        );
    });
}
unsafe extern "system" fn close_window(
    hwnd: windows_sys::Win32::Foundation::HWND,
    pid: isize,
) -> i32 {
    let mut found = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut found);
        if found == pid as u32 && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null()
        {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    1
}
#[tauri::command]
pub fn request_instance_restart(id: String) {
    changed(id, true)
}
#[tauri::command]
pub async fn desktop_restart_answer(id: String, seq: u64, force: bool) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || answer(id, seq, force))
        .await
        .map_err(|e| e.to_string())?
}
fn answer(id: String, seq: u64, force: bool) -> Result<String, String> {
    let valid = || CHANGES.lock().unwrap().get(&id) == Some(&seq);
    if !valid() {
        return Ok("expired".into());
    }
    let Some((n, process, second)) = PROMPTS.lock().unwrap().remove(&id) else {
        return Ok("expired".into());
    };
    if n != seq || second != force || target(&id) != Some(process) {
        return Ok("expired".into());
    }
    if force {
        use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | 0x00100000, 0, process.0.as_u32());
            if h.is_null() {
                return Err("open".into());
            }
            let ok = valid()
                && target(&id) == Some(process)
                && TerminateProcess(h, 0) != 0
                && WaitForSingleObject(h, 8000) == 0;
            CloseHandle(h);
            if !ok {
                return Err("close".into());
            }
        }
    } else {
        unsafe {
            EnumWindows(Some(close_window), process.0.as_u32() as isize);
        }
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(400));
            if target(&id) != Some(process) {
                break;
            }
        }
        if !valid() {
            return Ok("expired".into());
        }
        if target(&id) == Some(process) {
            PROMPTS
                .lock()
                .unwrap()
                .insert(id.clone(), (seq, process, true));
            return Ok("confirm".into());
        }
    }
    if !valid() || target(&id).is_some() {
        return Ok("expired".into());
    }
    if matches!(id.as_str(), "codex" | "claude-desktop") {
        let root = std::env::var("WINDIR").map_err(|e| e.to_string())?;
        std::process::Command::new(std::path::Path::new(&root).join("explorer.exe"))
            .arg(if id == "codex" {
                r"shell:AppsFolder\OpenAI.Codex_2p2nqsd0c76g0!App"
            } else {
                r"shell:AppsFolder\Claude_pzs8sxrjxfjjc!Claude"
            })
            .spawn()
            .map_err(|e| e.to_string())?;
    } else {
        crate::desktop_profiles::launch_desktop_profile(id.clone())?;
    }
    for _ in 0..12 {
        thread::sleep(Duration::from_secs(1));
        if target(&id).is_some() {
            return Ok("opened".into());
        }
    }
    Err("restart".into())
}
pub fn ssh_gateway() -> Option<String> {
    let raw =
        fs::read_to_string(crate::config::get_app_config_dir().join("desktop-ssh-url.txt")).ok()?;
    crate::desktop_ssh::normalize(&raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVars;

    fn arm(id: &str, seq: u64, process: Target, second: bool) {
        CHANGES.lock().unwrap().insert(id.into(), seq);
        PROMPTS
            .lock()
            .unwrap()
            .insert(id.into(), (seq, process, second));
    }
    fn gone() -> Target {
        (Pid::from_u32(u32::MAX - 1), 1)
    }

    #[test]
    #[serial_test::serial]
    fn a_newer_change_makes_the_earlier_prompt_expire() {
        let _home = EnvVars::new().set("CC_SWITCH_TEST_HOME", tempfile::tempdir().unwrap().path());
        arm("t-stale", 1, gone(), false);
        CHANGES.lock().unwrap().insert("t-stale".into(), 2); // consecutive change before answering
        assert_eq!(answer("t-stale".into(), 1, false).unwrap(), "expired");
        // The prompt record belongs to the older change and is left for the newer one to replace.
        assert_eq!(answer("t-stale".into(), 2, false).unwrap(), "expired");
    }

    #[test]
    #[serial_test::serial]
    fn an_answer_without_a_prompt_is_expired_and_never_touches_a_process() {
        CHANGES.lock().unwrap().insert("t-none".into(), 7);
        assert_eq!(answer("t-none".into(), 7, false).unwrap(), "expired");
        assert_eq!(answer("t-unknown".into(), 1, true).unwrap(), "expired");
    }

    #[test]
    #[serial_test::serial]
    fn a_forced_answer_cannot_skip_the_normal_close_step() {
        arm("t-skip", 3, gone(), false);
        // The UI only sends force=true after "confirm" was returned (second == true).
        assert_eq!(answer("t-skip".into(), 3, true).unwrap(), "expired");
        assert!(
            PROMPTS.lock().unwrap().get("t-skip").is_none(),
            "prompt is consumed"
        );
    }

    #[test]
    #[serial_test::serial]
    fn a_normal_answer_cannot_replay_a_forced_prompt() {
        arm("t-replay", 4, gone(), true);
        assert_eq!(answer("t-replay".into(), 4, false).unwrap(), "expired");
    }

    #[test]
    #[serial_test::serial]
    fn a_process_that_vanished_or_came_back_with_another_pid_is_not_signalled() {
        // The prompt was armed for one (pid, start time); `target` now finds none / another,
        // so the answer must expire instead of closing or launching anything.
        let _home = EnvVars::new().set("CC_SWITCH_TEST_HOME", tempfile::tempdir().unwrap().path());
        for (i, process) in [gone(), (Pid::from_u32(4), 0)].into_iter().enumerate() {
            let id = format!("t-pid-{i}");
            for force in [false, true] {
                arm(&id, 9, process, force);
                assert_eq!(answer(id.clone(), 9, force).unwrap(), "expired");
            }
        }
    }

    #[test]
    #[serial_test::serial]
    fn ssh_gateway_only_accepts_a_plain_https_origin() {
        let home = tempfile::tempdir().unwrap();
        let _env = EnvVars::new().set("CC_SWITCH_TEST_HOME", home.path());
        let path = crate::config::get_app_config_dir().join("desktop-ssh-url.txt");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let check = |raw: &str| {
            fs::write(&path, raw).unwrap();
            ssh_gateway()
        };
        assert_eq!(
            check("https://gw.example.com:15722/claude-desktop\n").as_deref(),
            Some("https://gw.example.com:15722/claude-desktop")
        );
        for bad in [
            "http://gw.example.com",
            "ftp://gw.example.com",
            "https://user@gw.example.com",
            "https://user:pw@gw.example.com",
            "https://gw.example.com/?token=1",
            "https://gw.example.com/#frag",
            "not a url",
            "",
        ] {
            assert!(check(bad).is_none(), "{bad:?}");
        }
        fs::remove_file(&path).unwrap();
        assert!(ssh_gateway().is_none(), "missing file");
    }
}
