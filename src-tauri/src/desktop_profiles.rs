use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, sync::Mutex};

#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    #[serde(default)]
    pub options: Options,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Options {
    pub provider: Option<String>,
    pub mode: String,
    pub members: Vec<String>,
    pub hidden: bool,
    pub gateway: String,
    pub restart: String,
}
static LOCK: Mutex<()> = Mutex::new(());
pub mod routing;
#[tauri::command]
pub async fn set_instance(
    state: tauri::State<'_, crate::store::AppState>,
    id: String,
    options: Options,
    move_by: i32,
) -> Result<bool, String> {
    if options.routed() && !state.proxy_service.is_running().await {
        state.proxy_service.start().await?;
    }
    let changed = routing::commit(&state.db, id.clone(), options, move_by)?;
    #[cfg(windows)]
    if changed {
        crate::desktop_restart::changed(id, false);
    }
    Ok(changed)
}
fn file() -> PathBuf {
    crate::config::get_app_config_dir().join("desktop-profiles.json")
}
#[tauri::command]
pub fn desktop_profiles() -> Result<Vec<Profile>, String> {
    let path = file();
    if !path.exists() {
        return Ok(vec![]);
    }
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn save_desktop_profile(
    id: Option<String>,
    name: String,
    root: Option<String>,
    remove: bool,
) -> Result<String, String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut list = desktop_profiles()?;
    let name = name.trim();
    if !remove
        && (name.is_empty()
            || name.chars().count() > 48
            || list
                .iter()
                .any(|p| Some(&p.id) != id.as_ref() && p.name.eq_ignore_ascii_case(name)))
    {
        return Err("Choose a unique name (1–48 characters).".into());
    }
    let result_id;
    if let Some(id) = id {
        let idx = list
            .iter()
            .position(|p| p.id == id)
            .ok_or("Unknown profile")?;
        if remove {
            list.remove(idx);
        } else {
            list[idx].name = name.into();
        }
        result_id = id;
    } else {
        if remove {
            return Err("Missing profile".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Windows required")?);
        let root = match root.filter(|s| !s.is_empty()) {
            Some(s) => PathBuf::from(s),
            None => local.join("CCSwitchProfiles").join(&id),
        };
        if !root.is_absolute()
            || root.to_string_lossy().starts_with('\\')
            || root.parent().is_none()
        {
            return Err("Choose a local profile folder".into());
        }
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let real = root.canonicalize().map_err(|e| e.to_string())?;
        if real == local.canonicalize().map_err(|e| e.to_string())?
            || list
                .iter()
                .any(|p| p.root.canonicalize().ok().as_ref() == Some(&real))
            || (fs::read_dir(&root)
                .map_err(|e| e.to_string())?
                .next()
                .is_some()
                && !(root.join("Claude").is_dir()
                    && root.join("Code").is_dir()
                    && !root.join("Claude-3p/configLibrary").exists()))
        {
            return Err("Choose an empty directory or an isolated official profile root.".into());
        }
        result_id = id.clone();
        list.push(Profile {
            options: Options::default(),
            id,
            name: name.into(),
            root,
        });
    }
    crate::config::write_json_file(&file(), &list).map_err(|e| e.to_string())?;
    Ok(result_id)
}

/// Folder CC Switch creates for profiles with an automatic location. Only these are ever
/// deleted from disk; a folder the user picked is only unlinked.
fn managed_root(root: &std::path::Path) -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("CCSwitchProfiles")
        .canonicalize()
        .ok()?;
    let real = root.canonicalize().ok()?;
    (real.parent() == Some(base.as_path())).then_some(real)
}

/// Unlinks the profile and deletes its data folder. `confirm` must repeat the profile's
/// name, so a stray call cannot delete anything.
#[tauri::command]
pub fn delete_desktop_profile(id: String, confirm: String) -> Result<(), String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut list = desktop_profiles()?;
    let idx = list
        .iter()
        .position(|p| p.id == id)
        .ok_or("Unknown profile")?;
    if confirm.trim() != list[idx].name {
        return Err("Type the profile name to confirm.".into());
    }
    let root = list[idx].root.clone();
    let real = if root.exists() {
        Some(managed_root(&root).ok_or("Only folders created by CC Switch can be deleted. Unlink the profile to keep the files.")?)
    } else {
        None
    };
    // Unlink first: if the delete fails half way the profile is gone but nothing else is lost.
    list.remove(idx);
    crate::config::write_json_file(&file(), &list).map_err(|e| e.to_string())?;
    if let Some(real) = real {
        fs::remove_dir_all(real).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn sources() -> Vec<(PathBuf, String)> {
    desktop_profiles()
        .unwrap_or_default()
        .into_iter()
        .flat_map(|p| {
            ["Code", "Usage"].map(|part| {
                (
                    p.root.join(part).join("projects"),
                    format!("desktop-profile-{}", p.id),
                )
            })
        })
        .collect()
}

#[cfg(windows)]
#[tauri::command]
pub fn launch_desktop_profile(id: String) -> Result<(), String> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let p = desktop_profiles()?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or("Unknown profile")?;
    if !p.root.is_dir() {
        return Err("Profile directory is missing".into());
    }
    let repo=RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages").map_err(|e|e.to_string())?;
    let packages = PathBuf::from(
        std::env::var_os("ProgramW6432")
            .or_else(|| std::env::var_os("ProgramFiles"))
            .ok_or("Missing Program Files")?,
    )
    .join("WindowsApps");
    let exe = repo
        .enum_keys()
        .flatten()
        .filter(|k| k.starts_with("Claude_") && k.ends_with("__pzs8sxrjxfjjc"))
        .map(|k| packages.join(k).join("app/Claude.exe"))
        .find(|f| f.is_file())
        .ok_or("Claude Desktop (Microsoft Store) not found")?;
    for part in ["Claude", "Code", "Claude-3p", "Roaming"] {
        fs::create_dir_all(p.root.join(part)).map_err(|e| e.to_string())?;
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.current_dir(exe.parent().unwrap())
        .arg(format!(
            "--user-data-dir={}",
            p.root
                .join(if p.options.provider.is_some() {
                    "Claude-3p"
                } else {
                    "Claude"
                })
                .display()
        ))
        .env("LOCALAPPDATA", &p.root)
        .env("APPDATA", p.root.join("Roaming"))
        .env("CLAUDE_CONFIG_DIR", p.root.join("Code"));
    for (k, _) in std::env::vars_os() {
        let key = k.to_string_lossy().to_uppercase();
        if key.starts_with("ANTHROPIC_") || key.starts_with("CLAUDE_CODE_USE_") {
            cmd.env_remove(k);
        }
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}
#[cfg(not(windows))]
#[tauri::command]
pub fn launch_desktop_profile(id: String) -> Result<(), String> {
    let _ = id;
    Err("Windows required".into())
}

#[cfg(test)]
mod tests;
