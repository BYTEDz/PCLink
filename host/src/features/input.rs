use crate::core::security::error_response;
use crate::core::state::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant};

#[derive(Debug)]
enum InputCmd {
    MouseMove { dx: i32, dy: i32 },
    MouseScroll { dx: i32, dy: i32 },
    MouseDown { button: String },
    MouseUp { button: String },
    MouseClick { button: String, clicks: u32 },
    RawKey { scan_code: u16, is_down: bool },
    KeyDown { key: String, modifiers: Vec<String> },
    KeyUp { key: String, modifiers: Vec<String> },
    KeyPress { key: String, modifiers: Vec<String> },
    TypeText { text: String },
    ReleaseAll,
}

struct RateLimiter {
    max_calls: usize,
    period: Duration,
    calls: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    fn new(max_calls: usize, period: Duration) -> Self {
        Self {
            max_calls,
            period,
            calls: Mutex::new(VecDeque::new()),
        }
    }

    fn allow(&self) -> bool {
        let now = Instant::now();
        let mut guard = self.calls.lock().unwrap();
        while guard
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.period)
        {
            guard.pop_front();
        }
        if guard.len() >= self.max_calls {
            return false;
        }
        guard.push_back(now);
        true
    }
}

pub struct InputEngine {
    tx: mpsc::Sender<InputCmd>,
    available: Arc<AtomicBool>,
    move_limiter: RateLimiter,
    scroll_limiter: RateLimiter,
}

impl InputEngine {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<InputCmd>();
        let available = Arc::new(AtomicBool::new(false));
        let avail_flag = available.clone();

        std::thread::Builder::new()
            .name("pclink-input".to_string())
            .spawn(move || {
                let mut backend = PlatformInput::new();
                avail_flag.store(backend.is_available(), Ordering::Relaxed);
                while let Ok(cmd) = rx.recv() {
                    backend.handle(cmd);
                }
            })
            .expect("failed to spawn pclink-input worker thread");

        Self {
            tx,
            available,
            move_limiter: RateLimiter::new(60, Duration::from_secs(1)),
            scroll_limiter: RateLimiter::new(60, Duration::from_secs(1)),
        }
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Relaxed)
    }

    pub fn mouse_move(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let _ = self.tx.send(InputCmd::MouseMove { dx, dy });
    }

    pub fn mouse_scroll(&self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let _ = self.tx.send(InputCmd::MouseScroll { dx, dy });
    }

    pub fn mouse_down(&self, button: &str) {
        let _ = self.tx.send(InputCmd::MouseDown {
            button: button.to_string(),
        });
    }

    pub fn mouse_up(&self, button: &str) {
        let _ = self.tx.send(InputCmd::MouseUp {
            button: button.to_string(),
        });
    }

    pub fn mouse_click(&self, button: &str, clicks: u32) {
        let _ = self.tx.send(InputCmd::MouseClick {
            button: button.to_string(),
            clicks: clicks.max(1),
        });
    }

    pub fn raw_key(&self, scan_code: u16, is_down: bool) {
        let _ = self.tx.send(InputCmd::RawKey { scan_code, is_down });
    }

    pub fn key_down(&self, key: &str, modifiers: Vec<String>) {
        let _ = self.tx.send(InputCmd::KeyDown {
            key: key.to_string(),
            modifiers,
        });
    }

    pub fn key_up(&self, key: &str, modifiers: Vec<String>) {
        let _ = self.tx.send(InputCmd::KeyUp {
            key: key.to_string(),
            modifiers,
        });
    }

    pub fn press_key(&self, key: &str, modifiers: Vec<String>) {
        let _ = self.tx.send(InputCmd::KeyPress {
            key: key.to_string(),
            modifiers,
        });
    }

    pub fn type_text(&self, text: &str) {
        let _ = self.tx.send(InputCmd::TypeText {
            text: text.to_string(),
        });
    }

    pub fn release_all(&self) {
        let _ = self.tx.send(InputCmd::ReleaseAll);
    }
}

#[derive(Deserialize)]
pub struct KeyboardInputPayload {
    pub text: Option<String>,
    pub key: Option<String>,
    #[serde(default)]
    pub modifiers: Vec<String>,
}

#[derive(Deserialize)]
pub struct MouseMovePayload {
    pub dx: i32,
    pub dy: i32,
}

#[derive(Deserialize)]
pub struct MouseClickPayload {
    #[serde(default = "default_left")]
    pub button: String,
    #[serde(default = "default_one")]
    pub clicks: u32,
}

#[derive(Deserialize)]
pub struct MouseScrollPayload {
    pub dx: i32,
    pub dy: i32,
}

fn default_left() -> String {
    "left".to_string()
}

fn default_one() -> u32 {
    1
}

pub async fn send_keyboard_input(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<KeyboardInputPayload>,
) -> Response {
    if !state.input.is_available() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Input control not available",
            None,
        );
    }
    if let Some(text) = payload.text.filter(|t| !t.is_empty()) {
        if text.chars().count() > 2000 {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Text exceeds 2000 characters",
                None,
            );
        }
        state.input.type_text(&text);
        return Json(serde_json::json!({ "status": "input sent" })).into_response();
    }
    if let Some(key) = payload.key.filter(|k| !k.is_empty()) {
        if key.len() > 20 || payload.modifiers.len() > 5 {
            return error_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid key or modifiers payload",
                None,
            );
        }
        state.input.press_key(&key, payload.modifiers);
        return Json(serde_json::json!({ "status": "input sent" })).into_response();
    }
    error_response(
        StatusCode::UNPROCESSABLE_ENTITY,
        "Either 'text' or 'key' must be provided.",
        None,
    )
}

pub async fn move_mouse(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<MouseMovePayload>,
) -> Response {
    if !state.input.is_available() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Input control not available",
            None,
        );
    }
    if !(-5000..=5000).contains(&payload.dx) || !(-5000..=5000).contains(&payload.dy) {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Mouse delta out of range",
            None,
        );
    }
    if !state.input.move_limiter.allow() {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Rate limit exceeded",
            None,
        );
    }
    state.input.mouse_move(payload.dx, payload.dy);
    Json(serde_json::json!({ "status": "moved" })).into_response()
}

pub async fn click_mouse(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<MouseClickPayload>,
) -> Response {
    if !state.input.is_available() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Input control not available",
            None,
        );
    }
    if !matches!(payload.button.as_str(), "left" | "right" | "middle")
        || !(1..=50).contains(&payload.clicks)
    {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid mouse click payload",
            None,
        );
    }
    state.input.mouse_click(&payload.button, payload.clicks);
    Json(serde_json::json!({ "status": "clicked" })).into_response()
}

pub async fn scroll_mouse(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<MouseScrollPayload>,
) -> Response {
    if !state.input.is_available() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Input control not available",
            None,
        );
    }
    if !(-1000..=1000).contains(&payload.dx) || !(-1000..=1000).contains(&payload.dy) {
        return error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Scroll delta out of range",
            None,
        );
    }
    if !state.input.scroll_limiter.allow() {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Rate limit exceeded",
            None,
        );
    }
    state.input.mouse_scroll(payload.dx, payload.dy);
    Json(serde_json::json!({ "status": "scrolled" })).into_response()
}

#[cfg(target_os = "linux")]
struct PlatformInput {
    dev: Option<evdev::uinput::VirtualDevice>,
    pressed_keys: std::collections::HashSet<u16>,
}

#[cfg(target_os = "linux")]
impl PlatformInput {
    fn new() -> Self {
        use evdev::{uinput::VirtualDevice, AttributeSet, KeyCode, RelativeAxisCode};

        let mut keys = AttributeSet::<KeyCode>::new();
        for code in 1u16..248 {
            keys.insert(KeyCode::new(code));
        }
        for btn in [
            KeyCode::BTN_LEFT,
            KeyCode::BTN_RIGHT,
            KeyCode::BTN_MIDDLE,
            KeyCode::BTN_SIDE,
            KeyCode::BTN_EXTRA,
        ] {
            keys.insert(btn);
        }

        let mut axes = AttributeSet::<RelativeAxisCode>::new();
        axes.insert(RelativeAxisCode::REL_X);
        axes.insert(RelativeAxisCode::REL_Y);
        axes.insert(RelativeAxisCode::REL_WHEEL);
        axes.insert(RelativeAxisCode::REL_HWHEEL);

        let dev = VirtualDevice::builder()
            .ok()
            .and_then(|b| b.name("PCLink Virtual Input").with_keys(&keys).ok())
            .and_then(|b| b.with_relative_axes(&axes).ok())
            .and_then(|b| b.build().ok());

        if dev.is_some() {
            tracing::info!("Initialized native Rust uinput device (PCLink Virtual Input)");
        } else {
            tracing::warn!(
                "Could not initialize /dev/uinput virtual input device; falling back to wtype/xdotool where available"
            );
        }
        Self {
            dev,
            pressed_keys: std::collections::HashSet::new(),
        }
    }

    fn is_available(&self) -> bool {
        self.dev.is_some()
    }

    fn handle(&mut self, cmd: InputCmd) {
        use evdev::{EventType, InputEvent, KeyCode, RelativeAxisCode};

        match cmd {
            InputCmd::MouseMove { dx, dy } => {
                if let Some(dev) = self.dev.as_mut() {
                    let events = [
                        InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_X.0, dx),
                        InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_Y.0, dy),
                    ];
                    let _ = dev.emit(&events);
                }
            }
            InputCmd::MouseScroll { dx, dy } => {
                if let Some(dev) = self.dev.as_mut() {
                    let mut events = Vec::with_capacity(2);
                    if dy != 0 {
                        events.push(InputEvent::new(
                            EventType::RELATIVE.0,
                            RelativeAxisCode::REL_WHEEL.0,
                            dy,
                        ));
                    }
                    if dx != 0 {
                        events.push(InputEvent::new(
                            EventType::RELATIVE.0,
                            RelativeAxisCode::REL_HWHEEL.0,
                            dx,
                        ));
                    }
                    if !events.is_empty() {
                        let _ = dev.emit(&events);
                    }
                }
            }
            InputCmd::MouseDown { button } => {
                if let Some(dev) = self.dev.as_mut() {
                    let btn = map_linux_button(&button);
                    let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, btn.0, 1)]);
                    self.pressed_keys.insert(btn.0);
                }
            }
            InputCmd::MouseUp { button } => {
                if let Some(dev) = self.dev.as_mut() {
                    let btn = map_linux_button(&button);
                    let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, btn.0, 0)]);
                    self.pressed_keys.remove(&btn.0);
                }
            }
            InputCmd::MouseClick { button, clicks } => {
                if let Some(dev) = self.dev.as_mut() {
                    let btn = map_linux_button(&button);
                    for i in 0..clicks {
                        let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, btn.0, 1)]);
                        std::thread::sleep(Duration::from_millis(10));
                        let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, btn.0, 0)]);
                        if i + 1 < clicks {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            }
            InputCmd::RawKey { scan_code, is_down } => {
                if let Some(dev) = self.dev.as_mut() {
                    if is_down {
                        tracing::info!("uinput raw_key DOWN scancode={scan_code}");
                        self.pressed_keys.insert(scan_code);
                    } else {
                        self.pressed_keys.remove(&scan_code);
                    }
                    let val = if is_down { 1 } else { 0 };
                    let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, scan_code, val)]);
                }
            }
            InputCmd::KeyDown { key, modifiers } => {
                if let Some(dev) = self.dev.as_mut() {
                    if let Some((code, shift)) = map_linux_key(&key) {
                        let mut mods = map_linux_modifiers(&modifiers);
                        if shift && !mods.contains(&KeyCode::KEY_LEFTSHIFT) {
                            mods.push(KeyCode::KEY_LEFTSHIFT);
                        }
                        let mut events: Vec<InputEvent> = Vec::with_capacity(mods.len() + 1);
                        for m in &mods {
                            events.push(InputEvent::new(EventType::KEY.0, m.0, 1));
                            self.pressed_keys.insert(m.0);
                        }
                        events.push(InputEvent::new(EventType::KEY.0, code.0, 1));
                        self.pressed_keys.insert(code.0);
                        let _ = dev.emit(&events);
                        return;
                    }
                }
                let _ = linux_press_key_cli(&key, &modifiers);
            }
            InputCmd::KeyUp { key, modifiers } => {
                if let Some(dev) = self.dev.as_mut() {
                    if let Some((code, shift)) = map_linux_key(&key) {
                        let mut mods = map_linux_modifiers(&modifiers);
                        if shift && !mods.contains(&KeyCode::KEY_LEFTSHIFT) {
                            mods.push(KeyCode::KEY_LEFTSHIFT);
                        }
                        let mut events = vec![InputEvent::new(EventType::KEY.0, code.0, 0)];
                        self.pressed_keys.remove(&code.0);
                        for m in mods.iter().rev() {
                            events.push(InputEvent::new(EventType::KEY.0, m.0, 0));
                            self.pressed_keys.remove(&m.0);
                        }
                        let _ = dev.emit(&events);
                    }
                }
            }
            InputCmd::ReleaseAll => {
                if self.pressed_keys.is_empty() {
                    return;
                }
                let codes: Vec<u16> = self.pressed_keys.drain().collect();
                tracing::warn!("Releasing stuck uinput keys/buttons on disconnect: {codes:?}");
                if let Some(dev) = self.dev.as_mut() {
                    let events: Vec<InputEvent> = codes
                        .into_iter()
                        .map(|c| InputEvent::new(EventType::KEY.0, c, 0))
                        .collect();
                    let _ = dev.emit(&events);
                }
            }
            InputCmd::KeyPress { key, modifiers } => {
                if let Some(dev) = self.dev.as_mut() {
                    if let Some((code, shift)) = map_linux_key(&key) {
                        let mut mods = map_linux_modifiers(&modifiers);
                        if shift && !mods.contains(&KeyCode::KEY_LEFTSHIFT) {
                            mods.push(KeyCode::KEY_LEFTSHIFT);
                        }
                        let mut down_events: Vec<InputEvent> = mods
                            .iter()
                            .map(|m| InputEvent::new(EventType::KEY.0, m.0, 1))
                            .collect();
                        down_events.push(InputEvent::new(EventType::KEY.0, code.0, 1));
                        let _ = dev.emit(&down_events);
                        std::thread::sleep(Duration::from_millis(10));
                        let mut up_events = vec![InputEvent::new(EventType::KEY.0, code.0, 0)];
                        for m in mods.iter().rev() {
                            up_events.push(InputEvent::new(EventType::KEY.0, m.0, 0));
                        }
                        let _ = dev.emit(&up_events);
                        return;
                    }
                }
                let _ = linux_press_key_cli(&key, &modifiers);
            }
            InputCmd::TypeText { text } => {
                if linux_type_text_cli(&text) {
                    return;
                }
                if let Some(dev) = self.dev.as_mut() {
                    if linux_clipboard_paste_wayland(dev, &text) {
                        return;
                    }
                    for ch in text.chars() {
                        let mut buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut buf);
                        if let Some((code, shift)) = map_linux_key(s) {
                            if shift {
                                let _ = dev.emit(&[InputEvent::new(
                                    EventType::KEY.0,
                                    KeyCode::KEY_LEFTSHIFT.0,
                                    1,
                                )]);
                            }
                            let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, code.0, 1)]);
                            std::thread::sleep(Duration::from_millis(8));
                            let _ = dev.emit(&[InputEvent::new(EventType::KEY.0, code.0, 0)]);
                            if shift {
                                let _ = dev.emit(&[InputEvent::new(
                                    EventType::KEY.0,
                                    KeyCode::KEY_LEFTSHIFT.0,
                                    0,
                                )]);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn map_linux_button(button: &str) -> evdev::KeyCode {
    use evdev::KeyCode;
    match button.to_ascii_lowercase().as_str() {
        "right" => KeyCode::BTN_RIGHT,
        "middle" => KeyCode::BTN_MIDDLE,
        "side" | "back" | "x1" => KeyCode::BTN_SIDE,
        "extra" | "forward" | "x2" => KeyCode::BTN_EXTRA,
        _ => KeyCode::BTN_LEFT,
    }
}

#[cfg(target_os = "linux")]
fn map_linux_modifiers(modifiers: &[String]) -> Vec<evdev::KeyCode> {
    use evdev::KeyCode;
    modifiers
        .iter()
        .filter_map(|m| match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(KeyCode::KEY_LEFTCTRL),
            "shift" => Some(KeyCode::KEY_LEFTSHIFT),
            "alt" => Some(KeyCode::KEY_LEFTALT),
            "altgr" => Some(KeyCode::KEY_RIGHTALT),
            "win" | "cmd" | "super" | "meta" => Some(KeyCode::KEY_LEFTMETA),
            _ => None,
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn map_linux_key(key: &str) -> Option<(evdev::KeyCode, bool)> {
    use evdev::KeyCode;
    if key.len() == 1 {
        let ch = key.chars().next()?;
        let is_upper = ch.is_ascii_uppercase();
        let lower = ch.to_ascii_lowercase();
        let code = match lower {
            'a' => KeyCode::KEY_A,
            'b' => KeyCode::KEY_B,
            'c' => KeyCode::KEY_C,
            'd' => KeyCode::KEY_D,
            'e' => KeyCode::KEY_E,
            'f' => KeyCode::KEY_F,
            'g' => KeyCode::KEY_G,
            'h' => KeyCode::KEY_H,
            'i' => KeyCode::KEY_I,
            'j' => KeyCode::KEY_J,
            'k' => KeyCode::KEY_K,
            'l' => KeyCode::KEY_L,
            'm' => KeyCode::KEY_M,
            'n' => KeyCode::KEY_N,
            'o' => KeyCode::KEY_O,
            'p' => KeyCode::KEY_P,
            'q' => KeyCode::KEY_Q,
            'r' => KeyCode::KEY_R,
            's' => KeyCode::KEY_S,
            't' => KeyCode::KEY_T,
            'u' => KeyCode::KEY_U,
            'v' => KeyCode::KEY_V,
            'w' => KeyCode::KEY_W,
            'x' => KeyCode::KEY_X,
            'y' => KeyCode::KEY_Y,
            'z' => KeyCode::KEY_Z,
            '0' => KeyCode::KEY_0,
            '1' => KeyCode::KEY_1,
            '2' => KeyCode::KEY_2,
            '3' => KeyCode::KEY_3,
            '4' => KeyCode::KEY_4,
            '5' => KeyCode::KEY_5,
            '6' => KeyCode::KEY_6,
            '7' => KeyCode::KEY_7,
            '8' => KeyCode::KEY_8,
            '9' => KeyCode::KEY_9,
            ' ' => KeyCode::KEY_SPACE,
            '\n' | '\r' => KeyCode::KEY_ENTER,
            '\t' => KeyCode::KEY_TAB,
            '-' => KeyCode::KEY_MINUS,
            '=' => KeyCode::KEY_EQUAL,
            '[' => KeyCode::KEY_LEFTBRACE,
            ']' => KeyCode::KEY_RIGHTBRACE,
            ';' => KeyCode::KEY_SEMICOLON,
            '\'' => KeyCode::KEY_APOSTROPHE,
            '`' => KeyCode::KEY_GRAVE,
            '\\' => KeyCode::KEY_BACKSLASH,
            ',' => KeyCode::KEY_COMMA,
            '.' => KeyCode::KEY_DOT,
            '/' => KeyCode::KEY_SLASH,
            _ => return None,
        };
        return Some((code, is_upper));
    }

    let code = match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyCode::KEY_ENTER,
        "esc" | "escape" => KeyCode::KEY_ESC,
        "tab" => KeyCode::KEY_TAB,
        "space" => KeyCode::KEY_SPACE,
        "backspace" => KeyCode::KEY_BACKSPACE,
        "delete" => KeyCode::KEY_DELETE,
        "up" => KeyCode::KEY_UP,
        "down" => KeyCode::KEY_DOWN,
        "left" => KeyCode::KEY_LEFT,
        "right" => KeyCode::KEY_RIGHT,
        "home" => KeyCode::KEY_HOME,
        "end" => KeyCode::KEY_END,
        "pageup" | "page_up" => KeyCode::KEY_PAGEUP,
        "pagedown" | "page_down" => KeyCode::KEY_PAGEDOWN,
        "caps_lock" | "capslock" => KeyCode::KEY_CAPSLOCK,
        "f1" => KeyCode::KEY_F1,
        "f2" => KeyCode::KEY_F2,
        "f3" => KeyCode::KEY_F3,
        "f4" => KeyCode::KEY_F4,
        "f5" => KeyCode::KEY_F5,
        "f6" => KeyCode::KEY_F6,
        "f7" => KeyCode::KEY_F7,
        "f8" => KeyCode::KEY_F8,
        "f9" => KeyCode::KEY_F9,
        "f10" => KeyCode::KEY_F10,
        "f11" => KeyCode::KEY_F11,
        "f12" => KeyCode::KEY_F12,
        "play_pause" => KeyCode::KEY_PLAYPAUSE,
        "next" => KeyCode::KEY_NEXTSONG,
        "prev" | "previous" => KeyCode::KEY_PREVIOUSSONG,
        "volume_up" => KeyCode::KEY_VOLUMEUP,
        "volume_down" => KeyCode::KEY_VOLUMEDOWN,
        "mute" => KeyCode::KEY_MUTE,
        _ => return None,
    };
    Some((code, false))
}

#[cfg(target_os = "linux")]
fn linux_is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .eq_ignore_ascii_case("wayland")
        || std::env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty())
}

#[cfg(target_os = "linux")]
fn linux_cli_key_name(key_lower: &str) -> &str {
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
        "pageup" | "page_up" => "Prior",
        "pagedown" | "page_down" => "Next",
        other => other,
    }
}

#[cfg(target_os = "linux")]
fn linux_type_text_cli(text: &str) -> bool {
    use std::process::{Command, Stdio};
    if linux_is_wayland()
        && Command::new("wtype")
            .arg(text)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    {
        return true;
    }
    Command::new("xdotool")
        .args(["type", "--clearmodifiers", "--", text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn linux_clipboard_paste_wayland(dev: &mut evdev::uinput::VirtualDevice, text: &str) -> bool {
    use evdev::{EventType, InputEvent, KeyCode};
    use std::io::Write;
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    if !child.wait().is_ok_and(|s| s.success()) {
        return false;
    }
    std::thread::sleep(Duration::from_millis(20));
    let _ = dev.emit(&[
        InputEvent::new(EventType::KEY.0, KeyCode::KEY_LEFTCTRL.0, 1),
        InputEvent::new(EventType::KEY.0, KeyCode::KEY_V.0, 1),
    ]);
    std::thread::sleep(Duration::from_millis(10));
    let _ = dev.emit(&[
        InputEvent::new(EventType::KEY.0, KeyCode::KEY_V.0, 0),
        InputEvent::new(EventType::KEY.0, KeyCode::KEY_LEFTCTRL.0, 0),
    ]);
    true
}

#[cfg(target_os = "linux")]
fn linux_press_key_cli(key: &str, modifiers: &[String]) -> bool {
    use std::process::{Command, Stdio};
    let key_lower = key.to_ascii_lowercase();
    let mapped_key = linux_cli_key_name(&key_lower);

    if linux_is_wayland() {
        let mut args = Vec::new();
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
            return true;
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
    Command::new("xdotool")
        .args(["key", "--clearmodifiers", &combo.join("+")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "windows")]
struct PlatformInput;

#[cfg(target_os = "windows")]
impl PlatformInput {
    fn new() -> Self {
        Self
    }

    fn is_available(&self) -> bool {
        true
    }

    fn handle(&mut self, cmd: InputCmd) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            keybd_event, mouse_event, KEYEVENTF_KEYUP, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
            MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
            MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
        };

        unsafe {
            match cmd {
                InputCmd::MouseMove { dx, dy } => {
                    mouse_event(MOUSEEVENTF_MOVE, dx, dy, 0, 0);
                }
                InputCmd::MouseScroll { dx, dy } => {
                    if dy != 0 {
                        mouse_event(MOUSEEVENTF_WHEEL, 0, 0, dy.saturating_mul(120), 0);
                    }
                    if dx != 0 {
                        mouse_event(MOUSEEVENTF_HWHEEL, 0, 0, dx.saturating_mul(120), 0);
                    }
                }
                InputCmd::MouseDown { button } => {
                    let flag = match button.to_ascii_lowercase().as_str() {
                        "right" => MOUSEEVENTF_RIGHTDOWN,
                        "middle" => MOUSEEVENTF_MIDDLEDOWN,
                        _ => MOUSEEVENTF_LEFTDOWN,
                    };
                    mouse_event(flag, 0, 0, 0, 0);
                }
                InputCmd::MouseUp { button } => {
                    let flag = match button.to_ascii_lowercase().as_str() {
                        "right" => MOUSEEVENTF_RIGHTUP,
                        "middle" => MOUSEEVENTF_MIDDLEUP,
                        _ => MOUSEEVENTF_LEFTUP,
                    };
                    mouse_event(flag, 0, 0, 0, 0);
                }
                InputCmd::MouseClick { button, clicks } => {
                    let (down, up) = match button.to_ascii_lowercase().as_str() {
                        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    };
                    for i in 0..clicks {
                        mouse_event(down, 0, 0, 0, 0);
                        std::thread::sleep(Duration::from_millis(10));
                        mouse_event(up, 0, 0, 0, 0);
                        if i + 1 < clicks {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
                InputCmd::RawKey { scan_code, is_down } => {
                    let flags = if is_down {
                        Default::default()
                    } else {
                        KEYEVENTF_KEYUP
                    };
                    keybd_event(scan_code as u8, 0, flags, 0);
                }
                InputCmd::KeyDown { key, modifiers } => {
                    if let Some(vk) = map_win_vk(&key) {
                        for m in map_win_mods(&modifiers) {
                            keybd_event(m, 0, Default::default(), 0);
                        }
                        keybd_event(vk, 0, Default::default(), 0);
                    }
                }
                InputCmd::KeyUp { key, modifiers } => {
                    if let Some(vk) = map_win_vk(&key) {
                        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
                        for m in map_win_mods(&modifiers).into_iter().rev() {
                            keybd_event(m, 0, KEYEVENTF_KEYUP, 0);
                        }
                    }
                }
                InputCmd::KeyPress { key, modifiers } => {
                    if let Some(vk) = map_win_vk(&key) {
                        let mods = map_win_mods(&modifiers);
                        for &m in &mods {
                            keybd_event(m, 0, Default::default(), 0);
                        }
                        keybd_event(vk, 0, Default::default(), 0);
                        std::thread::sleep(Duration::from_millis(15));
                        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
                        for &m in mods.iter().rev() {
                            keybd_event(m, 0, KEYEVENTF_KEYUP, 0);
                        }
                    }
                }
                InputCmd::TypeText { text } => {
                    use std::process::{Command, Stdio};
                    let _ = Command::new("powershell")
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
                        .status();
                }
                InputCmd::ReleaseAll => {
                    use windows::Win32::UI::Input::KeyboardAndMouse::{
                        VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
                    };
                    for vk in [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN] {
                        keybd_event(vk.0 as u8, 0, KEYEVENTF_KEYUP, 0);
                    }
                    mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                    mouse_event(MOUSEEVENTF_RIGHTUP, 0, 0, 0, 0);
                    mouse_event(MOUSEEVENTF_MIDDLEUP, 0, 0, 0, 0);
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn map_win_mods(modifiers: &[String]) -> Vec<u8> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT};
    modifiers
        .iter()
        .filter_map(|m| match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(VK_CONTROL.0 as u8),
            "shift" => Some(VK_SHIFT.0 as u8),
            "alt" => Some(VK_MENU.0 as u8),
            "win" | "cmd" | "super" | "meta" => Some(VK_LWIN.0 as u8),
            _ => None,
        })
        .collect()
}

#[cfg(target_os = "windows")]
fn map_win_vk(key: &str) -> Option<u8> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11, VK_F12, VK_F2,
        VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR,
        VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
    };
    Some(match key.to_ascii_lowercase().as_str() {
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
        "pageup" | "page_up" => VK_PRIOR.0 as u8,
        "pagedown" | "page_down" => VK_NEXT.0 as u8,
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
        _ => return None,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
struct PlatformInput;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl PlatformInput {
    fn new() -> Self {
        Self
    }

    fn is_available(&self) -> bool {
        false
    }

    fn handle(&mut self, _cmd: InputCmd) {}
}
