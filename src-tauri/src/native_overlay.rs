//! Native Windows recording overlay rendered with Direct2D + DirectWrite on a
//! borderless, non-activating layered Win32 window (`UpdateLayeredWindow`).
//!
//! Replaces the persistent WebView2 `recording_overlay` window on Windows so
//! zero `msedgewebview2.exe` processes stay resident while Handy sits in the tray.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use log::{debug, error, warn};
use tauri::AppHandle;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Brush, ID2D1DCRenderTarget, ID2D1Factory, ID2D1Geometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_SMALL, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_HIT_TEST_METRICS,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT,
    DWRITE_READING_DIRECTION_RIGHT_TO_LEFT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, ScreenToClient, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, GWLP_USERDATA, HCURSOR,
    HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, MSG, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST,
    WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::managers::transcription::{StreamPhase, StreamWorkKind};
use crate::notices::{Notice, NoticeCode, NoticeLevel};
use crate::settings::{OverlayPosition, Theme};
use crate::tray_i18n::get_tray_translations;

const WM_APP_CMD: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const ANIM_TIMER_ID: usize = 1;
const ANIM_INTERVAL_MS: u32 = 16;

const WAVE_BARS: usize = 9;
const SLOW_MODEL_LOAD_MS: u64 = 2000;
const FADE_IN_SECS: f32 = 0.20;
const FADE_OUT_SECS: f32 = 0.24;
const MORPH_SECS: f32 = 0.46;

const BASE_HEIGHT: f32 = 40.0;
const REST_WIDTH: f32 = 172.0;
const LIVE_PILL_WIDTH: f32 = 184.0;
const WORK_WIDTH: f32 = 216.0;
const OPEN_WIDTH: f32 = 392.0;
const CAP_MAX_HEIGHT: f32 = 64.0;
const TEXT_PAD_X: f32 = 14.0;
const TEXT_PAD_EDGE: f32 = 12.0;
const NOTICE_PILL_CHROME: f32 = 49.0;
const CANCEL_DIAMETER: f32 = 22.0;
const CANCEL_RIGHT_PAD: f32 = 10.0;
const FADE_MASK_HEIGHT: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualState {
    Recording,
    Streaming,
    Transcribing,
    Processing,
    Notice,
    LiveNotice,
}

impl VisualState {
    pub fn from_name(name: &str) -> Self {
        match name {
            "streaming" => Self::Streaming,
            "transcribing" => Self::Transcribing,
            "processing" => Self::Processing,
            "notice" => Self::Notice,
            "live_notice" => Self::LiveNotice,
            _ => Self::Recording,
        }
    }

    fn is_notice(self) -> bool {
        matches!(self, Self::Notice | Self::LiveNotice)
    }

    fn is_live(self) -> bool {
        matches!(self, Self::Streaming | Self::LiveNotice)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub logical_width: f32,
    pub logical_height: f32,
    pub content_scale: f32,
}

#[derive(Clone, Debug)]
pub struct OverlayLabels {
    pub transcribing: String,
    pub processing: String,
    pub loading_model: String,
    pub rtl: bool,
}

impl OverlayLabels {
    pub fn for_locale(locale: Option<String>) -> Self {
        let rtl = is_rtl_locale(locale.as_deref());
        let strings = get_tray_translations(locale);
        Self {
            transcribing: strings.overlay_transcribing,
            processing: strings.overlay_processing,
            loading_model: strings.overlay_loading_model,
            rtl,
        }
    }
}

fn is_rtl_locale(locale: Option<&str>) -> bool {
    let Some(lang) = locale else {
        return false;
    };
    let base = lang
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(base.as_str(), "ar" | "he" | "fa" | "ur")
}

pub fn notice_explanation(code: NoticeCode) -> Option<&'static str> {
    match code {
        NoticeCode::PasteFailed => Some("Text could not be pasted into the active application."),
        NoticeCode::PasteBlockedElevated => Some(
            "The active application is running as administrator, so Handy can't paste into it. You can copy the transcript from History.",
        ),
        NoticeCode::NoMicrophone => {
            Some("No audio input device was detected. Please connect a microphone or headset and try again.")
        }
        NoticeCode::MicrophoneSilent => Some(
            "Your microphone sent only silence. Check that it isn't muted, or choose a different microphone in Settings.",
        ),
        NoticeCode::MicPermissionDenied => Some(
            "Enable microphone access in Settings -> Privacy & security -> Microphone (including desktop app access).",
        ),
        NoticeCode::ModelLoadFailed => {
            Some("Handy couldn't load this model. Try again or choose a different one.")
        }
        NoticeCode::NoModelSelected => Some("Download or select a model in Settings > Models."),
        NoticeCode::PostProcessFailed => {
            Some("Post Process didn't finish, so the transcript was pasted as is.")
        }
        NoticeCode::FilePostProcessFailed => {
            Some("Post Process didn't finish, so the transcript was saved as is.")
        }
        NoticeCode::UpdateInstalling => Some("An update is installing. Try again in a minute."),
        NoticeCode::TranscriptionFailed
        | NoticeCode::RecordingFailed
        | NoticeCode::FileTranscriptionFailed => None,
    }
}

enum OverlayCmd {
    Show {
        state: VisualState,
        position: OverlayPosition,
        theme: Theme,
        labels: OverlayLabels,
        bounds: WindowBounds,
    },
    ShowNotice {
        notice: Notice,
        title: String,
        explanation: Option<String>,
        state: VisualState,
        position: OverlayPosition,
        theme: Theme,
        labels: OverlayLabels,
        bounds: WindowBounds,
    },
    Hide,
    RecordingReady,
    MicLevels(Vec<f32>),
    StreamText {
        committed: String,
        tentative: String,
    },
    StreamWorking(StreamWorkKind),
    ModelLoading(bool),
    Reposition {
        position: OverlayPosition,
        bounds: WindowBounds,
    },
    ThemeChanged(Theme),
}

struct OverlaySender {
    queue: Mutex<VecDeque<OverlayCmd>>,
    hwnd: AtomicIsize,
}

impl OverlaySender {
    fn send(&self, cmd: OverlayCmd) {
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(cmd, OverlayCmd::MicLevels(_)) {
                q.retain(|existing| !matches!(existing, OverlayCmd::MicLevels(_)));
            } else if matches!(cmd, OverlayCmd::StreamText { .. }) {
                q.retain(|existing| !matches!(existing, OverlayCmd::StreamText { .. }));
            }
            q.push_back(cmd);
        }
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_APP_CMD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

static OVERLAY: OnceLock<Arc<OverlaySender>> = OnceLock::new();

pub fn init(app: &AppHandle) {
    if OVERLAY.get().is_some() {
        return;
    }

    let sender = Arc::new(OverlaySender {
        queue: Mutex::new(VecDeque::new()),
        hwnd: AtomicIsize::new(0),
    });

    if OVERLAY.set(Arc::clone(&sender)).is_err() {
        return;
    }

    let app_handle = app.clone();
    let thread_sender = Arc::clone(&sender);
    let spawned = thread::Builder::new()
        .name("native-overlay".into())
        .spawn(move || run_overlay_thread(app_handle, thread_sender));

    if let Err(err) = spawned {
        error!("Failed to spawn native overlay thread: {err}");
    }
}

pub fn show(
    state: VisualState,
    position: OverlayPosition,
    theme: Theme,
    labels: OverlayLabels,
    bounds: WindowBounds,
) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::Show {
            state,
            position,
            theme,
            labels,
            bounds,
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub fn show_notice(
    notice: Notice,
    title: String,
    explanation: Option<String>,
    state: VisualState,
    position: OverlayPosition,
    theme: Theme,
    labels: OverlayLabels,
    bounds: WindowBounds,
) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::ShowNotice {
            notice,
            title,
            explanation,
            state,
            position,
            theme,
            labels,
            bounds,
        });
    }
}

pub fn hide() {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::Hide);
    }
}

pub fn recording_ready() {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::RecordingReady);
    }
}

pub fn mic_levels(levels: &[f32]) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::MicLevels(levels.to_vec()));
    }
}

pub fn stream_text(committed: &str, tentative: &str) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::StreamText {
            committed: committed.to_string(),
            tentative: tentative.to_string(),
        });
    }
}

pub fn stream_working(kind: StreamWorkKind) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::StreamWorking(kind));
    }
}

pub fn model_loading(loading: bool) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::ModelLoading(loading));
    }
}

pub fn reposition(position: OverlayPosition, bounds: WindowBounds) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::Reposition { position, bounds });
    }
}

pub fn theme_changed(theme: Theme) {
    if let Some(sender) = OVERLAY.get() {
        sender.send(OverlayCmd::ThemeChanged(theme));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Palette {
    surface: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    accent_soft: D2D1_COLOR_F,
    muted: D2D1_COLOR_F,
    faint: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    hair: D2D1_COLOR_F,
    error: D2D1_COLOR_F,
    warning: D2D1_COLOR_F,
}

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn palette_for(is_dark: bool) -> Palette {
    if is_dark {
        Palette {
            surface: rgba(0x2c, 0x2b, 0x29, 0.98),
            text: rgba(0xfb, 0xfb, 0xfb, 1.0),
            accent: rgba(0xf2, 0x8c, 0xbb, 1.0),
            accent_soft: rgba(0xf2, 0x8c, 0xbb, 0.20),
            muted: rgba(0xfb, 0xfb, 0xfb, 0.60),
            faint: rgba(0x80, 0x80, 0x80, 1.0),
            border: rgba(0x80, 0x80, 0x80, 0.20),
            hair: rgba(0x80, 0x80, 0x80, 0.10),
            error: rgba(0xf8, 0x71, 0x71, 1.0),
            warning: rgba(0xfb, 0xbf, 0x24, 1.0),
        }
    } else {
        Palette {
            surface: rgba(0xfb, 0xfb, 0xfb, 0.98),
            text: rgba(0x0f, 0x0f, 0x0f, 1.0),
            accent: rgba(0xfa, 0xa2, 0xca, 1.0),
            accent_soft: rgba(0xfa, 0xa2, 0xca, 0.20),
            muted: rgba(0x0f, 0x0f, 0x0f, 0.60),
            faint: rgba(0x80, 0x80, 0x80, 1.0),
            border: rgba(0x80, 0x80, 0x80, 0.20),
            hair: rgba(0x80, 0x80, 0x80, 0.10),
            error: rgba(0xdc, 0x26, 0x26, 1.0),
            warning: rgba(0xd9, 0x77, 0x06, 1.0),
        }
    }
}

fn resolve_is_dark(theme: Theme) -> bool {
    match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => windows_apps_use_dark_theme(),
    }
}

fn windows_apps_use_dark_theme() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|light| light == 0)
        .unwrap_or(true)
}

fn smooth_levels(prev: &mut [f32; 16], incoming: &[f32]) -> [f32; WAVE_BARS] {
    for (i, slot) in prev.iter_mut().enumerate() {
        let target = incoming.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        *slot = *slot * 0.7 + target * 0.3;
    }
    let mut bars = [0.0f32; WAVE_BARS];
    bars.copy_from_slice(&prev[..WAVE_BARS]);
    bars
}

fn wave_bar_height(level: f32) -> f32 {
    (3.0 + level.clamp(0.0, 1.0).powf(0.7) * 15.0).clamp(3.0, 18.0)
}

fn format_elapsed(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[derive(Clone, Copy, Debug)]
struct AnimatedValue {
    start: f32,
    current: f32,
    target: f32,
    started_at: Instant,
    duration: Duration,
}

impl AnimatedValue {
    fn fixed(value: f32, now: Instant) -> Self {
        Self {
            start: value,
            current: value,
            target: value,
            started_at: now,
            duration: Duration::ZERO,
        }
    }

    fn set_target(&mut self, target: f32, duration: Duration, now: Instant) {
        if (self.target - target).abs() < 0.25 {
            return;
        }
        self.start = self.current;
        self.target = target;
        self.started_at = now;
        self.duration = duration;
    }

    fn snap(&mut self, value: f32, now: Instant) {
        self.start = value;
        self.current = value;
        self.target = value;
        self.started_at = now;
        self.duration = Duration::ZERO;
    }

    fn update(&mut self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            self.current = self.target;
            return self.current;
        }
        let t = now.saturating_duration_since(self.started_at).as_secs_f32()
            / self.duration.as_secs_f32();
        if t >= 1.0 {
            self.current = self.target;
            self.duration = Duration::ZERO;
        } else {
            self.current = lerp(self.start, self.target, ease_out_cubic(t));
        }
        self.current
    }

    fn is_settled(&self) -> bool {
        self.duration.is_zero()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CardRect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
}

impl CardRect {
    fn width(self) -> f32 {
        self.right - self.left
    }

    fn height(self) -> f32 {
        self.bottom - self.top
    }

    fn contains(self, x: f32, y: f32) -> bool {
        if x < self.left || x > self.right || y < self.top || y > self.bottom {
            return false;
        }
        let r = self.radius.min(self.width() * 0.5).min(self.height() * 0.5);
        let dx = if x < self.left + r {
            (self.left + r) - x
        } else if x > self.right - r {
            x - (self.right - r)
        } else {
            0.0
        };
        let dy = if y < self.top + r {
            (self.top + r) - y
        } else if y > self.bottom - r {
            y - (self.bottom - r)
        } else {
            0.0
        };
        dx * dx + dy * dy <= r * r
    }
}

fn compute_card_rect(
    window_w: f32,
    window_h: f32,
    card_w: f32,
    card_h: f32,
    radius: f32,
    position: OverlayPosition,
) -> CardRect {
    let clamped_w = card_w.min((window_w - 2.0).max(1.0));
    let clamped_h = card_h.min((window_h - 2.0).max(1.0));
    let left = ((window_w - clamped_w) * 0.5).max(1.0);
    let top = match position {
        OverlayPosition::Top => 1.0,
        OverlayPosition::Bottom => (window_h - clamped_h - 1.0).max(1.0),
    };
    CardRect {
        left,
        top,
        right: left + clamped_w,
        bottom: top + clamped_h,
        radius,
    }
}

fn cancel_button_center(card: CardRect, control_row_top: f32, rtl: bool) -> (f32, f32) {
    let r = CANCEL_DIAMETER * 0.5;
    let cx = if rtl {
        card.left + CANCEL_RIGHT_PAD + r
    } else {
        card.right - CANCEL_RIGHT_PAD - r
    };
    let cy = control_row_top + BASE_HEIGHT * 0.5;
    (cx, cy)
}

fn point_in_circle(x: f32, y: f32, cx: f32, cy: f32, radius: f32) -> bool {
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= radius * radius
}

fn build_stream_display_text(
    committed: &str,
    tentative: &str,
    loading_notice: bool,
    loading_label: &str,
    notice_detail: Option<&str>,
) -> String {
    if let Some(detail) = notice_detail {
        return detail.to_string();
    }
    if loading_notice {
        return loading_label.to_string();
    }
    if !committed.is_empty() && !tentative.is_empty() {
        format!("{committed} {tentative}")
    } else if !committed.is_empty() {
        format!("{committed} ")
    } else {
        tentative.to_string()
    }
}

fn tentative_utf16_range(committed: &str, tentative: &str) -> Option<DWRITE_TEXT_RANGE> {
    if tentative.is_empty() {
        return None;
    }
    let start = if committed.is_empty() {
        0
    } else {
        committed.encode_utf16().count() as u32 + 1
    };
    let length = tentative.encode_utf16().count() as u32;
    Some(DWRITE_TEXT_RANGE {
        startPosition: start,
        length,
    })
}

struct DibSurface {
    hdc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> windows::core::Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(bmp) => bmp,
                Err(err) => {
                    let _ = DeleteDC(hdc);
                    return Err(err);
                }
            };
            let old_bitmap = SelectObject(hdc, HGDIOBJ(bitmap.0));
            Ok(Self {
                hdc,
                bitmap,
                old_bitmap,
                width,
                height,
            })
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old_bitmap);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.hdc);
        }
    }
}

struct D2dResources {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: ID2D1DCRenderTarget,
    round_stroke: ID2D1StrokeStyle,
    label_format: IDWriteTextFormat,
    timer_format_ltr: IDWriteTextFormat,
    timer_format_rtl: IDWriteTextFormat,
    notice_title_format: IDWriteTextFormat,
    stream_format: IDWriteTextFormat,
    notice_detail_format: IDWriteTextFormat,
}

impl D2dResources {
    fn create() -> windows::core::Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let target = factory.CreateDCRenderTarget(&rt_props)?;
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = factory.CreateStrokeStyle(&stroke_props, None)?;

            let label_format = make_text_format(
                &dwrite,
                12.0,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
                true,
            )?;
            let timer_format_ltr = make_text_format(
                &dwrite,
                12.0,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
                false,
            )?;
            let timer_format_rtl = make_text_format(
                &dwrite,
                12.0,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
                false,
            )?;
            let notice_title_format = make_text_format(
                &dwrite,
                12.0,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
                true,
            )?;
            let stream_format = make_text_format(
                &dwrite,
                15.0,
                DWRITE_FONT_STYLE_ITALIC,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_WORD_WRAPPING_WRAP,
                false,
            )?;
            stream_format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 20.25, 16.0)?;

            let notice_detail_format = make_text_format(
                &dwrite,
                13.0,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_WORD_WRAPPING_WRAP,
                false,
            )?;
            notice_detail_format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 18.2, 14.5)?;

            Ok(Self {
                factory,
                dwrite,
                target,
                round_stroke,
                label_format,
                timer_format_ltr,
                timer_format_rtl,
                notice_title_format,
                stream_format,
                notice_detail_format,
            })
        }
    }
}

unsafe fn make_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    style: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STYLE,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    para: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
    wrap: windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING,
    ellipsis: bool,
) -> windows::core::Result<IDWriteTextFormat> {
    let format = dwrite.CreateTextFormat(
        w!("Segoe UI"),
        None,
        DWRITE_FONT_WEIGHT_NORMAL,
        style,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!(""),
    )?;
    format.SetTextAlignment(align)?;
    format.SetParagraphAlignment(para)?;
    format.SetWordWrapping(wrap)?;
    if ellipsis {
        let sign = dwrite.CreateEllipsisTrimmingSign(&format)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        format.SetTrimming(&trimming, &sign)?;
    }
    Ok(format)
}

struct FrameDrawInput<'a> {
    bounds: WindowBounds,
    palette: Palette,
    now: Instant,
    shown_at: Instant,
    state: VisualState,
    position: OverlayPosition,
    rtl: bool,
    card: CardRect,
    control_row_top: f32,
    text_rect: Option<D2D_RECT_F>,
    text_layout: Option<&'a IDWriteTextLayout>,
    stream_full_text: &'a str,
    tentative_range: Option<DWRITE_TEXT_RANGE>,
    raw_text_h: f32,
    scroll_offset: f32,
    overflow: f32,
    live_open: bool,
    live_working: bool,
    compact_working: bool,
    loading_notice: bool,
    use_detail_format: bool,
    shown_notice: bool,
    live_notice: bool,
    notice_level: NoticeLevel,
    notice_title: &'a str,
    work_label: &'a str,
    capture_ready: bool,
    capture_ready_at: Option<Instant>,
    display_bars: [f32; WAVE_BARS],
    show_cancel: bool,
    hover_cancel: bool,
    pressed_cancel: bool,
}

struct OverlayState {
    app: AppHandle,
    sender: Arc<OverlaySender>,
    hwnd: HWND,
    d2d: Option<D2dResources>,
    surface: Option<DibSurface>,
    timer_active: bool,
    window_shown: bool,
    needs_topmost: bool,
    tracking_mouse: bool,
    hover_cancel: bool,
    pressed_cancel: bool,
    snap_layout_next_frame: bool,

    visible: bool,
    fading_out: bool,
    opacity: f32,
    opacity_started: Instant,
    opacity_from: f32,
    shown_at: Instant,

    state: VisualState,
    position: OverlayPosition,
    theme: Theme,
    is_dark: bool,
    labels: OverlayLabels,
    bounds: WindowBounds,

    capture_ready: bool,
    capture_ready_at: Option<Instant>,
    model_loading: bool,
    model_loading_since: Option<Instant>,
    load_notice_shown: bool,

    smoothed_raw: [f32; 16],
    target_bars: [f32; WAVE_BARS],
    display_bars: [f32; WAVE_BARS],

    stream_committed: String,
    stream_tentative: String,
    stream_phase: StreamPhase,
    work_kind: StreamWorkKind,
    scroll_offset: f32,
    pinned_to_bottom: bool,
    last_text_overflow: f32,

    notice: Option<Notice>,
    notice_title: String,
    notice_explanation: Option<String>,

    anim_width: AnimatedValue,
    anim_radius: AnimatedValue,
    anim_text_h: AnimatedValue,

    last_card: CardRect,
    last_control_row_top: f32,
    last_show_cancel: bool,
}

impl OverlayState {
    fn new(app: AppHandle, sender: Arc<OverlaySender>, hwnd: HWND) -> Self {
        let now = Instant::now();
        Self {
            app,
            sender,
            hwnd,
            d2d: None,
            surface: None,
            timer_active: false,
            window_shown: false,
            needs_topmost: false,
            tracking_mouse: false,
            hover_cancel: false,
            pressed_cancel: false,
            snap_layout_next_frame: true,
            visible: false,
            fading_out: false,
            opacity: 0.0,
            opacity_started: now,
            opacity_from: 0.0,
            shown_at: now,
            state: VisualState::Recording,
            position: OverlayPosition::Bottom,
            theme: Theme::System,
            is_dark: windows_apps_use_dark_theme(),
            labels: OverlayLabels {
                transcribing: "Transcribing...".to_string(),
                processing: "Processing...".to_string(),
                loading_model: "Loading model...".to_string(),
                rtl: false,
            },
            bounds: WindowBounds {
                x: 0,
                y: 0,
                width: 266,
                height: 50,
                logical_width: 266.0,
                logical_height: 50.0,
                content_scale: 1.0,
            },
            capture_ready: false,
            capture_ready_at: None,
            model_loading: false,
            model_loading_since: None,
            load_notice_shown: false,
            smoothed_raw: [0.0; 16],
            target_bars: [3.0; WAVE_BARS],
            display_bars: [3.0; WAVE_BARS],
            stream_committed: String::new(),
            stream_tentative: String::new(),
            stream_phase: StreamPhase::Listening,
            work_kind: StreamWorkKind::Transcribing,
            scroll_offset: 0.0,
            pinned_to_bottom: true,
            last_text_overflow: 0.0,
            notice: None,
            notice_title: String::new(),
            notice_explanation: None,
            anim_width: AnimatedValue::fixed(REST_WIDTH, now),
            anim_radius: AnimatedValue::fixed(24.0, now),
            anim_text_h: AnimatedValue::fixed(0.0, now),
            last_card: CardRect {
                left: 0.0,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                radius: 24.0,
            },
            last_control_row_top: 0.0,
            last_show_cancel: false,
        }
    }

    fn drain_commands(&mut self) {
        let cmds: Vec<OverlayCmd> = {
            let mut q = self.sender.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.drain(..).collect()
        };
        let now = Instant::now();
        let mut dirty = false;

        for cmd in cmds {
            match cmd {
                OverlayCmd::Show {
                    state,
                    position,
                    theme,
                    labels,
                    bounds,
                } => {
                    let was_hidden = !self.visible || self.fading_out;
                    let fresh_capture =
                        matches!(state, VisualState::Recording | VisualState::Streaming);
                    if !state.is_notice() {
                        self.notice = None;
                        self.notice_title.clear();
                        self.notice_explanation = None;
                    }
                    if fresh_capture {
                        self.capture_ready = false;
                        self.capture_ready_at = None;
                        self.smoothed_raw = [0.0; 16];
                        self.target_bars = [3.0; WAVE_BARS];
                        self.display_bars = [3.0; WAVE_BARS];
                        self.stream_committed.clear();
                        self.stream_tentative.clear();
                        self.scroll_offset = 0.0;
                        self.pinned_to_bottom = true;
                        self.last_text_overflow = 0.0;
                    }
                    if state == VisualState::Streaming {
                        self.stream_phase = StreamPhase::Listening;
                        self.work_kind = StreamWorkKind::Transcribing;
                        self.load_notice_shown = false;
                    }
                    self.state = state;
                    self.position = position;
                    self.theme = theme;
                    self.is_dark = resolve_is_dark(theme);
                    self.labels = labels;
                    self.bounds = bounds;
                    self.fading_out = false;
                    self.needs_topmost = true;

                    if was_hidden {
                        self.visible = true;
                        self.shown_at = now;
                        self.opacity_from = self.opacity;
                        self.opacity_started = now;
                        self.snap_layout_next_frame = true;
                    }
                    self.start_timer();
                    dirty = true;
                }
                OverlayCmd::ShowNotice {
                    notice,
                    title,
                    explanation,
                    state,
                    position,
                    theme,
                    labels,
                    bounds,
                } => {
                    let was_hidden = !self.visible || self.fading_out;
                    self.notice = Some(notice);
                    self.notice_title = title;
                    self.notice_explanation = explanation;
                    self.state = state;
                    self.position = position;
                    self.theme = theme;
                    self.is_dark = resolve_is_dark(theme);
                    self.labels = labels;
                    self.bounds = bounds;
                    self.fading_out = false;
                    self.hover_cancel = false;
                    self.pressed_cancel = false;
                    self.needs_topmost = true;

                    if was_hidden {
                        self.visible = true;
                        self.shown_at = now;
                        self.opacity_from = self.opacity;
                        self.opacity_started = now;
                        self.snap_layout_next_frame = true;
                    }
                    self.start_timer();
                    dirty = true;
                }
                OverlayCmd::Hide => {
                    if self.visible && !self.fading_out {
                        self.fading_out = true;
                        self.opacity_from = self.opacity;
                        self.opacity_started = now;
                        self.capture_ready = false;
                        self.hover_cancel = false;
                        self.pressed_cancel = false;
                        self.start_timer();
                        dirty = true;
                    }
                }
                OverlayCmd::RecordingReady => {
                    self.capture_ready = true;
                    self.capture_ready_at = Some(now);
                    dirty = true;
                }
                OverlayCmd::MicLevels(levels) => {
                    let smoothed = smooth_levels(&mut self.smoothed_raw, &levels);
                    for (slot, level) in self.target_bars.iter_mut().zip(smoothed.iter()) {
                        *slot = wave_bar_height(*level);
                    }
                    dirty = true;
                }
                OverlayCmd::StreamText {
                    committed,
                    tentative,
                } => {
                    self.stream_committed = committed;
                    self.stream_tentative = tentative;
                    dirty = true;
                }
                OverlayCmd::StreamWorking(kind) => {
                    self.stream_phase = StreamPhase::Working;
                    self.work_kind = kind;
                    dirty = true;
                }
                OverlayCmd::ModelLoading(loading) => {
                    self.model_loading = loading;
                    self.model_loading_since = if loading { Some(now) } else { None };
                    dirty = true;
                }
                OverlayCmd::Reposition { position, bounds } => {
                    self.position = position;
                    self.bounds = bounds;
                    self.needs_topmost = true;
                    dirty = true;
                }
                OverlayCmd::ThemeChanged(theme) => {
                    self.theme = theme;
                    self.is_dark = resolve_is_dark(theme);
                    dirty = true;
                }
            }
        }

        if dirty && self.visible {
            self.render_and_present(now);
        }
    }

    fn start_timer(&mut self) {
        if !self.timer_active {
            unsafe {
                if SetTimer(Some(self.hwnd), ANIM_TIMER_ID, ANIM_INTERVAL_MS, None) != 0 {
                    self.timer_active = true;
                }
            }
        }
    }

    fn stop_timer(&mut self) {
        if self.timer_active {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), ANIM_TIMER_ID);
            }
            self.timer_active = false;
        }
    }

    fn finish_hide(&mut self) {
        self.visible = false;
        self.fading_out = false;
        self.window_shown = false;
        self.needs_topmost = false;
        self.opacity = 0.0;
        self.hover_cancel = false;
        self.pressed_cancel = false;
        self.notice = None;
        self.notice_title.clear();
        self.notice_explanation = None;
        self.stream_committed.clear();
        self.stream_tentative.clear();
        self.stop_timer();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        // Release the offscreen bitmap while hidden so idle RAM stays minimal.
        self.surface = None;
    }

    fn on_timer(&mut self) {
        if !self.visible {
            self.stop_timer();
            return;
        }
        self.render_and_present(Instant::now());
    }

    fn ensure_surface(&mut self, width: i32, height: i32) -> Option<HDC> {
        let needs_new = self
            .surface
            .as_ref()
            .is_none_or(|s| s.width != width || s.height != height);
        if needs_new {
            match DibSurface::new(width, height) {
                Ok(surf) => self.surface = Some(surf),
                Err(err) => {
                    error!("Failed to allocate overlay DIB surface ({width}x{height}): {err}");
                    return None;
                }
            }
        }
        self.surface.as_ref().map(|s| s.hdc)
    }

    fn render_and_present(&mut self, now: Instant) {
        let elapsed_opacity = now
            .saturating_duration_since(self.opacity_started)
            .as_secs_f32();
        if self.fading_out {
            let t = (elapsed_opacity / FADE_OUT_SECS).clamp(0.0, 1.0);
            self.opacity = lerp(self.opacity_from, 0.0, t);
            if t >= 1.0 {
                self.finish_hide();
                return;
            }
        } else {
            let t = (elapsed_opacity / FADE_IN_SECS).clamp(0.0, 1.0);
            self.opacity = lerp(self.opacity_from, 1.0, ease_out_cubic(t));
        }

        let model_load_slow = self.model_loading
            && self.model_loading_since.is_some_and(|since| {
                now.saturating_duration_since(since) >= Duration::from_millis(SLOW_MODEL_LOAD_MS)
            });
        if model_load_slow && self.state == VisualState::Streaming {
            self.load_notice_shown = true;
        }

        for (disp, target) in self.display_bars.iter_mut().zip(self.target_bars.iter()) {
            *disp += (*target - *disp) * 0.38;
        }

        let bounds = self.bounds;
        let Some(hdc) = self.ensure_surface(bounds.width, bounds.height) else {
            return;
        };

        let d2d = match self.d2d.take() {
            Some(res) => res,
            None => match D2dResources::create() {
                Ok(res) => res,
                Err(err) => {
                    error!("Failed to initialize Direct2D/DirectWrite for native overlay: {err}");
                    return;
                }
            },
        };

        let palette = palette_for(self.is_dark);
        let morph = Duration::from_secs_f32(MORPH_SECS);
        let snap = self.snap_layout_next_frame;
        self.snap_layout_next_frame = false;

        let has_stream_text =
            !self.stream_committed.is_empty() || !self.stream_tentative.is_empty();
        let is_live = self.state.is_live();
        let live_notice = self.state == VisualState::LiveNotice && self.notice.is_some();
        let shown_notice = self.state.is_notice() && self.notice.is_some();
        let live_working =
            self.state == VisualState::Streaming && self.stream_phase == StreamPhase::Working;
        let compact_working = matches!(
            self.state,
            VisualState::Transcribing | VisualState::Processing
        );

        let notice_detail_text = if live_notice && !has_stream_text {
            self.notice_explanation
                .as_deref()
                .or_else(|| self.notice.as_ref().and_then(|n| n.detail.as_deref()))
        } else {
            None
        };
        let loading_notice = self.state == VisualState::Streaming
            && model_load_slow
            && !live_working
            && !has_stream_text;
        let live_open = if live_notice {
            has_stream_text || notice_detail_text.is_some()
        } else if self.state == VisualState::Streaming {
            has_stream_text || loading_notice || (self.load_notice_shown && !live_working)
        } else {
            false
        };
        let live_collapsed_working = live_working && !has_stream_text;

        let measured_notice_w = if shown_notice && !live_open {
            measure_single_line_width(&d2d.dwrite, &d2d.notice_title_format, &self.notice_title)
                .map(|w| (w.ceil() + NOTICE_PILL_CHROME).clamp(120.0, bounds.logical_width - 4.0))
                .unwrap_or(WORK_WIDTH)
        } else {
            WORK_WIDTH
        };

        let (target_w, target_radius) = if is_live {
            if live_open {
                (OPEN_WIDTH, 16.0)
            } else if live_notice {
                (measured_notice_w, 24.0)
            } else if live_collapsed_working {
                (WORK_WIDTH, 18.0)
            } else {
                (LIVE_PILL_WIDTH, 24.0)
            }
        } else if shown_notice {
            (measured_notice_w, 24.0)
        } else if compact_working {
            (WORK_WIDTH, 18.0)
        } else {
            (REST_WIDTH, 24.0)
        };

        if snap {
            self.anim_width.snap(target_w, now);
            self.anim_radius.snap(target_radius, now);
        } else {
            self.anim_width.set_target(target_w, morph, now);
            self.anim_radius.set_target(target_radius, morph, now);
        }
        let card_w = self.anim_width.update(now);
        let card_radius = self.anim_radius.update(now);

        let stream_full_text = build_stream_display_text(
            &self.stream_committed,
            &self.stream_tentative,
            loading_notice,
            &self.labels.loading_model,
            notice_detail_text,
        );
        let text_max_w = (OPEN_WIDTH - TEXT_PAD_X * 2.0).max(40.0);
        let use_detail_format = notice_detail_text.is_some() && !has_stream_text;
        let text_layout = if live_open {
            create_multiline_layout(
                &d2d.dwrite,
                if use_detail_format {
                    &d2d.notice_detail_format
                } else {
                    &d2d.stream_format
                },
                &stream_full_text,
                text_max_w,
                self.labels.rtl,
            )
            .ok()
        } else {
            None
        };

        let (raw_text_h, target_text_h) = if live_open {
            let measured = text_layout
                .as_ref()
                .and_then(layout_height)
                .unwrap_or(20.25)
                .max(20.25);
            let cap_h = measured.min(CAP_MAX_HEIGHT);
            (measured, cap_h + TEXT_PAD_EDGE)
        } else {
            (0.0, 0.0)
        };

        if snap {
            self.anim_text_h.snap(target_text_h, now);
        } else {
            self.anim_text_h.set_target(target_text_h, morph, now);
        }
        let text_region_h = self.anim_text_h.update(now);
        let card_h = BASE_HEIGHT + text_region_h;
        let card = compute_card_rect(
            bounds.logical_width,
            bounds.logical_height,
            card_w,
            card_h,
            card_radius,
            self.position,
        );

        let control_row_top = match self.position {
            OverlayPosition::Top => card.top,
            OverlayPosition::Bottom => card.bottom - BASE_HEIGHT,
        };

        let overflow = (raw_text_h - CAP_MAX_HEIGHT).max(0.0);
        self.last_text_overflow = overflow;
        if self.pinned_to_bottom {
            self.scroll_offset = overflow;
        } else {
            self.scroll_offset = self.scroll_offset.clamp(0.0, overflow);
        }

        let show_cancel = !shown_notice;
        self.last_card = card;
        self.last_control_row_top = control_row_top;
        self.last_show_cancel = show_cancel;

        let text_rect = if live_open && text_region_h > 2.0 {
            let (t, b) = match self.position {
                OverlayPosition::Top => (card.top + BASE_HEIGHT, card.bottom),
                OverlayPosition::Bottom => (card.top, control_row_top),
            };
            Some(D2D_RECT_F {
                left: card.left,
                top: t,
                right: card.right,
                bottom: b,
            })
        } else {
            None
        };

        let work_label = if (is_live && self.work_kind == StreamWorkKind::Polishing)
            || self.state == VisualState::Processing
        {
            self.labels.processing.as_str()
        } else if self.model_loading {
            self.labels.loading_model.as_str()
        } else {
            self.labels.transcribing.as_str()
        };

        let tentative_range = if has_stream_text && !loading_notice && !use_detail_format {
            tentative_utf16_range(&self.stream_committed, &self.stream_tentative)
        } else {
            None
        };

        let input = FrameDrawInput {
            bounds,
            palette,
            now,
            shown_at: self.shown_at,
            state: self.state,
            position: self.position,
            rtl: self.labels.rtl,
            card,
            control_row_top,
            text_rect,
            text_layout: text_layout.as_ref(),
            stream_full_text: &stream_full_text,
            tentative_range,
            raw_text_h,
            scroll_offset: self.scroll_offset,
            overflow,
            live_open,
            live_working,
            compact_working,
            loading_notice,
            use_detail_format,
            shown_notice,
            live_notice,
            notice_level: self
                .notice
                .as_ref()
                .map(|n| n.level)
                .unwrap_or(NoticeLevel::Error),
            notice_title: &self.notice_title,
            work_label,
            capture_ready: self.capture_ready,
            capture_ready_at: self.capture_ready_at,
            display_bars: self.display_bars,
            show_cancel,
            hover_cancel: self.hover_cancel,
            pressed_cancel: self.pressed_cancel,
        };

        let draw_result = draw_frame(&d2d, hdc, &input);
        if let Err(err) = draw_result {
            warn!("Native overlay Direct2D draw failed: {err}");
            // Drop `d2d` so resources are recreated cleanly on the next frame.
            return;
        }
        self.d2d = Some(d2d);

        let alpha = (self.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let pt_dst = POINT {
            x: bounds.x,
            y: bounds.y,
        };
        let sz = SIZE {
            cx: bounds.width,
            cy: bounds.height,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        unsafe {
            if let Err(err) = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pt_dst),
                Some(&sz),
                Some(hdc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            ) {
                warn!("UpdateLayeredWindow failed: {err}");
                return;
            }
            if !self.window_shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.window_shown = true;
            }
            if self.needs_topmost {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                self.needs_topmost = false;
            }
        }

        if !self.fading_out
            && shown_notice
            && self.opacity >= 1.0
            && self.anim_width.is_settled()
            && self.anim_radius.is_settled()
            && self.anim_text_h.is_settled()
        {
            self.stop_timer();
        }
    }

    fn client_to_logical(&self, x: i32, y: i32) -> (f32, f32) {
        let s = self.bounds.content_scale.max(0.1);
        (x as f32 / s, y as f32 / s)
    }

    fn is_over_cancel(&self, lx: f32, ly: f32) -> bool {
        if !self.last_show_cancel {
            return false;
        }
        let (cx, cy) =
            cancel_button_center(self.last_card, self.last_control_row_top, self.labels.rtl);
        point_in_circle(lx, ly, cx, cy, CANCEL_DIAMETER * 0.5 + 2.0)
    }

    fn handle_mouse_move(&mut self, x: i32, y: i32) {
        if !self.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                if TrackMouseEvent(&mut tme).is_ok() {
                    self.tracking_mouse = true;
                }
            }
        }
        let (lx, ly) = self.client_to_logical(x, y);
        let over = self.is_over_cancel(lx, ly);
        if over != self.hover_cancel {
            self.hover_cancel = over;
            if self.visible {
                self.render_and_present(Instant::now());
            }
        }
    }

    fn handle_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        if self.hover_cancel || self.pressed_cancel {
            self.hover_cancel = false;
            self.pressed_cancel = false;
            if self.visible {
                self.render_and_present(Instant::now());
            }
        }
    }

    fn handle_lbutton_down(&mut self, x: i32, y: i32) {
        let (lx, ly) = self.client_to_logical(x, y);
        if self.is_over_cancel(lx, ly) {
            self.pressed_cancel = true;
            if self.visible {
                self.render_and_present(Instant::now());
            }
        }
    }

    fn handle_lbutton_up(&mut self, x: i32, y: i32) {
        let was_pressed = self.pressed_cancel;
        self.pressed_cancel = false;
        let (lx, ly) = self.client_to_logical(x, y);

        if self.state.is_notice() && self.last_card.contains(lx, ly) {
            let app = self.app.clone();
            thread::spawn(move || {
                crate::overlay::dismiss_overlay_notice(&app);
            });
            return;
        }

        if was_pressed && self.is_over_cancel(lx, ly) {
            let app = self.app.clone();
            thread::spawn(move || {
                crate::utils::cancel_current_operation(&app);
            });
            return;
        }

        if self.visible {
            self.render_and_present(Instant::now());
        }
    }

    fn handle_mouse_wheel(&mut self, delta: i16) {
        if self.last_text_overflow <= 0.5 {
            return;
        }
        let step = (delta as f32 / 120.0) * 24.0;
        self.scroll_offset = (self.scroll_offset - step).clamp(0.0, self.last_text_overflow);
        self.pinned_to_bottom = (self.last_text_overflow - self.scroll_offset) <= 16.0;
        if self.visible {
            self.render_and_present(Instant::now());
        }
    }

    fn handle_nchittest(&self, screen_x: i32, screen_y: i32) -> LRESULT {
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let (lx, ly) = self.client_to_logical(pt.x, pt.y);
        if self.visible && self.last_card.contains(lx, ly) {
            LRESULT(HTCLIENT as isize)
        } else {
            LRESULT(HTTRANSPARENT as isize)
        }
    }

    fn handle_set_cursor(&self) -> bool {
        let pointer = self.hover_cancel || self.state.is_notice();
        let cursor_id = if pointer { IDC_HAND } else { IDC_ARROW };
        unsafe {
            if let Ok(cursor) = LoadCursorW(None, cursor_id) {
                let _: HCURSOR = SetCursor(Some(cursor));
                return true;
            }
        }
        false
    }
}

fn draw_frame(
    d2d: &D2dResources,
    hdc: HDC,
    input: &FrameDrawInput<'_>,
) -> windows::core::Result<()> {
    unsafe {
        let sub_rect = RECT {
            left: 0,
            top: 0,
            right: input.bounds.width,
            bottom: input.bounds.height,
        };
        d2d.target.BindDC(hdc, &sub_rect)?;
        d2d.target.BeginDraw();
        let inner = draw_frame_contents(d2d, input);
        let end = d2d.target.EndDraw(None, None);
        inner.and(end)
    }
}

unsafe fn draw_frame_contents(
    d2d: &D2dResources,
    input: &FrameDrawInput<'_>,
) -> windows::core::Result<()> {
    let transparent = D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    d2d.target.Clear(Some(&transparent));

    let scale_xform = Matrix3x2::scale(input.bounds.content_scale, input.bounds.content_scale);
    d2d.target.SetTransform(&scale_xform);

    let palette = input.palette;
    let surface_brush = d2d.target.CreateSolidColorBrush(&palette.surface, None)?;
    let border_brush = d2d.target.CreateSolidColorBrush(&palette.border, None)?;
    let accent_brush = d2d.target.CreateSolidColorBrush(&palette.accent, None)?;
    let accent_soft_brush = d2d
        .target
        .CreateSolidColorBrush(&palette.accent_soft, None)?;
    let text_brush = d2d.target.CreateSolidColorBrush(&palette.text, None)?;
    let muted_brush = d2d.target.CreateSolidColorBrush(&palette.muted, None)?;
    let faint_brush = d2d.target.CreateSolidColorBrush(&palette.faint, None)?;
    let hair_brush = d2d.target.CreateSolidColorBrush(&palette.hair, None)?;

    let card = input.card;
    let card_rr = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: card.left + 0.5,
            top: card.top + 0.5,
            right: card.right - 0.5,
            bottom: card.bottom - 0.5,
        },
        radiusX: card.radius,
        radiusY: card.radius,
    };
    d2d.target.FillRoundedRectangle(&card_rr, &surface_brush);
    d2d.target
        .DrawRoundedRectangle(&card_rr, &border_brush, 1.0, None);

    if let (Some(layout), Some(text_box)) = (input.text_layout, input.text_rect) {
        let (clip_top, clip_bottom) = match input.position {
            OverlayPosition::Top => (
                text_box.top,
                (text_box.bottom - TEXT_PAD_EDGE).max(text_box.top),
            ),
            OverlayPosition::Bottom => (
                (text_box.top + TEXT_PAD_EDGE).min(text_box.bottom),
                text_box.bottom,
            ),
        };
        if clip_bottom > clip_top + 1.0 {
            let clip_rect = D2D_RECT_F {
                left: card.left + TEXT_PAD_X,
                top: clip_top,
                right: card.right - TEXT_PAD_X,
                bottom: clip_bottom,
            };
            let visible_h = clip_bottom - clip_top;
            let text_y =
                if input.raw_text_h < visible_h && input.position == OverlayPosition::Bottom {
                    clip_bottom - input.raw_text_h
                } else {
                    clip_top - input.scroll_offset
                };

            if let Some(range) = input.tentative_range {
                let _ = layout.SetDrawingEffect(&muted_brush, range);
            }

            let use_fade = input.overflow > 0.5;
            let fade_layer = if use_fade {
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 0.0,
                        },
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 1.0,
                        },
                    },
                ];
                let collection = d2d.target.CreateGradientStopCollection(
                    &stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )?;
                let grad_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2::new(clip_rect.left, clip_rect.top),
                    endPoint: Vector2::new(
                        clip_rect.left,
                        (clip_rect.top + FADE_MASK_HEIGHT).min(clip_rect.bottom),
                    ),
                };
                let mask_brush: ID2D1Brush = d2d
                    .target
                    .CreateLinearGradientBrush(&grad_props, None, &collection)?
                    .cast()?;
                let layer = d2d.target.CreateLayer(None)?;
                let params = D2D1_LAYER_PARAMETERS {
                    contentBounds: clip_rect,
                    geometricMask: ManuallyDrop::new(None),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: ManuallyDrop::new(Some(mask_brush)),
                    layerOptions: D2D1_LAYER_OPTIONS_NONE,
                };
                d2d.target.PushLayer(&params, &layer);
                Some((layer, params))
            } else {
                d2d.target
                    .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                None
            };

            let fg_brush = if input.loading_notice || input.use_detail_format {
                &muted_brush
            } else {
                &text_brush
            };
            d2d.target.DrawTextLayout(
                Vector2::new(clip_rect.left, text_y),
                layout,
                fg_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            if input.state == VisualState::Streaming
                && !input.live_working
                && !input.loading_notice
                && !input.live_notice
            {
                let blink_on = ((input
                    .now
                    .saturating_duration_since(input.shown_at)
                    .as_millis()
                    / 525)
                    % 2)
                    == 0;
                if blink_on {
                    let utf16_len = input.stream_full_text.encode_utf16().count() as u32;
                    let mut cx = 0.0f32;
                    let mut cy = 0.0f32;
                    let mut hm = DWRITE_HIT_TEST_METRICS::default();
                    if layout
                        .HitTestTextPosition(utf16_len, false, &mut cx, &mut cy, &mut hm)
                        .is_ok()
                    {
                        let caret_h = hm.height.clamp(14.0, 18.0);
                        let caret_x = if input.rtl {
                            clip_rect.left + cx - 3.5
                        } else {
                            clip_rect.left + cx + 1.5
                        };
                        let caret_rr = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: caret_x,
                                top: text_y + cy + 2.0,
                                right: caret_x + 2.0,
                                bottom: text_y + cy + caret_h,
                            },
                            radiusX: 1.0,
                            radiusY: 1.0,
                        };
                        d2d.target.FillRoundedRectangle(&caret_rr, &accent_brush);
                    }
                }
            }

            if let Some((_layer, mut params)) = fade_layer {
                d2d.target.PopLayer();
                let _ = ManuallyDrop::take(&mut params.opacityBrush);
            } else {
                d2d.target.PopAxisAlignedClip();
            }
        }
    }

    let row_cy = input.control_row_top + BASE_HEIGHT * 0.5;
    if input.shown_notice {
        let notice_color = match input.notice_level {
            NoticeLevel::Warning => palette.warning,
            NoticeLevel::Error => palette.error,
        };
        let notice_brush = d2d.target.CreateSolidColorBrush(&notice_color, None)?;
        let (glyph_x, label_left, label_w) = if input.rtl {
            let gx = card.right - 13.0 - 8.0;
            let left = card.left + 13.0;
            let right = card.right - 13.0 - 16.0 - 7.0;
            (gx, left, (right - left).max(16.0))
        } else {
            let gx = card.left + 13.0 + 8.0;
            let left = card.left + 13.0 + 16.0 + 7.0;
            let right = card.right - 13.0;
            (gx, left, (right - left).max(16.0))
        };
        draw_notice_badge(&d2d.target, &notice_brush, &surface_brush, glyph_x, row_cy);

        if let Ok(title_layout) = create_single_line_layout(
            &d2d.dwrite,
            &d2d.notice_title_format,
            input.notice_title,
            label_w,
            BASE_HEIGHT,
            input.rtl,
        ) {
            d2d.target.DrawTextLayout(
                Vector2::new(label_left, input.control_row_top),
                &title_layout,
                &text_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    } else if input.live_working || input.compact_working {
        let spin_x = if input.rtl {
            card.right - 15.0 - 6.5
        } else {
            card.left + 15.0 + 6.5
        };
        let angle_deg = (input
            .now
            .saturating_duration_since(input.shown_at)
            .as_secs_f32()
            / 0.7)
            * 360.0
            % 360.0;
        draw_spinner(
            &d2d.factory,
            &d2d.target,
            &d2d.round_stroke,
            &hair_brush,
            &accent_brush,
            spin_x,
            row_cy,
            angle_deg,
        )?;

        let label_left = card.left + 36.0;
        let label_w = (card.right - 36.0 - label_left).max(20.0);
        if let Ok(work_layout) = create_single_line_layout(
            &d2d.dwrite,
            &d2d.label_format,
            input.work_label,
            label_w,
            BASE_HEIGHT,
            input.rtl,
        ) {
            d2d.target.DrawTextLayout(
                Vector2::new(label_left, input.control_row_top),
                &work_layout,
                &muted_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    } else {
        let dot_x = if input.rtl {
            card.right - 15.0 - 3.5
        } else {
            card.left + 15.0 + 3.5
        };
        let t_secs = input
            .now
            .saturating_duration_since(input.shown_at)
            .as_secs_f32();
        if input.capture_ready {
            let pulse_t = (t_secs % 1.9) / 1.9;
            if pulse_t < 0.7 {
                let p = pulse_t / 0.7;
                let ring_r = 3.5 + p * 7.0;
                let ring_color = D2D1_COLOR_F {
                    a: palette.accent_soft.a * (1.0 - p),
                    ..palette.accent_soft
                };
                let ring_brush = d2d.target.CreateSolidColorBrush(&ring_color, None)?;
                let ring = D2D1_ELLIPSE {
                    point: Vector2::new(dot_x, row_cy),
                    radiusX: ring_r,
                    radiusY: ring_r,
                };
                d2d.target.FillEllipse(&ring, &ring_brush);
            }
            let dot = D2D1_ELLIPSE {
                point: Vector2::new(dot_x, row_cy),
                radiusX: 3.5,
                radiusY: 3.5,
            };
            d2d.target.FillEllipse(&dot, &accent_brush);
        } else {
            let arm_color = D2D1_COLOR_F {
                a: palette.muted.a * 0.45,
                ..palette.muted
            };
            let arm_brush = d2d.target.CreateSolidColorBrush(&arm_color, None)?;
            let dot = D2D1_ELLIPSE {
                point: Vector2::new(dot_x, row_cy),
                radiusX: 3.5,
                radiusY: 3.5,
            };
            d2d.target.FillEllipse(&dot, &arm_brush);
        }

        let total_wave_w = WAVE_BARS as f32 * 4.0 + (WAVE_BARS - 1) as f32 * 3.0;
        let center_bias = if input.rtl { 4.0 } else { -4.0 };
        let wave_x0 = card.left + (card.width() - total_wave_w) * 0.5 + center_bias;
        for i in 0..WAVE_BARS {
            let x = wave_x0 + i as f32 * 7.0;
            if input.capture_ready {
                let h = input.display_bars[i].clamp(3.0, 18.0);
                let bar = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x,
                        top: row_cy - h * 0.5,
                        right: x + 4.0,
                        bottom: row_cy + h * 0.5,
                    },
                    radiusX: 2.0,
                    radiusY: 2.0,
                };
                d2d.target.FillRoundedRectangle(&bar, &accent_brush);
            } else {
                let dist_from_edge = i.min(WAVE_BARS - 1 - i) as f32;
                let phase = ((t_secs - dist_from_edge * 0.075).rem_euclid(0.9)) / 0.9;
                let wave = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
                let h = 6.0 * lerp(0.55, 1.5, wave);
                let alpha = palette.muted.a * lerp(0.25, 0.70, wave) * 0.65;
                let arm_bar_color = D2D1_COLOR_F {
                    a: alpha,
                    ..palette.muted
                };
                let bar_brush = d2d.target.CreateSolidColorBrush(&arm_bar_color, None)?;
                let bar = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x,
                        top: row_cy - h * 0.5,
                        right: x + 4.0,
                        bottom: row_cy + h * 0.5,
                    },
                    radiusX: 2.0,
                    radiusY: 2.0,
                };
                d2d.target.FillRoundedRectangle(&bar, &bar_brush);
            }
        }

        if input.live_open {
            let secs = input
                .capture_ready_at
                .map(|t| input.now.saturating_duration_since(t).as_secs())
                .unwrap_or(0);
            let timer_text = format_elapsed(secs);
            let (cancel_cx, _) = cancel_button_center(card, input.control_row_top, input.rtl);
            let timer_w = 48.0;
            let (timer_left, timer_format) = if input.rtl {
                (
                    cancel_cx + CANCEL_DIAMETER * 0.5 + 10.0,
                    &d2d.timer_format_rtl,
                )
            } else {
                (
                    cancel_cx - CANCEL_DIAMETER * 0.5 - 10.0 - timer_w,
                    &d2d.timer_format_ltr,
                )
            };
            if let Ok(timer_layout) = create_single_line_layout(
                &d2d.dwrite,
                timer_format,
                &timer_text,
                timer_w,
                BASE_HEIGHT,
                false,
            ) {
                d2d.target.DrawTextLayout(
                    Vector2::new(timer_left, input.control_row_top),
                    &timer_layout,
                    &faint_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }

    if input.show_cancel {
        let (cx, cy) = cancel_button_center(card, input.control_row_top, input.rtl);
        let scale = if input.pressed_cancel {
            0.95
        } else if input.hover_cancel {
            1.05
        } else {
            1.0
        };
        let bg = if input.hover_cancel {
            &accent_soft_brush
        } else {
            &hair_brush
        };
        let fg = if input.hover_cancel {
            &text_brush
        } else {
            &muted_brush
        };
        let circle = D2D1_ELLIPSE {
            point: Vector2::new(cx, cy),
            radiusX: CANCEL_DIAMETER * 0.5 * scale,
            radiusY: CANCEL_DIAMETER * 0.5 * scale,
        };
        d2d.target.FillEllipse(&circle, bg);
        let arm = 3.2 * scale;
        d2d.target.DrawLine(
            Vector2::new(cx - arm, cy - arm),
            Vector2::new(cx + arm, cy + arm),
            fg,
            1.4,
            &d2d.round_stroke,
        );
        d2d.target.DrawLine(
            Vector2::new(cx + arm, cy - arm),
            Vector2::new(cx - arm, cy + arm),
            fg,
            1.4,
            &d2d.round_stroke,
        );
    }

    Ok(())
}

fn measure_single_line_width(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
) -> Option<f32> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let layout = dwrite
            .CreateTextLayout(&utf16, format, 2000.0, BASE_HEIGHT)
            .ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics).ok()?;
        Some(metrics.widthIncludingTrailingWhitespace)
    }
}

fn create_single_line_layout(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
    rtl: bool,
) -> windows::core::Result<IDWriteTextLayout> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let layout = dwrite.CreateTextLayout(&utf16, format, max_w, max_h)?;
        layout.SetReadingDirection(if rtl {
            DWRITE_READING_DIRECTION_RIGHT_TO_LEFT
        } else {
            DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
        })?;
        Ok(layout)
    }
}

fn create_multiline_layout(
    dwrite: &IDWriteFactory,
    format: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    rtl: bool,
) -> windows::core::Result<IDWriteTextLayout> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let layout = dwrite.CreateTextLayout(&utf16, format, max_w, 10_000.0)?;
        layout.SetReadingDirection(if rtl {
            DWRITE_READING_DIRECTION_RIGHT_TO_LEFT
        } else {
            DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
        })?;
        Ok(layout)
    }
}

fn layout_height(layout: &IDWriteTextLayout) -> Option<f32> {
    unsafe {
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics).ok()?;
        Some(metrics.height)
    }
}

unsafe fn draw_notice_badge(
    target: &ID2D1DCRenderTarget,
    badge_brush: &ID2D1SolidColorBrush,
    cutout_brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
) {
    let circle = D2D1_ELLIPSE {
        point: Vector2::new(cx, cy),
        radiusX: 7.5,
        radiusY: 7.5,
    };
    target.FillEllipse(&circle, badge_brush);
    let stem = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: cx - 0.9,
            top: cy - 4.2,
            right: cx + 0.9,
            bottom: cy + 0.8,
        },
        radiusX: 0.9,
        radiusY: 0.9,
    };
    target.FillRoundedRectangle(&stem, cutout_brush);
    let dot = D2D1_ELLIPSE {
        point: Vector2::new(cx, cy + 3.2),
        radiusX: 1.0,
        radiusY: 1.0,
    };
    target.FillEllipse(&dot, cutout_brush);
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_spinner(
    factory: &ID2D1Factory,
    target: &ID2D1DCRenderTarget,
    stroke: &ID2D1StrokeStyle,
    track_brush: &ID2D1SolidColorBrush,
    arc_brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    angle_deg: f32,
) -> windows::core::Result<()> {
    let r = 6.5f32;
    let ring = D2D1_ELLIPSE {
        point: Vector2::new(cx, cy),
        radiusX: r,
        radiusY: r,
    };
    target.DrawEllipse(&ring, track_brush, 2.0, None);

    let start_rad = (angle_deg - 90.0).to_radians();
    let end_rad = (angle_deg + 10.0).to_radians();
    let p0 = Vector2::new(cx + r * start_rad.cos(), cy + r * start_rad.sin());
    let p1 = Vector2::new(cx + r * end_rad.cos(), cy + r * end_rad.sin());

    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
    let arc = D2D1_ARC_SEGMENT {
        point: p1,
        size: D2D_SIZE_F {
            width: r,
            height: r,
        },
        rotationAngle: 0.0,
        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
        arcSize: D2D1_ARC_SIZE_SMALL,
    };
    sink.AddArc(&arc);
    sink.EndFigure(D2D1_FIGURE_END_OPEN);
    sink.Close()?;

    let geom: ID2D1Geometry = path.cast()?;
    target.DrawGeometry(&geom, arc_brush, 2.0, stroke);
    Ok(())
}

fn run_overlay_thread(app: AppHandle, sender: Arc<OverlaySender>) {
    let class_name = w!("HandyNativeRecordingOverlay");
    let hinstance: HINSTANCE = unsafe {
        match GetModuleHandleW(PCWSTR::null()) {
            Ok(module) => HINSTANCE(module.0),
            Err(err) => {
                error!("Native overlay GetModuleHandleW failed: {err}");
                return;
            }
        }
    };

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(overlay_wnd_proc),
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };

    unsafe {
        if RegisterClassExW(&wc) == 0 {
            let err = windows::core::Error::from_win32();
            debug!("Native overlay RegisterClassExW: {err}");
        }
    }

    let hwnd = unsafe {
        match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class_name,
            w!("Recording"),
            WS_POPUP,
            0,
            0,
            266,
            50,
            None,
            None,
            Some(hinstance),
            None,
        ) {
            Ok(h) => h,
            Err(err) => {
                error!("Failed to create native overlay window: {err}");
                return;
            }
        }
    };

    let mut state = Box::new(OverlayState::new(app, Arc::clone(&sender), hwnd));
    let state_ptr = state.as_mut() as *mut OverlayState;
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    sender.hwnd.store(hwnd.0 as isize, Ordering::Release);
    state.drain_commands();

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    sender.hwnd.store(0, Ordering::Release);
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState;
    let state = ptr.as_mut();

    match msg {
        WM_APP_CMD => {
            if let Some(s) = state {
                s.drain_commands();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == ANIM_TIMER_ID {
                if let Some(s) = state {
                    s.on_timer();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            if let Some(s) = state {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                return s.handle_nchittest(x, y);
            }
            LRESULT(HTTRANSPARENT as isize)
        }
        WM_MOUSEMOVE => {
            if let Some(s) = state {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                s.handle_mouse_move(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(s) = state {
                s.handle_mouse_leave();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(s) = state {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                s.handle_lbutton_down(x, y);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(s) = state {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                s.handle_lbutton_up(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(s) = state {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                s.handle_mouse_wheel(delta);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Some(s) = state {
                if s.handle_set_cursor() {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETTINGCHANGE => {
            if let Some(s) = state {
                if s.theme == Theme::System {
                    let dark = windows_apps_use_dark_theme();
                    if dark != s.is_dark {
                        s.is_dark = dark;
                        if s.visible {
                            s.render_and_present(Instant::now());
                        }
                    }
                }
                if lparam.0 != 0 {
                    let param = PCWSTR(lparam.0 as *const u16);
                    if param.to_string().is_ok_and(|p| p == "ImmersiveColorSet") {
                        let app = s.app.clone();
                        let _ = s.app.run_on_main_thread(move || {
                            crate::tray::refresh_tray_icon(&app);
                        });
                    }
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_bar_height_matches_frontend_formula() {
        assert!((wave_bar_height(0.0) - 3.0).abs() < 1e-4);
        assert!((wave_bar_height(1.0) - 18.0).abs() < 1e-4);
        assert!((wave_bar_height(2.0) - 18.0).abs() < 1e-4);
        assert!((wave_bar_height(-0.5) - 3.0).abs() < 1e-4);
        let mid = wave_bar_height(0.5);
        assert!(mid > 11.0 && mid < 13.0, "expected ~12.2, got {mid}");
    }

    #[test]
    fn smooth_levels_applies_exponential_smoothing() {
        let mut state = [0.0f32; 16];
        let first = smooth_levels(&mut state, &[1.0, 0.5]);
        assert!((first[0] - 0.3).abs() < 1e-5);
        assert!((first[1] - 0.15).abs() < 1e-5);
        assert_eq!(first[2], 0.0);

        let second = smooth_levels(&mut state, &[1.0, 0.0]);
        assert!((second[0] - 0.51).abs() < 1e-5);
        assert!((second[1] - 0.105).abs() < 1e-5);
    }

    #[test]
    fn card_rect_anchors_to_screen_edge_and_hit_tests_corners() {
        let bottom = compute_card_rect(400.0, 120.0, 184.0, 40.0, 20.0, OverlayPosition::Bottom);
        assert!((bottom.left - 108.0).abs() < 1e-4);
        assert!((bottom.bottom - 119.0).abs() < 1e-4);
        assert!((bottom.top - 79.0).abs() < 1e-4);
        assert!(bottom.contains(200.0, 99.0));
        assert!(!bottom.contains(10.0, 99.0));
        assert!(!bottom.contains(bottom.left + 1.0, bottom.top + 1.0));

        let top = compute_card_rect(400.0, 120.0, 184.0, 40.0, 20.0, OverlayPosition::Top);
        assert!((top.top - 1.0).abs() < 1e-4);
        assert!((top.bottom - 41.0).abs() < 1e-4);
    }

    #[test]
    fn cancel_button_hit_area_flips_for_rtl() {
        let card = compute_card_rect(266.0, 50.0, 172.0, 40.0, 20.0, OverlayPosition::Bottom);
        let ltr = cancel_button_center(card, card.top, false);
        let rtl = cancel_button_center(card, card.top, true);
        assert!(ltr.0 > card.left + card.width() * 0.5);
        assert!(rtl.0 < card.left + card.width() * 0.5);
        assert!(point_in_circle(ltr.0, ltr.1, ltr.0, ltr.1, 11.0));
        assert!(!point_in_circle(card.left, ltr.1, ltr.0, ltr.1, 11.0));
    }

    #[test]
    fn format_elapsed_matches_mm_ss() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(9), "0:09");
        assert_eq!(format_elapsed(65), "1:05");
        assert_eq!(format_elapsed(600), "10:00");
    }

    #[test]
    fn stream_display_text_prefers_notice_then_loading_then_transcript() {
        assert_eq!(
            build_stream_display_text("hello", "world", true, "Loading...", Some("Error detail")),
            "Error detail"
        );
        assert_eq!(
            build_stream_display_text("", "", true, "Loading...", None),
            "Loading..."
        );
        assert_eq!(
            build_stream_display_text("hello", "world", false, "Loading...", None),
            "hello world"
        );
        assert_eq!(
            build_stream_display_text("hello", "", false, "Loading...", None),
            "hello "
        );
        assert_eq!(
            build_stream_display_text("", "world", false, "Loading...", None),
            "world"
        );
    }

    #[test]
    fn tentative_utf16_range_accounts_for_space_and_surrogate_pairs() {
        assert_eq!(tentative_utf16_range("hello", ""), None);
        assert_eq!(
            tentative_utf16_range("", "world"),
            Some(DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: 5,
            })
        );
        assert_eq!(
            tentative_utf16_range("hi 🎙", "there"),
            Some(DWRITE_TEXT_RANGE {
                startPosition: 6,
                length: 5,
            })
        );
    }

    #[test]
    fn animated_value_interpolates_and_completes() {
        let t0 = Instant::now();
        let mut anim = AnimatedValue::fixed(100.0, t0);
        anim.set_target(200.0, Duration::from_millis(200), t0);
        let mid = anim.update(t0 + Duration::from_millis(100));
        assert!(
            mid > 150.0 && mid < 200.0,
            "ease-out cubic at 50% should exceed 150, got {mid}"
        );
        assert!(!anim.is_settled());
        let end = anim.update(t0 + Duration::from_millis(250));
        assert_eq!(end, 200.0);
        assert!(anim.is_settled());
    }

    #[test]
    fn rtl_locale_detection_handles_regions() {
        assert!(is_rtl_locale(Some("ar")));
        assert!(is_rtl_locale(Some("he-IL")));
        assert!(!is_rtl_locale(Some("en-US")));
        assert!(!is_rtl_locale(None));
    }
}
