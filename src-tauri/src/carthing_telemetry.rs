//! Non-blocking localhost UDP telemetry emitter for the Car Thing voice HUD.
//!
//! Emits compact single-datagram JSON events (`show`, `ready`, `levels`,
//! `stream_text`, `stream_working`, `model_loading`, `notice`, `hide`) to
//! `carthing-bridge` on `127.0.0.1:19876` (configurable via `HANDY_CARTHING_ADDR`;
//! set to `off`/`0`/`false` to disable). Operates independently of desktop
//! `overlay_style` so `OverlayStyle::None` lets the Car Thing replace the
//! desktop overlay while keeping full voice reactivity and phase state.

use crate::managers::transcription::StreamWorkKind;
use crate::notices::NoticeLevel;
use serde_json::json;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_ADDR: &str = "127.0.0.1:19876";
const LEVEL_THROTTLE_MS: u64 = 33;
const MAX_STREAM_CHARS: usize = 260;

struct TelemetrySink {
    socket: UdpSocket,
    target: SocketAddr,
}

static SINK: OnceLock<Option<TelemetrySink>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);
static STREAMING: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_LEVEL_MS: AtomicU64 = AtomicU64::new(0);

fn parse_target(raw: Option<&str>) -> Option<SocketAddr> {
    let spec = match raw {
        Some(s) => s.trim(),
        None => DEFAULT_ADDR,
    };
    if spec.is_empty()
        || spec.eq_ignore_ascii_case("off")
        || spec.eq_ignore_ascii_case("false")
        || spec == "0"
    {
        return None;
    }
    spec.parse::<SocketAddr>().ok()
}

fn sink() -> Option<&'static TelemetrySink> {
    SINK.get_or_init(|| {
        let env_val = std::env::var("HANDY_CARTHING_ADDR").ok();
        let target = parse_target(env_val.as_deref())?;
        let socket = UdpSocket::bind("127.0.0.1:0").ok()?;
        let _ = socket.set_nonblocking(true);
        Some(TelemetrySink { socket, target })
    })
    .as_ref()
}

fn send_payload(payload: &serde_json::Value) {
    let Some(s) = sink() else {
        return;
    };
    if let Ok(bytes) = serde_json::to_vec(payload) {
        let _ = s.socket.send_to(&bytes, s.target);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn tail_chars(text: &str, max_chars: usize) -> &str {
    let count = text.chars().count();
    if count <= max_chars {
        return text;
    }
    let skip = count - max_chars;
    match text.char_indices().nth(skip) {
        Some((idx, _)) => &text[idx..],
        None => text,
    }
}

fn quantize_levels(levels: &[f32]) -> Vec<u8> {
    levels
        .iter()
        .take(16)
        .map(|&v| (v.clamp(0.0, 1.0) * 100.0).round() as u8)
        .collect()
}

pub fn show(state: &str, mic: Option<&str>) {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    ACTIVE.store(true, Ordering::SeqCst);
    if state == "streaming" {
        STREAMING.store(true, Ordering::SeqCst);
    } else if state == "recording" {
        STREAMING.store(false, Ordering::SeqCst);
    }
    let mut payload = json!({
        "v": 1,
        "event": "show",
        "state": state,
    });
    if let Some(m) = mic.filter(|s| !s.trim().is_empty()) {
        payload["mic"] = json!(m);
    }
    send_payload(&payload);
}

pub fn recording_ready() {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    send_payload(&json!({
        "v": 1,
        "event": "ready",
    }));
}

pub fn emit_levels(levels: &[f32]) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let now = now_ms();
    let last = LAST_LEVEL_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < LEVEL_THROTTLE_MS {
        return;
    }
    LAST_LEVEL_MS.store(now, Ordering::Relaxed);

    let quantized = quantize_levels(levels);
    send_payload(&json!({
        "v": 1,
        "event": "levels",
        "l": quantized,
    }));
}

pub fn stream_text(committed: &str, tentative: &str) {
    if !ACTIVE.load(Ordering::Relaxed) || !STREAMING.load(Ordering::Relaxed) {
        return;
    }
    send_payload(&json!({
        "v": 1,
        "event": "stream_text",
        "committed": tail_chars(committed, MAX_STREAM_CHARS),
        "tentative": tail_chars(tentative, MAX_STREAM_CHARS),
    }));
}

pub fn stream_working(kind: StreamWorkKind) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let kind_str = match kind {
        StreamWorkKind::Polishing => "polishing",
        StreamWorkKind::Transcribing => "transcribing",
    };
    send_payload(&json!({
        "v": 1,
        "event": "stream_working",
        "kind": kind_str,
    }));
}

pub fn model_loading(loading: bool) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    send_payload(&json!({
        "v": 1,
        "event": "model_loading",
        "loading": loading,
    }));
}

pub fn show_notice(
    title: &str,
    body: Option<&str>,
    level: NoticeLevel,
    auto_hide_after: Option<Duration>,
) {
    let gen = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    ACTIVE.store(false, Ordering::SeqCst);
    STREAMING.store(false, Ordering::SeqCst);
    let level_str = match level {
        NoticeLevel::Error => "error",
        NoticeLevel::Warning => "warning",
    };
    send_payload(&json!({
        "v": 1,
        "event": "notice",
        "title": title,
        "body": body.unwrap_or(""),
        "level": level_str,
    }));

    if let Some(delay) = auto_hide_after {
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            if GENERATION.load(Ordering::SeqCst) == gen {
                send_payload(&json!({
                    "v": 1,
                    "event": "hide",
                }));
            }
        });
    }
}

pub fn hide() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    ACTIVE.store(false, Ordering::SeqCst);
    STREAMING.store(false, Ordering::SeqCst);
    send_payload(&json!({
        "v": 1,
        "event": "hide",
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_target_defaults_and_disables_cleanly() {
        assert_eq!(parse_target(None), Some(DEFAULT_ADDR.parse().unwrap()));
        assert_eq!(parse_target(Some("off")), None);
        assert_eq!(parse_target(Some("FALSE")), None);
        assert_eq!(parse_target(Some("0")), None);
        assert_eq!(parse_target(Some("")), None);
        assert_eq!(
            parse_target(Some("127.0.0.1:21000")),
            Some("127.0.0.1:21000".parse().unwrap())
        );
    }

    #[test]
    fn quantize_levels_clamps_and_caps_16_bands() {
        let input = [-0.5, 0.0, 0.504, 1.0, 1.8];
        assert_eq!(quantize_levels(&input), vec![0, 0, 50, 100, 100]);
        let long = vec![0.25_f32; 24];
        assert_eq!(quantize_levels(&long).len(), 16);
    }

    #[test]
    fn tail_chars_preserves_utf8_boundaries() {
        assert_eq!(tail_chars("hello", 10), "hello");
        assert_eq!(tail_chars("a—b—c", 3), "b—c");
    }
}
