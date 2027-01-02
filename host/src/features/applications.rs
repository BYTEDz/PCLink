use crate::core::security::{error_response, query_param};
use crate::core::state::AppState;
use crate::features::utils::spawn_detached;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::io::ReaderStream;
use walkdir::WalkDir;

const APP_CACHE_TTL: Duration = Duration::from_secs(86_400);
const ICON_STREAM_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Application {
    pub name: String,
    pub command: String,
    pub icon_path: Option<String>,
    pub is_custom: bool,
}

#[derive(Deserialize)]
pub struct AppLaunchPayload {
    pub command: String,
}

struct AppCacheInner {
    apps: Vec<Application>,
    fetched_at: Option<Instant>,
    icon_cache: HashMap<String, Option<String>>,
}

pub struct AppCatalog {
    inner: Mutex<AppCacheInner>,
    icon_disk_cache_dir: PathBuf,
}

impl AppCatalog {
    pub fn new(app_data_dir: &Path) -> Self {
        let icon_disk_cache_dir = app_data_dir.join("cache").join("app_icons");
        let _ = std::fs::create_dir_all(&icon_disk_cache_dir);
        Self {
            inner: Mutex::new(AppCacheInner {
                apps: Vec::new(),
                fetched_at: None,
                icon_cache: HashMap::new(),
            }),
            icon_disk_cache_dir,
        }
    }

    pub fn get_applications(&self, force_refresh: bool) -> Vec<Application> {
        {
            let guard = self.inner.lock().unwrap();
            if !force_refresh
                && !guard.apps.is_empty()
                && guard
                    .fetched_at
                    .is_some_and(|t| t.elapsed() < APP_CACHE_TTL)
            {
                return guard.apps.clone();
            }
        }

        let mut icon_cache = HashMap::new();
        let apps = discover_apps(&mut icon_cache);

        let mut guard = self.inner.lock().unwrap();
        guard.apps = apps.clone();
        guard.fetched_at = Some(Instant::now());
        guard.icon_cache.extend(icon_cache);
        apps
    }

    pub fn resolve_icon(&self, raw_name: &str) -> Option<PathBuf> {
        if raw_name.is_empty() || raw_name.contains("..") {
            return None;
        }
        {
            let guard = self.inner.lock().unwrap();
            if let Some(cached) = guard.icon_cache.get(raw_name) {
                return cached.as_ref().map(PathBuf::from).filter(|p| p.is_file());
            }
        }

        let resolved = find_platform_icon(raw_name, &self.icon_disk_cache_dir);
        let mut guard = self.inner.lock().unwrap();
        guard.icon_cache.insert(
            raw_name.to_string(),
            resolved.as_ref().map(|p| p.to_string_lossy().into_owned()),
        );
        resolved
    }
}

pub async fn get_applications(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    let force_refresh = query_param(req.uri().query().unwrap_or(""), "force_refresh")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes"));
    let apps = tokio::task::spawn_blocking(move || state.apps.get_applications(force_refresh))
        .await
        .unwrap_or_default();
    Json(apps)
}

pub async fn launch_application(Json(payload): Json<AppLaunchPayload>) -> Response {
    let cmd = payload.command.trim().to_string();
    if cmd.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Empty command", None);
    }
    let _ = tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        let launch_cmd = if cmd.starts_with('"') {
            cmd
        } else {
            format!("\"{cmd}\"")
        };
        #[cfg(not(target_os = "windows"))]
        let launch_cmd = cmd;
        spawn_detached(&launch_cmd);
    })
    .await;
    Json(serde_json::json!({ "status": "success" })).into_response()
}

pub async fn get_application_icon(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let path = query_param(req.uri().query().unwrap_or(""), "path").unwrap_or_default();
    if path.is_empty() || path.contains("..") {
        return error_response(StatusCode::BAD_REQUEST, "Invalid path", None);
    }

    let resolved = tokio::task::spawn_blocking(move || state.apps.resolve_icon(&path))
        .await
        .ok()
        .flatten();

    let Some(icon_path) = resolved else {
        return error_response(StatusCode::NOT_FOUND, "Icon not found", None);
    };

    let Ok(file) = tokio::fs::File::open(&icon_path).await else {
        return error_response(StatusCode::NOT_FOUND, "Icon not found", None);
    };
    let len = file.metadata().await.map(|m| m.len()).ok();
    let media_type = icon_mime(&icon_path);
    let stream = ReaderStream::with_capacity(file, ICON_STREAM_CHUNK);

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, media_type)
        .header(header::CACHE_CONTROL, "public, max-age=604800");
    if let Some(len) = len {
        builder = builder.header(header::CONTENT_LENGTH, len);
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn icon_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "image/png",
    }
}

fn is_allowed_icon_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "svg" | "xpm" | "ico" | "bmp" | "jpg" | "jpeg")
    )
}

#[cfg(target_os = "linux")]
fn discover_apps(icon_cache: &mut HashMap<String, Option<String>>) -> Vec<Application> {
    let mut roots = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/snapd/desktop/applications"),
    ];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".local/share/applications"));
        roots.push(home.join(".local/share/flatpak/exports/share/applications"));
    }

    let mut by_name: HashMap<String, Application> = HashMap::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&root)
            .max_depth(3)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if !seen_files.insert(path.to_path_buf()) {
                continue;
            }
            if let Some(app) = parse_desktop_file(path, icon_cache) {
                by_name.entry(app.name.clone()).or_insert(app);
            }
        }
    }

    let mut apps: Vec<Application> = by_name.into_values().collect();
    apps.sort_by(|a, b| a.name.cmp(&b.name));
    apps
}

#[cfg(target_os = "linux")]
fn parse_desktop_file(
    path: &Path,
    icon_cache: &mut HashMap<String, Option<String>>,
) -> Option<Application> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut entry_type: Option<String> = None;
    let mut no_display = false;
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" if entry_type.is_none() => entry_type = Some(val.to_string()),
            "NoDisplay" => {
                no_display = matches!(val.to_ascii_lowercase().as_str(), "true" | "1" | "yes")
            }
            "Name" if name.is_none() => name = Some(val.to_string()),
            "Exec" if exec.is_none() => exec = Some(val.to_string()),
            "Icon" if icon.is_none() => icon = Some(val.to_string()),
            _ => {}
        }
    }

    if no_display {
        return None;
    }
    if entry_type.as_deref().unwrap_or("Application") != "Application" {
        return None;
    }
    let name = name.filter(|s| !s.is_empty())?;
    let raw_exec = exec.filter(|s| !s.is_empty())?;
    let clean_cmd = strip_desktop_field_codes(&raw_exec);
    if clean_cmd.is_empty() {
        return None;
    }

    let resolved_icon = icon.as_deref().and_then(|raw| {
        if let Some(cached) = icon_cache.get(raw) {
            return cached.clone();
        }
        let found = find_linux_icon(raw).map(|p| p.to_string_lossy().into_owned());
        icon_cache.insert(raw.to_string(), found.clone());
        found
    });

    Some(Application {
        name,
        command: clean_cmd,
        icon_path: Some(resolved_icon.or(icon).unwrap_or_default()),
        is_custom: false,
    })
}

#[cfg(target_os = "linux")]
fn strip_desktop_field_codes(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let chars: Vec<char> = exec.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() && chars[i + 1].is_ascii_alphabetic() {
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches('"')
        .to_string()
}

#[cfg(target_os = "linux")]
fn find_platform_icon(raw_name: &str, _disk_cache_dir: &Path) -> Option<PathBuf> {
    find_linux_icon(raw_name)
}

#[cfg(target_os = "linux")]
fn find_linux_icon(raw_name: &str) -> Option<PathBuf> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }

    let direct = PathBuf::from(trimmed);
    if direct.is_absolute() && is_allowed_icon_file(&direct) {
        return Some(direct);
    }

    let clean = [".png", ".svg", ".xpm", ".ico"]
        .iter()
        .find_map(|ext| trimmed.strip_suffix(ext))
        .unwrap_or(trimmed);

    let mut candidates = vec![clean.to_string()];
    if let Some(short) = clean.strip_prefix("org.kde.") {
        candidates.push(short.to_string());
        match short {
            "dolphin" => candidates.push("system-file-manager".to_string()),
            "konsole" => candidates.push("utilities-terminal".to_string()),
            "systemsettings" => candidates.push("preferences-system".to_string()),
            _ => {}
        }
    } else if let Some(last) = clean.rsplit('.').next().filter(|_| clean.contains('.')) {
        candidates.push(last.to_string());
    } else {
        candidates.push(format!("org.kde.{clean}"));
    }

    let mut search_roots = vec![
        PathBuf::from("/usr/share/icons/breeze/apps/48"),
        PathBuf::from("/usr/share/icons/breeze/apps/scalable"),
        PathBuf::from("/usr/share/icons/breeze/apps/32"),
        PathBuf::from("/usr/share/icons/breeze/apps/64"),
        PathBuf::from("/usr/share/icons/breeze/preferences/32"),
        PathBuf::from("/usr/share/icons/breeze/preferences/48"),
        PathBuf::from("/usr/share/icons/breeze-dark/apps/48"),
        PathBuf::from("/usr/share/icons/breeze-dark/apps/scalable"),
        PathBuf::from("/usr/share/icons/breeze-dark/apps/32"),
        PathBuf::from("/usr/share/icons/breeze-dark/preferences/32"),
        PathBuf::from("/usr/share/icons/hicolor/scalable/apps"),
        PathBuf::from("/usr/share/icons/hicolor/48x48/apps"),
        PathBuf::from("/usr/share/icons/hicolor/128x128/apps"),
        PathBuf::from("/usr/share/icons/hicolor/256x256/apps"),
        PathBuf::from("/usr/share/icons/hicolor/512x512/apps"),
        PathBuf::from("/usr/share/icons/hicolor/64x64/apps"),
        PathBuf::from("/usr/share/icons/hicolor/32x32/apps"),
        PathBuf::from("/usr/share/pixmaps"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor/scalable/apps"),
        PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor/128x128/apps"),
        PathBuf::from("/var/lib/snapd/desktop/icons"),
    ];
    if let Some(home) = dirs::home_dir() {
        search_roots.push(home.join(".local/share/icons/hicolor/scalable/apps"));
        search_roots.push(home.join(".local/share/icons/hicolor/48x48/apps"));
        search_roots.push(home.join(".local/share/icons/breeze/apps/48"));
        search_roots.push(home.join(".local/share/icons/breeze/apps/scalable"));
        search_roots.push(home.join(".local/share/flatpak/exports/share/icons/hicolor/scalable/apps"));
        search_roots.push(home.join(".local/share/flatpak/exports/share/icons/hicolor/128x128/apps"));
    }

    const EXTS: &[&str] = &[".svg", ".png", ".xpm"];
    for root in &search_roots {
        if !root.is_dir() {
            continue;
        }
        for cand in &candidates {
            for ext in EXTS {
                let candidate = root.join(format!("{cand}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    for theme in ["breeze", "breeze-dark", "Papirus", "Adwaita"] {
        let theme_dir = PathBuf::from("/usr/share/icons").join(theme);
        if !theme_dir.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&theme_dir)
            .min_depth(2)
            .max_depth(3)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if matches!(ext.as_deref(), Some("svg" | "png" | "xpm"))
                && candidates.iter().any(|c| c == stem)
            {
                return Some(p.to_path_buf());
            }
        }
    }

    None
}

#[cfg(target_os = "windows")]
fn discover_apps(_icon_cache: &mut HashMap<String, Option<String>>) -> Vec<Application> {
    use std::process::{Command, Stdio};
    let script = r#"
$sh = New-Object -ComObject WScript.Shell
$roots = @($sh.SpecialFolders('AllUsersPrograms'), $sh.SpecialFolders('Programs'))
$seen = @{}
$out = @()
foreach ($r in $roots) {
  if (Test-Path $r) {
    Get-ChildItem -Path $r -Recurse -Filter *.lnk -ErrorAction SilentlyContinue | ForEach-Object {
      try {
        $t = $sh.CreateShortcut($_.FullName).TargetPath
        if ($t -and $t.ToLower().EndsWith('.exe') -and (Test-Path $t) -and -not $seen.ContainsKey($_.BaseName)) {
          $seen[$_.BaseName] = $true
          $out += [PSCustomObject]@{ name = $_.BaseName; command = $t; icon_path = $t; is_custom = $false }
        }
      } catch {}
    }
  }
}
$out | Sort-Object name | ConvertTo-Json -Compress
"#;
    let Ok(output) = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let val: serde_json::Value = match serde_json::from_str(text.trim()) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let items = match val {
        serde_json::Value::Array(arr) => arr,
        serde_json::Value::Object(_) => vec![val],
        _ => return Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|v| {
            Some(Application {
                name: v.get("name")?.as_str()?.to_string(),
                command: v.get("command")?.as_str()?.to_string(),
                icon_path: v.get("icon_path").and_then(|i| i.as_str()).map(ToOwned::to_owned),
                is_custom: false,
            })
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn find_platform_icon(raw_name: &str, disk_cache_dir: &Path) -> Option<PathBuf> {
    use md5::{Digest, Md5};
    let path = PathBuf::from(raw_name);
    if !path.is_file() {
        return None;
    }
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ico"))
    {
        return Some(path);
    }
    let mtime = std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("{:x}", Md5::digest(format!("{raw_name}_{mtime}").as_bytes()));
    let cached = disk_cache_dir.join(format!("{key}.png"));
    if is_allowed_icon_file(&cached) {
        return Some(cached);
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn discover_apps(_icon_cache: &mut HashMap<String, Option<String>>) -> Vec<Application> {
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn find_platform_icon(raw_name: &str, _disk_cache_dir: &Path) -> Option<PathBuf> {
    let p = PathBuf::from(raw_name);
    (p.is_absolute() && is_allowed_icon_file(&p)).then_some(p)
}
