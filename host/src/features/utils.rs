use crate::core::security::{error_response, query_param};
use crate::core::state::AppState;
use arboard::Clipboard;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use image::{
    codecs::jpeg::JpegEncoder, imageops::FilterType, DynamicImage, ImageFormat, ImageReader,
    RgbaImage,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Cursor;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const COMMAND_COOLDOWN: Duration = Duration::from_secs(2);

pub struct UtilityState {
    recent_commands: Mutex<HashMap<String, Instant>>,
    clipboard: Mutex<Option<Clipboard>>,
}

impl UtilityState {
    pub fn new() -> Self {
        Self {
            recent_commands: Mutex::new(HashMap::new()),
            clipboard: Mutex::new(None),
        }
    }

    fn should_debounce_command(&self, command: &str) -> bool {
        let now = Instant::now();
        let mut map = self.recent_commands.lock().unwrap();
        map.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
        if let Some(prev) = map.get(command) {
            if now.duration_since(*prev) < COMMAND_COOLDOWN {
                return true;
            }
        }
        map.insert(command.to_string(), now);
        false
    }

    pub fn get_clipboard(&self) -> String {
        #[cfg(target_os = "linux")]
        if is_wayland() {
            if let Ok(out) = Command::new("wl-paste")
                .arg("--no-newline")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() {
                    return String::from_utf8_lossy(&out.stdout).into_owned();
                }
            }
        }
        let mut guard = self.clipboard.lock().unwrap();
        if guard.is_none() {
            *guard = Clipboard::new().ok();
        }
        guard
            .as_mut()
            .and_then(|cb| cb.get_text().ok())
            .unwrap_or_default()
    }

    pub fn set_clipboard(&self, text: &str) {
        #[cfg(target_os = "linux")]
        if is_wayland() {
            use std::io::Write;
            if let Ok(mut child) = Command::new("wl-copy")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return;
                }
            }
        }
        let mut guard = self.clipboard.lock().unwrap();
        if guard.is_none() {
            *guard = Clipboard::new().ok();
        }
        if let Some(cb) = guard.as_mut() {
            let _ = cb.set_text(text.to_string());
        }
    }
}

#[derive(Deserialize)]
pub struct CommandPayload {
    pub command: String,
}

#[derive(Deserialize)]
pub struct ClipboardPayload {
    pub text: String,
}

pub async fn run_command(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<CommandPayload>,
) -> Response {
    if payload.command.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Command cannot be empty.", None);
    }
    if state.utils.should_debounce_command(&payload.command) {
        return Json(serde_json::json!({ "status": "command sent" })).into_response();
    }
    let cmd = payload.command;
    let _ = tokio::task::spawn_blocking(move || spawn_detached(&cmd)).await;
    Json(serde_json::json!({ "status": "command sent" })).into_response()
}

pub async fn get_clipboard(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let text = tokio::task::spawn_blocking(move || state.utils.get_clipboard())
        .await
        .unwrap_or_default();
    Json(serde_json::json!({ "text": text }))
}

pub async fn set_clipboard(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ClipboardPayload>,
) -> impl IntoResponse {
    let _ = tokio::task::spawn_blocking(move || state.utils.set_clipboard(&payload.text)).await;
    Json(serde_json::json!({ "status": "Clipboard updated" }))
}

pub async fn get_screenshot(req: Request) -> Response {
    let query = req.uri().query().unwrap_or("");
    let max_width = query_param(query, "max_width")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| (100..=7680).contains(v));
    let max_height = query_param(query, "max_height")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| (100..=4320).contains(v));
    let quality = query_param(query, "quality")
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(80)
        .clamp(10, 100);
    let fmt_raw = query_param(query, "format")
        .unwrap_or_else(|| "webp".to_string())
        .to_ascii_lowercase();
    let fmt = match fmt_raw.as_str() {
        "jpg" | "jpeg" => "jpeg",
        "png" => "png",
        "webp" => "webp",
        _ => {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid format (expected webp, jpeg, jpg, or png)",
                None,
            )
        }
    };
    let monitor = query_param(query, "monitor")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .min(32);

    let encoded = tokio::task::spawn_blocking(move || {
        let img = capture_screen(monitor)?;
        encode_screenshot(img, max_width, max_height, quality, fmt)
    })
    .await;

    match encoded {
        Ok(Some(bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, format!("image/{fmt}"))
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        _ => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to capture screenshot.",
            None,
        ),
    }
}

fn encode_screenshot(
    mut img: DynamicImage,
    max_width: Option<u32>,
    max_height: Option<u32>,
    quality: u8,
    fmt: &str,
) -> Option<Vec<u8>> {
    if max_width.is_some() || max_height.is_some() {
        let target_w = max_width.unwrap_or(img.width());
        let target_h = max_height.unwrap_or(img.height());
        if target_w < img.width() || target_h < img.height() {
            img = img.resize(target_w, target_h, FilterType::Lanczos3);
        }
    }

    let mut out = Vec::new();
    match fmt {
        "jpeg" => {
            let rgb = img.to_rgb8();
            let enc = JpegEncoder::new_with_quality(&mut out, quality);
            DynamicImage::ImageRgb8(rgb).write_with_encoder(enc).ok()?;
        }
        "webp" => {
            if img
                .write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
                .is_err()
            {
                out.clear();
                img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
                    .ok()?;
            }
        }
        _ => {
            img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
                .ok()?;
        }
    }
    Some(out)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn capture_screen(monitor: usize) -> Option<DynamicImage> {
    let monitors = xcap::Monitor::all().ok()?;
    if monitors.is_empty() {
        return None;
    }
    let idx = if monitor == 0 {
        0
    } else {
        monitor.saturating_sub(1).min(monitors.len() - 1)
    };
    let rgba = monitors[idx].capture_image().ok()?;
    Some(DynamicImage::ImageRgba8(rgba))
}

#[cfg(target_os = "linux")]
fn capture_screen(_monitor: usize) -> Option<DynamicImage> {
    if is_wayland() {
        if let Some(bytes) = capture_wayland_png() {
            if let Ok(reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() {
                if let Ok(img) = reader.decode() {
                    return Some(img);
                }
            }
        }
    }
    capture_x11()
}

#[cfg(target_os = "linux")]
fn capture_wayland_png() -> Option<Vec<u8>> {
    let cache_dir = std::env::temp_dir().join("pclink_ss");
    let _ = std::fs::create_dir_all(&cache_dir);

    let gnome_tmp = cache_dir.join(format!("gnome_{}.png", std::process::id()));
    if Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.gnome.Shell.Screenshot",
            "--object-path",
            "/org/gnome/Shell/Screenshot",
            "--method",
            "org.gnome.Shell.Screenshot.Screenshot",
            "true",
            "false",
            &gnome_tmp.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        if let Ok(bytes) = std::fs::read(&gnome_tmp) {
            let _ = std::fs::remove_file(&gnome_tmp);
            return Some(bytes);
        }
    }

    if let Ok(out) = Command::new("grim")
        .arg("-")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() && !out.stdout.is_empty() {
            return Some(out.stdout);
        }
    }

    let kde_tmp = cache_dir.join(format!("spectacle_{}.png", std::process::id()));
    if Command::new("spectacle")
        .args(["-b", "-n", "-o", &kde_tmp.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        if let Ok(bytes) = std::fs::read(&kde_tmp) {
            let _ = std::fs::remove_file(&kde_tmp);
            return Some(bytes);
        }
    }

    None
}

#[cfg(target_os = "linux")]
fn capture_x11() -> Option<DynamicImage> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat as XImageFormat};

    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let screen = &conn.setup().roots[screen_num];
    let w = screen.width_in_pixels as u32;
    let h = screen.height_in_pixels as u32;
    let reply = conn
        .get_image(
            XImageFormat::Z_PIXMAP,
            screen.root,
            0,
            0,
            screen.width_in_pixels,
            screen.height_in_pixels,
            !0,
        )
        .ok()?
        .reply()
        .ok()?;
    let expected = (w as usize) * (h as usize) * 4;
    if reply.data.len() < expected {
        return None;
    }
    let mut rgba = Vec::with_capacity(expected);
    for px in reply.data[..expected].chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    RgbaImage::from_raw(w, h, rgba).map(DynamicImage::ImageRgba8)
}

#[cfg(target_os = "linux")]
fn is_wayland() -> bool {
    let st = std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if st == "wayland" {
        return true;
    }
    if st == "x11" {
        return false;
    }
    std::env::var("WAYLAND_DISPLAY")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

pub(crate) fn spawn_detached(command: &str) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        let _ = Command::new("cmd")
            .args(["/C", command])
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = Command::new("sh")
            .args(["-c", command])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}
