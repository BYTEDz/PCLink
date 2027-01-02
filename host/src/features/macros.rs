use crate::core::security::{error_response, extract_token};
use crate::core::state::AppState;
use crate::features::files::validate_user_path;
use crate::features::media::{apply_volume, execute_media_command};
use crate::features::system::execute_power_command;
use crate::features::utils::spawn_detached;
use axum::{
    extract::{Path as AxumPath, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

pub struct MacroStore {
    macros_file: PathBuf,
    macros: Mutex<HashMap<String, serde_json::Value>>,
}

impl MacroStore {
    pub fn new(app_data_dir: &Path) -> Self {
        let macros_file = app_data_dir.join("macros.json");
        let loaded = load_macros_from_disk(&macros_file);
        Self {
            macros_file,
            macros: Mutex::new(loaded),
        }
    }

    pub fn list(&self) -> Vec<serde_json::Value> {
        self.macros.lock().unwrap().values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<serde_json::Value> {
        self.macros.lock().unwrap().get(id).cloned()
    }

    pub fn save(&self, mut macro_data: serde_json::Value) -> serde_json::Value {
        let Some(obj) = macro_data.as_object_mut() else {
            return macro_data;
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        obj.insert("id".to_string(), serde_json::Value::String(id.clone()));

        let mut guard = self.macros.lock().unwrap();
        guard.insert(id, macro_data.clone());
        let _ = save_macros_to_disk(&self.macros_file, &guard);
        macro_data
    }

    pub fn delete(&self, id: &str) -> bool {
        let mut guard = self.macros.lock().unwrap();
        if guard.remove(id).is_some() {
            let _ = save_macros_to_disk(&self.macros_file, &guard);
            true
        } else {
            false
        }
    }
}

fn load_macros_from_disk(path: &Path) -> HashMap<String, serde_json::Value> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return HashMap::new();
    };
    match val {
        serde_json::Value::Object(map) => map.into_iter().collect(),
        serde_json::Value::Array(items) => {
            let mut map = HashMap::new();
            for mut item in items {
                let id = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("id".to_string(), serde_json::Value::String(id.clone()));
                }
                map.insert(id, item);
            }
            let _ = save_macros_to_disk(path, &map);
            map
        }
        _ => HashMap::new(),
    }
}

fn save_macros_to_disk(
    path: &Path,
    macros: &HashMap<String, serde_json::Value>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(macros)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Deserialize)]
struct MacroAction {
    #[serde(rename = "type")]
    action_type: String,
    #[serde(default)]
    payload: serde_json::Value,
}

#[derive(Deserialize)]
struct ExecuteMacroPayload {
    #[serde(default = "default_macro_name")]
    name: String,
    actions: Vec<MacroAction>,
}

fn default_macro_name() -> String {
    "Unnamed Macro".to_string()
}

pub async fn get_macros(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.macros.list())
}

pub async fn save_macro(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<serde_json::Value>,
) -> impl IntoResponse {
    Json(state.macros.save(payload))
}

pub async fn delete_macro(
    State(state): State<Arc<AppState>>,
    AxumPath(macro_id): AxumPath<String>,
) -> Response {
    if state.macros.delete(&macro_id) {
        Json(serde_json::json!({ "status": "success" })).into_response()
    } else {
        error_response(StatusCode::NOT_FOUND, "Macro not found", None)
    }
}

pub async fn get_available_actions() -> impl IntoResponse {
    let mut actions = available_actions_json();
    actions.sort_by(|a, b| {
        a.get("name_key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .cmp(b.get("name_key").and_then(|v| v.as_str()).unwrap_or(""))
    });
    Json(actions)
}

pub async fn execute_macro(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match axum::body::to_bytes(body, 2 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid request body", None),
    };
    let payload: ExecuteMacroPayload = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(_) => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid macro payload",
                None,
            )
        }
    };

    let steps: Vec<(String, serde_json::Value)> = payload
        .actions
        .into_iter()
        .map(|a| (a.action_type, a.payload))
        .collect();

    if let Err(resp) = enforce_command_step_permission(&state, &parts, &steps) {
        return resp;
    }

    match run_macro_steps(&state, &payload.name, &steps).await {
        Ok(()) => Json(serde_json::json!({ "status": "success" })).into_response(),
        Err(msg) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &msg, None),
    }
}

pub async fn run_macro(
    State(state): State<Arc<AppState>>,
    AxumPath(macro_id): AxumPath<String>,
    req: Request,
) -> Response {
    let Some(macro_val) = state.macros.get(&macro_id) else {
        return error_response(StatusCode::NOT_FOUND, "Macro not found", None);
    };

    let name = macro_val
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Unnamed Macro")
        .to_string();
    let steps = parse_steps_from_value(&macro_val);

    let (parts, _) = req.into_parts();
    if let Err(resp) = enforce_command_step_permission(&state, &parts, &steps) {
        return resp;
    }

    let state_clone = state.clone();
    tokio::spawn(async move {
        if let Err(e) = run_macro_steps(&state_clone, &name, &steps).await {
            tracing::error!("Background macro '{name}' failed: {e}");
        }
    });

    Json(serde_json::json!({ "status": "started" })).into_response()
}

pub async fn duplicate_macro(
    State(state): State<Arc<AppState>>,
    AxumPath(macro_id): AxumPath<String>,
) -> Response {
    let Some(mut macro_val) = state.macros.get(&macro_id) else {
        return error_response(StatusCode::NOT_FOUND, "Macro not found", None);
    };

    if let Some(obj) = macro_val.as_object_mut() {
        let orig_name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Unnamed Macro");
        obj.insert(
            "name".to_string(),
            serde_json::Value::String(format!("{orig_name} (Copy)")),
        );
        obj.insert(
            "id".to_string(),
            serde_json::Value::String(Uuid::new_v4().to_string()),
        );
    }

    Json(state.macros.save(macro_val)).into_response()
}

fn parse_steps_from_value(val: &serde_json::Value) -> Vec<(String, serde_json::Value)> {
    val.get("actions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|step| {
                    let action_type = step.get("type")?.as_str()?.to_string();
                    let payload = step
                        .get("payload")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));
                    Some((action_type, payload))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn enforce_command_step_permission(
    state: &AppState,
    parts: &axum::http::request::Parts,
    steps: &[(String, serde_json::Value)],
) -> Result<(), Response> {
    if !steps.iter().any(|(t, _)| t == "command") {
        return Ok(());
    }
    if !state.config_store.is_service_enabled("terminal", false) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "The 'terminal' service is currently disabled globally.",
            None,
        ));
    }
    let is_admin = parts
        .headers
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        == Some("1");
    if is_admin {
        return Ok(());
    }
    let query = parts.uri.query().unwrap_or("");
    if let Some(token) = extract_token(&parts.headers, query) {
        if let Some(device) = state.device_store.get_device_by_api_key(&token) {
            if device.is_approved && device.permissions.contains("terminal") {
                return Ok(());
            }
        }
    }
    Err(error_response(
        StatusCode::FORBIDDEN,
        "PERMISSION_DENIED",
        None,
    ))
}

async fn run_macro_steps(
    state: &Arc<AppState>,
    name: &str,
    steps: &[(String, serde_json::Value)],
) -> Result<(), String> {
    tracing::info!("Executing macro: {name} ({} steps)", steps.len());
    for (idx, (action_type, payload)) in steps.iter().enumerate() {
        if let Err(err) = execute_step(state, action_type, payload).await {
            tracing::error!("Macro '{name}' failed at step {} ({action_type}): {err}", idx + 1);
            return Err(err);
        }
    }
    Ok(())
}

async fn execute_step(
    state: &Arc<AppState>,
    action_type: &str,
    payload: &serde_json::Value,
) -> Result<(), String> {
    if action_type.starts_with("ext:") {
        return Err("Extension macro actions require the Python extension worker".to_string());
    }

    match action_type {
        "launch_app" => {
            let cmd = req_str(payload, "command", "Missing command")?.to_string();
            tokio::task::spawn_blocking(move || spawn_detached(&cmd))
                .await
                .map_err(|e| e.to_string())?;
        }
        "power" => {
            let cmd = req_str(payload, "command", "Missing power command")?.to_string();
            tokio::task::spawn_blocking(move || execute_power_command(&cmd, true))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|(_, msg)| msg)?;
        }
        "media" => {
            let raw = req_str(payload, "action", "Missing media action")?;
            let norm = match raw {
                "toggle_play" | "play" | "pause" => "play_pause",
                "next_track" => "next",
                "prev_track" | "prev" => "previous",
                "vol_up" => "volume_up",
                "vol_down" => "volume_down",
                "mute" => "mute_toggle",
                "seek_forward" | "forward" => "seek_fwd",
                "seek_backward" | "backward" | "rewind" => "seek_bwd",
                other => other,
            }
            .to_string();
            let s = state.clone();
            tokio::task::spawn_blocking(move || {
                let res = execute_media_command(&s.media, &norm);
                s.media.apply_optimistic_toggle(&norm);
                res
            })
            .await
            .map_err(|e| e.to_string())??;
        }
        "volume" => {
            let level = parse_int_field(payload, "level")
                .ok_or_else(|| "Missing volume level".to_string())?
                .clamp(0, 100) as i32;
            tokio::task::spawn_blocking(move || apply_volume(level))
                .await
                .map_err(|e| e.to_string())??;
        }
        "delay" => {
            let ms = parse_int_field(payload, "duration_ms")
                .filter(|v| *v > 0)
                .ok_or_else(|| "Missing duration".to_string())?;
            tokio::time::sleep(Duration::from_millis(ms as u64)).await;
        }
        "command" => {
            let cmd = req_str(payload, "command", "Missing shell command")?.to_string();
            tokio::task::spawn_blocking(move || spawn_detached(&cmd))
                .await
                .map_err(|e| e.to_string())?;
        }
        "input_text" => {
            let text = payload
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing text".to_string())?
                .to_string();
            tokio::task::spawn_blocking(move || type_text(&text))
                .await
                .map_err(|e| e.to_string())??;
        }
        "input_keys" => {
            let key = payload
                .get("custom_key")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| payload.get("key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
                .ok_or_else(|| "Missing key".to_string())?
                .to_string();
            let modifiers: Vec<String> = payload
                .get("modifiers")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            tokio::task::spawn_blocking(move || press_key_combo(&key, &modifiers))
                .await
                .map_err(|e| e.to_string())??;
        }
        "clipboard" => {
            let text = payload
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing clipboard text".to_string())?
                .to_string();
            let s = state.clone();
            tokio::task::spawn_blocking(move || s.utils.set_clipboard(&text))
                .await
                .map_err(|e| e.to_string())?;
        }
        "notification" => {
            let title = payload
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("PCLink Macro")
                .to_string();
            let msg = payload
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            tokio::task::spawn_blocking(move || send_os_notification(&title, &msg))
                .await
                .map_err(|e| e.to_string())?;
        }
        "file" => {
            let raw_path = req_str(payload, "path", "Missing file path")?;
            let resolved = validate_user_path(raw_path, true)
                .map_err(|_| format!("Invalid or inaccessible path: {raw_path}"))?;
            tokio::task::spawn_blocking(move || open_path_os(&resolved))
                .await
                .map_err(|e| e.to_string())?;
        }
        other => return Err(format!("Unknown action type: {other}")),
    }

    Ok(())
}

fn req_str<'a>(payload: &'a serde_json::Value, key: &str, err: &str) -> Result<&'a str, String> {
    payload
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err.to_string())
}

fn parse_int_field(payload: &serde_json::Value, key: &str) -> Option<i64> {
    let val = payload.get(key)?;
    val.as_i64()
        .or_else(|| val.as_f64().map(|f| f as i64))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn send_os_notification(title: &str, message: &str) {
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("notify-send")
            .args([title, message])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let t = title.replace('"', "\\\"");
        let m = message.replace('"', "\\\"");
        let script = format!("display notification \"{m}\" with title \"{t}\"");
        let _ = Command::new("osascript").args(["-e", &script]).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        tracing::info!("Macro notification: {title} - {message}");
    }
}

fn open_path_os(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(target_os = "linux")]
fn type_text(text: &str) -> Result<(), String> {
    let is_wayland = std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .eq_ignore_ascii_case("wayland")
        || std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty());

    if is_wayland
        && Command::new("wtype")
            .arg(text)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    {
        return Ok(());
    }
    if Command::new("xdotool")
        .args(["type", "--clearmodifiers", "--", text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        return Ok(());
    }
    Err("No working keyboard typing tool (wtype/xdotool) found".to_string())
}

#[cfg(target_os = "linux")]
fn map_linux_key_name(key_lower: &str) -> &str {
    match key_lower {
        "enter" | "return" => "Return",
        "esc" | "escape" => "Escape",
        "tab" => "Tab",
        "space" => "space",
        "backspace" => "BackSpace",
        "delete" => "Delete",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Prior",
        "pagedown" => "Next",
        other => other,
    }
}

#[cfg(target_os = "linux")]
fn press_key_combo(key: &str, modifiers: &[String]) -> Result<(), String> {
    let key_lower = key.to_ascii_lowercase();
    let mapped_key = map_linux_key_name(&key_lower);
    let is_wayland = std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .eq_ignore_ascii_case("wayland")
        || std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty());

    if is_wayland {
        let mut args: Vec<String> = Vec::new();
        for m in modifiers {
            let wm = match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => "ctrl",
                "shift" => "shift",
                "alt" => "alt",
                "win" | "cmd" | "super" | "meta" => "logo",
                _ => continue,
            };
            args.push("-M".to_string());
            args.push(wm.to_string());
        }
        args.push("-k".to_string());
        args.push(mapped_key.to_string());
        for m in modifiers.iter().rev() {
            let wm = match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => "ctrl",
                "shift" => "shift",
                "alt" => "alt",
                "win" | "cmd" | "super" | "meta" => "logo",
                _ => continue,
            };
            args.push("-m".to_string());
            args.push(wm.to_string());
        }
        if Command::new("wtype")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
    }

    let mut combo: Vec<String> = modifiers
        .iter()
        .filter_map(|m| match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some("ctrl".to_string()),
            "shift" => Some("shift".to_string()),
            "alt" => Some("alt".to_string()),
            "win" | "cmd" | "super" | "meta" => Some("super".to_string()),
            _ => None,
        })
        .collect();
    combo.push(mapped_key.to_string());
    if Command::new("xdotool")
        .args(["key", "--clearmodifiers", &combo.join("+")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        return Ok(());
    }
    Err("No working key injection tool (wtype/xdotool) found".to_string())
}

#[cfg(target_os = "windows")]
fn type_text(text: &str) -> Result<(), String> {
    let ok = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait($env:PCLINK_MACRO_TEXT)",
        ])
        .env("PCLINK_MACRO_TEXT", text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        Ok(())
    } else {
        Err("Failed to type text via SendKeys".to_string())
    }
}

#[cfg(target_os = "windows")]
fn press_key_combo(key: &str, modifiers: &[String]) -> Result<(), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        keybd_event, KEYEVENTF_KEYUP, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
        VK_F1, VK_F10, VK_F11, VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9,
        VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT,
        VK_SPACE, VK_TAB, VK_UP,
    };

    let mut mod_vks = Vec::new();
    for m in modifiers {
        let vk = match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => VK_CONTROL.0 as u8,
            "shift" => VK_SHIFT.0 as u8,
            "alt" => VK_MENU.0 as u8,
            "win" | "cmd" | "super" | "meta" => VK_LWIN.0 as u8,
            _ => continue,
        };
        mod_vks.push(vk);
    }

    let vk = match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => VK_RETURN.0 as u8,
        "esc" | "escape" => VK_ESCAPE.0 as u8,
        "tab" => VK_TAB.0 as u8,
        "space" => VK_SPACE.0 as u8,
        "backspace" => VK_BACK.0 as u8,
        "delete" => VK_DELETE.0 as u8,
        "up" => VK_UP.0 as u8,
        "down" => VK_DOWN.0 as u8,
        "left" => VK_LEFT.0 as u8,
        "right" => VK_RIGHT.0 as u8,
        "home" => VK_HOME.0 as u8,
        "end" => VK_END.0 as u8,
        "pageup" => VK_PRIOR.0 as u8,
        "pagedown" => VK_NEXT.0 as u8,
        "f1" => VK_F1.0 as u8,
        "f2" => VK_F2.0 as u8,
        "f3" => VK_F3.0 as u8,
        "f4" => VK_F4.0 as u8,
        "f5" => VK_F5.0 as u8,
        "f6" => VK_F6.0 as u8,
        "f7" => VK_F7.0 as u8,
        "f8" => VK_F8.0 as u8,
        "f9" => VK_F9.0 as u8,
        "f10" => VK_F10.0 as u8,
        "f11" => VK_F11.0 as u8,
        "f12" => VK_F12.0 as u8,
        other if other.len() == 1 => other.as_bytes()[0].to_ascii_uppercase(),
        other => return Err(format!("Unsupported key: {other}")),
    };

    unsafe {
        for &m in &mod_vks {
            keybd_event(m, 0, Default::default(), 0);
        }
        keybd_event(vk, 0, Default::default(), 0);
        std::thread::sleep(Duration::from_millis(20));
        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
        for &m in mod_vks.iter().rev() {
            keybd_event(m, 0, KEYEVENTF_KEYUP, 0);
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn type_text(_text: &str) -> Result<(), String> {
    Err("input_text is not yet supported on this platform".to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn press_key_combo(_key: &str, _modifiers: &[String]) -> Result<(), String> {
    Err("input_keys is not yet supported on this platform".to_string())
}

fn available_actions_json() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "type": "launch_app",
            "name_key": "action_type_launch_app",
            "description_key": "action_desc_launch_app",
            "icon": "rocket_launch",
            "parameters": [
                { "name": "command", "label_key": "app_to_launch_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "power",
            "name_key": "action_type_power",
            "description_key": "action_desc_power",
            "icon": "power_settings_new",
            "parameters": [
                {
                    "name": "command",
                    "label_key": "power_action_label",
                    "type": "select",
                    "required": true,
                    "default_value": null,
                    "options": [
                        { "name_key": "power_action_shutdown", "value": "shutdown" },
                        { "name_key": "power_action_reboot", "value": "reboot" },
                        { "name_key": "power_action_sleep", "value": "sleep" },
                        { "name_key": "power_action_lock", "value": "lock" },
                        { "name_key": "power_action_logout", "value": "logout" }
                    ]
                }
            ]
        }),
        serde_json::json!({
            "type": "media",
            "name_key": "action_type_media",
            "description_key": "action_desc_media",
            "icon": "play_circle_filled",
            "parameters": [
                {
                    "name": "action",
                    "label_key": "media_action_label",
                    "type": "select",
                    "required": true,
                    "default_value": null,
                    "options": [
                        { "name_key": "media_action_play_pause", "value": "play_pause" },
                        { "name_key": "media_action_next", "value": "next" },
                        { "name_key": "media_action_previous", "value": "previous" }
                    ]
                }
            ]
        }),
        serde_json::json!({
            "type": "volume",
            "name_key": "action_type_volume",
            "description_key": "action_desc_volume",
            "icon": "volume_up",
            "parameters": [
                { "name": "level", "label_key": "volume_level_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "delay",
            "name_key": "action_type_delay",
            "description_key": "action_desc_delay",
            "icon": "timer",
            "parameters": [
                { "name": "duration_ms", "label_key": "duration_ms_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "command",
            "name_key": "action_type_command",
            "description_key": "action_desc_command",
            "icon": "terminal",
            "parameters": [
                { "name": "command", "label_key": "command_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "input_text",
            "name_key": "action_type_input_text",
            "description_key": "action_desc_input_text",
            "icon": "keyboard",
            "parameters": [
                { "name": "text", "label_key": "text_to_type_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "input_keys",
            "name_key": "action_type_keyboard_shortcut",
            "description_key": "action_desc_keyboard_shortcut",
            "icon": "keyboard_command_key",
            "parameters": [
                {
                    "name": "key",
                    "label_key": "key_label",
                    "type": "select",
                    "required": true,
                    "default_value": null,
                    "options": [
                        { "name_key": "key_char_custom", "value": "" },
                        { "name_key": "key_enter", "value": "enter" },
                        { "name_key": "key_esc", "value": "esc" },
                        { "name_key": "key_tab", "value": "tab" },
                        { "name_key": "key_space", "value": "space" },
                        { "name_key": "key_backspace", "value": "backspace" },
                        { "name_key": "key_delete", "value": "delete" },
                        { "name_key": "key_up", "value": "up" },
                        { "name_key": "key_down", "value": "down" },
                        { "name_key": "key_left", "value": "left" },
                        { "name_key": "key_right", "value": "right" },
                        { "name_key": "key_home", "value": "home" },
                        { "name_key": "key_end", "value": "end" },
                        { "name_key": "key_pageup", "value": "pageup" },
                        { "name_key": "key_pagedown", "value": "pagedown" },
                        { "name_key": "key_f1", "value": "f1" },
                        { "name_key": "key_f2", "value": "f2" },
                        { "name_key": "key_f3", "value": "f3" },
                        { "name_key": "key_f4", "value": "f4" },
                        { "name_key": "key_f5", "value": "f5" },
                        { "name_key": "key_f6", "value": "f6" },
                        { "name_key": "key_f7", "value": "f7" },
                        { "name_key": "key_f8", "value": "f8" },
                        { "name_key": "key_f9", "value": "f9" },
                        { "name_key": "key_f10", "value": "f10" },
                        { "name_key": "key_f11", "value": "f11" },
                        { "name_key": "key_f12", "value": "f12" }
                    ]
                },
                { "name": "custom_key", "label_key": "custom_key_label", "type": "string", "required": false, "options": [], "default_value": null },
                {
                    "name": "modifiers",
                    "label_key": "modifiers_label",
                    "type": "multiselect",
                    "required": false,
                    "default_value": null,
                    "options": [
                        { "name_key": "modifier_ctrl", "value": "ctrl" },
                        { "name_key": "modifier_shift", "value": "shift" },
                        { "name_key": "modifier_alt", "value": "alt" },
                        { "name_key": "modifier_cmd", "value": "win" }
                    ]
                }
            ]
        }),
        serde_json::json!({
            "type": "clipboard",
            "name_key": "action_type_clipboard",
            "description_key": "action_desc_clipboard",
            "icon": "content_paste",
            "parameters": [
                { "name": "text", "label_key": "clipboard_text_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "notification",
            "name_key": "action_type_notification",
            "description_key": "action_desc_notification",
            "icon": "notifications",
            "parameters": [
                { "name": "title", "label_key": "notification_title_label", "type": "string", "required": true, "options": [], "default_value": null },
                { "name": "message", "label_key": "notification_message_label", "type": "string", "required": false, "options": [], "default_value": null }
            ]
        }),
        serde_json::json!({
            "type": "file",
            "name_key": "action_type_open_file",
            "description_key": "action_desc_open_file",
            "icon": "folder_open",
            "parameters": [
                { "name": "path", "label_key": "path_label", "type": "string", "required": true, "options": [], "default_value": null }
            ]
        }),
    ]
}
