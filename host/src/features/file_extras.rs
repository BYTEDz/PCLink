use crate::core::security::{error_response, query_param};
use crate::features::files::{modified_seconds, validate_user_path};
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::stream::unfold;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::convert::Infallible;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tokio::sync::mpsc;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[derive(Deserialize)]
pub struct CompressPayload {
    pub file_paths: Vec<String>,
    pub output_path: String,
}

#[derive(Deserialize)]
pub struct ExtractPayload {
    pub zip_path: String,
    pub destination: String,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize)]
pub struct PathPayload {
    pub path: String,
}

pub async fn native_thumbnail(req: Request) -> Response {
    let raw_path = match query_param(req.uri().query().unwrap_or(""), "path") {
        Some(p) if !p.is_empty() => p,
        _ => return error_response(StatusCode::BAD_REQUEST, "Path cannot be empty", None),
    };
    let resolved = match validate_user_path(&raw_path, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !resolved.is_file() {
        return error_response(StatusCode::NOT_FOUND, "Thumbnail not available", None);
    }

    match tokio::task::spawn_blocking(move || build_or_get_thumbnail(&resolved)).await {
        Ok(Some(png_bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .header(
                header::CACHE_CONTROL,
                "public, max-age=604800, stale-while-revalidate=86400",
            )
            .body(Body::from(png_bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        _ => error_response(StatusCode::NOT_FOUND, "Thumbnail not available", None),
    }
}

pub async fn native_media_info(req: Request) -> Response {
    let raw_path = match query_param(req.uri().query().unwrap_or(""), "path") {
        Some(p) if !p.is_empty() => p,
        _ => return error_response(StatusCode::BAD_REQUEST, "Path cannot be empty", None),
    };
    let resolved = match validate_user_path(&raw_path, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !resolved.is_file() || (!is_video_ext(&resolved) && !is_audio_ext(&resolved)) {
        return error_response(StatusCode::NOT_FOUND, "Media info not available", None);
    }

    match tokio::task::spawn_blocking(move || probe_media_info(&resolved)).await {
        Ok(Some(info)) => Json(info).into_response(),
        _ => error_response(StatusCode::NOT_FOUND, "Media info not available", None),
    }
}

pub async fn native_open(Json(payload): Json<PathPayload>) -> Response {
    let resolved = match validate_user_path(&payload.path, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let spawn_result = {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            Command::new("cmd")
                .args(["/C", "start", "", &resolved.to_string_lossy()])
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(&resolved)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(&resolved)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        }
    };

    match spawn_result {
        Ok(_) => Json(serde_json::json!({ "status": "success" })).into_response(),
        Err(err) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to open path: {err}"),
            None,
        ),
    }
}

pub async fn native_compress(Json(payload): Json<CompressPayload>) -> Response {
    if payload.file_paths.is_empty() {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "file_paths cannot be empty",
            None,
        );
    }

    let (tx, rx) = mpsc::channel::<String>(32);
    tokio::task::spawn_blocking(move || {
        let result = run_compress(&payload, &tx);
        let final_event = match result {
            Ok(()) => serde_json::json!({ "status": "complete", "progress": 100 }),
            Err(msg) => serde_json::json!({ "status": "error", "message": msg }),
        };
        let _ = tx.blocking_send(format!("data: {final_event}\n\n"));
    });

    sse_response(rx)
}

pub async fn native_extract(Json(payload): Json<ExtractPayload>) -> Response {
    let (tx, rx) = mpsc::channel::<String>(32);
    tokio::task::spawn_blocking(move || {
        let result = run_extract(&payload, &tx);
        let final_event = match result {
            Ok(()) => serde_json::json!({ "status": "complete", "progress": 100 }),
            Err(msg) => serde_json::json!({ "status": "error", "message": msg }),
        };
        let _ = tx.blocking_send(format!("data: {final_event}\n\n"));
    });

    sse_response(rx)
}

fn sse_response(rx: mpsc::Receiver<String>) -> Response {
    let stream = unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|line| (Ok::<_, Infallible>(Bytes::from(line)), rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn run_compress(payload: &CompressPayload, tx: &mpsc::Sender<String>) -> Result<(), String> {
    let mut sources = Vec::with_capacity(payload.file_paths.len());
    for raw in &payload.file_paths {
        let path = validate_user_path(raw, true).map_err(|_| format!("Path not found: {raw}"))?;
        sources.push(path);
    }
    let output_path = validate_user_path(&payload.output_path, false)
        .map_err(|_| format!("Invalid output path: {}", payload.output_path))?;

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let mut entries: Vec<(PathBuf, String, u64, bool)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for src in &sources {
        if src.is_file() {
            let size = src.metadata().map(|m| m.len()).unwrap_or(0);
            let name = src
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            total_bytes = total_bytes.saturating_add(size);
            entries.push((src.clone(), name, size, false));
        } else if src.is_dir() {
            let base = src.parent().unwrap_or(src);
            for entry in WalkDir::new(src).into_iter().flatten() {
                let path = entry.path();
                let Ok(rel) = path.strip_prefix(base) else {
                    continue;
                };
                let arcname = rel.to_string_lossy().replace('\\', "/");
                if arcname.is_empty() {
                    continue;
                }
                if entry.file_type().is_dir() {
                    entries.push((path.to_path_buf(), format!("{arcname}/"), 0, true));
                } else if entry.file_type().is_file() {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    total_bytes = total_bytes.saturating_add(size);
                    entries.push((path.to_path_buf(), arcname, size, false));
                }
            }
        }
    }

    let out_file = std::fs::File::create(&output_path).map_err(|e| e.to_string())?;
    let mut writer = ZipWriter::new(out_file);

    if total_bytes == 0 && entries.iter().all(|(_, _, _, is_dir)| !*is_dir) {
        writer.finish().map_err(|e| e.to_string())?;
        return Ok(());
    }

    let _ = tx.blocking_send(format!(
        "data: {}\n\n",
        serde_json::json!({ "progress": 0 })
    ));

    let mut written: u64 = 0;
    let mut last_pct: i64 = 0;
    let mut buf = [0u8; 65_536];

    for (src_path, arcname, size, is_dir) in entries {
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(size >= 0xFFFF_FFFF);

        if is_dir {
            writer
                .add_directory(arcname, options)
                .map_err(|e| e.to_string())?;
            continue;
        }

        writer
            .start_file(arcname, options)
            .map_err(|e| e.to_string())?;
        if let Ok(mut f) = std::fs::File::open(&src_path) {
            use std::io::{Read, Write};
            loop {
                let n = f.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
        }
        written = written.saturating_add(size);
        let pct = if total_bytes > 0 {
            ((written as f64 / total_bytes as f64) * 100.0) as i64
        } else {
            100
        };
        if pct > last_pct {
            last_pct = pct;
            let _ = tx.blocking_send(format!(
                "data: {}\n\n",
                serde_json::json!({ "progress": pct })
            ));
        }
    }

    writer.finish().map_err(|e| e.to_string())?;
    Ok(())
}

fn run_extract(payload: &ExtractPayload, tx: &mpsc::Sender<String>) -> Result<(), String> {
    let zip_path = validate_user_path(&payload.zip_path, true)
        .map_err(|_| format!("Path not found: {}", payload.zip_path))?;
    let dest_raw = validate_user_path(&payload.destination, false)
        .map_err(|_| format!("Invalid destination: {}", payload.destination))?;
    std::fs::create_dir_all(&dest_raw).map_err(|e| e.to_string())?;
    let dest = std::fs::canonicalize(&dest_raw).map_err(|e| e.to_string())?;

    let file = std::fs::File::open(&zip_path).map_err(|e| e.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|e| e.to_string())?;

    let count = archive.len();
    let mut total_bytes: u64 = 0;
    for i in 0..count {
        if let Ok(entry) = match payload.password.as_deref() {
            Some(pwd) => archive.by_index_decrypt(i, pwd.as_bytes()),
            None => archive.by_index(i),
        } {
            total_bytes = total_bytes.saturating_add(entry.size());
        }
    }

    let _ = tx.blocking_send(format!(
        "data: {}\n\n",
        serde_json::json!({ "progress": 0 })
    ));

    let mut extracted: u64 = 0;
    let mut last_pct: i64 = 0;

    for i in 0..count {
        let mut entry = match payload.password.as_deref() {
            Some(pwd) => archive.by_index_decrypt(i, pwd.as_bytes()),
            None => archive.by_index(i),
        }
        .map_err(|e| e.to_string())?;

        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        let target = dest.join(rel_path);
        if !target.starts_with(&dest) {
            continue;
        }

        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = std::fs::File::create(&target).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        }

        extracted = extracted.saturating_add(entry.size());
        if total_bytes > 0 {
            let pct = ((extracted as f64 / total_bytes as f64) * 100.0) as i64;
            if pct > last_pct {
                last_pct = pct;
                let _ = tx.blocking_send(format!(
                    "data: {}\n\n",
                    serde_json::json!({ "progress": pct })
                ));
            }
        }
    }

    Ok(())
}

fn build_or_get_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    let cache_dir = std::env::temp_dir().join("pclink_thumbnails");
    let _ = std::fs::create_dir_all(&cache_dir);

    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    hasher.update(format!(":{}:{}", modified_seconds(&meta), meta.len()).as_bytes());
    let key: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let cache_file = cache_dir.join(format!("{key}.png"));

    if let Ok(cached) = std::fs::read(&cache_file) {
        if !cached.is_empty() {
            return Some(cached);
        }
    }

    let png_bytes = if is_image_ext(path) {
        generate_image_thumbnail(path)?
    } else if is_video_ext(path) {
        generate_video_thumbnail(path)?
    } else {
        return None;
    };

    let _ = std::fs::write(&cache_file, &png_bytes);
    Some(png_bytes)
}

fn generate_image_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(ori) = orientation {
        img.apply_orientation(ori);
    }
    let thumb = img.thumbnail(256, 256);
    let mut out = Vec::new();
    thumb
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .ok()?;
    Some(out)
}

fn generate_video_thumbnail(path: &Path) -> Option<Vec<u8>> {
    for seek_args in [&["-ss", "00:00:01"][..], &[][..]] {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-y", "-v", "error"]);
        cmd.args(seek_args);
        cmd.arg("-i").arg(path).args([
            "-frames:v",
            "1",
            "-vf",
            "scale=min(256\\,iw):-1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ]);
        if let Ok(output) = cmd.output() {
            if output.status.success() && !output.stdout.is_empty() {
                return Some(output.stdout);
            }
        }
    }
    None
}

fn probe_media_info(path: &Path) -> Option<serde_json::Value> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let mut duration_ms: i64 = parsed
        .pointer("/format/duration")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .map(|s| (s * 1000.0) as i64)
        .unwrap_or(0);

    let video_stream = parsed
        .get("streams")
        .and_then(|s| s.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"))
        });

    if duration_ms == 0 {
        if let Some(stream) = video_stream {
            duration_ms = stream
                .get("duration")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok())
                .map(|s| (s * 1000.0) as i64)
                .unwrap_or(0);
        }
    }

    if let Some(stream) = video_stream {
        if let (Some(w), Some(h)) = (
            stream.get("width").and_then(|v| v.as_i64()),
            stream.get("height").and_then(|v| v.as_i64()),
        ) {
            return Some(serde_json::json!({
                "duration": duration_ms,
                "width": w,
                "height": h,
            }));
        }
    }

    Some(serde_json::json!({ "duration": duration_ms }))
}

fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_image_ext(path: &Path) -> bool {
    matches!(
        ext_lower(path).as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "ico" | "tiff" | "tif"
    )
}

fn is_video_ext(path: &Path) -> bool {
    matches!(
        ext_lower(path).as_str(),
        "mp4" | "mkv" | "avi" | "webm" | "mov" | "flv" | "wmv" | "m4v"
    )
}

fn is_audio_ext(path: &Path) -> bool {
    matches!(
        ext_lower(path).as_str(),
        "mp3" | "wav" | "ogg" | "flac" | "m4a" | "aac" | "wma"
    )
}
