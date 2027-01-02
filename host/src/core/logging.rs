use crate::core::security::{error_response, query_param, require_admin};
use crate::core::state::AppState;
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Local;
use serde::Serialize;
use std::collections::VecDeque;
use std::fmt::{self, Write as FmtWrite};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing::{Event, Level};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const MAX_READ_LINES: usize = 2000;

struct LogFileWriter {
    path: PathBuf,
}

impl LogFileWriter {
    fn append(&self, line: &str) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.len() >= MAX_LOG_BYTES {
                let backup = self.path.with_extension("log.1");
                let _ = fs::rename(&self.path, &backup);
            }
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

struct FileLogLayer {
    writer: Mutex<LogFileWriter>,
}

struct EventVisitor {
    message: String,
    fields: Vec<String>,
}

impl EventVisitor {
    fn new() -> Self {
        Self {
            message: String::new(),
            fields: Vec::new(),
        }
    }

    fn into_text(mut self) -> String {
        if !self.fields.is_empty() {
            if !self.message.is_empty() {
                self.message.push(' ');
            }
            self.message.push_str(&self.fields.join(" "));
        }
        self.message
    }
}

impl Visit for EventVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let mut s = String::new();
        let _ = write!(&mut s, "{value:?}");
        if field.name() == "message" {
            self.message = s;
        } else {
            self.fields.push(format!("{}={s}", field.name()));
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for FileLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let level_str = match *meta.level() {
            Level::ERROR => "ERROR",
            Level::WARN => "WARNING",
            Level::INFO => "INFO",
            Level::DEBUG => "DEBUG",
            Level::TRACE => "DEBUG",
        };

        let mut visitor = EventVisitor::new();
        event.record(&mut visitor);
        let msg = visitor.into_text();
        let now = Local::now();
        let ts = now.format("%Y-%m-%d %H:%M:%S,%3f");
        let target = meta.target();
        let formatted = format!("{ts} - {target:<22} - {level_str:<8} - {msg}");

        if let Ok(writer) = self.writer.lock() {
            writer.append(&formatted);
        }
    }
}

pub fn init_logging(app_data_dir: &Path) {
    let log_file = app_data_dir.join("pclink.log");
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("pclink_host=info"));

    let stdout_layer = tracing_subscriber::fmt::layer().with_target(true);
    let file_layer = FileLogLayer {
        writer: Mutex::new(LogFileWriter { path: log_file }),
    };

    tracing_subscriber::registry()
        .with(env_filter)
        .with(stdout_layer)
        .with(file_layer)
        .init();
}

#[derive(Serialize)]
struct StructuredLogEntry {
    timestamp: f64,
    time_str: String,
    level: String,
    level_no: u8,
    logger: String,
    message: String,
    category: &'static str,
    details: Option<serde_json::Value>,
}

fn level_to_no(level: &str) -> u8 {
    match level.to_ascii_uppercase().as_str() {
        "DEBUG" | "TRACE" => 10,
        "INFO" => 20,
        "WARN" | "WARNING" => 30,
        "ERROR" => 40,
        "CRITICAL" | "FATAL" => 50,
        _ => 0,
    }
}

fn normalize_level(level: &str) -> String {
    match level.trim().to_ascii_uppercase().as_str() {
        "WARN" => "WARNING".to_string(),
        other => other.to_string(),
    }
}

fn parse_log_line(line: &str) -> StructuredLogEntry {
    let parts: Vec<&str> = line.splitn(4, " - ").collect();
    if parts.len() == 4 {
        let ts_raw = parts[0].trim();
        let time_str = ts_raw
            .split_whitespace()
            .nth(1)
            .and_then(|t| t.split(',').next())
            .unwrap_or("")
            .to_string();
        let logger = parts[1].trim().to_string();
        let level = normalize_level(parts[2]);
        let level_no = level_to_no(&level);
        return StructuredLogEntry {
            timestamp: 0.0,
            time_str,
            level,
            level_no,
            logger,
            message: line.to_string(),
            category: "system",
            details: None,
        };
    }

    StructuredLogEntry {
        timestamp: 0.0,
        time_str: String::new(),
        level: "INFO".to_string(),
        level_no: 20,
        logger: "pclink".to_string(),
        message: line.to_string(),
        category: "system",
        details: None,
    }
}

pub async fn get_server_logs(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }

    let query = req.uri().query().unwrap_or("");
    let level_filter = query_param(query, "level")
        .filter(|s| !s.is_empty())
        .map(|s| normalize_level(&s));
    let min_level_no = query_param(query, "min_level")
        .filter(|s| !s.is_empty())
        .map(|s| level_to_no(&s))
        .unwrap_or(0);
    let search_lower = query_param(query, "search")
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let limit = query_param(query, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(200)
        .clamp(1, 1000);

    let log_file = state.config.app_data_dir.join("pclink.log");
    let level_filter_task = level_filter.clone();
    let search_lower_task = search_lower.clone();
    let result = tokio::task::spawn_blocking(move || {
        if !log_file.exists() {
            return (Vec::new(), false);
        }
        let Ok(file) = fs::File::open(&log_file) else {
            return (Vec::new(), false);
        };
        let reader = BufReader::new(file);
        let mut tail: VecDeque<String> = VecDeque::with_capacity(MAX_READ_LINES);
        let mut had_any = false;

        for line in reader.lines().map_while(Result::ok) {
            had_any = true;
            if tail.len() == MAX_READ_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }

        let mut entries: Vec<StructuredLogEntry> = Vec::new();
        for line in tail.into_iter().rev() {
            let entry = parse_log_line(&line);
            if let Some(ref target) = level_filter_task {
                if &entry.level != target {
                    continue;
                }
            }
            if min_level_no > 0 && entry.level_no < min_level_no {
                continue;
            }
            if let Some(ref q) = search_lower_task {
                if !entry.message.to_ascii_lowercase().contains(q) {
                    continue;
                }
            }
            entries.push(entry);
            if entries.len() >= limit {
                break;
            }
        }
        entries.reverse();
        (entries, had_any)
    })
    .await;

    let (entries, had_any) = match result {
        Ok(pair) => pair,
        Err(_) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed reading logs",
                None,
            )
        }
    };

    if !entries.is_empty() {
        let formatted = entries
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        return Json(serde_json::json!({
            "logs": formatted,
            "lines": entries.len(),
            "structured": entries,
        }))
        .into_response();
    }

    let filter_desc = level_filter
        .or_else(|| (min_level_no > 0).then(|| min_level_no.to_string()))
        .unwrap_or_else(|| "ALL".to_string());
    let mut msg = if had_any {
        format!("--- No log records matching level '{filter_desc}'")
    } else {
        format!("--- No log records found for filter '{filter_desc}'")
    };
    if let Some(ref q) = search_lower {
        msg.push_str(&format!(" and search '{q}'"));
    }
    msg.push_str(" ---");

    Json(serde_json::json!({
        "logs": msg,
        "lines": 0,
        "structured": [],
    }))
    .into_response()
}

pub async fn clear_server_logs(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if let Err(resp) = require_admin(&req) {
        return resp;
    }

    let log_file = state.config.app_data_dir.join("pclink.log");
    let cleared = tokio::task::spawn_blocking(move || fs::write(&log_file, "").is_ok())
        .await
        .unwrap_or(false);

    // Best-effort clear of Python's in-memory buffer too
    let url = format!("{}/logs/clear", state.config.upstream_http_base());
    let _ = state
        .http_client
        .post(&url)
        .header("x-internal-verified-admin", "1")
        .header("x-internal-gateway-secret", &state.config.internal_secret)
        .send()
        .await;

    if cleared {
        tracing::info!("Server logs cleared via web UI");
        Json(serde_json::json!({ "status": "success", "message": "Logs cleared" }))
            .into_response()
    } else {
        Json(serde_json::json!({ "status": "success", "message": "In-memory logs cleared" }))
            .into_response()
    }
}
