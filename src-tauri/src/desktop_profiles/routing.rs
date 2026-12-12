use super::*;
use crate::{
    app_config::AppType,
    claude_desktop_config as desktop,
    database::Database,
    mode::stack::{self, DesktopStackModel},
    provider::Provider,
};
use serde_json::{json, Value};
impl Options {
    pub fn routed(&self) -> bool {
        matches!(self.mode.as_str(), "route" | "stack")
    }
}
pub struct Selection {
    pub profile: Profile,
    pub provider: Provider,
    pub extra: Vec<(Provider, DesktopStackModel)>,
}
fn provider(db: &Database, id: &str) -> Result<Provider, String> {
    db.get_provider_by_id(id, &AppType::ClaudeDesktop)
        .map_err(|e| e.to_string())?
        .ok_or("Provider unavailable".into())
}
pub fn select(db: &Database, p: Profile) -> Result<Selection, String> {
    let options = &p.options;
    let current = provider(db, options.provider.as_deref().ok_or("Select a provider")?)?;
    let mut extra = vec![];
    if options.mode == "stack" {
        for id in &options.members {
            if id == &current.id {
                continue;
            }
            let other = provider(db, id)?;
            let key = uuid::Uuid::parse_str(id)
                .map_err(|_| "Invalid member")?
                .as_u128()
                .to_string();
            for m in stack::desktop_models(&key, &other) {
                extra.push((other.clone(), m))
            }
        }
    }
    Ok(Selection {
        profile: p,
        provider: current,
        extra,
    })
}
pub fn selection(db: &Database, id: &str) -> Result<Selection, String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let p = desktop_profiles()?
        .into_iter()
        .find(|p| p.id == id && p.options.routed())
        .ok_or("Inactive instance")?;
    select(db, p)
}
pub fn key(id: &str) -> String {
    format!("desktop_instance_gateway_{id}")
}
fn profile_value(db: &Database, p: &Profile) -> Result<Option<Value>, String> {
    if !p.options.routed() {
        let selected = p
            .options
            .provider
            .as_deref()
            .map(|id| provider(db, id))
            .transpose()?;
        return desktop::direct_target(selected.as_ref()).map_err(|e| e.to_string());
    }
    let selected = select(db, p.clone())?;
    let models = selected
        .extra
        .into_iter()
        .map(|(_, m)| m)
        .collect::<Vec<_>>();
    let mut v = desktop::route_profile(db, &selected.provider, "http://localhost", &models)
        .map_err(|e| e.to_string())?;
    let mut base = p.options.gateway.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        base = desktop::proxy_gateway_base_url_from_db(db).map_err(|e| e.to_string())?;
    } else {
        let url = tauri::Url::parse(&base).map_err(|_| "Invalid HTTPS origin")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || url.password().is_some()
            || !url.username().is_empty()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Invalid HTTPS origin".into());
        }
    }
    let origin = base.trim_end_matches("/claude-desktop");
    v["inferenceGatewayBaseUrl"] = json!(format!("{origin}/instances/{}/claude-desktop", p.id));
    let k = key(&p.id);
    let token = match db
        .get_setting(&k)
        .map_err(|e| e.to_string())?
        .filter(|v| !v.is_empty())
    {
        Some(t) => t,
        None => {
            let t = format!("ccs-{}", uuid::Uuid::new_v4().simple());
            db.set_setting(&k, &t).map_err(|e| e.to_string())?;
            t
        }
    };
    v["inferenceGatewayApiKey"] = json!(token);
    Ok(Some(v))
}
pub fn commit(db: &Database, id: String, options: Options, move_by: i32) -> Result<bool, String> {
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let mut list = desktop_profiles()?;
    let i = list
        .iter()
        .position(|p| p.id == id)
        .ok_or("Unknown profile")?;
    let old = list[i].clone();
    let changed = old.options.provider != options.provider
        || old.options.mode != options.mode
        || old.options.members != options.members
        || old.options.gateway != options.gateway;
    list[i].options = options;
    if changed {
        let v = profile_value(db, &list[i])?;
        desktop::apply_instance(db, &old.root, v.as_ref()).map_err(|e| e.to_string())?;
    }
    let dest = (i as i64 + move_by as i64).clamp(0, list.len() as i64 - 1) as usize;
    list.swap(i, dest);
    if let Err(e) = crate::config::write_json_file(&file(), &list) {
        if changed {
            let previous = profile_value(db, &old)?;
            desktop::apply_instance(db, &old.root, previous.as_ref()).map_err(|e| e.to_string())?;
        }
        return Err(e.to_string());
    }
    Ok(changed)
}
