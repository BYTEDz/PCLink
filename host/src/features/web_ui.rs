use crate::core::security::extract_web_session_token;
use crate::core::state::AppState;
use axum::{
    body::Body,
    extract::{ConnectInfo, Path as AxumPath, Request, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio_util::io::ReaderStream;
use walkdir::WalkDir;

const SERVER_VERSION: &str = "5.2.2";
const STATIC_STREAM_CHUNK: usize = 64 * 1024;

const CACHE_UPSTREAM_URLS: &[(&str, &str)] = &[
    ("tailwindcss.js", "https://cdn.tailwindcss.com"),
    (
        "daisyui.min.css",
        "https://cdn.jsdelivr.net/npm/daisyui@4.12.10/dist/full.min.css",
    ),
];

pub fn spawn_prewarm_cache(state: Arc<AppState>) {
    tokio::spawn(async move {
        let cache_dir = state.config.app_data_dir.join("web_cache");
        let _ = std::fs::create_dir_all(&cache_dir);
        let Ok(client) = reqwest::Client::builder()
            .user_agent("PCLink-Server")
            .timeout(Duration::from_secs(10))
            .build()
        else {
            return;
        };

        for (filename, url) in CACHE_UPSTREAM_URLS {
            let target = cache_dir.join(filename);
            if std::fs::metadata(&target).is_ok_and(|m| m.len() > 0) {
                continue;
            }
            if let Ok(resp) = client.get(*url).send().await {
                if resp.status().is_success() {
                    if let Ok(bytes) = resp.bytes().await {
                        let tmp = target.with_extension("tmp");
                        if std::fs::write(&tmp, &bytes).is_ok()
                            && std::fs::rename(&tmp, &target).is_ok()
                        {
                            tracing::info!("Cached web UI asset locally: {filename}");
                        } else {
                            let _ = std::fs::remove_file(&tmp);
                        }
                    }
                }
            }
        }
    });
}

pub async fn redirect_root() -> impl IntoResponse {
    Redirect::temporary("/ui/")
}

pub async fn serve_web_ui(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let is_admin = req
        .headers()
        .get("x-internal-verified-admin")
        .and_then(|v| v.to_str().ok())
        == Some("1");
    let peer_ip = peer.ip().to_string();
    let authed = is_admin
        || (state.web_auth.is_setup_completed()
            && extract_web_session_token(req.headers())
                .is_some_and(|tk| state.web_auth.validate_session(&tk, Some(&peer_ip))));

    let template_name = if authed { "base.html" } else { "auth.html" };
    render_ui_page(template_name)
}

pub async fn serve_auth_page() -> Response {
    render_ui_page("auth.html")
}

pub async fn serve_static_file(AxumPath(rel_path): AxumPath<String>) -> Response {
    let Some(base) = find_ui_dir("src/pclink/web_ui/static") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_safe_file(&base, &rel_path, "no-cache").await
}

pub async fn serve_asset_file(AxumPath(rel_path): AxumPath<String>) -> Response {
    let Some(base) = find_ui_dir("src/pclink/assets") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    serve_safe_file(&base, &rel_path, "no-cache").await
}

pub async fn serve_cached_asset(
    State(state): State<Arc<AppState>>,
    AxumPath(filename): AxumPath<String>,
) -> Response {
    let Some((_, upstream_url)) = CACHE_UPSTREAM_URLS
        .iter()
        .find(|(name, _)| *name == filename)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let cache_dir = state.config.app_data_dir.join("web_cache");
    let cache_path = cache_dir.join(&filename);
    let media_type = if filename.ends_with(".js") {
        "application/javascript"
    } else {
        "text/css"
    };

    if std::fs::metadata(&cache_path).is_ok_and(|m| m.len() > 0) {
        return serve_file_direct(
            &cache_path,
            media_type,
            "public, max-age=31536000, immutable",
        )
        .await;
    }

    if let Ok(client) = reqwest::Client::builder()
        .user_agent("PCLink-Server")
        .timeout(Duration::from_secs(8))
        .build()
    {
        if let Ok(resp) = client.get(*upstream_url).send().await {
            if resp.status().is_success() {
                if let Ok(bytes) = resp.bytes().await {
                    let _ = std::fs::create_dir_all(&cache_dir);
                    let _ = std::fs::write(&cache_path, &bytes);
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, media_type)
                        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
                        .body(Body::from(bytes))
                        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
                }
            }
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, media_type)
        .body(Body::from("/* Offline fallback: Asset unavailable */"))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn render_ui_page(template_name: &str) -> Response {
    let Some(templates_dir) = find_ui_dir("src/pclink/web_ui/templates") else {
        return (StatusCode::NOT_FOUND, "Web UI templates not found").into_response();
    };
    let asset_ver = compute_asset_version();
    let Some(html) = render_template(&templates_dir, template_name, &asset_ver, 0) else {
        return (StatusCode::NOT_FOUND, "Template not found").into_response();
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(Html(html).0))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn render_template(templates_dir: &Path, name: &str, asset_ver: &str, depth: u8) -> Option<String> {
    if depth > 8 || name.contains("..") {
        return None;
    }
    let path = templates_dir.join(name);
    let raw = std::fs::read_to_string(path).ok()?;

    // Expand {% include '...' %} and {% include "..." %}
    let mut expanded = String::with_capacity(raw.len());
    let mut rest = raw.as_str();
    while let Some(start) = rest.find("{%") {
        expanded.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("%}") else {
            expanded.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let tag = after_open[..end].trim();
        if let Some(inc) = tag.strip_prefix("include").map(str::trim) {
            let unquoted = inc
                .trim_matches('\'')
                .trim_matches('"')
                .trim();
            if let Some(included) = render_template(templates_dir, unquoted, asset_ver, depth + 1) {
                expanded.push_str(&included);
            }
        }
        rest = &after_open[end + 2..];
    }
    expanded.push_str(rest);

    Some(
        expanded
            .replace("{{ server_version }}", SERVER_VERSION)
            .replace("{{ asset_version }}", asset_ver),
    )
}

fn compute_asset_version() -> String {
    let mut latest: u128 = 0;
    for rel in ["src/pclink/web_ui/static", "src/pclink/assets"] {
        if let Some(dir) = find_ui_dir(rel) {
            for entry in WalkDir::new(dir).max_depth(4).into_iter().flatten() {
                if entry.file_type().is_file() {
                    if let Ok(ns) = entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos())
                        .ok_or(())
                    {
                        latest = latest.max(ns);
                    }
                }
            }
        }
    }
    format!("{SERVER_VERSION}-{latest}")
}

fn find_ui_dir(rel: &str) -> Option<PathBuf> {
    let mut bases = vec![PathBuf::from(".")];
    if let Ok(exe) = std::env::current_exe() {
        let mut p = exe.parent().map(PathBuf::from);
        for _ in 0..4 {
            if let Some(dir) = p {
                bases.push(dir.clone());
                p = dir.parent().map(PathBuf::from);
            } else {
                break;
            }
        }
    }
    for base in bases {
        let candidate = base.join(rel);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

async fn serve_safe_file(base: &Path, rel_path: &str, cache_control: &str) -> Response {
    let rel = Path::new(rel_path.trim_start_matches('/'));
    if rel
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(base_canon) = std::fs::canonicalize(base) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(file_canon) = std::fs::canonicalize(base_canon.join(rel)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !file_canon.starts_with(&base_canon) || !file_canon.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_file_direct(&file_canon, guess_static_mime(&file_canon), cache_control).await
}

async fn serve_file_direct(path: &Path, media_type: &str, cache_control: &str) -> Response {
    let Ok(file) = tokio::fs::File::open(path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let len = file.metadata().await.map(|m| m.len()).ok();
    let stream = ReaderStream::with_capacity(file, STATIC_STREAM_CHUNK);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, media_type)
        .header(header::CACHE_CONTROL, cache_control);
    if let Some(len) = len {
        builder = builder.header(header::CONTENT_LENGTH, len);
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn guess_static_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}
