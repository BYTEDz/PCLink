use crate::core::security::error_response;
use crate::core::state::AppState;
use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MEDIA_CACHE_TTL: Duration = Duration::from_secs(1);
const STICKY_PAUSE_TTL: Duration = Duration::from_secs(5);
const COMMAND_LOCK_TTL: Duration = Duration::from_secs(3);

#[derive(Clone, Serialize)]
pub struct MediaSnapshot {
    pub status: String,
    pub control_level: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_title: Option<String>,
    pub duration_sec: i64,
    pub position_sec: i64,
    pub server_timestamp: f64,
    pub is_shuffle_active: Option<bool>,
    pub repeat_mode: Option<String>,
    pub source_app: Option<String>,
}

impl Default for MediaSnapshot {
    fn default() -> Self {
        Self {
            status: "stopped".to_string(),
            control_level: "basic".to_string(),
            title: Some("Nothing Playing".to_string()),
            artist: Some(String::new()),
            album_title: Some(String::new()),
            duration_sec: 0,
            position_sec: 0,
            server_timestamp: unix_now(),
            is_shuffle_active: Some(false),
            repeat_mode: Some("NONE".to_string()),
            source_app: None,
        }
    }
}

struct MediaCache {
    last_fetch: Option<Instant>,
    data: MediaSnapshot,
    last_valid: Option<MediaSnapshot>,
    last_valid_at: Option<Instant>,
    command_lock_target: Option<String>,
    command_lock_until: Option<Instant>,
}

pub struct MediaState {
    cache: Mutex<MediaCache>,
    #[cfg(target_os = "linux")]
    uinput: Mutex<Option<evdev::uinput::VirtualDevice>>,
    #[cfg(target_os = "linux")]
    last_mpris_pos: Mutex<Option<(String, i64, Instant, String)>>,
    #[cfg(target_os = "linux")]
    last_active_bus: Mutex<Option<String>>,
}

impl MediaState {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(MediaCache {
                last_fetch: None,
                data: MediaSnapshot::default(),
                last_valid: None,
                last_valid_at: None,
                command_lock_target: None,
                command_lock_until: None,
            }),
            #[cfg(target_os = "linux")]
            uinput: Mutex::new(None),
            #[cfg(target_os = "linux")]
            last_mpris_pos: Mutex::new(None),
            #[cfg(target_os = "linux")]
            last_active_bus: Mutex::new(None),
        }
    }

    #[cfg(target_os = "linux")]
    fn active_lock_target(&self) -> Option<String> {
        let mut cache = self.cache.lock().unwrap();
        if cache
            .command_lock_until
            .is_some_and(|until| Instant::now() < until)
        {
            cache.command_lock_target.clone()
        } else {
            cache.command_lock_target = None;
            cache.command_lock_until = None;
            None
        }
    }

    #[cfg(target_os = "linux")]
    fn emit_uinput_media_key(&self, action: &str) -> bool {
        use evdev::{uinput::VirtualDevice, AttributeSet, EventType, InputEvent, KeyCode};

        let code = match action {
            "play_pause" => KeyCode::KEY_PLAYPAUSE,
            "next" => KeyCode::KEY_NEXTSONG,
            "previous" => KeyCode::KEY_PREVIOUSSONG,
            "stop" => KeyCode::KEY_STOPCD,
            "volume_up" => KeyCode::KEY_VOLUMEUP,
            "volume_down" => KeyCode::KEY_VOLUMEDOWN,
            "mute_toggle" => KeyCode::KEY_MUTE,
            "seek_fwd" => KeyCode::KEY_RIGHT,
            "seek_bwd" => KeyCode::KEY_LEFT,
            _ => return false,
        };

        let mut guard = self.uinput.lock().unwrap();
        if guard.is_none() {
            let mut keys = AttributeSet::<KeyCode>::new();
            for k in [
                KeyCode::KEY_PLAYPAUSE,
                KeyCode::KEY_NEXTSONG,
                KeyCode::KEY_PREVIOUSSONG,
                KeyCode::KEY_STOPCD,
                KeyCode::KEY_VOLUMEUP,
                KeyCode::KEY_VOLUMEDOWN,
                KeyCode::KEY_MUTE,
                KeyCode::KEY_RIGHT,
                KeyCode::KEY_LEFT,
            ] {
                keys.insert(k);
            }
            if let Ok(builder) = VirtualDevice::builder() {
                if let Ok(b) = builder.name("PCLink Virtual Media").with_keys(&keys) {
                    if let Ok(dev) = b.build() {
                        std::thread::sleep(Duration::from_millis(80));
                        *guard = Some(dev);
                    }
                }
            }
        }
        let Some(dev) = guard.as_mut() else {
            return false;
        };
        let down = InputEvent::new(EventType::KEY.0, code.0, 1);
        let up = InputEvent::new(EventType::KEY.0, code.0, 0);
        dev.emit(&[down, up]).is_ok()
    }

    pub fn current_info(&self) -> MediaSnapshot {
        {
            let cache = self.cache.lock().unwrap();
            if cache
                .last_fetch
                .is_some_and(|t| t.elapsed() < MEDIA_CACHE_TTL)
            {
                let mut snap = cache.data.clone();
                if cache
                    .command_lock_until
                    .is_some_and(|until| Instant::now() < until)
                {
                    if let Some(ref target) = cache.command_lock_target {
                        snap.status = target.clone();
                    }
                }
                snap.server_timestamp = unix_now();
                return snap;
            }
        }

        let mut fresh = probe_os_media(self);
        let is_empty = matches!(fresh.status.as_str(), "stopped" | "no_session")
            || fresh.title.as_deref().unwrap_or("").is_empty()
            || fresh.title.as_deref() == Some("Nothing Playing");

        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        let lock_target = if cache.command_lock_until.is_some_and(|until| now < until) {
            cache.command_lock_target.clone()
        } else {
            cache.command_lock_target = None;
            cache.command_lock_until = None;
            None
        };

        if is_empty {
            if let (Some(prev), Some(at)) = (&cache.last_valid, cache.last_valid_at) {
                if at.elapsed() < STICKY_PAUSE_TTL || lock_target.is_some() {
                    fresh = prev.clone();
                    fresh.status = lock_target.unwrap_or_else(|| "paused".to_string());
                }
            }
        } else {
            if let Some(target) = lock_target {
                fresh.status = target;
            }
            cache.last_valid = Some(fresh.clone());
            cache.last_valid_at = Some(now);
        }
        fresh.server_timestamp = unix_now();
        cache.data = fresh.clone();
        cache.last_fetch = Some(now);
        fresh
    }

    pub fn apply_optimistic_toggle(&self, action: &str) {
        if !matches!(action, "play_pause" | "toggle_play" | "play" | "pause") {
            return;
        }
        let now = Instant::now();
        let target = {
            let mut cache = self.cache.lock().unwrap();
            let base_status = cache
                .command_lock_target
                .as_deref()
                .filter(|_| cache.command_lock_until.is_some_and(|until| now < until))
                .or_else(|| cache.last_valid.as_ref().map(|v| v.status.as_str()))
                .unwrap_or(cache.data.status.as_str());

            let next = match action {
                "play" => "playing",
                "pause" => "paused",
                _ => {
                    if base_status == "playing" {
                        "paused"
                    } else {
                        "playing"
                    }
                }
            }
            .to_string();

            cache.command_lock_target = Some(next.clone());
            cache.command_lock_until = Some(now + COMMAND_LOCK_TTL);

            if let Some(ref mut valid) = cache.last_valid {
                valid.status = next.clone();
                valid.server_timestamp = unix_now();
                cache.data = valid.clone();
                cache.last_fetch = Some(now);
                cache.last_valid_at = Some(now);
            } else {
                cache.data.status = next.clone();
                cache.data.server_timestamp = unix_now();
                cache.last_fetch = Some(now);
            }
            next
        };

        #[cfg(target_os = "linux")]
        if let Some(entry) = self.last_mpris_pos.lock().unwrap().as_mut() {
            entry.2 = now;
            entry.3 = target;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = target;
    }
}

#[derive(Deserialize)]
pub struct MediaActionPayload {
    pub action: String,
}

#[derive(Deserialize)]
pub struct SeekPayload {
    pub position_sec: i64,
}

pub async fn get_media_info(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let snap = tokio::task::spawn_blocking(move || state.media.current_info())
        .await
        .unwrap_or_default();
    Json(snap)
}

pub async fn media_command(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<MediaActionPayload>,
) -> impl IntoResponse {
    let norm = match payload.action.as_str() {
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

    let state_clone = state.clone();
    let snap = tokio::task::spawn_blocking(move || {
        let _ = execute_media_command(&state_clone.media, &norm);
        state_clone.media.apply_optimistic_toggle(&norm);
        state_clone.media.current_info()
    })
    .await
    .unwrap_or_default();
    Json(snap)
}

pub async fn seek_media_position(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SeekPayload>,
) -> impl IntoResponse {
    let pos = payload.position_sec.max(0);
    let snap = tokio::task::spawn_blocking(move || {
        let _ = execute_media_seek(&state.media, pos);
        state.media.current_info()
    })
    .await
    .unwrap_or_default();
    Json(snap)
}

pub async fn get_volume() -> Response {
    match tokio::task::spawn_blocking(probe_volume).await {
        Ok(Ok((level, muted))) => {
            Json(serde_json::json!({ "level": level, "muted": muted })).into_response()
        }
        Ok(Err(msg)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &msg, None),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Volume probe failed", None),
    }
}

pub async fn set_volume(AxumPath(level): AxumPath<i32>) -> Response {
    if !(0..=100).contains(&level) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Volume must be between 0 and 100",
            None,
        );
    }
    match tokio::task::spawn_blocking(move || apply_volume(level)).await {
        Ok(Ok(())) => Json(serde_json::json!({ "status": "volume set" })).into_response(),
        Ok(Err(msg)) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &msg, None),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Volume set failed", None),
    }
}

#[cfg(target_os = "windows")]
fn probe_os_media(_media: &MediaState) -> MediaSnapshot {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as MediaManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
    };
    let Ok(op) = MediaManager::RequestAsync() else {
        return MediaSnapshot::default();
    };
    let Ok(mgr) = op.get() else {
        return MediaSnapshot::default();
    };
    let Ok(session) = mgr.GetCurrentSession() else {
        return MediaSnapshot::default();
    };
    let Ok(props_op) = session.TryGetMediaPropertiesAsync() else {
        return MediaSnapshot::default();
    };
    let Ok(props) = props_op.get() else {
        return MediaSnapshot::default();
    };
    let playback_status = session
        .GetPlaybackInfo()
        .and_then(|p| p.PlaybackStatus())
        .unwrap_or(PlaybackStatus::Stopped);
    let status = match playback_status {
        PlaybackStatus::Playing => "playing",
        PlaybackStatus::Paused => "paused",
        _ => "stopped",
    };
    let (position_sec, duration_sec) = session
        .GetTimelineProperties()
        .map(|tl| {
            let pos = tl.Position().map(|d| d.Duration / 10_000_000).unwrap_or(0);
            let dur = tl.EndTime().map(|d| d.Duration / 10_000_000).unwrap_or(0);
            (pos, dur)
        })
        .unwrap_or((0, 0));
    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
    MediaSnapshot {
        status: status.to_string(),
        control_level: "full".to_string(),
        title: Some(if title.is_empty() {
            "Unknown Media".to_string()
        } else {
            title
        }),
        artist: Some(artist),
        album_title: Some(album),
        duration_sec,
        position_sec,
        server_timestamp: unix_now(),
        is_shuffle_active: Some(false),
        repeat_mode: Some("NONE".to_string()),
        source_app: Some("System Media".to_string()),
    }
}

#[cfg(target_os = "linux")]
fn probe_os_media(media: &MediaState) -> MediaSnapshot {
    if let Ok(status_out) = Command::new("playerctl").arg("status").output() {
        if status_out.status.success() {
            let status = String::from_utf8_lossy(&status_out.stdout)
                .trim()
                .to_ascii_lowercase();
            if matches!(status.as_str(), "playing" | "paused") {
                let title = run_stdout("playerctl", &["metadata", "title"]).unwrap_or_default();
                let artist = run_stdout("playerctl", &["metadata", "artist"]).unwrap_or_default();
                return MediaSnapshot {
                    status,
                    control_level: "full".to_string(),
                    title: Some(if title.is_empty() {
                        "Unknown".to_string()
                    } else {
                        title
                    }),
                    artist: Some(artist),
                    album_title: Some(String::new()),
                    duration_sec: 0,
                    position_sec: 0,
                    server_timestamp: unix_now(),
                    is_shuffle_active: Some(false),
                    repeat_mode: Some("NONE".to_string()),
                    source_app: Some("MPRIS".to_string()),
                };
            }
        }
    }

    let mut paused_fallback: Option<(String, MediaSnapshot)> = None;
    for bus in prioritized_mpris_players(media) {
        let Some(raw) = run_stdout(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                &bus,
                "--object-path",
                "/org/mpris/MediaPlayer2",
                "--method",
                "org.freedesktop.DBus.Properties.GetAll",
                "org.mpris.MediaPlayer2.Player",
            ],
        ) else {
            continue;
        };

        let position_us = extract_gvariant_int(&raw, "'Position': <").or_else(|| {
            run_stdout(
                "gdbus",
                &[
                    "call",
                    "--session",
                    "--dest",
                    &bus,
                    "--object-path",
                    "/org/mpris/MediaPlayer2",
                    "--method",
                    "org.freedesktop.DBus.Properties.Get",
                    "org.mpris.MediaPlayer2.Player",
                    "Position",
                ],
            )
            .and_then(|s| extract_gvariant_int(&s, "<"))
        });
        let explicit_status = extract_gvariant_field(&raw, "PlaybackStatus")
            .or_else(|| {
                run_stdout(
                    "gdbus",
                    &[
                        "call",
                        "--session",
                        "--dest",
                        &bus,
                        "--object-path",
                        "/org/mpris/MediaPlayer2",
                        "--method",
                        "org.freedesktop.DBus.Properties.Get",
                        "org.mpris.MediaPlayer2.Player",
                        "PlaybackStatus",
                    ],
                )
                .and_then(|s| extract_gvariant_quoted(&s))
            })
            .map(|s| s.to_ascii_lowercase());

        let status = match explicit_status.as_deref() {
            Some("playing") => "playing".to_string(),
            Some("paused") => "paused".to_string(),
            Some("stopped") => continue,
            _ => {
                if !raw.contains("'CanControl': <true>")
                    && !raw.contains("'CanPause': <true>")
                    && position_us.is_none()
                {
                    continue;
                }
                infer_status_from_position(media, &bus, position_us.unwrap_or(0))
            }
        };

        let meta_extra = if raw.contains("'xesam:") || raw.contains("'mpris:length'") {
            None
        } else {
            run_stdout(
                "gdbus",
                &[
                    "call",
                    "--session",
                    "--dest",
                    &bus,
                    "--object-path",
                    "/org/mpris/MediaPlayer2",
                    "--method",
                    "org.freedesktop.DBus.Properties.Get",
                    "org.mpris.MediaPlayer2.Player",
                    "Metadata",
                ],
            )
        };
        let meta_src = meta_extra.as_deref().unwrap_or(&raw);

        let identity = run_stdout(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                &bus,
                "--object-path",
                "/org/mpris/MediaPlayer2",
                "--method",
                "org.freedesktop.DBus.Properties.Get",
                "org.mpris.MediaPlayer2",
                "Identity",
            ],
        )
        .and_then(|s| extract_gvariant_quoted(&s))
        .filter(|s| !s.is_empty());

        let bus_short = bus
            .strip_prefix("org.mpris.MediaPlayer2.")
            .unwrap_or(&bus)
            .split(".instance_")
            .next()
            .unwrap_or(&bus)
            .rsplit('.')
            .next()
            .unwrap_or("MPRIS")
            .to_string();
        let source_app = identity.clone().unwrap_or_else(|| bus_short.clone());

        let title = extract_gvariant_field(meta_src, "xesam:title")
            .filter(|s| !s.is_empty())
            .or_else(|| {
                extract_gvariant_field(meta_src, "xesam:url")
                    .and_then(|u| filename_from_url(&u))
            })
            .unwrap_or_else(|| source_app.clone());
        let artist = extract_gvariant_array_first(meta_src, "xesam:artist")
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let album = extract_gvariant_field(meta_src, "xesam:album").unwrap_or_default();
        let duration_sec = extract_gvariant_int(meta_src, "'mpris:length': <")
            .map(|us| us / 1_000_000)
            .unwrap_or(0);
        let position_sec = position_us.map(|us| us / 1_000_000).unwrap_or(0);
        let is_shuffle = raw.contains("'Shuffle': <true>");
        let repeat_mode = extract_gvariant_field(&raw, "LoopStatus")
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "NONE".to_string());

        let snap = MediaSnapshot {
            status: status.clone(),
            control_level: "full".to_string(),
            title: Some(title),
            artist: Some(artist),
            album_title: Some(album),
            duration_sec,
            position_sec,
            server_timestamp: unix_now(),
            is_shuffle_active: Some(is_shuffle),
            repeat_mode: Some(repeat_mode),
            source_app: Some(source_app),
        };
        if status == "playing" {
            *media.last_active_bus.lock().unwrap() = Some(bus);
            return snap;
        }
        if paused_fallback.is_none() {
            paused_fallback = Some((bus, snap));
        }
    }
    if let Some((bus, snap)) = paused_fallback {
        *media.last_active_bus.lock().unwrap() = Some(bus);
        return snap;
    }

    *media.last_active_bus.lock().unwrap() = None;
    MediaSnapshot::default()
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn probe_os_media(_media: &MediaState) -> MediaSnapshot {
    MediaSnapshot::default()
}

#[cfg(target_os = "windows")]
pub(crate) fn execute_media_command(_media: &MediaState, action: &str) -> Result<(), String> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as MediaManager;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        keybd_event, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VK_LEFT, VK_MEDIA_NEXT_TRACK,
        VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_RIGHT, VK_VOLUME_DOWN,
        VK_VOLUME_MUTE, VK_VOLUME_UP,
    };

    if matches!(action, "play_pause" | "next" | "previous" | "stop") {
        if let Ok(mgr) = MediaManager::RequestAsync().and_then(|op| op.get()) {
            if let Ok(session) = mgr.GetCurrentSession() {
                let ok = match action {
                    "play_pause" => session.TryTogglePlayPauseAsync().and_then(|o| o.get()).is_ok(),
                    "next" => session.TrySkipNextAsync().and_then(|o| o.get()).is_ok(),
                    "previous" => session.TrySkipPreviousAsync().and_then(|o| o.get()).is_ok(),
                    "stop" => session.TryStopAsync().and_then(|o| o.get()).is_ok(),
                    _ => false,
                };
                if ok {
                    return Ok(());
                }
            }
        }
    }

    let vk = match action {
        "play_pause" => VK_MEDIA_PLAY_PAUSE.0 as u8,
        "next" => VK_MEDIA_NEXT_TRACK.0 as u8,
        "previous" => VK_MEDIA_PREV_TRACK.0 as u8,
        "stop" => VK_MEDIA_STOP.0 as u8,
        "volume_up" => VK_VOLUME_UP.0 as u8,
        "volume_down" => VK_VOLUME_DOWN.0 as u8,
        "mute_toggle" => VK_VOLUME_MUTE.0 as u8,
        "seek_fwd" => VK_RIGHT.0 as u8,
        "seek_bwd" => VK_LEFT.0 as u8,
        _ => return Ok(()),
    };
    unsafe {
        keybd_event(vk, 0, KEYEVENTF_EXTENDEDKEY, 0);
        std::thread::sleep(Duration::from_millis(20));
        keybd_event(vk, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, 0);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn execute_media_command(media: &MediaState, action: &str) -> Result<(), String> {
    let buses = prioritized_mpris_players(media);
    let has_active_bus = media
        .last_active_bus
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|active| buses.first() == Some(active));

    let mpris_call: Option<(&str, &[&str])> = match action {
        "play_pause" => Some(("org.mpris.MediaPlayer2.Player.PlayPause", &[])),
        "next" => Some(("org.mpris.MediaPlayer2.Player.Next", &[])),
        "previous" => Some(("org.mpris.MediaPlayer2.Player.Previous", &[])),
        "stop" => Some(("org.mpris.MediaPlayer2.Player.Stop", &[])),
        "seek_fwd" => Some(("org.mpris.MediaPlayer2.Player.Seek", &["int64:10000000"])),
        "seek_bwd" => Some(("org.mpris.MediaPlayer2.Player.Seek", &["int64:-10000000"])),
        _ => None,
    };

    if has_active_bus {
        if let (Some((method, extra)), Some(active)) = (mpris_call, buses.first()) {
            if send_mpris_method(active, method, extra) {
                return Ok(());
            }
        }
    }

    let playerctl_args: Option<&[&str]> = match action {
        "play_pause" => Some(&["-a", "play-pause"]),
        "next" => Some(&["-a", "next"]),
        "previous" => Some(&["-a", "previous"]),
        "stop" => Some(&["-a", "stop"]),
        "seek_fwd" => Some(&["-a", "position", "10+"]),
        "seek_bwd" => Some(&["-a", "position", "10-"]),
        _ => None,
    };
    if let Some(args) = playerctl_args {
        if Command::new("playerctl")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
    }

    if let Some((method, extra)) = mpris_call {
        let mut hit = false;
        for bus in &buses {
            if send_mpris_method(bus, method, extra) {
                hit = true;
            }
        }
        if hit {
            return Ok(());
        }
    }

    match action {
        "volume_up" => {
            if Command::new("pactl")
                .args(["set-sink-volume", "@DEFAULT_SINK@", "+5%"])
                .status()
                .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        "volume_down" => {
            if Command::new("pactl")
                .args(["set-sink-volume", "@DEFAULT_SINK@", "-5%"])
                .status()
                .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        "mute_toggle" => {
            if Command::new("pactl")
                .args(["set-sink-mute", "@DEFAULT_SINK@", "toggle"])
                .status()
                .is_ok_and(|s| s.success())
            {
                return Ok(());
            }
        }
        _ => {}
    }

    if media.emit_uinput_media_key(action) {
        return Ok(());
    }
    tracing::warn!("Media command '{action}' had no active MPRIS player and uinput failed");
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn execute_media_command(_media: &MediaState, action: &str) -> Result<(), String> {
    let script = match action {
        "play_pause" => Some("tell application \"System Events\" to key code 16 using {option down}"),
        "next" => Some("tell application \"System Events\" to key code 17 using {option down}"),
        "previous" => Some("tell application \"System Events\" to key code 18 using {option down}"),
        _ => None,
    };
    if let Some(s) = script {
        let _ = Command::new("osascript").args(["-e", s]).status();
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn execute_media_seek(_media: &MediaState, position_sec: i64) -> Result<(), String> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as MediaManager;
    if let Ok(mgr) = MediaManager::RequestAsync().and_then(|op| op.get()) {
        if let Ok(session) = mgr.GetCurrentSession() {
            let _ = session
                .TryChangePlaybackPositionAsync(position_sec.saturating_mul(10_000_000))
                .and_then(|o| o.get());
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn execute_media_seek(media: &MediaState, position_sec: i64) -> Result<(), String> {
    let buses = prioritized_mpris_players(media);
    let has_active_bus = media
        .last_active_bus
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|active| buses.first() == Some(active));
    let pos_us = position_sec.saturating_mul(1_000_000);

    let send_seek = |bus: &str| -> bool {
        let track_id = run_stdout(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                bus,
                "--object-path",
                "/org/mpris/MediaPlayer2",
                "--method",
                "org.freedesktop.DBus.Properties.Get",
                "org.mpris.MediaPlayer2.Player",
                "Metadata",
            ],
        )
        .and_then(|raw| {
            extract_gvariant_str(&raw, "'mpris:trackid': <objectpath '")
                .or_else(|| extract_gvariant_str(&raw, "'mpris:trackid': <'"))
        })
        .unwrap_or_else(|| "/org/mpris/MediaPlayer2/TrackList/NoTrack".to_string());
        send_mpris_method(
            bus,
            "org.mpris.MediaPlayer2.Player.SetPosition",
            &[&format!("objpath:{track_id}"), &format!("int64:{pos_us}")],
        )
    };

    if has_active_bus {
        if let Some(active) = buses.first() {
            if send_seek(active) {
                return Ok(());
            }
        }
    }

    if Command::new("playerctl")
        .args(["-a", "position", &position_sec.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        return Ok(());
    }
    for bus in &buses {
        let _ = send_seek(bus);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn execute_media_seek(_media: &MediaState, _position_sec: i64) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "windows")]
fn probe_volume() -> Result<(i32, bool), String> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<(i32, bool), String> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| e.to_string())?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| e.to_string())?;
            let ep: IAudioEndpointVolume =
                device.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
            let level = (ep.GetMasterVolumeLevelScalar().map_err(|e| e.to_string())? * 100.0)
                .round() as i32;
            let muted = ep.GetMute().map_err(|e| e.to_string())?.as_bool();
            Ok((level.clamp(0, 100), muted))
        })();
        CoUninitialize();
        res
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn apply_volume(level: i32) -> Result<(), String> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Result<(), String> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| e.to_string())?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| e.to_string())?;
            let ep: IAudioEndpointVolume =
                device.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
            ep.SetMute(level == 0, std::ptr::null())
                .map_err(|e| e.to_string())?;
            if level > 0 {
                ep.SetMasterVolumeLevelScalar(level as f32 / 100.0, std::ptr::null())
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        CoUninitialize();
        res
    }
}

#[cfg(target_os = "macos")]
fn probe_volume() -> Result<(i32, bool), String> {
    let vol = run_stdout("osascript", &["-e", "output volume of (get volume settings)"])
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(100);
    let muted = run_stdout("osascript", &["-e", "output muted of (get volume settings)"])
        .is_some_and(|s| s == "true");
    Ok((vol.clamp(0, 100), muted))
}

#[cfg(target_os = "macos")]
pub(crate) fn apply_volume(level: i32) -> Result<(), String> {
    if level == 0 {
        Command::new("osascript")
            .args(["-e", "set volume output muted true"])
            .status()
            .map_err(|e| e.to_string())?;
    } else {
        Command::new("osascript")
            .args(["-e", "set volume output muted false"])
            .status()
            .map_err(|e| e.to_string())?;
        Command::new("osascript")
            .args(["-e", &format!("set volume output volume {level}")])
            .status()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn probe_volume() -> Result<(i32, bool), String> {
    if let Some(out) = run_stdout("pactl", &["get-sink-volume", "@DEFAULT_SINK@"]) {
        if let Some(lvl) = extract_first_percent(&out) {
            let muted = run_stdout("pactl", &["get-sink-mute", "@DEFAULT_SINK@"])
                .is_some_and(|m| m.to_ascii_lowercase().contains("yes"));
            return Ok((lvl.clamp(0, 100), muted));
        }
    }
    if let Some(out) = run_stdout("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"]) {
        if let Some(val_str) = out
            .split_whitespace()
            .find_map(|tok| tok.parse::<f64>().ok())
        {
            let lvl = (val_str * 100.0).round() as i32;
            return Ok((lvl.clamp(0, 100), out.contains("[MUTED]")));
        }
    }
    for control in ["Master", "PCM", "Speaker"] {
        if let Some(out) = run_stdout("amixer", &["sget", control]) {
            if let Some(lvl) = extract_first_percent(&out) {
                return Ok((lvl.clamp(0, 100), out.contains("[off]")));
            }
        }
    }
    Ok((100, false))
}

#[cfg(target_os = "linux")]
pub(crate) fn apply_volume(level: i32) -> Result<(), String> {
    if Command::new("pactl")
        .args([
            "set-sink-mute",
            "@DEFAULT_SINK@",
            if level == 0 { "1" } else { "0" },
        ])
        .status()
        .is_ok_and(|s| s.success())
    {
        if level > 0 {
            let _ = Command::new("pactl")
                .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{level}%")])
                .status();
        }
        return Ok(());
    }
    if Command::new("wpctl")
        .args([
            "set-mute",
            "@DEFAULT_AUDIO_SINK@",
            if level == 0 { "1" } else { "0" },
        ])
        .status()
        .is_ok_and(|s| s.success())
    {
        if level > 0 {
            let _ = Command::new("wpctl")
                .args([
                    "set-volume",
                    "@DEFAULT_AUDIO_SINK@",
                    &format!("{:.2}", level as f64 / 100.0),
                ])
                .status();
        }
        return Ok(());
    }
    for control in ["Master", "PCM", "Speaker"] {
        let mut cmd = Command::new("amixer");
        if level == 0 {
            cmd.args(["-q", "set", control, "mute"]);
        } else {
            cmd.args(["-q", "set", control, "unmute"]);
        }
        if cmd.status().is_ok_and(|s| s.success()) {
            if level > 0 {
                let _ = Command::new("amixer")
                    .args(["-q", "set", control, &format!("{level}%")])
                    .status();
            }
            return Ok(());
        }
    }
    Err("No working audio control interface found on Linux host".to_string())
}

#[cfg(not(target_os = "windows"))]
fn run_stdout(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn list_mpris_players() -> Vec<String> {
    let Some(out) = run_stdout(
        "dbus-send",
        &[
            "--session",
            "--dest=org.freedesktop.DBus",
            "--type=method_call",
            "--print-reply",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.ListNames",
        ],
    ) else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|line| {
            let start = line.find("\"org.mpris.MediaPlayer2.")?;
            let rest = &line[start + 1..];
            let end = rest.find('"')?;
            Some(rest[..end].to_string())
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn extract_gvariant_str(haystack: &str, marker: &str) -> Option<String> {
    let start = haystack.find(marker)? + marker.len();
    let rest = &haystack[start..];
    let end = rest.find('\'')?;
    Some(rest[..end].to_string())
}

#[cfg(target_os = "linux")]
fn prioritized_mpris_players(media: &MediaState) -> Vec<String> {
    let mut buses = list_mpris_players();
    if let Some(active) = media.last_active_bus.lock().unwrap().clone() {
        if let Some(pos) = buses.iter().position(|b| b == &active) {
            let b = buses.remove(pos);
            buses.insert(0, b);
        }
    }
    buses
}

#[cfg(target_os = "linux")]
fn send_mpris_method(bus: &str, method: &str, extra_args: &[&str]) -> bool {
    Command::new("dbus-send")
        .args([
            "--session",
            &format!("--dest={bus}"),
            "--type=method_call",
            "/org/mpris/MediaPlayer2",
            method,
        ])
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn infer_status_from_position(media: &MediaState, bus: &str, pos_us: i64) -> String {
    let lock_target = media.active_lock_target();
    let active_bus = media.last_active_bus.lock().unwrap().clone();
    let lock_applies =
        lock_target.is_some() && (active_bus.is_none() || active_bus.as_deref() == Some(bus));

    let mut guard = media.last_mpris_pos.lock().unwrap();
    let now = Instant::now();

    if lock_applies {
        let locked = lock_target.unwrap();
        *guard = Some((bus.to_string(), pos_us, now, locked.clone()));
        return locked;
    }

    let status = match guard.as_ref() {
        Some((prev_bus, prev_pos, moved_at, prev_status)) if prev_bus == bus => {
            if pos_us != *prev_pos {
                "playing".to_string()
            } else if prev_status == "playing" && moved_at.elapsed() < Duration::from_millis(2500) {
                "playing".to_string()
            } else {
                "paused".to_string()
            }
        }
        _ => {
            if pos_us > 0 {
                "playing".to_string()
            } else {
                "paused".to_string()
            }
        }
    };
    let should_reset_timer = match guard.as_ref() {
        Some((prev_bus, prev_pos, _, _)) => prev_bus != bus || *prev_pos != pos_us,
        None => true,
    };
    if should_reset_timer {
        *guard = Some((bus.to_string(), pos_us, now, status.clone()));
    } else if let Some(entry) = guard.as_mut() {
        entry.3 = status.clone();
    }
    status
}

#[cfg(target_os = "linux")]
fn extract_gvariant_quoted(haystack: &str) -> Option<String> {
    let start = haystack.find('<')? + 1;
    let rest = haystack[start..].trim_start();
    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = &rest[1..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_string())
}

#[cfg(target_os = "linux")]
fn filename_from_url(url: &str) -> Option<String> {
    let last = url.rsplit('/').next()?.split('?').next()?;
    let decoded = percent_decode(last);
    (!decoded.is_empty()).then_some(decoded)
}

#[cfg(target_os = "linux")]
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "linux")]
fn extract_gvariant_field(haystack: &str, key: &str) -> Option<String> {
    let marker = format!("'{key}': <");
    let start = haystack.find(&marker)? + marker.len();
    let rest = haystack[start..].trim_start();
    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = &rest[1..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_string())
}

#[cfg(target_os = "linux")]
fn extract_gvariant_array_first(haystack: &str, key: &str) -> Option<String> {
    let marker = format!("'{key}': <[");
    let start = haystack.find(&marker)? + marker.len();
    let rest = haystack[start..].trim_start();
    let quote = rest.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let inner = &rest[1..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_string())
}

#[cfg(target_os = "linux")]
fn extract_gvariant_int(haystack: &str, marker: &str) -> Option<i64> {
    let start = haystack.find(marker)? + marker.len();
    let rest = &haystack[start..];
    let cleaned = rest
        .strip_prefix("int64 ")
        .or_else(|| rest.strip_prefix("uint64 "))
        .unwrap_or(rest);
    let digits: String = cleaned
        .chars()
        .take_while(|c| *c == '-' || c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

#[cfg(target_os = "linux")]
fn extract_first_percent(text: &str) -> Option<i32> {
    let pct_idx = text.find('%')?;
    let prefix = &text[..pct_idx];
    let digits: String = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
