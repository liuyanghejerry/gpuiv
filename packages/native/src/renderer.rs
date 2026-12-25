//! GPUIX retained renderer for napi desktop hosts and GPUI's browser platform.
//!
//! Mutation-based API: React's reconciler sends individual mutations
//! (createElement, appendChild, setStyle, etc.) instead of a full JSON tree.
//! Rust maintains a RetainedTree and rebuilds GPUI elements from it each frame.
//!
//! Desktop lifecycle:
//!   const renderer = new GpuixRenderer(eventCallback)
//!   renderer.init({ title: 'My App', width: 800, height: 600 })
//!   renderer.applyBatch(json)             // one atomic Vue commit
//!   startFrameLoop(renderer)              // macOS wakes on vsync; Win/Linux polls UI thread
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
use futures::{channel::mpsc, StreamExt as _};
use gpui::AppContext as _;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use napi::bindgen_prelude::*;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use napi_derive::napi;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen::JsCast as _;

use crate::accessibility::{apply_a11y_click, apply_accessibility};
use crate::custom_elements::{CustomElementRegistry, CustomRenderContext};
use crate::element_tree::EventPayload;
use crate::retained_tree::{RetainedTree, StyleTable};
use crate::style::StyleDesc;
use crate::text::{selectable_text, selection_frame_reset, SharedSelection};
use crate::theme::Theme;

/// The Window menu items act on the focused window, and the root element is the
/// only place in GPUIX that has one. `crate::app_menu` owns everything else.
#[cfg(target_os = "macos")]
fn with_window_menu_actions(root: gpui::Div) -> gpui::Div {
    use crate::app_menu::{CloseWindow, MinimizeWindow, ZoomWindow};
    use gpui::prelude::*;

    root.on_action(|_: &MinimizeWindow, window, _cx| window.minimize_window())
        .on_action(|_: &ZoomWindow, window, _cx| window.zoom_window())
        .on_action(|_: &CloseWindow, window, _cx| window.remove_window())
}

#[cfg(not(target_os = "macos"))]
fn with_window_menu_actions(root: gpui::Div) -> gpui::Div {
    root
}

/// Parse a CSS font-weight value (string or number) into a GPUI FontWeight.
/// Accepts named keywords ("bold", "semibold"), numeric strings ("700"),
/// and raw numbers (700). Falls back to 400 (normal) for unrecognized values.
pub(crate) fn parse_font_weight(value: &crate::style::FontWeightValue) -> gpui::FontWeight {
    match value {
        crate::style::FontWeightValue::Num(n) => gpui::FontWeight((*n as f32).clamp(1.0, 1000.0)),
        crate::style::FontWeightValue::Str(s) => {
            let lower = s.trim().to_ascii_lowercase();
            match lower.as_str() {
                "100" | "thin" => gpui::FontWeight(100.0),
                "200" | "extralight" | "extra-light" => gpui::FontWeight(200.0),
                "300" | "light" => gpui::FontWeight(300.0),
                "400" | "normal" => gpui::FontWeight(400.0),
                "500" | "medium" => gpui::FontWeight(500.0),
                "600" | "semibold" | "semi-bold" => gpui::FontWeight(600.0),
                "700" | "bold" => gpui::FontWeight(700.0),
                "800" | "extrabold" | "extra-bold" => gpui::FontWeight(800.0),
                "900" | "black" => gpui::FontWeight(900.0),
                _ => lower
                    .parse::<f32>()
                    .map(|n| gpui::FontWeight(n.clamp(1.0, 1000.0)))
                    .unwrap_or(gpui::FontWeight(400.0)),
            }
        }
    }
}

/// Abstracted event callback shared by desktop, browser, and test renderers.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub type EventCallback = Arc<dyn Fn(EventPayload) + Send + Sync>;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub type EventCallback = Rc<dyn Fn(EventPayload)>;

/// Validate and convert a JS number (f64) to a u64 element ID.
/// JS numbers are f64 — lossless for integers up to 2^53.
fn raw_dimension_u32(value: f64, label: &str) -> std::result::Result<u32, String> {
    if !value.is_finite() || value <= 0.0 || value.fract() != 0.0 || value > u32::MAX as f64 {
        return Err(format!("Image {label} must be a positive integer, got {value}"));
    }
    Ok(value as u32)
}

pub(crate) fn dimension_u32(value: f64, label: &str) -> Result<u32> {
    raw_dimension_u32(value, label).map_err(Error::from_reason)
}

fn raw_element_id(id: f64) -> std::result::Result<u64, String> {
    if !id.is_finite() || id < 0.0 || id.fract() != 0.0 || id > 9_007_199_254_740_991.0 {
        return Err(format!("Invalid element id: {id}"));
    }
    Ok(id as u64)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn to_element_id(id: f64) -> Result<u64> {
    raw_element_id(id).map_err(Error::from_reason)
}

/// Normalize the JS `[x, y, w, h]` dirty rect of a canvas upload. `None`
/// (or anything malformed) means "the whole canvas".
pub(crate) fn parse_dirty_rect(dirty: Option<Vec<f64>>) -> Option<(u32, u32, u32, u32)> {
    let values = dirty?;
    if values.len() != 4 {
        return None;
    }
    let [x, y, w, h] = [values[0], values[1], values[2], values[3]];
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    if w < 0.0 || h < 0.0 {
        return None;
    }
    Some((x as u32, y as u32, w as u32, h as u32))
}

thread_local! {
    #[cfg(target_os = "macos")]
    static MAC_PLATFORM: RefCell<Option<Rc<gpui_macos::MacPlatform>>> = const { RefCell::new(None) };
    #[cfg(target_os = "macos")]
    static GPUI_APP: RefCell<Option<gpui::ApplicationHandle>> = const { RefCell::new(None) };
    #[cfg(target_os = "macos")]
    static GPUI_WINDOW: RefCell<Option<gpui::WindowHandle<GpuixView>>> = const { RefCell::new(None) };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    static WEB_APP: RefCell<Option<gpui::ApplicationHandle>> = const { RefCell::new(None) };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    static WEB_WINDOW: RefCell<Option<gpui::WindowHandle<GpuixView>>> = const { RefCell::new(None) };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    static PENDING_DEBUG_OVERLAY: RefCell<Option<gpui::DebugFrameOverlayMode>> =
        const { RefCell::new(None) };
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    static PENDING_FOCUS_ELEMENT: RefCell<Option<u64>> = const { RefCell::new(None) };
}

const SELECTION_SCROLL_TICK_MS: u64 = 24;

/// The JS handler for URLs the platform asks the app to open. gpui only
/// takes URL-open observers on `Application` (pre-run), so init registers a
/// Rust observer on every platform and this process-wide slot is what it
/// fires; `onOpenUrls` arms it from JS at any time. Preserve startup batches
/// until JS registers, including deliveries during `run_embedded`.
static OPEN_URLS_CALLBACK: Mutex<crate::open_urls::OpenUrls> =
    Mutex::new(crate::open_urls::OpenUrls::new());

fn emit_open_urls(urls: Vec<String>) {
    OPEN_URLS_CALLBACK.lock().unwrap().emit(urls);
}

/// The window's frame on screen as reported to JS: logical points, origin at
/// the main display's top-left.
#[napi(object)]
pub struct WindowBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

pub(crate) fn window_bounds_js(bounds: gpui::Bounds<gpui::Pixels>) -> WindowBounds {
    WindowBounds {
        x: f64::from(f32::from(bounds.origin.x)),
        y: f64::from(f32::from(bounds.origin.y)),
        width: f64::from(f32::from(bounds.size.width)),
        height: f64::from(f32::from(bounds.size.height)),
    }
}

pub(crate) fn window_resize_size(width: f64, height: f64) -> Result<gpui::Size<gpui::Pixels>> {
    let width_px = width as f32;
    let height_px = height as f32;
    if !width_px.is_finite() || width_px <= 0.0 || !height_px.is_finite() || height_px <= 0.0 {
        return Err(Error::from_reason(
            "resizeWindow width and height must be positive, finite numbers representable as GPUI pixels",
        ));
    }
    Ok(gpui::size(gpui::px(width_px), gpui::px(height_px)))
}

/// A saved opening position, when the window options carry a complete one.
/// A half-present pair is ignored — a position with one coordinate missing
/// is a bug in whatever saved it, and opening half-centered would be worse
/// than opening centered.
pub(crate) fn requested_window_origin(
    x: Option<f64>,
    y: Option<f64>,
) -> Option<gpui::Point<gpui::Pixels>> {
    match (x, y) {
        (Some(x), Some(y)) => Some(gpui::point(gpui::px(x as f32), gpui::px(y as f32))),
        _ => None,
    }
}
const SELECTION_SCROLL_EDGE_PX: f32 = 36.0;
const SELECTION_SCROLL_MAX_STEP_PX: f32 = 24.0;

/// Signed list scroll step for a pointer near a viewport edge.
fn selection_scroll_step(
    bounds: gpui::Bounds<gpui::Pixels>,
    position: gpui::Point<gpui::Pixels>,
) -> f32 {
    let height = f32::from(bounds.size.height);
    if height <= 0.0 {
        return 0.0;
    }
    let edge = SELECTION_SCROLL_EDGE_PX.min(height / 6.0);
    if edge <= 0.0 {
        return 0.0;
    }
    let y = f32::from(position.y);
    let top = f32::from(bounds.top());
    let bottom = f32::from(bounds.bottom());
    let scaled = |penetration: f32| {
        let progress = (penetration / edge).clamp(0.0, 1.0);
        SELECTION_SCROLL_MAX_STEP_PX * progress * progress
    };
    if y < top + edge {
        -scaled(top + edge - y)
    } else if y > bottom - edge {
        scaled(y - (bottom - edge))
    } else {
        0.0
    }
}

/// Queue a virtual-list scroll for the next `GpuixView::render`. `offset_in_item` may be
/// negative: gpui then anchors the viewport top above the item, which is what
/// keeps a row pixel-stable while unmeasured rows are spliced in above it.
pub(crate) fn queue_virtual_list_scroll(
    pending: &mut HashMap<u64, gpui::ListOffset>,
    id: u64,
    index: usize,
    offset_in_item: f32,
) {
    pending.insert(
        id,
        gpui::ListOffset {
            item_ix: index,
            offset_in_item: gpui::px(offset_in_item),
        },
    );
}

fn parse_debug_frame_overlay_mode_str(
    mode: &str,
) -> std::result::Result<gpui::DebugFrameOverlayMode, String> {
    match mode {
        "hidden" => Ok(gpui::DebugFrameOverlayMode::Hidden),
        "minimal" => Ok(gpui::DebugFrameOverlayMode::Minimal),
        "full" => Ok(gpui::DebugFrameOverlayMode::Full),
        other => Err(format!(
            "Unknown debug frame overlay mode {other:?}. Use hidden, minimal, or full."
        )),
    }
}

#[cfg(test)]
mod selection_scroll_tests {
    use super::*;

    #[test]
    fn selection_scroll_ramps_at_viewport_edges() {
        let bounds = gpui::Bounds::new(
            gpui::point(gpui::px(10.0), gpui::px(20.0)),
            gpui::size(gpui::px(300.0), gpui::px(200.0)),
        );
        assert_eq!(
            selection_scroll_step(bounds, gpui::point(gpui::px(20.0), gpui::px(120.0))),
            0.0
        );
        assert!(
            selection_scroll_step(bounds, gpui::point(gpui::px(20.0), gpui::px(20.0))) < 0.0
        );
        assert!(
            selection_scroll_step(bounds, gpui::point(gpui::px(20.0), gpui::px(220.0))) > 0.0
        );
        assert!(
            selection_scroll_step(bounds, gpui::point(gpui::px(20.0), gpui::px(220.0)))
                > selection_scroll_step(bounds, gpui::point(gpui::px(20.0), gpui::px(200.0)))
        );
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn parse_debug_frame_overlay_mode(mode: &str) -> Result<gpui::DebugFrameOverlayMode> {
    parse_debug_frame_overlay_mode_str(mode).map_err(Error::from_reason)
}

pub(crate) fn debug_frame_overlay_mode_name(mode: gpui::DebugFrameOverlayMode) -> &'static str {
    match mode {
        gpui::DebugFrameOverlayMode::Hidden => "hidden",
        gpui::DebugFrameOverlayMode::Minimal => "minimal",
        gpui::DebugFrameOverlayMode::Full => "full",
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn debug_frame_overlay_stats_js(
    stats: gpui::DebugFrameOverlayStats,
) -> DebugFrameOverlayStats {
    DebugFrameOverlayStats {
        current_ms: stats.current_ms.map(|ms| ms as f64),
        p90_ms: stats.p90_ms.map(|ms| ms as f64),
        p99_ms: stats.p99_ms.map(|ms| ms as f64),
        max_ms: stats.max_ms.map(|ms| ms as f64),
        frames: stats.frames as f64,
        samples: stats.samples as f64,
    }
}

/// Draw and present one frame now so paint-recorded state is current when the
/// caller reads it. Default snapshot reads never take this path.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn render_window_now<C: gpui::AppContext>(
    window: gpui::AnyWindowHandle,
    cx: &mut C,
) -> anyhow::Result<()> {
    window.update(cx, |_root, window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        window.present_cached_frame();
    })
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn recv_ui_response<T>(receiver: std::sync::mpsc::Receiver<T>, operation: &str) -> Result<T> {
    match receiver.recv_timeout(Duration::from_secs(2)) {
        Ok(response) => Ok(response),
        Err(RecvTimeoutError::Timeout) => Err(Error::from_reason(format!(
            "Timed out after 2 seconds waiting for {operation}"
        ))),
        Err(RecvTimeoutError::Disconnected) => Err(Error::from_reason(format!(
            "The GPUI UI thread stopped during {operation}"
        ))),
    }
}

/// Whether the process's single GPUI UI thread was ever started, and the
/// channel every renderer sends its commands through. One GPUI application
/// owns the platform event loop per process; the first renderer spawns the
/// thread, later renderers open their windows through the same channel.
/// `RUNNING` is never reset: after the last window closes the process is on
/// its way out.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
static UI_THREAD_COMMANDS: std::sync::OnceLock<mpsc::UnboundedSender<UiCommand>> =
    std::sync::OnceLock::new();
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
static UI_THREAD_RUNNING: AtomicBool = AtomicBool::new(false);
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
static NEXT_WINDOW_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn next_window_id() -> u64 {
    NEXT_WINDOW_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(target_os = "macos")]
/// Open one `GpuixView` window on `cx` and arm its close veto. Shared by the
/// first window (inside `run_embedded`) and later windows opened on the
/// already-running application.
fn open_gpuix_window(
    cx: &mut gpui::App,
    window_options: &WindowOptions,
    width: f64,
    height: f64,
    activate: bool,
    tree: &Arc<Mutex<RetainedTree>>,
    callback: &Option<EventCallback>,
    title: &str,
    selection: &SharedSelection,
    canvas_surfaces: &crate::canvas::CanvasStore,
) -> Result<gpui::WindowHandle<GpuixView>> {
    let size = gpui::size(gpui::px(width as f32), gpui::px(height as f32));
    // A saved x/y pair restores the last position; anything else opens
    // centered.
    let bounds = match requested_window_origin(window_options.x, window_options.y) {
        Some(origin) => gpui::Bounds { origin, size },
        None => gpui::Bounds::centered(None, size, cx),
    };

    let window_handle = cx
        .open_window(
            to_gpui_window_options(window_options, bounds),
            |_window, cx| {
                cx.new(|_| {
                    GpuixView::new(
                        tree.clone(),
                        callback.clone(),
                        title.to_string(),
                        selection.clone(),
                        canvas_surfaces.clone(),
                    )
                })
            },
        )
        .map_err(|error| Error::from_reason(format!("Failed to open the GPUI window: {error}")))?;

    // The close veto reads live view state at close time, so arming later
    // (setWindowObservers) needs no re-register. A weak handle: a strong one
    // would leak the view entity at process exit (GPUI asserts on leaked
    // handles).
    if let Err(error) = window_handle.update(cx, |_view, window, cx| {
        let entity = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            let Some(entity) = entity.upgrade() else {
                return true;
            };
            let mut allow = true;
            let _ = entity.update(cx, |view, _cx| {
                if view.window_should_close {
                    emit_event_full(
                        &view.event_callback,
                        view.window_key_event_id,
                        "windowShouldClose",
                        |_| {},
                    );
                    allow = false;
                }
            });
            allow
        });
    }) {
        log::error!("Failed to install the close interceptor: {error:#}");
    }
    // `focus: false` must also skip `cx.activate`: the window flag only
    // decides key status inside the app, activation is what steals focus.
    if activate {
        cx.activate(true);
    }
    Ok(window_handle)
}

#[cfg(target_os = "macos")]
impl GpuixRenderer {
    /// Open this renderer's window on the already-running GPUI application.
    /// The app, its menu bar, and its URL observers belong to the process and
    /// stay with the first renderer; only the window is new.
    fn open_window_macos(&self, options: WindowOptions) -> Result<()> {
        let width = options.width.unwrap_or(800.0);
        let height = options.height.unwrap_or(600.0);
        let title = options.title.clone().unwrap_or_else(|| "GPUIX".to_string());
        let activate = options.focus.unwrap_or(true);
        let tree = self.tree.clone();
        let callback = self.event_callback_for_view();
        let selection = self.selection.clone();
        let canvas_surfaces = self.canvas_surfaces.clone();

        let handle = GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                open_gpuix_window(
                    cx,
                    &options,
                    width,
                    height,
                    activate,
                    &tree,
                    &callback,
                    &title,
                    &selection,
                    &canvas_surfaces,
                )
            })
        })?;

        *self.window.lock().unwrap() = Some(handle);
        *self.initialized.lock().unwrap() = true;
        self.event_callback.lock().unwrap().take();
        Ok(())
    }

    fn window_handle(&self) -> Result<gpui::WindowHandle<GpuixView>> {
        self.window
            .lock()
            .unwrap()
            .ok_or_else(|| Error::from_reason("GPUI window is not initialized"))
    }

    fn update_window<R>(
        &self,
        update: impl FnOnce(&mut GpuixView, &mut gpui::Window, &mut gpui::Context<GpuixView>) -> R,
    ) -> Result<R> {
        let window = self.window_handle()?;

        GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                window
                    .update(cx, update)
                    .map_err(|error| Error::from_reason(error.to_string()))
            })
        })
    }

    // Input handlers can update GpuixView, so dispatch without leasing the root view.
    fn update_window_without_view<R>(
        &self,
        update: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> R,
    ) -> Result<R> {
        let window = self.window_handle()?;

        GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                gpui::AnyWindowHandle::from(window)
                    .update(cx, move |_view, window, cx| update(window, cx))
                    .map_err(|error| Error::from_reason(error.to_string()))
            })
        })
    }

    fn invalidate_window(&self) -> Result<()> {
        /* Mark the tree dirty; the frame loop's `tick()` draws once per tick.
         * Drawing synchronously here meant one full build+layout+paint per
         * `applyBatch` — with live components flushing ~130 batches/s (spinners,
         * bounds polls, streamed text) that saturates the main thread, and while
         * scrolling (largest mounted tree) it drops frames. `cx.notify()` alone
         * is not enough: gpui flushes that as an effect and draws inside the
         * same `finish_update` call. Windows/Linux already send an async
         * `UiCommand::Invalidate`; this brings macOS in line. Paths needing
         * same-frame feedback (selection drag, IME) still call
         * `window.refresh()` themselves. */
        self.repaint_dirty.store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
enum MouseInput {
    Click {
        x: f64,
        y: f64,
        button: u32,
        modifiers: gpui::Modifiers,
    },
    Down {
        x: f64,
        y: f64,
        button: u32,
        modifiers: gpui::Modifiers,
    },
    Up {
        x: f64,
        y: f64,
        button: u32,
        modifiers: gpui::Modifiers,
    },
    Move {
        x: f64,
        y: f64,
        pressed_button: Option<u32>,
        modifiers: gpui::Modifiers,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: gpui::Modifiers,
    },
    Pinch {
        x: f64,
        y: f64,
        delta: f64,
        phase: gpui::TouchPhase,
        modifiers: gpui::Modifiers,
    },
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
enum KeyInput {
    Keystrokes(String),
    Down { keystroke: String, is_held: bool },
    Up(String),
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
enum ClockControl {
    Pause,
    Set(f64),
    FastForward(f64),
    Resume,
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
/// One window's worth of state for a window the UI thread opens on request.
struct OpenWindowRequest {
    id: u64,
    options: WindowOptions,
    activate: bool,
    tree: Arc<Mutex<RetainedTree>>,
    callback: Option<EventCallback>,
    selection: SharedSelection,
    canvas_surfaces: crate::canvas::CanvasStore,
    painted_frame: crate::automation::SharedPaintedFrame,
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
enum UiCommand {
    /// Open one more window on the UI thread.
    OpenWindow {
        request: OpenWindowRequest,
        response: SyncSender<std::result::Result<(), String>>,
    },
    /// One command addressed to one window of this process.
    ForWindow {
        id: u64,
        command: WindowCommand,
    },
    OpenUrl(String),
    WriteClipboardImage {
        png: Vec<u8>,
    },
    ReadClipboardImage {
        response: SyncSender<Option<Vec<u8>>>,
    },
    WriteClipboardText {
        text: String,
    },
    ReadClipboardText {
        response: SyncSender<Option<String>>,
    },
    PromptForPaths {
        options: PathPromptOptionsDesc,
        callback: ThreadsafeFunction<PathPromptOutcome>,
    },
    PromptForNewPath {
        directory: String,
        suggested_name: Option<String>,
        callback: ThreadsafeFunction<NewPathPromptOutcome>,
    },
    SetAppIdentity {
        identifier: String,
        name: String,
    },
    ShowSystemNotification(gpui::SystemNotification),
    DismissSystemNotification(String),
    SetSystemNotificationResponseCallback {
        callback: ThreadsafeFunction<crate::notifications::SystemNotificationResponseJs>,
    },
    RegisterUrlScheme {
        scheme: String,
        callback: ThreadsafeFunction<()>,
    },
    SetTray {
        request: crate::tray::TrayRequest,
        callback: ThreadsafeFunction<()>,
    },
    SetTrayMenu {
        request: crate::tray::TrayMenuRequest,
        callback: ThreadsafeFunction<()>,
    },
    ClearTray {
        callback: ThreadsafeFunction<()>,
    },
    RegisterGlobalShortcut {
        request: crate::hotkeys::HotkeyRequest,
        on_trigger: Option<ThreadsafeFunction<()>>,
        callback: ThreadsafeFunction<()>,
    },
    UnregisterGlobalShortcut {
        accelerator: String,
        callback: ThreadsafeFunction<()>,
    },
    AddFonts {
        fonts: Vec<std::borrow::Cow<'static, [u8]>>,
        response: SyncSender<std::result::Result<(), String>>,
    },
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
/// A command that one particular window executes.
enum WindowCommand {
    Invalidate,
    ActivateWindow,
    SetWindowTitle(String),
    FocusNext,
    FocusPrevious,
    GetFocusedElementId {
        response: SyncSender<Option<u64>>,
    },
    FocusNextWithin(u64),
    FocusPreviousWithin(u64),
    SetWindowKeyEvents {
        key_down: bool,
        key_up: bool,
        event_id: u64,
    },
    SetWindowObservers {
        should_close: bool,
        reopen: bool,
        event_id: u64,
    },
    SetWindowSelectionChange {
        enabled: bool,
        event_id: u64,
    },
    CloseWindow,
    GetWindowSize {
        response: SyncSender<WindowSize>,
    },
    SetDebugFrameOverlay(gpui::DebugFrameOverlayMode),
    CycleDebugFrameOverlay {
        response: SyncSender<String>,
    },
    GetDebugFrameOverlay {
        response: SyncSender<String>,
    },
    GetDebugFrameOverlayStats {
        response: SyncSender<DebugFrameOverlayStats>,
    },
    ResetDebugFrameOverlayStats,
    ScrollTo {
        id: u64,
        x: f32,
        y: f32,
    },
    ScrollIntoView {
        id: u64,
    },
    SetImagePixels {
        id: u64,
        width: u32,
        height: u32,
        bytes: Vec<u8>,
        format: crate::custom_elements::img::PixelFormat,
        response: SyncSender<std::result::Result<(), String>>,
    },
    SetImage {
        id: u64,
        bytes: Vec<u8>,
        response: SyncSender<std::result::Result<(), String>>,
    },
    ScrollToItem {
        id: u64,
        index: usize,
        offset: f32,
    },
    GetScrollOffset {
        id: u64,
        response: SyncSender<Option<[f64; 2]>>,
    },
    GetListScrollTop {
        id: u64,
        response: SyncSender<Option<[f64; 3]>>,
    },
    GetVirtualListGeometry {
        id: u64,
        index: usize,
        response: SyncSender<Option<Vec<f64>>>,
    },
    RenderNow {
        response: SyncSender<()>,
    },
    GetInputTextOffset {
        id: u64,
        x: f32,
        y: f32,
        response: SyncSender<std::result::Result<Option<usize>, String>>,
    },
    GetInputTextHit {
        ids: Vec<u64>,
        x: f32,
        y: f32,
        response: SyncSender<Option<(u64, usize)>>,
    },
    ScrollInputCaretIntoView(u64),
    FocusElement(u64),
    SetPointerCapture(u64),
    ReleasePointerCapture,
    ControlClock {
        control: ClockControl,
        response: SyncSender<f64>,
    },
    DispatchMouse {
        input: MouseInput,
        response: SyncSender<std::result::Result<(), String>>,
    },
    DispatchKey {
        input: KeyInput,
        response: SyncSender<std::result::Result<(), String>>,
    },
    Blur,
    ToggleFullscreen,
    MinimizeWindow,
    ZoomWindow,
    ResizeWindow(gpui::Size<gpui::Pixels>),
    IsFullscreen {
        response: SyncSender<bool>,
    },
    GetWindowBounds {
        response: SyncSender<WindowBounds>,
    },
}

/// GPUI drains `on_next_frame` callbacks before drawing the requested frame.
/// An automation query must observe one complete paint between its request
/// and reply, rather than combine the current retained tree with old bounds.
/// Both callbacks use GPUI's public scheduler, which wakes idle frame sources.
#[cfg(test)]
fn after_requested_paint(
    window: &gpui::Window,
    callback: impl FnOnce(&mut gpui::Window, &mut gpui::App) + 'static,
) {
    window.on_next_frame(move |window, _cx| window.on_next_frame(callback));
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn refresh_ui_window(
    window: gpui::WindowHandle<GpuixView>,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    window.update(cx, |_view, window, cx| {
        cx.notify();
        window.refresh();
    })
}

/// File dialogs answer through a oneshot channel only after the user closes
/// them, so the napi call must not block on the answer. Await it on a
/// background thread and hand the outcome to the JS callback from there.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn resolve_path_prompt(
    cx: &gpui::App,
    receiver: futures::channel::oneshot::Receiver<anyhow::Result<Option<Vec<std::path::PathBuf>>>>,
    callback: ThreadsafeFunction<PathPromptOutcome>,
) {
    cx.background_executor()
        .spawn(async move {
            let outcome = match receiver.await {
                Ok(Ok(paths)) => Ok(PathPromptOutcome {
                    paths: paths.map(|paths| {
                        paths
                            .iter()
                            .map(|path| path.to_string_lossy().into_owned())
                            .collect()
                    }),
                }),
                Ok(Err(error)) => Err(Error::from_reason(format!("{error:#}"))),
                Err(_) => Err(Error::from_reason(
                    "the file dialog was closed without an answer",
                )),
            };
            callback.call(outcome, ThreadsafeFunctionCallMode::NonBlocking);
        })
        .detach();
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn resolve_new_path_prompt(
    cx: &gpui::App,
    receiver: futures::channel::oneshot::Receiver<anyhow::Result<Option<std::path::PathBuf>>>,
    callback: ThreadsafeFunction<NewPathPromptOutcome>,
) {
    cx.background_executor()
        .spawn(async move {
            let outcome = match receiver.await {
                Ok(Ok(path)) => Ok(NewPathPromptOutcome {
                    path: path.map(|path| path.to_string_lossy().into_owned()),
                }),
                Ok(Err(error)) => Err(Error::from_reason(format!("{error:#}"))),
                Err(_) => Err(Error::from_reason(
                    "the file dialog was closed without an answer",
                )),
            };
            callback.call(outcome, ThreadsafeFunctionCallMode::NonBlocking);
        })
        .detach();
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
async fn run_ui_commands(
    mut commands: mpsc::UnboundedReceiver<UiCommand>,
    first_window_id: u64,
    first_window: gpui::WindowHandle<GpuixView>,
    cx: &mut gpui::AsyncApp,
) {
    // Every window the UI thread owns, keyed by the id its renderer assigned.
    let mut windows: HashMap<u64, gpui::WindowHandle<GpuixView>> =
        HashMap::from([(first_window_id, first_window)]);
    while let Some(command) = commands.next().await {
        // App-level commands (clipboard, notifications, dialogs, tray) borrow
        // the first window as their handle into the app; any live window works
        // and the first one outlives the others by construction.
        let window = first_window;
        let result = match command {
            UiCommand::ForWindow { id, command } => {
                let closing = matches!(command, WindowCommand::CloseWindow);
                match windows.get(&id) {
                    Some(window) => {
                        let result = run_window_command(*window, command, cx);
                        // remove_window detaches the handle; drop it so later
                        // commands fail fast instead of updating a dead window.
                        if closing {
                            windows.remove(&id);
                        }
                        result
                    }
                    None => Err(anyhow::anyhow!("window {id} is closed")),
                }
            }
            UiCommand::OpenWindow { request, response } => {
                let opened = open_threaded_window(&mut windows, request, cx);
                response
                    .send(opened.map_err(|error| format!("{error:#}")))
                    .ok();
                Ok(())
            }
            UiCommand::OpenUrl(url) => window.update(cx, move |_view, _window, cx| {
                cx.open_url(&url);
            }),
            UiCommand::WriteClipboardImage { png } => {
                window.update(cx, move |_view, _window, cx| {
                    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
                    cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
                })
            }
            UiCommand::ReadClipboardImage { response } => {
                window.update(cx, move |_view, _window, cx| {
                    let png = cx.read_from_clipboard().and_then(|item| {
                        item.entries.into_iter().find_map(|entry| match entry {
                            gpui::ClipboardEntry::Image(image) => Some(image.bytes),
                            _ => None,
                        })
                    });
                    response.send(png);
                })
            }
            UiCommand::WriteClipboardText { text } => {
                window.update(cx, move |_view, _window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                })
            }
            UiCommand::ReadClipboardText { response } => {
                window.update(cx, move |_view, _window, cx| {
                    let text = cx
                        .read_from_clipboard()
                        .and_then(|item| item.text());
                    response.send(text);
                })
            }
            UiCommand::PromptForPaths { options, callback } => window.update(cx, move |_view, _window, cx| {
                let receiver = cx.prompt_for_paths(options.to_gpui());
                resolve_path_prompt(cx, receiver, callback);
            }),
            UiCommand::PromptForNewPath {
                directory,
                suggested_name,
                callback,
            } => window.update(cx, move |_view, _window, cx| {
                let receiver =
                    cx.prompt_for_new_path(std::path::Path::new(&directory), suggested_name.as_deref());
                resolve_new_path_prompt(cx, receiver, callback);
            }),
            UiCommand::SetAppIdentity { identifier, name } => {
                window.update(cx, move |_view, _window, cx| {
                    cx.set_app_identity(&identifier, &name);
                })
            }
            UiCommand::ShowSystemNotification(notification) => {
                window.update(cx, move |_view, _window, cx| {
                    cx.show_system_notification(notification);
                })
            }
            UiCommand::DismissSystemNotification(tag) => {
                window.update(cx, move |_view, _window, cx| {
                    cx.dismiss_system_notification(&tag);
                })
            }
            UiCommand::SetSystemNotificationResponseCallback { callback } => {
                window.update(cx, move |_view, _window, cx| {
                    cx.on_system_notification_response(move |response, _cx| {
                        callback.call(
                            Ok(crate::notifications::SystemNotificationResponseJs::from(
                                response,
                            )),
                            ThreadsafeFunctionCallMode::NonBlocking,
                        );
                    });
                })
            }
            UiCommand::RegisterUrlScheme { scheme, callback } => {
                window.update(cx, move |_view, _window, cx| {
                    // GPUI's Windows/Linux ports return `unimplemented` for
                    // the claim; registration is per-user OS state our own
                    // code writes (url_scheme.rs — same keys/entries the
                    // packager's `register` installs). Delivery stays with
                    // GPUI's `on_open_urls`, which both ports implement.
                    let registration = cx.background_spawn(async move {
                        crate::url_scheme::register(&scheme)
                            .map_err(Error::from_reason)
                    });
                    // `Context::spawn` hands the owning view's weak entity
                    // alongside the async app; the registration needs neither.
                    cx.spawn(async move |_view, _cx| {
                        let result = registration.await;
                        callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
                    })
                    .detach();
                })
            }
            UiCommand::SetTray { request, callback } => {
                window.update(cx, move |_view, _window, _cx| {
                    // Main thread (the UI loop) is where the tray lives on
                    // both platforms; the work is small and synchronous.
                    let result = crate::tray::set(request)
                        .map_err(napi::Error::from_reason);
                    callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
                })
            }
            UiCommand::SetTrayMenu { request, callback } => {
                window.update(cx, move |_view, _window, _cx| {
                    let result = crate::tray::set_menu(request)
                        .map_err(napi::Error::from_reason);
                    callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
                })
            }
            UiCommand::ClearTray { callback } => {
                window.update(cx, move |_view, _window, _cx| {
                    crate::tray::clear();
                    callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
                })
            }
            UiCommand::RegisterGlobalShortcut { request, on_trigger, callback } => {
                window.update(cx, move |_view, _window, _cx| {
                    let result =
                        crate::hotkeys::set(request, on_trigger).map_err(napi::Error::from_reason);
                    callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
                })
            }
            UiCommand::UnregisterGlobalShortcut { accelerator, callback } => {
                window.update(cx, move |_view, _window, _cx| {
                    crate::hotkeys::clear(&accelerator);
                    callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
                })
            }
            UiCommand::AddFonts { fonts, response } => {
                let added = cx.update(|cx| {
                    cx.text_system()
                        .add_fonts(fonts)
                        .map_err(|error| format!("{error:#}"))
                });
                response.send(added).ok();
                refresh_ui_window(window, cx)
            }
        };
        if let Err(error) = result {
            // The last window can close mid-command; logging `window not found`
            // for every later command is noise, and the loop must stop anyway.
            if cx.update(|cx| cx.windows().is_empty()) {
                break;
            }
            log::error!("Failed to handle GPUI UI command: {error:#}");
        }
    }
    cx.update(|cx| cx.quit());
}

/// Run one window-scoped command against its window.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn run_window_command(
    window: gpui::WindowHandle<GpuixView>,
    command: WindowCommand,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    match command {
        WindowCommand::Invalidate => refresh_ui_window(window, cx),
        WindowCommand::ActivateWindow => window.update(cx, |_view, window, cx| {
            cx.activate(true);
            window.activate_window();
        }),
        WindowCommand::GetWindowSize { response } => {
            window.update(cx, move |_view, window, _cx| {
                let size = window.viewport_size();
                response
                    .send(WindowSize {
                        width: f32::from(size.width) as f64,
                        height: f32::from(size.height) as f64,
                    })
                    .ok();
            })
        }
        WindowCommand::SetWindowTitle(title) => window.update(cx, move |view, window, cx| {
            view.window_title = title;
            cx.notify();
            window.refresh();
        }),
        WindowCommand::SetDebugFrameOverlay(mode) => {
            window.update(cx, move |_view, window, _cx| {
                window.set_debug_frame_overlay_mode(mode);
            })
        }
        WindowCommand::CycleDebugFrameOverlay { response } => {
            window.update(cx, move |_view, window, _cx| {
                window.cycle_debug_frame_overlay_mode();
                response
                    .send(
                        debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).into(),
                    )
                    .ok();
            })
        }
        WindowCommand::GetDebugFrameOverlay { response } => {
            window.update(cx, move |_view, window, _cx| {
                response
                    .send(
                        debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).into(),
                    )
                    .ok();
            })
        }
        WindowCommand::GetDebugFrameOverlayStats { response } => {
            window.update(cx, move |_view, window, _cx| {
                response
                    .send(debug_frame_overlay_stats_js(
                        window.debug_frame_overlay_stats(),
                    ))
                    .ok();
            })
        }
        WindowCommand::ResetDebugFrameOverlayStats => window.update(cx, |_view, window, _cx| {
            window.reset_debug_frame_overlay_stats();
        }),
        WindowCommand::ScrollTo { id, x, y } => {
            window.update(cx, move |view, _window, _cx| {
                view.apply_scroll_to(id, x, y);
            });
            refresh_ui_window(window, cx)
        }
        WindowCommand::ScrollToItem { id, index, offset } => {
            window.update(cx, move |view, _window, _cx| {
                view.apply_scroll_to_item(id, index, offset);
            });
            refresh_ui_window(window, cx)
        }
        WindowCommand::ScrollIntoView { id } => window.update(cx, |view, window, cx| {
            if view.scroll_element_into_view(id) {
                cx.notify();
                window.refresh();
            }
        }),
        WindowCommand::SetImagePixels {
            id,
            width,
            height,
            bytes,
            format,
            response,
        } => window.update(cx, move |view, window, cx| {
            response
                .send(view.set_image_pixels(id, width, height, bytes, format, window, cx))
                .ok();
        }),
        WindowCommand::SetImage { id, bytes, response } => {
            window.update(cx, move |view, window, cx| {
                response
                    .send(view.set_encoded_image(id, bytes, window, cx))
                    .ok();
            })
        }
        WindowCommand::GetScrollOffset { id, response } => {
            window.update(cx, move |view, _window, _cx| {
                response.send(view.scroll_offset(id)).ok();
            })
        }
        WindowCommand::GetListScrollTop { id, response } => {
            window.update(cx, move |view, _window, _cx| {
                response.send(view.virtual_list_scroll_top(id)).ok();
            })
        }
        WindowCommand::GetVirtualListGeometry { id, index, response } => {
            window.update(cx, move |view, _window, _cx| {
                response.send(view.virtual_list_geometry(id, index)).ok();
            })
        }
        WindowCommand::RenderNow { response } => {
            render_window_now(window.into(), cx).map(|()| {
                response.send(()).ok();
            })
        }
        WindowCommand::GetInputTextOffset { id, x, y, response } => {
            window.update(cx, move |view, _window, cx| {
                let result = view
                    .custom_registry
                    .editor_entity(id)
                    .ok_or_else(|| format!("element {id} is not a text editor"))
                    .map(|entity| entity.read(cx).utf16_index_for_window_point(x, y));
                response.send(result).ok();
            })
        }
        WindowCommand::GetInputTextHit {
            ids,
            x,
            y,
            response,
        } => window.update(cx, move |view, _window, cx| {
            response.send(view.input_text_hit(&ids, x, y, cx)).ok();
        }),
        WindowCommand::ScrollInputCaretIntoView(id) => {
            window.update(cx, move |view, window, cx| {
                view.scroll_input_caret_into_view(id, cx);
                cx.notify();
                window.refresh();
            })
        }
        WindowCommand::FocusElement(id) => window.update(cx, move |view, window, cx| {
            view.request_focus(id, window, cx);
            window.refresh();
        }),
        WindowCommand::SetPointerCapture(id) => window.update(cx, move |view, _window, cx| {
            view.pointer_capture_target = Some(id);
            cx.notify();
        }),
        WindowCommand::ReleasePointerCapture => window
            .update(cx, move |view, window, cx| {
                view.pointer_capture_target = None;
                window.release_pointer();
                cx.notify();
            }),
        WindowCommand::ControlClock { control, response } => {
            window.update(cx, move |view, _window, cx| {
                let now_ms = match control {
                    ClockControl::Pause => view.clock.pause(),
                    ClockControl::Set(now_ms) => view.clock.set_ms(now_ms),
                    ClockControl::FastForward(delta_ms) => view.clock.fast_forward_ms(delta_ms),
                    ClockControl::Resume => view.clock.resume(),
                };
                cx.notify();
                response.send(now_ms).ok();
            })
        }
        WindowCommand::DispatchMouse { input, response } => {
            // Mouse handlers can update GpuixView during dispatch; entering
            // through AnyWindowHandle avoids holding the root view lease
            // while they run, which would abort the process.
            let result =
                gpui::AnyWindowHandle::from(window).update(cx, move |_view, window, cx| {
                    match input {
                        MouseInput::Click {
                            x,
                            y,
                            button,
                            modifiers,
                        } => {
                            crate::automation::dispatch_click(
                                window, cx, x, y, button, modifiers,
                            );
                        }
                        MouseInput::Down {
                            x,
                            y,
                            button,
                            modifiers,
                        } => {
                            crate::automation::dispatch_mouse_down(
                                window, cx, x, y, button, modifiers,
                            );
                        }
                        MouseInput::Up {
                            x,
                            y,
                            button,
                            modifiers,
                        } => {
                            crate::automation::dispatch_mouse_up(
                                window, cx, x, y, button, modifiers,
                            );
                        }
                        MouseInput::Move {
                            x,
                            y,
                            pressed_button,
                            modifiers,
                        } => {
                            crate::automation::dispatch_mouse_move(
                                window,
                                cx,
                                x,
                                y,
                                pressed_button,
                                modifiers,
                            );
                        }
                        MouseInput::Wheel {
                            x,
                            y,
                            delta_x,
                            delta_y,
                            modifiers,
                        } => {
                            crate::automation::dispatch_scroll_wheel(
                                window, cx, x, y, delta_x, delta_y, modifiers,
                            );
                        }
                        MouseInput::Pinch {
                            x,
                            y,
                            delta,
                            phase,
                            modifiers,
                        } => {
                            crate::automation::dispatch_pinch(
                                window, cx, x, y, delta, phase, modifiers,
                            );
                        }
                    }
                });
            response
                .send(
                    result
                        .as_ref()
                        .map(|_| ())
                        .map_err(|error| format!("{error:#}")),
                )
                .ok();
            result
        }
        WindowCommand::DispatchKey { input, response } => {
            let result = gpui::AnyWindowHandle::from(window)
                .update(cx, move |_view, window, cx| match input {
                    KeyInput::Keystrokes(keystrokes) => {
                        crate::automation::dispatch_keystrokes(window, cx, &keystrokes)
                    }
                    KeyInput::Down { keystroke, is_held } => {
                        crate::automation::dispatch_key_down(window, cx, &keystroke, is_held)
                    }
                    KeyInput::Up(keystroke) => {
                        crate::automation::dispatch_key_up(window, cx, &keystroke)
                    }
                })
                .and_then(|result| result.map_err(anyhow::Error::msg));
            response
                .send(
                    result
                        .as_ref()
                        .map(|_| ())
                        .map_err(|error| format!("{error:#}")),
                )
                .ok();
            result
        }
        WindowCommand::FocusNext => window.update(cx, |_view, window, cx| window.focus_next(cx)),
        WindowCommand::FocusPrevious => {
            window.update(cx, |_view, window, cx| window.focus_prev(cx))
        }
        WindowCommand::GetFocusedElementId { response } => {
            window.update(cx, |view, window, _cx| {
                response.send(view.focused_element_id(window)).ok();
            })
        }
        WindowCommand::FocusNextWithin(id) => window.update(cx, |view, window, cx| {
            view.focus_next_within(id, window, cx);
            cx.notify();
            window.refresh();
        }),
        WindowCommand::FocusPreviousWithin(id) => window.update(cx, |view, window, cx| {
            view.focus_previous_within(id, window, cx);
            cx.notify();
            window.refresh();
        }),
        WindowCommand::SetWindowKeyEvents {
            key_down,
            key_up,
            event_id,
        } => window.update(cx, move |view, window, cx| {
            view.window_key_down = key_down;
            view.window_key_up = key_up;
            view.window_key_event_id = event_id;
            cx.notify();
            window.refresh();
        }),
        WindowCommand::SetWindowObservers {
            should_close,
            reopen,
            event_id,
        } => window.update(cx, move |view, window, cx| {
            view.window_should_close = should_close;
            view.app_reopen = reopen;
            view.window_key_event_id = event_id;
            cx.notify();
            window.refresh();
        }),
        WindowCommand::SetWindowSelectionChange { enabled, event_id } => {
            window.update(cx, move |view, window, cx| {
                view.set_selection_change_listener(enabled, event_id);
                cx.notify();
                window.refresh();
            })
        }
        WindowCommand::CloseWindow => {
            window.update(cx, |_view, window, _cx| window.remove_window())
        }
        WindowCommand::Blur => window.update(cx, |_view, window, _cx| window.blur()),
        WindowCommand::ToggleFullscreen => {
            window.update(cx, |_view, window, _cx| window.toggle_fullscreen())
        }
        WindowCommand::MinimizeWindow => {
            window.update(cx, |_view, window, _cx| window.minimize_window())
        }
        WindowCommand::ZoomWindow => {
            window.update(cx, |_view, window, _cx| window.zoom_window())
        }
        WindowCommand::ResizeWindow(size) => {
            window.update(cx, |_view, window, _cx| window.resize(size))
        }
        WindowCommand::IsFullscreen { response } => window.update(cx, move |_view, window, _cx| {
            response.send(window.is_fullscreen());
        }),
        WindowCommand::GetWindowBounds { response } => {
            window.update(cx, move |_view, window, _cx| {
                response.send(window_bounds_js(window.bounds()));
            })
        }
    }
}

/// Open the window an `OpenWindow` request describes on the UI thread.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn open_threaded_window(
    windows: &mut HashMap<u64, gpui::WindowHandle<GpuixView>>,
    request: OpenWindowRequest,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<()> {
    let title = request
        .options
        .title
        .clone()
        .unwrap_or_else(|| "GPUIX".to_string());
    let width = request.options.width.unwrap_or(800.0);
    let height = request.options.height.unwrap_or(600.0);
    let activate = request.activate;
    let window = cx.update(|cx| {
        let size = gpui::size(gpui::px(width as f32), gpui::px(height as f32));
        // A layer-shell surface is positioned by the compositor from its
        // anchor, so it opens at the origin; a saved x/y pair restores the
        // last position; a normal window is centered.
        let bounds = if request.options.layer_shell.is_some() {
            gpui::Bounds {
                origin: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                size,
            }
        } else if let Some(origin) = requested_window_origin(request.options.x, request.options.y)
        {
            gpui::Bounds { origin, size }
        } else {
            gpui::Bounds::centered(None, size, cx)
        };
        cx.open_window(
            to_gpui_window_options(&request.options, bounds),
            |_window, cx| {
                cx.new(|_| {
                    let mut view = GpuixView::new(
                        request.tree.clone(),
                        request.callback.clone(),
                        title,
                        request.selection.clone(),
                        request.canvas_surfaces.clone(),
                    );
                    view.painted_frame = Some(request.painted_frame.clone());
                    view
                })
            },
        )
    })?;
    if activate {
        cx.update(|cx| cx.activate(true));
    }
    windows.insert(request.id, window);
    Ok(())
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_string())
}

/// The main GPUI renderer exposed to Node.js.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[napi]
pub struct GpuixRenderer {
    event_callback: Mutex<Option<Arc<ThreadsafeFunction<EventPayload>>>>,
    tree: Arc<Mutex<RetainedTree>>,
    initialized: Arc<Mutex<bool>>,
    /// Shared with GpuixView so napi methods can read the live selection
    /// without an App context. Paint and napi calls can use different threads.
    selection: SharedSelection,
    /// Uploaded `<canvas>` pixel buffers, shared with `GpuixView`.
    canvas_surfaces: crate::canvas::CanvasStore,
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    ui_commands: Mutex<Option<mpsc::UnboundedSender<UiCommand>>>,
    /// The id this renderer's window is known by on the UI thread. Assigned
    /// in `init`, before the window opens.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    window_id: Mutex<u64>,
    /// Last completed frame, published by this renderer's UI-thread view.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    painted_frame: crate::automation::SharedPaintedFrame,
    /// This renderer's own window. App-level callbacks (`appReopen`) address
    /// the process's first window through the `GPUI_WINDOW` thread-local
    /// instead; this handle is what the napi methods talk to.
    #[cfg(target_os = "macos")]
    window: Mutex<Option<gpui::WindowHandle<GpuixView>>>,
    /// Set by `invalidate_window`, consumed by `tick`: one coalesced draw per
    /// tick for everything `applyBatch` marked dirty.
    #[cfg(target_os = "macos")]
    repaint_dirty: std::sync::atomic::AtomicBool,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[napi]
impl GpuixRenderer {
    fn event_callback_for_view(&self) -> Option<EventCallback> {
        self.event_callback.lock().unwrap().clone().map(|tsf| {
            Arc::new(move |payload: EventPayload| {
                tsf.call(Ok(payload), ThreadsafeFunctionCallMode::NonBlocking);
            }) as EventCallback
        })
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn send_ui_command(&self, command: UiCommand) -> Result<()> {
        self.ui_commands
            .lock()
            .unwrap()
            .as_ref()
            .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?
            .unbounded_send(command)
            .map_err(|_| Error::from_reason("The GPUI UI thread is not running"))
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn send_window_command(&self, command: WindowCommand) -> Result<()> {
        self.send_ui_command(UiCommand::ForWindow {
            id: *self.window_id.lock().unwrap(),
            command,
        })
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn dispatch_mouse_input(&self, input: MouseInput) -> Result<()> {
        let (response_sender, response_receiver) = sync_channel(1);
        self.send_window_command(WindowCommand::DispatchMouse {
            input,
            response: response_sender,
        })?;
        recv_ui_response(response_receiver, "the GPUI UI command")?.map_err(Error::from_reason)
    }

    /// Draw a frame now for a read whose caller requested fresh paint state.
    fn render_now(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window_without_view(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.present_cached_frame();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::RenderNow { response })?;
            return recv_ui_response(receiver, "the forced render");
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    fn automation_bounds(&self) -> Result<HashMap<u64, crate::automation::ElementBounds>> {
        #[cfg(target_os = "macos")]
        return self.update_window(|view, _window, _cx| view.paint_state.all_bounds());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return Ok(self.painted_frame.all_bounds());

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    fn element_bounds(&self, id: u64) -> Result<Option<crate::automation::ElementBounds>> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, _cx| view.paint_state.get_bounds(id));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return Ok(self.painted_frame.bounds(id));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = id;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    fn elements_at(&self, x: f64, y: f64) -> Result<Vec<u64>> {
        let bounds = self.automation_bounds()?;
        let tree = self.tree.lock().unwrap();
        Ok(tree.elements_at(x, y, &|id| bounds.get(&id).copied()))
    }

    fn input_text_offset(&self, id: u64, x: f32, y: f32) -> Result<Option<usize>> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, cx| {
            let entity = view
                .custom_registry
                .editor_entity(id)
                .ok_or_else(|| Error::from_reason(format!("element {id} is not a text editor")))?;
            Ok(entity.read(cx).utf16_index_for_window_point(x, y))
        })?;

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetInputTextOffset { id, x, y, response })?;
            return recv_ui_response(receiver, "the input text offset query")?
                .map_err(Error::from_reason);
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (id, x, y);
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    fn input_text_hit(&self, ids: Vec<u64>, x: f32, y: f32) -> Result<Option<(u64, usize)>> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, cx| view.input_text_hit(&ids, x, y, cx));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetInputTextHit {
                ids,
                x,
                y,
                response,
            })?;
            return recv_ui_response(receiver, "the input text hit query");
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (ids, x, y);
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn control_clock(&self, control: ClockControl) -> Result<f64> {
        let (response, receiver) = sync_channel(1);
        self.send_window_command(WindowCommand::ControlClock { control, response })?;
        recv_ui_response(receiver, "the automation clock command")
    }

    fn request_invalidate(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.invalidate_window();

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::Invalidate);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    #[napi(constructor)]
    pub fn new(event_callback: Option<ThreadsafeFunction<EventPayload>>) -> Self {
        let _ = env_logger::try_init();
        // Syntect's first highlight loads and compiles the full two-face
        // grammar set (hundreds of ms on slow machines). Initialize here,
        // before the first paint can race a background thread for the
        // OnceLock and stall inside a frame budget.
        crate::syntax::warmup();
        Self {
            event_callback: Mutex::new(event_callback.map(Arc::new)),
            tree: Arc::new(Mutex::new(RetainedTree::new())),
            initialized: Arc::new(Mutex::new(false)),
            selection: SharedSelection::default(),
            canvas_surfaces: crate::canvas::CanvasStore::default(),
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
            ui_commands: Mutex::new(None),
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
            window_id: Mutex::new(0),
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
            painted_frame: crate::automation::SharedPaintedFrame::default(),
            #[cfg(target_os = "macos")]
            window: Mutex::new(None),
            #[cfg(target_os = "macos")]
            repaint_dirty: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Initialize GPUI using the native event-loop architecture for this OS.
    #[napi]
    pub fn init(&self, options: Option<WindowOptions>) -> Result<()> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = options;
            return Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ));
        }

        #[cfg(target_os = "macos")]
        return self.init_macos(options);

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.init_threaded(options);
    }

    #[cfg(target_os = "macos")]
    fn init_macos(&self, options: Option<WindowOptions>) -> Result<()> {
        let options = options.unwrap_or_default();

        {
            let initialized = self.initialized.lock().unwrap();
            if *initialized {
                return Err(Error::from_reason("Renderer is already initialized"));
            }
        }
        if MAC_PLATFORM.with(|platform| platform.borrow().is_some()) {
            // The application already runs: this is a second renderer, which
            // means a second window on the existing app.
            return self.open_window_macos(options);
        }

        let width = options.width.unwrap_or(800.0);
        let height = options.height.unwrap_or(600.0);
        let title = options.title.clone().unwrap_or_else(|| "GPUIX".to_string());
        let window_options = options.clone();
        let app_name = window_options
            .app_name
            .clone()
            .unwrap_or_else(|| title.clone());
        // `focus: false` must also skip `cx.activate`: the window flag only
        // decides key status inside the app, activation is what steals focus.
        let activate = options.focus.unwrap_or(true);
        let platform = Rc::new(gpui_macos::MacPlatform::new_embedded());

        let tree = self.tree.clone();
        let callback = self.event_callback_for_view();

        let selection = self.selection.clone();
        let canvas_surfaces = self.canvas_surfaces.clone();
        let opened_window = Rc::new(RefCell::new(None));
        let startup_error = Rc::new(RefCell::new(None));
        let opened_window_for_app = opened_window.clone();
        let startup_error_for_app = startup_error.clone();
        // bun/node is not a .app. A Dock icon with no window cannot relaunch.
        // Last window close quits AppKit; tick() returns false and JS exits.
        let app = gpui::Application::with_platform(platform.clone())
            .with_quit_mode(gpui::QuitMode::LastWindowClosed);
        // A Dock-icon relaunch of a running process lands here (macOS
        // applicationShouldHandleReopen). Without a handler nothing happens;
        // with `appReopen` observed, JS decides (focus the window, open a
        // document, …).
        app.on_reopen(|cx: &mut gpui::App| {
            GPUI_WINDOW.with(|stored| {
                if let Some(handle) = stored.borrow().as_ref() {
                    let _ = handle.update(cx, |view, _window, _cx| {
                        if view.app_reopen {
                            emit_event_full(
                                &view.event_callback,
                                view.window_key_event_id,
                                "appReopen",
                                |_| {},
                            );
                        }
                    });
                }
            });
        });
        // Deep links and friends. Registered before run for the same reason
        // as on_reopen above; the JS handler is armed later via `onOpenUrls`.
        app.on_open_urls(emit_open_urls);
        let app_handle = app.run_embedded(move |cx: &mut gpui::App| {
            crate::custom_elements::input::init(cx);
            crate::custom_elements::img::init(cx);
            // After the other bindings: `set_menus` reads key equivalents out of
            // the keymap, so every binding must exist before it runs.
            #[cfg(target_os = "macos")]
            crate::app_menu::init(&app_name, cx);

            match open_gpuix_window(
                cx,
                &window_options,
                width,
                height,
                activate,
                &tree,
                &callback,
                &title,
                &selection,
                &canvas_surfaces,
            ) {
                Ok(window_handle) => {
                    *opened_window_for_app.borrow_mut() = Some(window_handle);
                }
                Err(error) => {
                    *startup_error_for_app.borrow_mut() = Some(error.to_string());
                }
            }
        });

        let startup_result = match startup_error.borrow_mut().take() {
            Some(error) => Err(Error::from_reason(format!(
                "Failed to open the GPUI window: {error}"
            ))),
            None => opened_window
                .borrow_mut()
                .take()
                .ok_or_else(|| Error::from_reason("GPUI did not open the application window")),
        };
        let window_handle = match startup_result {
            Ok(window_handle) => window_handle,
            Err(error) => {
                app_handle.update(|cx| cx.quit());
                if platform.pump_events() {
                    MAC_PLATFORM.with(|stored| {
                        *stored.borrow_mut() = Some(platform.clone());
                    });
                }
                return Err(error);
            }
        };

        MAC_PLATFORM.with(|stored| {
            *stored.borrow_mut() = Some(platform);
        });
        GPUI_APP.with(|a| {
            *a.borrow_mut() = Some(app_handle);
        });
        // The first renderer's window is the process's main window: it is
        // what app-level callbacks (appReopen) address.
        GPUI_WINDOW.with(|stored| {
            if stored.borrow().is_none() {
                *stored.borrow_mut() = Some(window_handle);
            }
        });
        *self.window.lock().unwrap() = Some(window_handle);

        *self.initialized.lock().unwrap() = true;
        self.event_callback.lock().unwrap().take();
        Ok(())
    }

    // GPUI declares PerMonitorV2 only in the host exe manifest (zed#8936).
    // A napi .node is loaded by node.exe/bun.exe, so that manifest never applies.
    // Call on gpuix-ui only, before WindowsPlatform::new. Never on the Node thread:
    // the V2 fallback is SetThreadDpiAwarenessContext, which would change bun itself.
    #[cfg(target_os = "windows")]
    fn enable_per_monitor_dpi() {
        use windows::Win32::UI::HiDpi::{
            AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext,
            SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };

        unsafe {
            let current = GetThreadDpiAwarenessContext();
            if AreDpiAwarenessContextsEqual(current, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .as_bool()
            {
                return;
            }
            if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() {
                return;
            }
            if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE).is_ok() {
                return;
            }
            // Process awareness is already locked (node/bun manifest). This thread has no HWND yet.
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn init_threaded(&self, options: Option<WindowOptions>) -> Result<()> {
        let options = options.unwrap_or_default();
        if *self.initialized.lock().unwrap() {
            return Err(Error::from_reason("Renderer is already initialized"));
        }
        let window_id = next_window_id();
        // The UI thread already runs: this is a second renderer, opening its
        // window on the process's existing GPUI application.
        if let Some(sender) = UI_THREAD_COMMANDS.get() {
            return self.open_window_threaded(options, window_id, sender.clone());
        }

        let width = options.width.unwrap_or(800.0);
        let height = options.height.unwrap_or(600.0);
        let title = options.title.clone().unwrap_or_else(|| "GPUIX".to_string());
        // `focus: false` must also skip `cx.activate`: the window flag only
        // decides key status inside the app, activation is what steals focus.
        let activate = options.focus.unwrap_or(true);
        let window_options = options.clone();
        let tree = self.tree.clone();
        let selection = self.selection.clone();
        let canvas_surfaces = self.canvas_surfaces.clone();
        let painted_frame = self.painted_frame.clone();
        let callback = self.event_callback_for_view();
        let (command_sender, command_receiver) = mpsc::unbounded();
        let (startup_sender, startup_receiver) = sync_channel(1);
        let exit_startup_sender = startup_sender.clone();

        std::thread::Builder::new()
            .name("gpuix-ui".to_string())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                Self::enable_per_monitor_dpi();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // Default is already LastWindowClosed on Windows/Linux.
                    // Set it anyway so a GPUI default change cannot leave bun
                    // running after the last window closes, as on macOS.
                    let application = gpui_platform::application()
                        .with_quit_mode(gpui::QuitMode::LastWindowClosed);
                    // Deep links and friends: registered before run, armed
                    // from JS later via `onOpenUrls` (same slot as macOS).
                    application.on_open_urls(emit_open_urls);
                    application.run(move |cx| {
                            crate::custom_elements::input::init(cx);
                            crate::custom_elements::img::init(cx);
                            let size = gpui::size(gpui::px(width as f32), gpui::px(height as f32));
                            // A layer-shell surface is positioned by the compositor from its
                            // anchor, so it opens at the origin; a saved x/y pair restores the
                            // last position; a normal window is centered.
                            let bounds = if window_options.layer_shell.is_some() {
                                gpui::Bounds {
                                    origin: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                                    size,
                                }
                            } else if let Some(origin) =
                                requested_window_origin(window_options.x, window_options.y)
                            {
                                gpui::Bounds { origin, size }
                            } else {
                                gpui::Bounds::centered(None, size, cx)
                            };
                            let window = match cx.open_window(
                                to_gpui_window_options(&window_options, bounds),
                                |_window, cx| {
                                    cx.new(|_| {
                                        let mut view = GpuixView::new(
                                            tree,
                                            callback,
                                            title,
                                            selection,
                                            canvas_surfaces,
                                        );
                                        view.painted_frame = Some(painted_frame);
                                        view
                                    })
                                },
                            ) {
                                Ok(window) => window,
                                Err(error) => {
                                    startup_sender
                                        .send(Err(format!("Failed to open the GPUI window: {error}")))
                                        .ok();
                                    cx.quit();
                                    return;
                                }
                            };

                            cx.spawn(async move |cx| {
                                run_ui_commands(command_receiver, window_id, window, cx).await;
                            })
                            .detach();
                            if activate {
                                cx.activate(true);
                            }
                            UI_THREAD_RUNNING.store(true, Ordering::Release);
                            startup_sender.send(Ok(())).ok();
                        });
                }));
                UI_THREAD_RUNNING.store(false, Ordering::Release);

                let error = match result {
                    Ok(()) => {
                        "The GPUI event loop exited before initialization completed".to_string()
                    }
                    Err(payload) => format!(
                        "The GPUI UI thread panicked during initialization: {}",
                        panic_message(payload)
                    ),
                };
                exit_startup_sender.try_send(Err(error)).ok();
            })
            .map_err(|error| {
                Error::from_reason(format!("Failed to spawn the GPUI UI thread: {error}"))
            })?;

        startup_receiver
            .recv()
            .map_err(|_| Error::from_reason("The GPUI UI thread stopped during initialization"))?
            .map_err(Error::from_reason)?;

        let _ = UI_THREAD_COMMANDS.set(command_sender.clone());
        *self.ui_commands.lock().unwrap() = Some(command_sender);
        *self.window_id.lock().unwrap() = window_id;
        *self.initialized.lock().unwrap() = true;
        self.event_callback.lock().unwrap().take();
        Ok(())
    }

    /// Open this renderer's window on the already-running UI thread through
    /// the shared command channel; the app, its URL observers and its quit
    /// mode belong to the process and stay with the first renderer.
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn open_window_threaded(
        &self,
        options: WindowOptions,
        window_id: u64,
        sender: mpsc::UnboundedSender<UiCommand>,
    ) -> Result<()> {
        let (response, receiver) = sync_channel(1);
        sender
            .unbounded_send(UiCommand::OpenWindow {
                request: OpenWindowRequest {
                    id: window_id,
                    activate: options.focus.unwrap_or(true),
                    options,
                    tree: self.tree.clone(),
                    callback: self.event_callback_for_view(),
                    selection: self.selection.clone(),
                    canvas_surfaces: self.canvas_surfaces.clone(),
                    painted_frame: self.painted_frame.clone(),
                },
                response,
            })
            .map_err(|_| Error::from_reason("The GPUI UI thread is not running"))?;
        recv_ui_response(receiver, "the window open command")?.map_err(Error::from_reason)?;
        *self.ui_commands.lock().unwrap() = Some(sender);
        *self.window_id.lock().unwrap() = window_id;
        *self.initialized.lock().unwrap() = true;
        self.event_callback.lock().unwrap().take();
        Ok(())
    }

    /// Apply a batch of mutations in a single FFI call.
    ///
    /// Accepts a JSON array of mutation tuples. Each tuple is an array where
    /// the first element is the operation name (string) and remaining elements
    /// are the arguments:
    ///
    ///   ["createElement",    id, "type"]
    ///   ["destroyElement",   id]
    ///   ["appendChild",      parentId, childId]
    ///   ["insertBefore",     parentId, childId, beforeId]
    ///   ["setStyle",         id, { ...style }]
    ///   ["setText",          id, "content"]
    ///   ["setEventListener", id, "eventType", true|false]
    ///   ["setRoot",          id]
    ///   ["setCustomProp",    id, "key", value]
    ///
    /// Returns accumulated destroyed IDs from all destroyElement ops.
    /// Acquires the tree mutex ONCE for the entire batch.
    #[napi]
    pub fn apply_batch(&self, json: String) -> Result<Vec<f64>> {
        let mut tree = self.tree.lock().unwrap();
        let destroyed =
            apply_batch_to_tree(&mut tree, json.as_bytes()).map_err(Error::from_reason)?;
        let dirty = tree.take_dirty();
        drop(tree);
        self.canvas_surfaces.remove_destroyed(&destroyed);
        // A re-render that changed nothing sends a batch of identical resends.
        // Waking the window for it makes it rebuild and diff the whole element
        // tree to draw the frame it already has.
        if dirty {
            self.request_invalidate()?;
        }
        Ok(destroyed)
    }

    // ── Fonts ────────────────────────────────────────────────────────

    /// Register raw font bytes with GPUI's text system on the thread that
    /// owns the App, then repaint so later frames can use the new family.
    ///
    /// Load fonts right after `init()`, before any batch paints text in the
    /// family: GPUI caches a failed family lookup, so text that already fell
    /// back to a system font keeps the fallback even after the font arrives.
    fn add_fonts(&self, fonts: Vec<std::borrow::Cow<'static, [u8]>>) -> Result<()> {
        for font in &fonts {
            check_font(font).map_err(Error::from_reason)?;
        }
        #[cfg(target_os = "macos")]
        {
            GPUI_APP.with(|app| {
                let app = app.borrow();
                let app = app
                    .as_ref()
                    .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
                app.update(|cx| {
                    cx.text_system()
                        .add_fonts(fonts)
                        .map_err(|error| Error::from_reason(format!("{error:#}")))
                })
            })?;
            return self.request_invalidate();
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_ui_command(UiCommand::AddFonts { fonts, response })?;
            return recv_ui_response(receiver, "the font loading command")?
                .map_err(Error::from_reason);
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = fonts;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Register a `.ttf`/`.otf` font file so `fontFamily` can reference the
    /// family name it declares. Call right after `init()`, before text in
    /// that family is first painted (see `add_fonts`).
    #[napi]
    pub fn load_font(&self, path: String) -> Result<()> {
        let bytes = std::fs::read(&path).map_err(|error| {
            Error::from_reason(format!("Failed to read font file {path:?}: {error}"))
        })?;
        self.add_fonts(vec![std::borrow::Cow::Owned(bytes)])
    }

    /// Register a font from raw `.ttf`/`.otf` bytes, like `loadFont` but for
    /// fonts bundled into the JS bundle or fetched over the network.
    #[napi]
    pub fn load_font_bytes(&self, data: Buffer) -> Result<()> {
        self.add_fonts(vec![std::borrow::Cow::Owned(data.to_vec())])
    }

    // ── <canvas> pixel bridge ─────────────────────────────────────────

    /// Upload a full RGBA pixel buffer for a `<canvas>` element and repaint.
    ///
    /// Deliberately outside `applyBatch`: a canvas repaint moves megabytes of
    /// pixels, and the batch JSON would escape and re-parse every byte. JS
    /// keeps its own copy as the source of truth; this store only feeds the
    /// GPU paint and `readCanvasPixels`. The optional `dirty` rect —
    /// `[x, y, w, h]` in buffer pixels — restricts the GPU upload to the
    /// tiles it intersects; omit it to replace the whole canvas.
    #[napi]
    pub fn upload_canvas_pixels(
        &self,
        element_id: f64,
        width: f64,
        height: f64,
        pixels: Uint8Array,
        dirty: Option<Vec<f64>>,
    ) -> Result<()> {
        let id = to_element_id(element_id)?;
        let rect = parse_dirty_rect(dirty);
        self.canvas_surfaces
            .upload_region(id, width as u32, height as u32, &pixels, rect)
            .map_err(Error::from_reason)?;
        drop(pixels);
        self.request_invalidate()
    }

    /// Upload a `<canvas>` element's pixels straight from its 2D context
    /// core — Rust to Rust, no byte round-trip through JS — and repaint.
    /// The core materializes its pending display list as part of the
    /// handoff, splicing only the dirty region into the store's mirror, so
    /// one call per flush is the whole upload path and its cost tracks the
    /// dirty area, not the canvas size. A flush with nothing pending skips
    /// the repaint.
    #[napi]
    pub fn upload_canvas_from_context(
        &self,
        element_id: f64,
        ctx: &crate::canvas2d::context::GpuixCanvas2DCore,
    ) -> Result<()> {
        let id = to_element_id(element_id)?;
        if self.canvas_surfaces.upload_from_core(id, ctx).map_err(Error::from_reason)? {
            self.request_invalidate()
        } else {
            Ok(())
        }
    }

    /// Read back the last uploaded buffer, converted back to RGBA.
    #[napi]
    pub fn read_canvas_pixels(&self, element_id: f64) -> Result<Option<Buffer>> {
        let id = to_element_id(element_id)?;
        Ok(self.canvas_surfaces.read(id).map(Buffer::from))
    }

    /// The last uploaded canvas buffer encoded as a PNG byte stream, or
    /// null before the first upload. This is the `toDataURL`/`toBlob`
    /// export path; encoding runs here, on the JS thread.
    #[napi]
    pub fn canvas_to_png(&self, element_id: f64) -> Result<Option<Buffer>> {
        let id = to_element_id(element_id)?;
        match self.canvas_surfaces.to_png(id) {
            Some(png) => Ok(Some(Buffer::from(
                png.map_err(|error| Error::from_reason(format!("PNG encode failed: {error}")))?,
            ))),
            None => Ok(None),
        }
    }

    /// Arm gpui pointer capture on the element from its next press on, like
    /// `setPointerCapture` requested before the press: move and up keep
    /// targeting the element after the pointer leaves its bounds. Capture
    /// releases on mouse up, when the element stops painting, or through
    /// `releasePointerCapture`.
    #[napi]
    pub fn set_pointer_capture(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(|view, _window, cx| {
            view.pointer_capture_target = Some(id);
            cx.notify();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            self.send_window_command(WindowCommand::SetPointerCapture(id))?;
            self.request_invalidate()
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = id;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    /// Release any active pointer capture now, like HTML
    /// `releasePointerCapture`.
    #[napi]
    pub fn release_pointer_capture(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|view, window, cx| {
            view.pointer_capture_target = None;
            window.release_pointer();
            cx.notify();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            self.send_window_command(WindowCommand::ReleasePointerCapture)
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    // ── Frame loop ───────────────────────────────────────────────────

    /// Pump the native event loop. Returns false after the last window closes.
    #[napi]
    pub fn tick(&self) -> Result<bool> {
        let initialized = *self.initialized.lock().unwrap();
        if !initialized {
            return Err(Error::from_reason(
                "Renderer not initialized. Call init() first.",
            ));
        }

        #[cfg(target_os = "macos")]
        {
            /* One coalesced draw per tick for everything `applyBatch` marked
             * dirty since the last one — the frame loop caps the rate, so a
             * burst of batches costs one frame, not one frame each. */
            if self.repaint_dirty.swap(false, std::sync::atomic::Ordering::AcqRel) {
                let _ = self.update_window(|_view, window, cx| {
                    cx.notify();
                    window.refresh();
                });
            }
            let running = MAC_PLATFORM.with(|p| {
                p.borrow()
                    .as_ref()
                    .map(|platform| platform.pump_events())
                    .unwrap_or(false)
            });
            return Ok(running);
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let running = UI_THREAD_RUNNING.load(Ordering::Acquire);
            if !running {
                self.ui_commands.lock().unwrap().take();
            }
            return Ok(running);
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    #[napi]
    pub fn is_initialized(&self) -> bool {
        *self.initialized.lock().unwrap()
    }

    /// Wake JavaScript after the display link queues a frame. Returns true on macOS,
    /// false on other platforms. Call tick() in the callback; it never blocks.
    /// Wakes coalesce while JavaScript is busy and do not keep the process alive.
    /// Pass null to clear the callback. Already queued callbacks may still arrive.
    #[napi]
    pub fn set_frame_wake_callback(&self, callback: Option<Function<(), ()>>) -> Result<bool> {
        #[cfg(target_os = "macos")]
        {
            use std::sync::atomic::{AtomicBool, Ordering};

            let Some(callback) = callback else {
                gpui_macos::set_frame_wake_hook(None);
                return Ok(true);
            };
            if !self.is_initialized() {
                return Err(Error::from_reason(
                    "Call init() before setting a frame wake callback",
                ));
            }
            let pending = Arc::new(AtomicBool::new(false));
            let handled = pending.clone();
            let wake = callback
                .build_threadsafe_function::<()>()
                .callee_handled::<false>()
                .weak::<true>()
                .build_callback(move |_| {
                    handled.store(false, Ordering::Release);
                    Ok(())
                })?;
            gpui_macos::set_frame_wake_hook(Some(Arc::new(move || {
                if !pending.swap(true, Ordering::AcqRel)
                    && wake.call((), ThreadsafeFunctionCallMode::NonBlocking) != napi::Status::Ok
                {
                    pending.store(false, Ordering::Release);
                }
            })));
            return Ok(true);
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = callback;
            Ok(false)
        }
    }

    /// Whether JavaScript must call tick() until it returns false.
    ///
    /// macOS: tick() pumps AppKit. Windows/Linux: tick() only reports whether
    /// the UI thread is still inside `Platform::run`. Both return false after
    /// the last window closes so the JS frame loop can exit the process.
    #[napi]
    pub fn requires_tick(&self) -> bool {
        cfg!(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        ))
    }

    #[napi]
    pub fn get_window_size(&self, force_render: Option<bool>) -> Result<WindowSize> {
        if force_render == Some(true) {
            self.render_now()?;
        }
        // The paintable size of the window in logical pixels, excluding any
        // platform title bar. This used to answer a hardcoded 800x600, so
        // anything that turned a mouse position into layout coordinates
        // pointed at the wrong place on every window that was not exactly that
        // size.
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| {
            let size = window.viewport_size();
            WindowSize {
                width: f32::from(size.width) as f64,
                height: f32::from(size.height) as f64,
            }
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            if let Some((width, height)) = self.painted_frame.viewport() {
                return Ok(WindowSize { width, height });
            }
            // Before the first paint there is no published viewport yet.
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetWindowSize { response })?;
            return recv_ui_response(receiver, "the window size query");
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    #[napi]
    pub fn get_window_insets(&self) -> Result<WindowInsets> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| WindowInsets::from_gpui(window.insets()));

        #[cfg(not(target_os = "macos"))]
        Ok(WindowInsets::default())
    }

    /// `"hidden"` | `"minimal"` | `"full"`. Paints into the scene after layout.
    #[napi]
    pub fn set_debug_frame_overlay(&self, mode: String) -> Result<String> {
        let mode = parse_debug_frame_overlay_mode(&mode)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |_view, window, _cx| {
            window.set_debug_frame_overlay_mode(mode);
            debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            self.send_window_command(WindowCommand::SetDebugFrameOverlay(mode))?;
            return self.debug_frame_overlay_mode();
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Hidden → minimal → full → hidden.
    #[napi]
    pub fn cycle_debug_frame_overlay(&self) -> Result<String> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |_view, window, _cx| {
            window.cycle_debug_frame_overlay_mode();
            debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::CycleDebugFrameOverlay { response })?;
            return recv_ui_response(receiver, "the debug frame overlay query");
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    #[napi]
    pub fn get_debug_frame_overlay(&self) -> Result<String> {
        self.debug_frame_overlay_mode()
    }

    fn debug_frame_overlay_mode(&self) -> Result<String> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| {
            debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetDebugFrameOverlay { response })?;
            recv_ui_response(receiver, "the debug frame overlay query")
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Clears the last 1000 draw samples. Frame count stays.
    #[napi]
    pub fn reset_debug_frame_overlay_stats(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| {
            window.reset_debug_frame_overlay_stats();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ResetDebugFrameOverlayStats);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Same numbers as the on-screen overlay: current, p90, p99, max, frames.
    #[napi]
    pub fn get_debug_frame_overlay_stats(&self) -> Result<DebugFrameOverlayStats> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| {
            debug_frame_overlay_stats_js(window.debug_frame_overlay_stats())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetDebugFrameOverlayStats { response })?;
            match receiver.recv_timeout(Duration::from_secs(2)) {
                Ok(stats) => Ok(stats),
                Err(RecvTimeoutError::Timeout) => Err(Error::from_reason(
                    "Timed out after 2 seconds waiting for debug frame overlay stats",
                )),
                Err(RecvTimeoutError::Disconnected) => Err(Error::from_reason(
                    "The GPUI UI thread stopped during the debug frame overlay stats query",
                )),
            }
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Bring the window forward and give it focus. This is how a window opened
    /// with `show: false` or `focus: false` is revealed later.
    #[napi]
    pub fn activate_window(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, cx| {
            cx.activate(true);
            window.activate_window();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ActivateWindow);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Toggle the window between normal and fullscreen.
    #[napi]
    pub fn toggle_fullscreen(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window.toggle_fullscreen());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ToggleFullscreen);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Request a content-viewport size in logical pixels. The platform applies
    /// the resize asynchronously and owns any size constraints.
    #[napi]
    pub fn resize_window(&self, width: f64, height: f64) -> Result<()> {
        let size = window_resize_size(width, height)?;

        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window.resize(size));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ResizeWindow(size));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Whether the window is currently fullscreen.
    #[napi]
    pub fn is_fullscreen(&self) -> Result<bool> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window.is_fullscreen());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::IsFullscreen { response })?;
            return recv_ui_response(receiver, "the fullscreen query");
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// The window's frame on screen: logical points, origin at the main
    /// display's top-left, including the native titlebar where present
    /// (`getWindowSize` reports the content viewport). Save it and pass it
    /// back as the `x`/`y` window options to restore the position on the
    /// next launch.
    #[napi]
    pub fn get_window_bounds(&self) -> Result<WindowBounds> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window_bounds_js(window.bounds()));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetWindowBounds { response })?;
            return recv_ui_response(receiver, "the window bounds query");
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Minimize the window to the platform's taskbar / Dock.
    #[napi]
    pub fn minimize_window(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window.minimize_window());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::MinimizeWindow);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Toggle platform zoom (macOS) or maximize/restore (Windows/Linux).
    /// This does not enter fullscreen.
    #[napi]
    pub fn zoom_window(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window.zoom_window());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ZoomWindow);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "Window zoom is not supported on this platform",
        ))
    }

    /// Hand a URL to the user's default browser / handler.
    #[napi]
    pub fn open_url(&self, url: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| cx.open_url(&url));
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::OpenUrl(url));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = url;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Set the app's process-wide identity and user-visible name. Call once,
    /// early: Windows attributes toasts to the AppUserModelID, and the OS
    /// presents `name` wherever it names the app.
    #[napi]
    pub fn set_app_identity(&self, identifier: String, name: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| cx.set_app_identity(&identifier, &name));
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::SetAppIdentity { identifier, name });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = identifier;
            let _ = name;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Set the label on the application's Dock icon badge, or clear it with
    /// `null`. macOS only; a no-op elsewhere, matching GPUI's
    /// `App::set_dock_badge`. An accessory app (no Dock icon) has nowhere to
    /// draw the badge.
    #[napi]
    pub fn set_dock_badge(&self, label: Option<String>) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| cx.set_dock_badge(label.as_deref()));
            Ok(())
        });

        #[cfg(not(target_os = "macos"))]
        {
            let _ = label;
            Ok(())
        }
    }

    /// Install the process tray (status item / notify icon). One tray per
    /// process: a second call replaces the first. `on_click` fires on a tray
    /// click; `callback` reports whether installation succeeded.
    #[napi]
    pub fn set_tray(
        &self,
        desc: crate::tray::TrayDesc,
        on_click: Option<ThreadsafeFunction<()>>,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        let request = crate::tray::TrayRequest { desc, on_click };

        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|_cx| {
                let result = crate::tray::set(request).map_err(Error::from_reason);
                callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::SetTray { request, callback });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = request;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Replace the installed tray's popup menu. Null or an empty list removes
    /// it; `on_action` receives the selected item id. The tray must exist.
    #[napi]
    pub fn set_tray_menu(
        &self,
        items: Option<Vec<crate::tray::TrayMenuItemDesc>>,
        on_action: Option<ThreadsafeFunction<String>>,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        let request = crate::tray::TrayMenuRequest { items, on_action };

        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|_cx| {
                let result = crate::tray::set_menu(request).map_err(Error::from_reason);
                callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::SetTrayMenu { request, callback });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = request;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Remove the tray installed by `set_tray`.
    #[napi]
    pub fn clear_tray(&self, callback: ThreadsafeFunction<()>) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|_cx| {
                crate::tray::clear();
                callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::ClearTray { callback });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = callback;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Register a system-wide hotkey. Registering an accelerator again
    /// replaces it. `on_trigger` fires whenever the combination is pressed
    /// anywhere in the OS; `callback` reports whether registration succeeded.
    #[napi]
    pub fn register_global_shortcut(
        &self,
        request: crate::hotkeys::HotkeyRequest,
        on_trigger: Option<ThreadsafeFunction<()>>,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|_cx| {
                let result = crate::hotkeys::set(request, on_trigger).map_err(Error::from_reason);
                callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::RegisterGlobalShortcut {
            request,
            on_trigger,
            callback,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (request, on_trigger);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Remove a hotkey registered by `register_global_shortcut`.
    #[napi]
    pub fn unregister_global_shortcut(
        &self,
        accelerator: String,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|_cx| {
                crate::hotkeys::clear(&accelerator);
                callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::UnregisterGlobalShortcut {
            accelerator,
            callback,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (accelerator, callback);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Post a notification to the OS notification center. A notification
    /// whose `tag` matches an earlier one replaces it where the platform
    /// supports it. Returns the effective tag — the described one, or a
    /// generated tag when omitted. On macOS, notifications only deliver from
    /// a packaged .app bundle; a bare `bun` process is skipped by the
    /// platform's bundle guard.
    #[napi]
    pub fn show_system_notification(
        &self,
        notification: crate::notifications::SystemNotificationDesc,
    ) -> Result<String> {
        let tag = notification
            .tag
            .clone()
            .unwrap_or_else(crate::notifications::next_notification_tag);
        let converted = notification.to_gpui(&tag);

        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| cx.show_system_notification(converted));
            Ok(tag)
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self
            .send_ui_command(UiCommand::ShowSystemNotification(converted))
            .map(|()| tag);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = converted;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Remove the delivered or pending notification with this tag.
    /// Best-effort: platforms that cannot retract a notification once shown
    /// let it age out of the notification center on its own.
    #[napi]
    pub fn dismiss_system_notification(&self, tag: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| cx.dismiss_system_notification(&tag));
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::DismissSystemNotification(tag));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = tag;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Register the handler invoked when the user activates a system
    /// notification — by clicking its body or one of its action buttons.
    /// Replaces any earlier handler. The response carries the notification's
    /// `tag` and the pressed action's id (null for a body click).
    #[napi]
    pub fn on_system_notification_response(
        &self,
        callback: ThreadsafeFunction<crate::notifications::SystemNotificationResponseJs>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                cx.on_system_notification_response(move |response, _cx| {
                    callback.call(
                        Ok(crate::notifications::SystemNotificationResponseJs::from(response)),
                        ThreadsafeFunctionCallMode::NonBlocking,
                    );
                });
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::SetSystemNotificationResponseCallback { callback });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = callback;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Register the handler invoked when the platform asks the app to open
    /// one or more URLs — deep links, files dropped on the Dock icon, and
    /// friends. Replaces any earlier handler and replays queued startup
    /// batches in order. Pass null to unregister; subsequent batches queue
    /// until the next registration. This is a process-wide subscription.
    #[napi]
    pub fn on_open_urls(&self, callback: Option<ThreadsafeFunction<Vec<String>>>) -> Result<()> {
        OPEN_URLS_CALLBACK.lock().unwrap().register(callback);
        Ok(())
    }

    /// Register the app as the handler for a URL scheme (e.g. `myapp` for
    /// `myapp://` URLs). The callback receives `(null)` on success or the
    /// failure reason: macOS requires 12+, a bundle id, and an installed
    /// app; Windows and Linux report unsupported.
    #[napi]
    pub fn register_url_scheme(
        &self,
        scheme: String,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                let registration = cx.register_url_scheme(&scheme);
                cx.spawn(async move |_cx| {
                    let result = registration
                        .await
                        .map_err(|error| Error::from_reason(format!("{error:#}")));
                    callback.call(result, ThreadsafeFunctionCallMode::NonBlocking);
                })
                .detach();
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::RegisterUrlScheme { scheme, callback });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = scheme;
            let _ = callback;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Put a straight-alpha RGBA image on the clipboard as PNG.
    #[napi]
    pub fn write_clipboard_image(&self, data: Buffer, width: u32, height: u32) -> Result<()> {
        let png = encode_rgba_png(&data, width, height)?;

        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
                cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::WriteClipboardImage { png });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = png;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Open the platform's file-selection dialog. The callback receives
    /// `(error, outcome)`; `outcome.paths` is `null` when the user cancelled.
    #[napi]
    pub fn prompt_for_paths(
        &self,
        options: PathPromptOptionsDesc,
        callback: ThreadsafeFunction<PathPromptOutcome>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                let receiver = cx.prompt_for_paths(options.to_gpui());
                resolve_path_prompt(cx, receiver, callback);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::PromptForPaths { options, callback });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = options;
            let _ = callback;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Read an image from the clipboard, decoded to straight-alpha RGBA.
    /// Returns null when the clipboard holds no image.
    #[napi]
    pub fn read_clipboard_image(&self) -> Result<Option<ClipboardImage>> {
        #[cfg(target_os = "macos")]
        {
            let png = GPUI_APP.with(|app| {
                let app = app.borrow();
                let app = app
                    .as_ref()
                    .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
                Ok::<_, Error>(app.update(|cx| clipboard_image_bytes(cx)))
            })?;
            return decode_clipboard_image(png);
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_ui_command(UiCommand::ReadClipboardImage { response })?;
            let png = recv_ui_response(receiver, "the clipboard image query")?;
            return decode_clipboard_image(png);
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Put text on the clipboard.
    #[napi]
    pub fn write_clipboard_text(&self, text: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::WriteClipboardText { text });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = text;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Read text from the clipboard. Returns null when the clipboard holds
    /// no text entry.
    #[napi]
    pub fn read_clipboard_text(&self) -> Result<Option<String>> {
        #[cfg(target_os = "macos")]
        {
            return GPUI_APP.with(|app| {
                let app = app.borrow();
                let app = app
                    .as_ref()
                    .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
                Ok(app.update(|cx| cx.read_from_clipboard().and_then(|item| item.text())))
            });
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_ui_command(UiCommand::ReadClipboardText { response })?;
            recv_ui_response(receiver, "the clipboard text query")
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Replace the application menu bar at runtime (macOS only). `onAction`
    /// receives the `id` of the fired item. A menu named "Window" receives
    /// the window list, exactly like the default bar.
    #[napi]
    pub fn set_menus(
        &self,
        menus: Vec<crate::app_menu::JsMenuDesc>,
        on_action: ThreadsafeFunction<String>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| crate::app_menu::set_js_menus(menus, on_action, cx))
        });

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (menus, on_action);
            Err(Error::from_reason(
                "setMenus is macOS-only: the application menu bar is a macOS concept in GPUI",
            ))
        }
    }

    /// Arm or disarm the window-level close and reopen observers. Both emit
    /// on the same event id as the window key events.
    #[napi]
    pub fn set_window_observers(
        &self,
        should_close: bool,
        reopen: bool,
        event_id: f64,
    ) -> Result<()> {
        let event_id = to_element_id(event_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.window_should_close = should_close;
            view.app_reopen = reopen;
            view.window_key_event_id = event_id;
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::SetWindowObservers {
            should_close,
            reopen,
            event_id,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (should_close, reopen, event_id);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Close the window for real. When a `windowShouldClose` observer is
    /// armed, an OS close attempt is vetoed and delivered to JS instead; this
    /// is the confirmed close that follows. Closing the last window quits
    /// (QuitMode::LastWindowClosed).
    #[napi]
    pub fn close_window(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, _cx| window.remove_window());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::CloseWindow);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    /// Open the platform's save dialog starting in `directory` (defaults to
    /// the process working directory). The callback receives `(error,
    /// outcome)`; `outcome.path` is `null` when the user cancelled.
    #[napi]
    pub fn prompt_for_new_path(
        &self,
        directory: Option<String>,
        suggested_name: Option<String>,
        callback: ThreadsafeFunction<NewPathPromptOutcome>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        return GPUI_APP.with(|app| {
            let app = app.borrow();
            let app = app
                .as_ref()
                .ok_or_else(|| Error::from_reason("GPUI application is not initialized"))?;
            app.update(|cx| {
                let directory = directory.unwrap_or_else(|| ".".into());
                let receiver =
                    cx.prompt_for_new_path(std::path::Path::new(&directory), suggested_name.as_deref());
                resolve_new_path_prompt(cx, receiver, callback);
            });
            Ok(())
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_ui_command(UiCommand::PromptForNewPath {
            directory: directory.unwrap_or_else(|| ".".into()),
            suggested_name,
            callback,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = directory;
            let _ = suggested_name;
            let _ = callback;
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    #[napi]
    pub fn set_window_title(&self, title: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.window_title = title;
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::SetWindowTitle(title));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason(
            "The production GPUIX renderer does not support this operating system",
        ))
    }

    #[napi]
    pub fn focus_element(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.request_focus(id, window, cx);
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::FocusElement(id));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    #[napi]
    pub fn blur(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |_view, window, _cx| window.blur());

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::Blur);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Move focus to the next GPUI tab stop.
    #[napi]
    pub fn focus_next(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, cx| window.focus_next(cx));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::FocusNext);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Move focus to the previous GPUI tab stop.
    #[napi]
    pub fn focus_previous(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window(|_view, window, cx| window.focus_prev(cx));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::FocusPrevious);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Host id of the focused element, or null when nothing is focused.
    #[napi]
    pub fn get_focused_element_id(&self) -> Result<Option<f64>> {
        #[cfg(target_os = "macos")]
        return self.update_window(|view, window, _cx| {
            view.focused_element_id(window).map(|id| id as f64)
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetFocusedElementId { response })?;
            return recv_ui_response(receiver, "the focused element id query")
                .map(|id| id.map(|id| id as f64));
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Move focus to the next tab stop inside `element_id`, wrapping in that subtree.
    #[napi]
    pub fn focus_next_within(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.focus_next_within(id, window, cx);
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::FocusNextWithin(id));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Move focus to the previous tab stop inside `element_id`, wrapping in that subtree.
    #[napi]
    pub fn focus_previous_within(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.focus_previous_within(id, window, cx);
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::FocusPreviousWithin(id));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Enable the window key events requested by the JS renderer.
    #[napi]
    pub fn set_window_key_events(&self, key_down: bool, key_up: bool, event_id: f64) -> Result<()> {
        let event_id = to_element_id(event_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.window_key_down = key_down;
            view.window_key_up = key_up;
            view.window_key_event_id = event_id;
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::SetWindowKeyEvents {
            key_down,
            key_up,
            event_id,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Enable the window selectionChange event requested by the JS renderer.
    #[napi]
    pub fn set_window_selection_change(&self, enabled: bool, event_id: f64) -> Result<()> {
        let event_id = to_element_id(event_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.set_selection_change_listener(enabled, event_id);
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::SetWindowSelectionChange { enabled, event_id });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    // ── Selection API ────────────────────────────────────────────────

    /// The current text selection joined in document order, or null.
    #[napi]
    pub fn get_selected_text(&self) -> Option<String> {
        self.selection.lock().selected_text()
    }

    /// Drop the current selection and request a repaint.
    #[napi]
    pub fn clear_selection(&self) -> Result<()> {
        self.selection.lock().clear();
        self.request_invalidate()
    }

    // ── Scroll API ───────────────────────────────────────────────────
    // Scroll handles and virtual-list states live on GpuixView; every
    // programmatic scroll reaches them through the window update closure.

    /// Set the scroll offset of a scrollable element.
    /// x and y are negative pixel values (scroll down = more negative y).
    #[napi]
    pub fn scroll_to(&self, element_id: f64, x: f64, y: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        {
            self.update_window(move |view, _window, _cx| {
                view.apply_scroll_to(id, x as f32, y as f32);
            })?;
            return self.invalidate_window();
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ScrollTo {
            id,
            x: x as f32,
            y: y as f32,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Minimally scroll the closest vertical scroll ancestor until the
    /// input's current caret line is visible.
    #[napi]
    pub fn scroll_input_caret_into_view(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, window, cx| {
            view.scroll_input_caret_into_view(id, cx);
            cx.notify();
            window.refresh();
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ScrollInputCaretIntoView(id));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Scroll this element's nearest scroll parent until the element is visible.
    #[napi]
    pub fn scroll_into_view(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        {
            self.update_window(move |view, window, cx| {
                if view.scroll_element_into_view(id) {
                    cx.notify();
                    window.refresh();
                }
            })?;
            return Ok(());
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ScrollIntoView { id });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Paint packed RGBA (default) or BGRA pixels onto an `<img>` host node.
    #[napi]
    pub fn set_image_pixels(
        &self,
        element_id: f64,
        width: f64,
        height: f64,
        pixels: Buffer,
        format: Option<String>,
    ) -> Result<()> {
        let id = to_element_id(element_id)?;
        let width = dimension_u32(width, "width")?;
        let height = dimension_u32(height, "height")?;
        let format = crate::custom_elements::img::PixelFormat::parse(format.as_deref())
            .map_err(Error::from_reason)?;
        let bytes = pixels.to_vec();
        #[cfg(target_os = "macos")]
        {
            return self.update_window(move |view, window, cx| {
                view.set_image_pixels(id, width, height, bytes, format, window, cx)
            })?
            .map_err(Error::from_reason);
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::SetImagePixels {
                id,
                width,
                height,
                bytes,
                format,
                response,
            })?;
            return recv_ui_response(receiver, "the image pixel upload")?
                .map_err(Error::from_reason);
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Decode PNG, JPEG, WebP, GIF, SVG, BMP, TIFF, ICO, or Netpbm bytes onto
    /// an `<img>` host node. Prefer `setImagePixels` for live waveforms.
    #[napi]
    pub fn set_image(&self, element_id: f64, bytes: Buffer) -> Result<()> {
        let id = to_element_id(element_id)?;
        let bytes = bytes.to_vec();
        #[cfg(target_os = "macos")]
        {
            return self.update_window(move |view, window, cx| {
                view.set_encoded_image(id, bytes, window, cx)
            })?
            .map_err(Error::from_reason);
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::SetImage { id, bytes, response })?;
            return recv_ui_response(receiver, "the encoded image upload")?
                .map_err(Error::from_reason);
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Scroll a child into view by its index in the children list.
    ///
    /// For a `<virtual-list>` the scroll is queued and applied on the next
    /// render, after that frame's child splice, so indices computed against a
    /// just-committed child list are never shifted twice. `offsetInItem` is in
    /// pixels and may be negative, which anchors the viewport top above the
    /// item and resolves against measured heights at layout time.
    #[napi]
    pub fn scroll_to_item(
        &self,
        element_id: f64,
        index: f64,
        offset_in_item: Option<f64>,
    ) -> Result<()> {
        let id = to_element_id(element_id)?;
        let index = index as usize;
        let offset = offset_in_item.unwrap_or(0.0) as f32;
        #[cfg(target_os = "macos")]
        {
            self.update_window(move |view, _window, _cx| {
                view.apply_scroll_to_item(id, index, offset);
            })?;
            return self.invalidate_window();
        }

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.send_window_command(WindowCommand::ScrollToItem { id, index, offset });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = offset;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    /// The logical scroll anchor of a `<virtual-list>`:
    /// `[itemIndex, offsetInItemPx, viewportHeightPx]`, or null for anything
    /// else. `itemIndex == item count` is gpui's at-end sentinel.
    ///
    /// Unlike `getScrollOffset` this is exact even while row heights are still
    /// estimates, because it is the anchor gpui itself scrolls by.
    #[napi]
    pub fn get_list_scroll_top(&self, element_id: f64) -> Result<Option<Vec<f64>>> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self.update_window(|view, _window, _cx| view.virtual_list_scroll_top(id))
            .map(|top| top.map(|top| top.to_vec()));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetListScrollTop { id, response })?;
            return Ok(
                recv_ui_response(receiver, "the GPUI list scroll query")?.map(|top| top.to_vec())
            );
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Sticky-header geometry of a `<virtual-list>` item:
    /// `[anchorIndex, viewportX, viewportY, viewportWidth, viewportHeight]`,
    /// plus `[itemX, itemY, itemW, itemH]` when the item is at or below the
    /// scroll anchor and measured (window pixels). An item above the anchor
    /// has no pixel bounds — compare its index against `anchorIndex` instead.
    /// Null when `elementId` is not a mounted virtual list.
    #[napi]
    pub fn get_virtual_list_geometry(
        &self,
        element_id: f64,
        index: f64,
    ) -> Result<Option<Vec<f64>>> {
        let id = to_element_id(element_id)?;
        let index = index as usize;
        #[cfg(target_os = "macos")]
        return self
            .update_window(|view, _window, _cx| view.virtual_list_geometry(id, index));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetVirtualListGeometry { id, index, response })?;
            return Ok(
                recv_ui_response(receiver, "the GPUI list geometry query")?.map(|g| g.to_vec())
            );
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    /// Get the current scroll offset of a scrollable element.
    /// Returns [x, y] or null if the element has no scroll handle.
    #[napi]
    pub fn get_scroll_offset(&self, element_id: f64) -> Result<Option<Vec<f64>>> {
        let id = to_element_id(element_id)?;
        #[cfg(target_os = "macos")]
        return self
            .update_window(|view, _window, _cx| view.scroll_offset(id).map(|[x, y]| vec![x, y]));

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        {
            let (response, receiver) = sync_channel(1);
            self.send_window_command(WindowCommand::GetScrollOffset { id, response })?;
            return Ok(
                recv_ui_response(receiver, "the GPUI scroll query")?.map(|[x, y]| vec![x, y])
            );
        }

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    #[napi]
    pub fn get_automation_tree(&self, force_render: Option<bool>) -> Result<String> {
        if force_render == Some(true) {
            self.render_now()?;
        }
        let bounds = self.automation_bounds()?;
        let tree = self.tree.lock().unwrap();
        let json = tree.to_automation_json(&bounds);
        serde_json::to_string(&json)
            .map_err(|e| Error::from_reason(format!("JSON serialization failed: {}", e)))
    }

    #[napi]
    pub fn get_element_bounds(
        &self,
        id: f64,
        force_render: Option<bool>,
    ) -> Result<Option<ElementBounds>> {
        let id = to_element_id(id)?;
        if force_render == Some(true) {
            self.render_now()?;
        }
        Ok(self.element_bounds(id)?.map(ElementBounds::from_painted))
    }

    /// The elements whose last painted box holds the window point `(x, y)`,
    /// topmost first, like the DOM's `elementsFromPoint`. An element that did
    /// not paint is never listed, `overflow: hidden | scroll` clips what lies
    /// outside it, and `pointer-events: none` is skipped.
    #[napi]
    pub fn get_elements_at(
        &self,
        x: f64,
        y: f64,
        force_render: Option<bool>,
    ) -> Result<Vec<f64>> {
        if force_render == Some(true) {
            self.render_now()?;
        }
        Ok(self
            .elements_at(x, y)?
            .into_iter()
            .map(|id| id as f64)
            .collect())
    }

    /// The closest UTF-16 offset in an input/textarea for a window-space
    /// point. The point is clamped into the text; -1 means it has not laid out.
    #[napi]
    pub fn get_input_text_offset(&self, element_id: f64, x: f64, y: f64) -> Result<f64> {
        let id = to_element_id(element_id)?;
        Ok(self
            .input_text_offset(id, x as f32, y as f32)?
            .map(|index| f64::from(index as u32))
            .unwrap_or(-1.0))
    }

    /// Return `[elementId, utf16Offset]` for the input nearest a window-space
    /// point, or an empty array when none of the supplied inputs has painted.
    #[napi]
    pub fn get_input_text_hit(&self, element_ids: Vec<f64>, x: f64, y: f64) -> Result<Vec<f64>> {
        let ids = element_ids
            .into_iter()
            .map(to_element_id)
            .collect::<Result<Vec<_>>>()?;
        Ok(self
            .input_text_hit(ids, x as f32, y as f32)?
            .map(|(id, offset)| vec![id as f64, f64::from(offset as u32)])
            .unwrap_or_default())
    }

    #[napi]
    pub fn get_all_text(&self) -> Vec<String> {
        let tree = self.tree.lock().unwrap();
        let mut texts = Vec::new();
        if let Some(root_id) = tree.root_id {
            collect_text(root_id, &tree, &mut texts);
        }
        texts
    }

    #[napi]
    pub fn get_painted_text(&self) -> Vec<String> {
        #[cfg(target_os = "macos")]
        return self
            .update_window(|view, _window, _cx| view.paint_state.painted_text())
            .unwrap_or_default();

        #[cfg(not(target_os = "macos"))]
        Vec::new()
    }

    /// Every highlight wash painted in the last frame, in paint order.
    ///
    /// Test-facing: the washes live in gpui paint state, so a test cannot
    /// assert on `highlight` without a screenshot.
    #[napi]
    pub fn get_painted_highlights(&self) -> Vec<crate::element_tree::HighlightMatch> {
        #[cfg(target_os = "macos")]
        return self
            .update_window(|view, _window, _cx| view.paint_state.painted_highlights())
            .unwrap_or_default()
            .into_iter()
            .map(Into::into)
            .collect();

        #[cfg(not(target_os = "macos"))]
        Vec::new()
    }

    #[napi]
    pub fn simulate_click(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let button = button.unwrap_or(0);
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_click(window, cx, x, y, button, modifiers);
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_mouse_input(MouseInput::Click {
            x,
            y,
            button,
            modifiers,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (x, y, button, modifiers);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    #[napi]
    pub fn simulate_mouse_down(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let button = button.unwrap_or(0);
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_mouse_down(window, cx, x, y, button, modifiers);
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_mouse_input(MouseInput::Down {
            x,
            y,
            button,
            modifiers,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (x, y, button, modifiers);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    #[napi]
    pub fn simulate_mouse_up(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let button = button.unwrap_or(0);
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_mouse_up(window, cx, x, y, button, modifiers);
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_mouse_input(MouseInput::Up {
            x,
            y,
            button,
            modifiers,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (x, y, button, modifiers);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    #[napi]
    pub fn simulate_mouse_move(
        &self,
        x: f64,
        y: f64,
        pressed_button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_mouse_move(window, cx, x, y, pressed_button, modifiers);
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_mouse_input(MouseInput::Move {
            x,
            y,
            pressed_button,
            modifiers,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (x, y, pressed_button, modifiers);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    #[napi]
    pub fn simulate_scroll_wheel(
        &self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_scroll_wheel(
                window, cx, x, y, delta_x, delta_y, modifiers,
            );
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_mouse_input(MouseInput::Wheel {
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (x, y, delta_x, delta_y, modifiers);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    /// Simulate one pinch gesture step at the given position. `delta` is the
    /// zoom delta (0.1 ≈ a 10% zoom-in); `phase` is "started", "moved",
    /// "ended" or "cancelled", the same vocabulary as the event payload.
    #[napi]
    pub fn simulate_pinch(
        &self,
        x: f64,
        y: f64,
        delta: f64,
        phase: Option<String>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());
        let phase = crate::automation::parse_touch_phase(phase.as_deref());

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_pinch(window, cx, x, y, delta, phase, modifiers);
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_mouse_input(MouseInput::Pinch {
            x,
            y,
            delta,
            phase,
            modifiers,
        });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (x, y, delta, phase, modifiers);
            Err(Error::from_reason(
                "The production GPUIX renderer does not support this operating system",
            ))
        }
    }

    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
    fn dispatch_key_input(&self, input: KeyInput) -> Result<()> {
        let (response_sender, response_receiver) = sync_channel(1);
        self.send_window_command(WindowCommand::DispatchKey {
            input,
            response: response_sender,
        })?;
        recv_ui_response(response_receiver, "the GPUI key command")?.map_err(Error::from_reason)
    }

    /// Simulate space-separated keystrokes through the focused element's input pipeline.
    #[napi]
    pub fn simulate_keystrokes(&self, keystrokes: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_keystrokes(window, cx, &keystrokes)
        })?
        .map_err(Error::from_reason);

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_key_input(KeyInput::Keystrokes(keystrokes));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = keystrokes;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    /// Simulate a single key down through the focused element's input pipeline.
    #[napi]
    pub fn simulate_key_down(&self, keystroke: String, is_held: Option<bool>) -> Result<()> {
        let is_held = is_held.unwrap_or(false);

        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_key_down(window, cx, &keystroke, is_held)
        })?
        .map_err(Error::from_reason);

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_key_input(KeyInput::Down { keystroke, is_held });

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = (keystroke, is_held);
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    /// Simulate a single key up through the focused element's input pipeline.
    #[napi]
    pub fn simulate_key_up(&self, keystroke: String) -> Result<()> {
        #[cfg(target_os = "macos")]
        return self.update_window_without_view(move |window, cx| {
            crate::automation::dispatch_key_up(window, cx, &keystroke)
        })?
        .map_err(Error::from_reason);

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.dispatch_key_input(KeyInput::Up(keystroke));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = keystroke;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    #[napi]
    pub fn clock_pause(&self) -> Result<f64> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, cx| {
            let now_ms = view.clock.pause();
            cx.notify();
            now_ms
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.control_clock(ClockControl::Pause);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    #[napi]
    pub fn clock_set(&self, now_ms: f64) -> Result<f64> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, cx| {
            let now_ms = view.clock.set_ms(now_ms);
            cx.notify();
            now_ms
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.control_clock(ClockControl::Set(now_ms));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = now_ms;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    #[napi]
    pub fn clock_fast_forward(&self, delta_ms: f64) -> Result<f64> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, cx| {
            let now_ms = view.clock.fast_forward_ms(delta_ms);
            cx.notify();
            now_ms
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.control_clock(ClockControl::FastForward(delta_ms));

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        {
            let _ = delta_ms;
            Err(Error::from_reason("Unsupported operating system"))
        }
    }

    #[napi]
    pub fn clock_resume(&self) -> Result<f64> {
        #[cfg(target_os = "macos")]
        return self.update_window(move |view, _window, cx| {
            let now_ms = view.clock.resume();
            cx.notify();
            now_ms
        });

        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        return self.control_clock(ClockControl::Resume);

        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux",
            target_os = "freebsd"
        )))]
        Err(Error::from_reason("Unsupported operating system"))
    }

    #[napi]
    pub fn capture_screenshot(&self, path: String) -> Result<()> {
        #[cfg(all(target_os = "macos", feature = "test-support"))]
        {
            let image = self.update_window(move |_view, window, cx| {
                cx.notify();
                window.refresh();
                window.render_to_image()
            })?
            .map_err(|e| Error::from_reason(format!("Screenshot capture failed: {}", e)))?;
            image
                .save(&path)
                .map_err(|e| Error::from_reason(format!("Failed to save screenshot: {}", e)))?;
            Ok(())
        }

        #[cfg(not(all(target_os = "macos", feature = "test-support")))]
        {
            let _ = path;
            Err(Error::from_reason(
                "captureScreenshot needs the test-support build on macOS",
            ))
        }
    }
}

fn collect_text(id: u64, tree: &RetainedTree, texts: &mut Vec<String>) {
    if let Some(element) = tree.elements.get(&id) {
        if let Some(ref content) = element.content {
            texts.push(content.to_string());
        }
        for &child_id in &element.children {
            collect_text(child_id, tree, texts);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn start_web_app(
    tree: Arc<Mutex<RetainedTree>>,
    selection: SharedSelection,
    event_callback: EventCallback,
) -> Result<(), wasm_bindgen::JsValue> {
    if WEB_APP.with(|stored| stored.borrow().is_some()) {
        return Err(wasm_bindgen::JsValue::from_str(
            "GPUIX web is already running",
        ));
    }
    gpui_platform::web_init();
    let app = gpui_platform::single_threaded_web().run_embedded(move |cx| {
        crate::custom_elements::input::init(cx);
        let window = cx.open_window(Default::default(), |window, cx| {
            if let Some(mode) = PENDING_DEBUG_OVERLAY.with(|pending| pending.borrow_mut().take()) {
                window.set_debug_frame_overlay_mode(mode);
            }
            cx.new(|_| {
                GpuixView::new(
                    tree,
                    Some(event_callback),
                    "GPUIX Web".to_string(),
                    selection,
                    crate::canvas::CanvasStore::default(),
                )
            })
        });
        match window {
            Ok(window) => WEB_WINDOW.with(|stored| *stored.borrow_mut() = Some(window)),
            Err(error) => log::error!("Failed to open the GPUIX web window: {error:#}"),
        }
        cx.activate(true);
    });
    WEB_APP.with(|stored| *stored.borrow_mut() = Some(app));
    Ok(())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn web_element_id(id: f64) -> Result<u64, wasm_bindgen::JsValue> {
    raw_element_id(id).map_err(|error| wasm_bindgen::JsValue::from_str(&error))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn web_number_array(values: impl IntoIterator<Item = f64>) -> wasm_bindgen::JsValue {
    let result = js_sys::Array::new();
    for value in values {
        result.push(&value.into());
    }
    result.into()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn web_string_array(values: impl IntoIterator<Item = String>) -> wasm_bindgen::JsValue {
    let result = js_sys::Array::new();
    for value in values {
        result.push(&value.into());
    }
    result.into()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn update_web_window<R>(
    update: impl FnOnce(&mut GpuixView, &mut gpui::Window, &mut gpui::Context<GpuixView>) -> R,
) -> Result<R, wasm_bindgen::JsValue> {
    WEB_APP.with(|app| {
        let app = app.borrow();
        let app = app
            .as_ref()
            .ok_or_else(|| wasm_bindgen::JsValue::from_str("GPUIX web is not initialized"))?;
        app.update(|cx| {
            WEB_WINDOW.with(|window| {
                let window = (*window.borrow()).ok_or_else(|| {
                    wasm_bindgen::JsValue::from_str("GPUIX web window is not ready")
                })?;
                window
                    .update(cx, update)
                    .map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))
            })
        })
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn update_web_window_without_view<R>(
    update: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> R,
) -> Result<R, wasm_bindgen::JsValue> {
    WEB_APP.with(|app| {
        let app = app.borrow();
        let app = app
            .as_ref()
            .ok_or_else(|| wasm_bindgen::JsValue::from_str("GPUIX web is not initialized"))?;
        app.update(|cx| {
            WEB_WINDOW.with(|window| {
                let window = (*window.borrow()).ok_or_else(|| {
                    wasm_bindgen::JsValue::from_str("GPUIX web window is not ready")
                })?;
                gpui::AnyWindowHandle::from(window)
                    .update(cx, move |_view, window, cx| update(window, cx))
                    .map_err(|error| wasm_bindgen::JsValue::from_str(&error.to_string()))
            })
        })
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn notify_web() {
    if let Err(error) = update_web_window(|_view, _window, cx| cx.notify()) {
        if WEB_WINDOW.with(|window| window.borrow().is_some()) {
            log::error!("Failed to invalidate the GPUIX web window: {error:?}");
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn web_event_callback(callback: js_sys::Function) -> EventCallback {
    Rc::new(move |payload| {
        let Ok(json) = serde_json::to_string(&payload) else {
            log::error!("Failed to serialize GPUIX browser event");
            return;
        };
        let Ok(payload) = js_sys::JSON::parse(&json) else {
            log::error!("Failed to create GPUIX browser event object");
            return;
        };
        let callback = callback.clone();
        let task = wasm_bindgen::closure::Closure::once_into_js(move || {
            if let Err(error) = callback.call2(
                &wasm_bindgen::JsValue::UNDEFINED,
                &wasm_bindgen::JsValue::NULL,
                &payload,
            ) {
                log::error!("GPUIX browser event callback failed: {error:?}");
            }
        });
        let task: js_sys::Function = task.unchecked_into();
        if let Some(window) = web_sys::window() {
            window.queue_microtask(&task);
        }
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen(js_name = GpuixRenderer)]
pub struct WebGpuixRenderer {
    tree: Arc<Mutex<RetainedTree>>,
    selection: SharedSelection,
    event_callback: EventCallback,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[wasm_bindgen::prelude::wasm_bindgen(js_class = GpuixRenderer)]
impl WebGpuixRenderer {
    #[wasm_bindgen::prelude::wasm_bindgen(constructor)]
    pub fn new(event_callback: js_sys::Function) -> Self {
        Self {
            tree: Arc::new(Mutex::new(RetainedTree::new())),
            selection: SharedSelection::default(),
            event_callback: web_event_callback(event_callback),
        }
    }

    pub fn init(&self, _options: wasm_bindgen::JsValue) -> Result<(), wasm_bindgen::JsValue> {
        start_web_app(
            self.tree.clone(),
            self.selection.clone(),
            self.event_callback.clone(),
        )
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = applyBatch)]
    pub fn apply_batch(
        &self,
        json: String,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let mut tree = self.tree.lock().unwrap();
        let destroyed = apply_batch_to_tree(&mut tree, json.as_bytes())
            .map_err(|error| wasm_bindgen::JsValue::from_str(&error))?;
        let dirty = tree.take_dirty();
        drop(tree);
        if dirty {
            notify_web();
        }
        Ok(web_number_array(destroyed))
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = isInitialized)]
    pub fn is_initialized(&self) -> bool {
        WEB_APP.with(|app| app.borrow().is_some())
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = requiresTick)]
    pub fn requires_tick(&self) -> bool {
        false
    }

    pub fn tick(&self) {}

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getWindowSize)]
    pub fn get_window_size(&self) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let window = web_sys::window()
            .ok_or_else(|| wasm_bindgen::JsValue::from_str("Browser window is unavailable"))?;
        let size = js_sys::Object::new();
        js_sys::Reflect::set(&size, &"width".into(), &window.inner_width()?)?;
        js_sys::Reflect::set(&size, &"height".into(), &window.inner_height()?)?;
        Ok(size.into())
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getWindowInsets)]
    pub fn get_window_insets(&self) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let insets = update_web_window(|_view, window, _cx| window.insets())?;
        window_insets_js(insets)
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = setWindowTitle)]
    pub fn set_window_title(&self, title: String) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window(move |view, _window, cx| {
            view.window_title = title;
            cx.notify();
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = focusElement)]
    pub fn focus_element(&self, element_id: f64) -> Result<(), wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        PENDING_FOCUS_ELEMENT.with(|pending| *pending.borrow_mut() = Some(id));
        notify_web();
        Ok(())
    }

    pub fn blur(&self) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window(|_view, window, _cx| window.blur())
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = focusNext)]
    pub fn focus_next(&self) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window(|_view, window, cx| window.focus_next(cx))
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = focusPrevious)]
    pub fn focus_previous(&self) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window(|_view, window, cx| window.focus_prev(cx))
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = setWindowKeyEvents)]
    pub fn set_window_key_events(
        &self,
        key_down: bool,
        key_up: bool,
        event_id: f64,
    ) -> Result<(), wasm_bindgen::JsValue> {
        let event_id = web_element_id(event_id)?;
        update_web_window(move |view, _window, cx| {
            view.window_key_down = key_down;
            view.window_key_up = key_up;
            view.window_key_event_id = event_id;
            cx.notify();
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = setWindowSelectionChange)]
    pub fn set_window_selection_change(
        &self,
        enabled: bool,
        event_id: f64,
    ) -> Result<(), wasm_bindgen::JsValue> {
        let event_id = web_element_id(event_id)?;
        update_web_window(move |view, _window, cx| {
            view.set_selection_change_listener(enabled, event_id);
            cx.notify();
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getSelectedText)]
    pub fn get_selected_text(&self) -> wasm_bindgen::JsValue {
        self.selection
            .lock()
            .selected_text()
            .map_or(wasm_bindgen::JsValue::NULL, |value| {
                wasm_bindgen::JsValue::from_str(&value)
            })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = clearSelection)]
    pub fn clear_selection(&self) {
        self.selection.lock().clear();
        notify_web();
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = scrollTo)]
    pub fn scroll_to(&self, element_id: f64, x: f64, y: f64) -> Result<(), wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        update_web_window(move |view, _window, _cx| {
            view.apply_scroll_to(id, x as f32, y as f32);
        })?;
        notify_web();
        Ok(())
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = scrollInputCaretIntoView)]
    pub fn scroll_input_caret_into_view(
        &self,
        element_id: f64,
    ) -> Result<(), wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        update_web_window(move |view, _window, cx| {
            view.scroll_input_caret_into_view(id, cx);
            cx.notify();
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = scrollToItem)]
    pub fn scroll_to_item(
        &self,
        element_id: f64,
        index: f64,
        offset_in_item: Option<f64>,
    ) -> Result<(), wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        let index = index as usize;
        let offset = offset_in_item.unwrap_or(0.0) as f32;
        update_web_window(move |view, _window, _cx| {
            view.apply_scroll_to_item(id, index, offset);
        })?;
        notify_web();
        Ok(())
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getListScrollTop)]
    pub fn get_list_scroll_top(
        &self,
        element_id: f64,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        let top =
            update_web_window(move |view, _window, _cx| view.virtual_list_scroll_top(id))?;
        let Some(top) = top else {
            return Ok(wasm_bindgen::JsValue::NULL);
        };
        Ok(web_number_array(top))
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getScrollOffset)]
    pub fn get_scroll_offset(
        &self,
        element_id: f64,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        let offset = update_web_window(move |view, _window, _cx| view.scroll_offset(id))?;
        let Some([x, y]) = offset else {
            return Ok(wasm_bindgen::JsValue::NULL);
        };
        Ok(web_number_array([x, y]))
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getAutomationTree)]
    pub fn get_automation_tree(&self) -> Result<String, wasm_bindgen::JsValue> {
        notify_web();
        let bounds = update_web_window(|view, _window, _cx| view.paint_state.all_bounds())?;
        let tree = self.tree.lock().unwrap();
        serde_json::to_string(&tree.to_automation_json(&bounds)).map_err(|error| {
            wasm_bindgen::JsValue::from_str(&format!("JSON serialization failed: {error}"))
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getElementBounds)]
    pub fn get_element_bounds(
        &self,
        element_id: f64,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        let Some(bounds) =
            update_web_window(move |view, _window, _cx| view.paint_state.get_bounds(id))?
        else {
            return Ok(wasm_bindgen::JsValue::NULL);
        };
        element_bounds_js(bounds)
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getInputTextOffset)]
    pub fn get_input_text_offset(
        &self,
        element_id: f64,
        x: f64,
        y: f64,
    ) -> Result<f64, wasm_bindgen::JsValue> {
        let id = web_element_id(element_id)?;
        let index = update_web_window(move |view, _window, cx| {
            let entity = view.custom_registry.editor_entity(id).ok_or_else(|| {
                wasm_bindgen::JsValue::from_str(&format!("element {id} is not a text editor"))
            })?;
            Ok::<_, wasm_bindgen::JsValue>(
                entity
                    .read(cx)
                    .utf16_index_for_window_point(x as f32, y as f32),
            )
        })??;
        Ok(index.map(|index| f64::from(index as u32)).unwrap_or(-1.0))
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getInputTextHit)]
    pub fn get_input_text_hit(
        &self,
        element_ids: Vec<f64>,
        x: f64,
        y: f64,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
        let ids = element_ids
            .into_iter()
            .map(web_element_id)
            .collect::<Result<Vec<_>, _>>()?;
        let hit = update_web_window(move |view, _window, cx| {
            view.input_text_hit(&ids, x as f32, y as f32, cx)
        })?;
        Ok(match hit {
            Some((id, offset)) => web_number_array([id as f64, f64::from(offset as u32)]),
            None => web_number_array([]),
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getAllText)]
    pub fn get_all_text(&self) -> wasm_bindgen::JsValue {
        let tree = self.tree.lock().unwrap();
        let mut texts = Vec::new();
        if let Some(root_id) = tree.root_id {
            collect_text(root_id, &tree, &mut texts);
        }
        web_string_array(texts)
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getPaintedText)]
    pub fn get_painted_text(&self) -> wasm_bindgen::JsValue {
        let painted = update_web_window(|view, _window, _cx| view.paint_state.painted_text())
            .unwrap_or_default();
        web_string_array(painted)
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = simulateClick)]
    pub fn simulate_click(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
    ) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window_without_view(move |window, cx| {
            crate::automation::dispatch_click(window, cx, x, y, button.unwrap_or(0));
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = simulateMouseDown)]
    pub fn simulate_mouse_down(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
    ) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window_without_view(move |window, cx| {
            crate::automation::dispatch_mouse_down(window, cx, x, y, button.unwrap_or(0));
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = simulateMouseUp)]
    pub fn simulate_mouse_up(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
    ) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window_without_view(move |window, cx| {
            crate::automation::dispatch_mouse_up(window, cx, x, y, button.unwrap_or(0));
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = simulateMouseMove)]
    pub fn simulate_mouse_move(
        &self,
        x: f64,
        y: f64,
        pressed_button: Option<u32>,
    ) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window_without_view(move |window, cx| {
            crate::automation::dispatch_mouse_move(window, cx, x, y, pressed_button);
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = simulateScrollWheel)]
    pub fn simulate_scroll_wheel(
        &self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<(), wasm_bindgen::JsValue> {
        update_web_window_without_view(move |window, cx| {
            crate::automation::dispatch_scroll_wheel(window, cx, x, y, delta_x, delta_y);
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = simulatePinch)]
    pub fn simulate_pinch(
        &self,
        x: f64,
        y: f64,
        delta: f64,
        phase: Option<String>,
    ) -> Result<(), wasm_bindgen::JsValue> {
        let phase = crate::automation::parse_touch_phase(phase.as_deref());
        update_web_window_without_view(move |window, cx| {
            crate::automation::dispatch_pinch(
                window,
                cx,
                x,
                y,
                delta,
                phase,
                gpui::Modifiers::default(),
            );
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = clockPause)]
    pub fn clock_pause(&self) -> Result<f64, wasm_bindgen::JsValue> {
        update_web_window(|view, _window, cx| {
            let now_ms = view.clock.pause();
            cx.notify();
            now_ms
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = clockSet)]
    pub fn clock_set(&self, now_ms: f64) -> Result<f64, wasm_bindgen::JsValue> {
        update_web_window(move |view, _window, cx| {
            let now_ms = view.clock.set_ms(now_ms);
            cx.notify();
            now_ms
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = clockFastForward)]
    pub fn clock_fast_forward(&self, delta_ms: f64) -> Result<f64, wasm_bindgen::JsValue> {
        update_web_window(move |view, _window, cx| {
            let now_ms = view.clock.fast_forward_ms(delta_ms);
            cx.notify();
            now_ms
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = clockResume)]
    pub fn clock_resume(&self) -> Result<f64, wasm_bindgen::JsValue> {
        update_web_window(|view, _window, cx| {
            let now_ms = view.clock.resume();
            cx.notify();
            now_ms
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = setDebugFrameOverlay)]
    pub fn set_debug_frame_overlay(&self, mode: String) -> Result<String, wasm_bindgen::JsValue> {
        let mode = parse_debug_frame_overlay_mode_str(&mode)
            .map_err(|error| wasm_bindgen::JsValue::from_str(&error))?;
        // Graphics init is async. render() sets the overlay before WEB_WINDOW exists.
        if WEB_WINDOW.with(|window| window.borrow().is_none()) {
            PENDING_DEBUG_OVERLAY.with(|pending| *pending.borrow_mut() = Some(mode));
            return Ok(debug_frame_overlay_mode_name(mode).to_string());
        }
        update_web_window(move |_view, window, cx| {
            window.set_debug_frame_overlay_mode(mode);
            cx.notify();
            debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
        })
    }

    #[wasm_bindgen::prelude::wasm_bindgen(js_name = getDebugFrameOverlay)]
    pub fn get_debug_frame_overlay(&self) -> Result<String, wasm_bindgen::JsValue> {
        if WEB_WINDOW.with(|window| window.borrow().is_none()) {
            let pending = PENDING_DEBUG_OVERLAY.with(|pending| *pending.borrow());
            return Ok(debug_frame_overlay_mode_name(
                pending.unwrap_or(gpui::DebugFrameOverlayMode::Hidden),
            )
            .to_string());
        }
        update_web_window(|_view, window, _cx| {
            debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
        })
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd"
))]
impl Drop for GpuixRenderer {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if *self.initialized.lock().unwrap() {
            gpui_macos::set_frame_wake_hook(None);
        }
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
        self.ui_commands.lock().unwrap().take();
    }
}

// ── GPUI View ────────────────────────────────────────────────────────

/// Zero-size canvas that installs the window-level key listeners the JS
/// renderer asked for. Listeners are registered during paint, so they follow
/// the same frame lifecycle as every other GPUI subscription.
fn window_key_events(
    callback: Option<EventCallback>,
    key_down: bool,
    key_up: bool,
    event_id: u64,
) -> impl gpui::IntoElement {
    use gpui::prelude::*;

    gpui::canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            // Root capture runs first in GPUI's key dispatch, before every
            // element listener, so each keystroke gets a fresh id even when an
            // element later stops propagation.
            let callback_down = callback.clone();
            window.on_root_key_event(move |event: &gpui::KeyDownEvent, phase, _window, _cx| {
                if phase == gpui::DispatchPhase::Capture {
                    next_keystroke_id();
                    return;
                }
                if key_down {
                    emit_key_event(
                        &callback_down,
                        event_id,
                        "windowKeyDown",
                        &event.keystroke,
                        Some(event.is_held),
                    );
                }
                // Tab is a navigation key, never text, like in a browser field.
                // Every element listener already ran; stopping here only keeps
                // the platform from inserting "\t" into the focused <input>.
                // The JS host decides whether focus moves.
                if event.keystroke.key == "tab" {
                    _cx.stop_propagation();
                }
            });
            let callback_up = callback.clone();
            window.on_root_key_event(move |event: &gpui::KeyUpEvent, phase, _window, _cx| {
                if phase == gpui::DispatchPhase::Capture {
                    next_keystroke_id();
                    return;
                }
                if key_up {
                    emit_key_event(&callback_up, event_id, "windowKeyUp", &event.keystroke, None);
                }
            });
        },
    )
    .absolute()
    .w(gpui::px(0.0))
    .h(gpui::px(0.0))
}

/// What `onLayout` and `onScrollChange` last reported per element. See
/// `GpuixView::paint_reports`.
#[derive(Default)]
pub(crate) struct PaintReports {
    /// Border-box size last delivered through `onLayout`.
    sizes: HashMap<u64, (f32, f32)>,
    /// Scroll offset last seen for `onScrollChange`. Recorded on the first
    /// paint without an event, so only movement is reported.
    scrolls: HashMap<u64, (f32, f32)>,
}

pub(crate) type SharedPaintReports = Rc<RefCell<PaintReports>>;

/// The root view of a GPUIV window. Custom elements render with its
/// `Context`, so they can create entities, focus handles and subscriptions.
pub struct GpuixView {
    pub(crate) tree: Arc<Mutex<RetainedTree>>,
    pub(crate) event_callback: Option<EventCallback>,
    pub(crate) window_title: String,
    /// Persistent FocusHandles keyed by element ID.
    /// Created lazily for elements with keyboard or focus/blur listeners.
    /// Handles persist across renders so GPUI maintains focus state.
    pub(crate) focus_handles: HashMap<u64, gpui::FocusHandle>,
    /// Latest focus request that arrived before its element had a focus
    /// handle. Consumed in sync_focus_handles once the handle exists.
    pending_focus_element: Option<PendingFocus>,
    /// Active focus/blur subscriptions keyed by element and event type.
    pub(crate) focus_subscriptions: HashMap<(u64, String), gpui::Subscription>,
    /// Registry for custom element types (input, editor, diff, etc.).
    /// Stores factories (one per type) and live instances (one per element ID).
    pub(crate) custom_registry: CustomElementRegistry,
    /// Uploaded `<canvas>` pixel surfaces, shared with the napi methods.
    pub(crate) canvas_surfaces: crate::canvas::CanvasStore,
    /// The element `setPointerCapture` armed, if any.
    pub(crate) pointer_capture_target: Option<u64>,
    /// Persistent ScrollHandles keyed by element ID.
    /// Created lazily for elements with overflow: "scroll" (or per-axis scroll).
    /// Handles persist across renders so GPUI maintains scroll offset state.
    pub(crate) scroll_handles: HashMap<u64, gpui::ScrollHandle>,
    /// Native animation clocks keyed by retained element ID.
    pub(crate) motion_states: HashMap<u64, crate::motion::MotionState>,
    /// Live text selection, shared with the paint closures and the napi methods.
    pub(crate) selection: SharedSelection,
    /// Automation bounds, text-selection registry and paint logs for this
    /// window's current frame. Render installs it as the thread's current
    /// paint state so paint hooks address their own window.
    pub(crate) paint_state: crate::text::paint::SharedPaintState,
    /// Completed-frame snapshot for the JS thread on Windows and Linux.
    pub(crate) painted_frame: Option<crate::automation::SharedPaintedFrame>,
    /// Persistent measurement and scroll state for React-backed virtual lists.
    virtual_lists: HashMap<u64, VirtualListEntry>,
    /// Virtual-list scrolls queued for the next `GpuixView::render`, applied
    /// AFTER `VirtualListEntry::sync` splices that frame's child changes.
    ///
    /// Never applied eagerly: JS computes row indices against the child list it
    /// just committed, but that commit only reaches `gpui::ListState` when the
    /// next render splices it in. An eager `scroll_to` would be shifted a
    /// second time by `splice_focusable` and land on the wrong row.
    pending_list_scrolls: HashMap<u64, gpui::ListOffset>,
    /// Latest pointer sample and list during selection edge scrolling.
    selection_drag_position: Option<gpui::Point<gpui::Pixels>>,
    selection_scroll_list: Option<u64>,
    selection_scroll_task: Option<gpui::Task<()>>,
    /// Motion / review clock. Live wall time unless automation freezes it.
    pub(crate) clock: crate::automation::AutomationClock,
    /// Resolved `highlight` state, keyed by the element that declared it.
    /// Empty in every app that does not use search.
    highlights: HashMap<u64, HighlightCacheEntry>,
    /// What `onLayout` and `onScrollChange` last reported, for the elements
    /// that have the listener. Shared with the paint closures that compare
    /// against it.
    paint_reports: SharedPaintReports,
    /// Retained text layouts across frames. See [`RetainedTextLayouts`].
    text_layouts: RetainedTextLayouts,
    /// Whether the JS renderer asked for window-level key events, and the
    /// event id (generation) they belong to. A queued event from an old root
    /// carries a stale id and must not enter its replacement.
    pub(crate) window_key_down: bool,
    pub(crate) window_key_up: bool,
    pub(crate) window_key_event_id: u64,
    /// While `windowShouldClose` is observed, an OS close attempt is vetoed
    /// and emitted instead; JS closes for real through `closeWindow()`.
    pub(crate) window_should_close: bool,
    /// While `appReopen` is observed, a Dock-icon relaunch emits instead of
    /// doing nothing (a running bun process has no second instance to spawn).
    pub(crate) app_reopen: bool,
    pub(crate) window_selection_change: bool,
    pub(crate) window_selection_event_id: u64,
    /// Last identity delivered through `selectionChange`. Only written once an
    /// event is really queued, so adding the listener later still reports.
    reported_selection: Option<u64>,
}

impl GpuixView {
    pub(crate) fn new(
        tree: Arc<Mutex<RetainedTree>>,
        event_callback: Option<EventCallback>,
        window_title: String,
        selection: SharedSelection,
        canvas_surfaces: crate::canvas::CanvasStore,
    ) -> Self {
        Self {
            tree,
            event_callback,
            window_title,
            focus_handles: HashMap::new(),
            pending_focus_element: None,
            focus_subscriptions: HashMap::new(),
            custom_registry: CustomElementRegistry::with_defaults(),
            canvas_surfaces,
            pointer_capture_target: None,
            scroll_handles: HashMap::new(),
            motion_states: HashMap::new(),
            selection,
            paint_state: std::sync::Arc::new(crate::text::paint::WindowPaintState::new()),
            painted_frame: None,
            virtual_lists: HashMap::new(),
            pending_list_scrolls: HashMap::new(),
            selection_drag_position: None,
            selection_scroll_list: None,
            selection_scroll_task: None,
            clock: crate::automation::AutomationClock::new(),
            highlights: HashMap::new(),
            paint_reports: SharedPaintReports::default(),
            text_layouts: RetainedTextLayouts::default(),
            window_key_down: false,
            window_key_up: false,
            window_key_event_id: 0,
            window_should_close: false,
            app_reopen: false,
            window_selection_change: false,
            window_selection_event_id: 0,
            reported_selection: None,
        }
    }

    pub(crate) fn set_selection_change_listener(&mut self, enabled: bool, event_id: u64) {
        self.window_selection_change = enabled;
        self.window_selection_event_id = event_id;
        self.reported_selection = None;
    }

    /// Set a scroll offset on a virtual list (scrollbar semantics) or a plain
    /// scroll container. Ids that own neither state are ignored.
    pub(crate) fn apply_scroll_to(&mut self, id: u64, x: f32, y: f32) {
        if let Some(entry) = self.virtual_lists.get(&id) {
            entry
                .state
                .set_offset_from_scrollbar(gpui::point(gpui::px(x), gpui::px(y)));
        } else if let Some(handle) = self.scroll_handles.get(&id) {
            handle.set_offset(gpui::point(gpui::px(x), gpui::px(y)));
        }
    }

    /// Scroll a virtual list to an item on the next render (after that frame's
    /// child splice), or a plain scroll container's handle right away.
    pub(crate) fn apply_scroll_to_item(&mut self, id: u64, index: usize, offset_in_item: f32) {
        if self.virtual_lists.contains_key(&id) {
            queue_virtual_list_scroll(&mut self.pending_list_scrolls, id, index, offset_in_item);
        } else if let Some(handle) = self.scroll_handles.get(&id) {
            handle.scroll_to_item(index);
        }
    }

    pub(crate) fn scroll_offset(&self, id: u64) -> Option<[f64; 2]> {
        if let Some(entry) = self.virtual_lists.get(&id) {
            let offset = entry.state.scroll_px_offset_for_scrollbar();
            Some([
                f64::from(f32::from(offset.x)),
                f64::from(f32::from(offset.y)),
            ])
        } else {
            self.scroll_handles.get(&id).map(|handle| {
                let offset = handle.offset();
                [
                    f64::from(f32::from(offset.x)),
                    f64::from(f32::from(offset.y)),
                ]
            })
        }
    }

    pub(crate) fn set_live_image(
        &mut self,
        id: u64,
        image: std::sync::Arc<gpui::RenderImage>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> std::result::Result<(), String> {
        {
            let tree = self.tree.lock().unwrap();
            let element = tree
                .elements
                .get(&id)
                .ok_or_else(|| format!("Unknown element id {id}"))?;
            if element.element_type != "img" {
                return Err(format!(
                    "setImage is only valid on <img>, got <{}>",
                    element.element_type
                ));
            }
        }
        let previous = self.custom_registry.set_live_image(id, image)?;
        if let Some(previous) = previous {
            window.drop_image(previous).ok();
        }
        cx.notify();
        window.refresh();
        Ok(())
    }

    pub(crate) fn set_image_pixels(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        bytes: Vec<u8>,
        format: crate::custom_elements::img::PixelFormat,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> std::result::Result<(), String> {
        let image =
            crate::custom_elements::img::render_image_from_pixels(width, height, bytes, format)?;
        self.set_live_image(id, image, window, cx)
    }

    pub(crate) fn set_encoded_image(
        &mut self,
        id: u64,
        bytes: Vec<u8>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> std::result::Result<(), String> {
        let image =
            crate::custom_elements::img::render_image_from_encoded(bytes, cx.svg_renderer())?;
        self.set_live_image(id, image, window, cx)
    }

    /// Adds the fonts in `bytes` to the window's text system and repaints, so
    /// text that names one of them picks it up. Shared by the test renderer;
    /// production loads fonts on the App thread through
    /// `GpuixRenderer::add_fonts`, which works before any window exists.
    pub(crate) fn register_font(
        &mut self,
        bytes: Vec<u8>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> std::result::Result<(), String> {
        check_font(&bytes)?;
        window
            .text_system()
            .add_fonts(vec![std::borrow::Cow::Owned(bytes)])
            .map_err(|error| error.to_string())?;
        cx.notify();
        window.refresh();
        Ok(())
    }

    pub(crate) fn scroll_element_into_view(&mut self, id: u64) -> bool {
        let Some((scroller_id, child_index)) = self.scroll_target(id) else {
            return false;
        };
        if self.scroll_virtual_list_to_item(scroller_id, child_index, 0.0) {
            return true;
        }
        if let Some(handle) = self.scroll_handles.get(&scroller_id) {
            handle.scroll_to_item(child_index);
            return true;
        }
        false
    }

    fn scroll_target(&self, id: u64) -> Option<(u64, usize)> {
        let tree = self.tree.lock().unwrap();
        let mut current = id;
        loop {
            let element = tree.elements.get(&current)?;
            let parent_id = element.parent?;
            let parent = tree.elements.get(&parent_id)?;
            let index = parent.children.iter().position(|child| *child == current)?;
            if let Some(entry) = self.virtual_lists.get(&parent_id) {
                return Some((parent_id, entry.logical_index_of(current)?));
            }
            if self.scroll_handles.contains_key(&parent_id) {
                return Some((parent_id, index));
            }
            current = parent_id;
        }
    }

    /// Emit `selectionChange` when the selected range set changed this frame.
    ///
    /// Reads the same `SelectionState` as `getSelectedText`. Keyed on identity
    /// so an unchanged frame does not emit. Empty on mount is not a change.
    /// `reported_selection` is written only when an event is queued, so adding
    /// `onSelectionChange` later still reports a live selection.
    fn emit_selection_change(&mut self, callback: &Option<EventCallback>) {
        if !self.window_selection_change {
            return;
        }
        let selection = self.selection.lock();
        let identity = selection.identity();
        if self.reported_selection == Some(identity) {
            return;
        }
        if identity == 0 && self.reported_selection.is_none() {
            return;
        }
        let value = selection.selected_text();
        drop(selection);
        self.reported_selection = Some(identity);
        emit_event_full(
            callback,
            self.window_selection_event_id,
            // `windowSelectionChange`, not upstream's `selectionChange`: our
            // `<input>`/`<textarea>` push-selection model already emits a
            // per-element `selectionChange`, and the JS registry dispatches on
            // the event type first. The Vue side normalizes back to
            // `selectionChange` before the app handler runs.
            "windowSelectionChange",
            |payload| {
                payload.value = value;
            },
        );
    }

    fn build_virtual_child(
        &mut self,
        list_id: u64,
        index: usize,
        expected_child_id: u64,
        inherited: Inherited,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::AnyElement {
        use gpui::prelude::*;

        let row_focus_handle = self.virtual_lists.get_mut(&list_id).and_then(|entry| {
            entry.seen_rows.insert(expected_child_id);
            (entry.child_at(index) == Some(expected_child_id))
                .then(|| {
                    index
                        .checked_sub(entry.window_start)
                        .and_then(|offset| entry.row_focus_handles.get(offset).cloned())
                })
                .flatten()
                .flatten()
        });

        let tree_arc = self.tree.clone();
        let tree = tree_arc.lock().unwrap();
        let window_start = self
            .virtual_lists
            .get(&list_id)
            .map(|entry| entry.window_start)
            .unwrap_or(0);
        let child_matches = tree.elements.get(&list_id).and_then(|list| {
            index
                .checked_sub(window_start)
                .and_then(|offset| list.children.get(offset))
        }) == Some(&expected_child_id);
        if !child_matches {
            let height = self
                .virtual_lists
                .get(&list_id)
                .and_then(|entry| entry.config.estimated_item_height)
                .unwrap_or(1.0);
            return unmounted_virtual_row(height);
        }

        let callback = self.event_callback.clone();
        let now = self.clock.now();
        let (motion_active, motion_settled) =
            sync_motion_states(&tree, &mut self.motion_states, now);
        let mut highlight_events = Vec::new();

        // Re-resolve against the tree as it is NOW. gpui calls this during
        // layout and prepaint, after the root render returned, and on Windows
        // and Linux the Node thread can commit new text in between. Reusing the
        // captured ranges would paint a wash over the wrong glyphs, or at a byte
        // offset that is no longer a character boundary.
        let mut inherited = inherited;
        if let Some(declaration) = inherited.highlight.as_ref().map(|ctx| ctx.declaration) {
            inherited.highlight = tree
                .elements
                .get(&declaration)
                .and_then(|element| element.custom_props().get("highlight"))
                .and_then(|value| {
                    resolve_highlight(
                        &mut self.highlights,
                        &tree,
                        declaration,
                        value,
                        &Theme::dark(),
                        false,
                    )
                })
                .map(|(context, _)| context);
        }

        let keyboard_focus = self.keyboard_focus_path(&tree, window, cx);
        let mut build_ctx = BuildCtx {
            tree: &tree,
            event_callback: &callback,
            focus_handles: &self.focus_handles,
            scroll_handles: &mut self.scroll_handles,
            custom_registry: &mut self.custom_registry,
            canvas_surfaces: &self.canvas_surfaces,
            pointer_capture_target: self.pointer_capture_target,
            virtual_lists: &mut self.virtual_lists,
            pending_list_scrolls: &mut self.pending_list_scrolls,
            motion_states: &mut self.motion_states,
            now,
            selection: self.selection.clone(),
            inherited,
            highlights: &mut self.highlights,
            highlight_events: &mut highlight_events,
            paint_reports: &self.paint_reports,
            keyboard_focus,
            text_layouts: &mut self.text_layouts,
        };
        let child = build_element(expected_child_id, &mut build_ctx, window, cx);
        emit_highlight_events(&callback, &highlight_events);
        emit_motion_settled(&callback, &tree, &motion_settled);
        if motion_active {
            window.request_animation_frame();
        }
        let Some(focus_handle) = row_focus_handle else {
            return child;
        };
        gpui::div()
            .id(gpui::SharedString::from(format!(
                "__gpuix_virtual_row_{}_{}",
                list_id, expected_child_id
            )))
            .w_full()
            .track_focus(&focus_handle)
            .child(child)
            .into_any_element()
    }

    pub(crate) fn scroll_virtual_list_to_item(
        &mut self,
        id: u64,
        index: usize,
        offset_in_item: f32,
    ) -> bool {
        if !self.virtual_lists.contains_key(&id) {
            return false;
        }
        queue_virtual_list_scroll(&mut self.pending_list_scrolls, id, index, offset_in_item);
        emit_event_full(&self.event_callback, id, "visibleRange", |payload| {
            payload.start_index = Some(index as f64);
            payload.end_index = Some((index + 1) as f64);
        });
        true
    }

    /// The list's logical scroll anchor as
    /// `[item_ix, offset_in_item_px, viewport_height_px]`.
    ///
    /// `item_ix == item count` is gpui's at-end sentinel (a bottom-aligned
    /// list resting at its very end); the viewport height is what lets a
    /// caller convert that into a position relative to the trailing rows.
    pub(crate) fn virtual_list_scroll_top(&self, id: u64) -> Option<[f64; 3]> {
        let state = &self.virtual_lists.get(&id)?.state;
        let top = state.logical_scroll_top();
        Some([
            top.item_ix as f64,
            f64::from(f32::from(top.offset_in_item)),
            f64::from(f32::from(state.viewport_bounds().size.height)),
        ])
    }

    /// Geometry for sticky-header decisions: `[anchorIndex, viewportX, Y, W,
    /// H]`, plus `[itemX, itemY, itemW, itemH]` when the item is at or below
    /// the scroll anchor and measured. An item above the anchor (or not yet
    /// measured) has no pixel bounds — `anchorIndex` still answers "has this
    /// header scrolled past the top".
    pub(crate) fn virtual_list_geometry(&self, id: u64, index: usize) -> Option<Vec<f64>> {
        let state = &self.virtual_lists.get(&id)?.state;
        let anchor = state.logical_scroll_top();
        let viewport = state.viewport_bounds();
        let mut out = vec![
            anchor.item_ix as f64,
            f64::from(f32::from(viewport.origin.x)),
            f64::from(f32::from(viewport.origin.y)),
            f64::from(f32::from(viewport.size.width)),
            f64::from(f32::from(viewport.size.height)),
        ];
        if let Some(bounds) = state.bounds_for_item(index) {
            out.extend([
                f64::from(f32::from(bounds.origin.x)),
                f64::from(f32::from(bounds.origin.y)),
                f64::from(f32::from(bounds.size.width)),
                f64::from(f32::from(bounds.size.height)),
            ]);
        }
        Some(out)
    }

    pub(crate) fn set_virtual_list_offset(&self, id: u64, x: f32, y: f32) -> bool {
        let Some(entry) = self.virtual_lists.get(&id) else {
            return false;
        };
        entry
            .state
            .set_offset_from_scrollbar(gpui::point(gpui::px(x), gpui::px(y)));
        true
    }

    pub(crate) fn virtual_list_offset(&self, id: u64) -> Option<[f64; 2]> {
        let offset = self
            .virtual_lists
            .get(&id)?
            .state
            .scroll_px_offset_for_scrollbar();
        Some([
            f64::from(f32::from(offset.x)),
            f64::from(f32::from(offset.y)),
        ])
    }

    pub(crate) fn reveal_virtual_list_ancestor(&mut self, id: u64) -> bool {
        let tree_arc = self.tree.clone();
        let tree = tree_arc.lock().unwrap();
        let mut current = id;
        let location = loop {
            let Some(parent_id) = tree
                .elements
                .get(&current)
                .and_then(|element| element.parent)
            else {
                break None;
            };
            // The virtual list stores only the windowed slice of children, so
            // the child position must be converted to the logical item index —
            // a windowStart of 50 plus child 5 is item 55.
            if let Some(entry) = self.virtual_lists.get(&parent_id) {
                break entry
                    .logical_index_of(current)
                    .map(|index| (parent_id, index));
            }
            current = parent_id;
        };
        drop(tree);

        let Some((list_id, index)) = location else {
            return false;
        };
        self.scroll_virtual_list_to_item(list_id, index, 0.0)
    }
}

/// Everything `build_element` threads through the tree.
///
/// Split into a struct because the recursion needs eight-plus shared references
/// and adding one more to every call site is how this file rots. `window` and
/// `cx` stay separate parameters: they are `&mut` and gpui reborrows them.
/// Two-level cache for one element's `highlight`.
///
/// The group list is keyed by `search_revision`, which a query change does NOT
/// move, so typing in a find bar never re-walks or re-folds text. The matches
/// are additionally keyed by the matcher hash, which excludes `activeIndex` and
/// the colours, so moving the find cursor only re-colours what it already found.
///
/// Do not key the group list on `subtree_revision`: `highlight` is a custom
/// prop, so every keystroke moves that revision and the cache would do nothing.
struct HighlightCacheEntry {
    revision: u64,
    groups: Arc<crate::text::GroupList>,
    matcher_hash: u64,
    /// The spec plus the located matches. Ordinals and colours are decided at
    /// paint, so a colour or `activeIndex` change reuses this whole value.
    context: Arc<crate::text::HighlightContext>,
    /// Last identity delivered through `onHighlight`. Only written once an
    /// event is really queued, so adding the listener later still reports.
    reported: Option<u64>,
}

#[cfg(feature = "test-support")]
#[napi(object)]
pub struct TestResourceStats {
    pub retained_elements: u32,
    pub interned_styles: u32,
    pub focus_handles: u32,
    pub focus_subscriptions: u32,
    pub scroll_handles: u32,
    pub motion_states: u32,
    pub virtual_lists: u32,
    pub highlight_entries: u32,
    pub custom_elements: u32,
    pub live_images: u32,
    pub canvas_surfaces: u32,
    pub canvas_tiles: u32,
    pub retired_canvas_images: u32,
    pub syntax_documents: u32,
    pub syntax_retained_bytes: f64,
}

#[cfg(feature = "test-support")]
impl GpuixView {
    pub(crate) fn resource_stats(&self) -> TestResourceStats {
        let tree = self.tree.lock().unwrap();
        let (custom_elements, live_images) = self.custom_registry.resource_counts();
        let (canvas_surfaces, canvas_tiles, retired_canvas_images) =
            self.canvas_surfaces.resource_counts();
        let syntax = crate::syntax::cache::stats();
        TestResourceStats {
            retained_elements: tree.elements.len() as u32,
            interned_styles: tree.styles.len() as u32,
            focus_handles: self.focus_handles.len() as u32,
            focus_subscriptions: self.focus_subscriptions.len() as u32,
            scroll_handles: self.scroll_handles.len() as u32,
            motion_states: self.motion_states.len() as u32,
            virtual_lists: self.virtual_lists.len() as u32,
            highlight_entries: self.highlights.len() as u32,
            custom_elements: custom_elements as u32,
            live_images: live_images as u32,
            canvas_surfaces: canvas_surfaces as u32,
            canvas_tiles: canvas_tiles as u32,
            retired_canvas_images: retired_canvas_images as u32,
            syntax_documents: syntax.documents as u32,
            syntax_retained_bytes: syntax.retained_bytes as f64,
        }
    }
}

fn emit_highlight_events(callback: &Option<EventCallback>, events: &[(u64, usize)]) {
    for &(id, total) in events {
        emit_event_full(callback, id, "highlight", |payload| {
            payload.match_count = Some(total as f64);
        });
    }
}

fn emit_motion_settled(
    callback: &Option<EventCallback>,
    tree: &crate::retained_tree::RetainedTree,
    completions: &[(u64, u64)],
) {
    for &(id, generation) in completions {
        let Some(element) = tree.elements.get(&id) else {
            continue;
        };
        if !element.events().contains("motionComplete") {
            continue;
        }
        emit_event_full(callback, id, "motionComplete", |payload| {
            payload.motion_generation = Some(generation as f64);
        });
    }
}

/// Advance every declared motion track once per frame, before the build.
///
/// Walking `tree.motion_ids` instead of hooking the build means offscreen
/// virtual-list rows keep advancing and settle on schedule — a build only
/// visits mounted children, and exit animations must finish even when the
/// row is outside the window.
fn sync_motion_states(
    tree: &crate::retained_tree::RetainedTree,
    states: &mut HashMap<u64, crate::motion::MotionState>,
    now: web_time::Instant,
) -> (bool, Vec<(u64, u64)>) {
    states.retain(|id, _| tree.motion_ids.contains(id));
    let mut active = false;
    let mut settled = Vec::new();

    for &id in &tree.motion_ids {
        let Some(source) = tree
            .elements
            .get(&id)
            .and_then(|element| element.custom_props().get("motion"))
        else {
            continue;
        };
        let state = match states.entry(id) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                match crate::motion::MotionState::new(source, now) {
                    Ok(state) => entry.insert(state),
                    Err(error) => {
                        log::warn!("Invalid motion description for element {id}: {error}");
                        entry.insert(crate::motion::MotionState::invalid(source, now))
                    }
                }
            }
        };
        if let Err(error) = state.sync(source, now) {
            log::warn!("Invalid motion update for element {id}: {error}");
        }
        let frame = state.frame(now);
        active |= frame.active;
        if frame.just_settled {
            settled.push((id, frame.generation));
        }
    }

    (active, settled)
}

/// Resolve one element's `highlight` prop, reusing both cache levels.
///
/// Returns the context, plus the match count when `has_listener` and the result
/// differs from the last one this element reported. Identity, not count:
/// swapping a query for a different one with the same number of hits is still a
/// new result.
fn resolve_highlight(
    cache: &mut HashMap<u64, HighlightCacheEntry>,
    tree: &RetainedTree,
    id: u64,
    value: &serde_json::Value,
    theme: &Theme,
    has_listener: bool,
) -> Option<(Arc<crate::text::HighlightContext>, Option<usize>)> {
    let set = crate::text::HighlightSet::parse(value, theme)?;
    // `search_revision`, NOT `subtree_revision`: `highlight` is a custom prop,
    // so the general revision moves on every keystroke and this cache would
    // never hit for the one case it exists for.
    let revision = tree.elements.get(&id)?.search_revision;
    let matcher_hash = set.matcher_hash();

    let cached = cache
        .get(&id)
        .filter(|entry| entry.revision == revision && entry.matcher_hash == matcher_hash);
    let context = match cached {
        // Nothing moved at all. Returning the same `Arc` keeps the whole
        // subtree's inherited value identical, which the cache tests assert.
        Some(entry) if entry.context.set == set => entry.context.clone(),
        // Same matches, different colours or find cursor: reuse the located
        // matches and swap only the spec. No text is scanned.
        Some(entry) => {
            let context = Arc::new(crate::text::HighlightContext {
                declaration: id,
                set,
                matches: entry.context.matches.clone(),
            });
            cache.get_mut(&id)?.context = context.clone();
            context
        }
        None => {
            let groups = match cache.get(&id) {
                Some(entry) if entry.revision == revision => entry.groups.clone(),
                _ => Arc::new(crate::text::GroupList::collect(tree, id)),
            };
            let context = Arc::new(crate::text::HighlightContext {
                declaration: id,
                matches: Arc::new(crate::text::search::resolve(&groups, &set)),
                set,
            });
            let reported = cache.get(&id).and_then(|entry| entry.reported);
            cache.insert(
                id,
                HighlightCacheEntry {
                    revision,
                    groups,
                    matcher_hash,
                    context: context.clone(),
                    reported,
                },
            );
            context
        }
    };

    if !has_listener {
        return Some((context, None));
    }
    let identity = context.matches.identity();
    let entry = cache.get_mut(&id)?;
    if entry.reported == Some(identity) {
        return Some((context, None));
    }
    entry.reported = Some(identity);
    let total = context.matches.total;
    Some((context, Some(total)))
}

pub(crate) struct BuildCtx<'a> {
    pub tree: &'a RetainedTree,
    pub event_callback: &'a Option<EventCallback>,
    pub focus_handles: &'a HashMap<u64, gpui::FocusHandle>,
    pub scroll_handles: &'a mut HashMap<u64, gpui::ScrollHandle>,
    pub custom_registry: &'a mut CustomElementRegistry,
    /// Uploaded `<canvas>` pixel surfaces, keyed by host element id.
    pub canvas_surfaces: &'a crate::canvas::CanvasStore,
    /// The element `setPointerCapture` armed, if any. A build-time flag:
    /// arming happens through gpui's `capture_pointer()`, which takes effect
    /// on the element's next press.
    pub pointer_capture_target: Option<u64>,
    virtual_lists: &'a mut HashMap<u64, VirtualListEntry>,
    pub pending_list_scrolls: &'a mut HashMap<u64, gpui::ListOffset>,
    pub motion_states: &'a mut HashMap<u64, crate::motion::MotionState>,
    pub now: web_time::Instant,
    pub selection: SharedSelection,
    /// Inherited text state, resolved the way CSS inherits it. The renderer's
    /// own theme only seeds the root selection wash; custom elements resolve
    /// their own theme from their `theme` prop.
    pub inherited: Inherited,
    /// Persistent `highlight` caches, keyed by the declaring element.
    highlights: &'a mut HashMap<u64, HighlightCacheEntry>,
    /// `onHighlight` payloads queued during the build.
    ///
    /// Never emitted inline: a handler that calls `setState` repaints, which
    /// would re-enter the build and emit again. They are flushed once the root
    /// build has returned.
    highlight_events: &'a mut Vec<(u64, usize)>,
    /// What `onLayout`/`onScrollChange` last reported, shared with the paint
    /// closures.
    paint_reports: &'a SharedPaintReports,
    /// The control holding keyboard focus and its ancestors. See
    /// `GpuixView::keyboard_focus_path`.
    pub keyboard_focus: Option<std::sync::Arc<[u64]>>,
    /// Retained gpui text layouts for host text runs. See [`RetainedTextLayouts`].
    pub text_layouts: &'a mut RetainedTextLayouts,
}

/// One retained gpui [`gpui::TextLayout`] per host text run, kept across
/// frames so gpui can reuse a run's measurements when its text, resolved
/// style and wrap width are unchanged (see `TextLayout::retained`). Without
/// it every frame re-shapes and re-wraps every `<text>` in the tree, which
/// was most of Taffy's time in a frame over a large text tree.
///
/// Only runs built this frame or last frame are kept: `begin_frame` drops
/// whatever the previous frame did not build, so removed elements and rows a
/// virtual list scrolled away release their layouts.
#[derive(Default)]
pub(crate) struct RetainedTextLayouts {
    current: rustc_hash::FxHashMap<u64, gpui::TextLayout>,
    previous: rustc_hash::FxHashMap<u64, gpui::TextLayout>,
}

impl RetainedTextLayouts {
    /// Called once per root render, before any run is built.
    fn begin_frame(&mut self) {
        std::mem::swap(&mut self.current, &mut self.previous);
        self.current.clear();
    }

    /// The retained layout for `id`'s run. A second build of the same run in
    /// one frame (gpui may build a virtual-list row more than once) gets a
    /// fresh, unshared layout: two live elements must never share one, since
    /// each `request_layout` restarts its in-frame state.
    fn layout_for(&mut self, id: u64) -> gpui::TextLayout {
        if self.current.contains_key(&id) {
            return gpui::TextLayout::default();
        }
        let layout = self
            .previous
            .remove(&id)
            .unwrap_or_else(gpui::TextLayout::retained);
        self.current.insert(id, layout.clone());
        layout
    }
}

/// Style properties that cascade into descendants.
///
/// Not `Copy`: `highlight` holds an `Arc`. Every call site must clone
/// explicitly, including the deferred `build_virtual_child` callback, which gpui
/// may run more than once per frame.
#[derive(Clone)]
pub(crate) struct Inherited {
    /// False once an ancestor sets `userSelect: "none"`.
    pub selectable: bool,
    /// A visual-only overlay suppresses host hitboxes and listeners throughout
    /// its subtree; `pointerEvents: "none"` alone does not inherit in GPUIV.
    pub pass_through: bool,
    /// Selection wash colour for this subtree.
    pub selection_wash: gpui::Hsla,
    /// The nearest ancestor's `highlight`, resolved. `None` in every app that
    /// does not use search. It carries the declaring element id, which is what
    /// a virtual-list row re-resolves against: that row is built after the root
    /// render returns, and on Windows and Linux the Node thread can edit text
    /// in between, so a stale range would paint over the wrong glyphs.
    pub highlight: Option<Arc<crate::text::HighlightContext>>,
}

impl Inherited {
    fn root(theme: &Theme) -> Self {
        let mut wash = theme.accent;
        wash.a = 0.35;
        Self {
            selectable: true,
            pass_through: false,
            selection_wash: wash,
            highlight: None,
        }
    }

    /// Apply the inheritable parts of `style` for the subtree below it.
    fn descend(mut self, style: Option<&StyleDesc>) -> Self {
        let Some(style) = style else { return self };
        match style.user_select.as_deref() {
            Some("none") => self.selectable = false,
            Some("text") | Some("auto") => self.selectable = true,
            _ => {}
        }
        if let Some(color) = style
            .selection_color
            .as_deref()
            .and_then(crate::color::parse_color_rgba)
        {
            self.selection_wash = color.into();
        }
        self
    }
}

fn json_usize(value: &serde_json::Value) -> Option<usize> {
    value
        .as_u64()
        .map(|n| n as usize)
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| *n >= 0.0 && n.is_finite())
                .map(|n| n as usize)
        })
        .or_else(|| value.as_i64().filter(|n| *n >= 0).map(|n| n as usize))
}

fn window_start_from_element(element: &crate::retained_tree::RetainedElement) -> usize {
    element.custom_props()
        .get("windowStart")
        .and_then(json_usize)
        .unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq)]
struct VirtualListConfig {
    alignment: gpui::ListAlignment,
    follow_tail: bool,
    overdraw: f32,
    estimated_item_height: Option<f32>,
    item_count: Option<usize>,
}

impl VirtualListConfig {
    fn from_element(element: &crate::retained_tree::RetainedElement) -> Self {
        let prop = |key: &str| element.custom_props().get(key);
        let alignment = match prop("alignment").and_then(serde_json::Value::as_str) {
            Some("bottom") => gpui::ListAlignment::Bottom,
            _ => gpui::ListAlignment::Top,
        };
        let follow_tail = prop("followTail")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let overdraw = prop("overdraw")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(512.0)
            .max(0.0) as f32;
        let estimated_item_height = prop("estimatedItemHeight")
            .and_then(serde_json::Value::as_f64)
            .filter(|height| *height > 0.0)
            .map(|height| height as f32);
        let item_count = estimated_item_height.and_then(|_| prop("itemCount").and_then(json_usize));
        Self {
            alignment,
            follow_tail,
            overdraw,
            estimated_item_height,
            item_count,
        }
    }

    fn logical_count(self, child_len: usize) -> usize {
        self.item_count.unwrap_or(child_len)
    }

    fn make_state(
        self,
        item_count: usize,
        focus_handles: &[Option<gpui::FocusHandle>],
    ) -> gpui::ListState {
        let mut state = gpui::ListState::new(item_count, self.alignment, gpui::px(self.overdraw));
        if focus_handles.len() == item_count {
            state.splice_focusable(0..item_count, focus_handles.iter().cloned());
        } else {
            state.splice_focusable(0..item_count, (0..item_count).map(|_| None));
        }
        if let Some(height) = self.estimated_item_height {
            state = state.with_uniform_item_height(gpui::px(height));
        }
        if self.follow_tail {
            state.set_follow_mode(gpui::FollowMode::Tail);
        }
        state
    }
}

struct VirtualListEntry {
    state: gpui::ListState,
    config: VirtualListConfig,
    window_start: usize,
    child_ids: Vec<u64>,
    child_revisions: Vec<u64>,
    row_focus_handles: Vec<Option<gpui::FocusHandle>>,
    seen_rows: HashSet<u64>,
}

impl VirtualListEntry {
    fn new(
        config: VirtualListConfig,
        window_start: usize,
        child_ids: Vec<u64>,
        child_revisions: Vec<u64>,
        row_focus_handles: Vec<Option<gpui::FocusHandle>>,
    ) -> Self {
        let item_count = config.logical_count(child_ids.len());
        let state = config.make_state(item_count, &row_focus_handles);
        if row_focus_handles.len() != item_count {
            for (offset, handle) in row_focus_handles.iter().enumerate() {
                if handle.is_some() {
                    let logical = window_start + offset;
                    if logical < item_count {
                        state.splice_focusable(
                            logical..logical + 1,
                            std::iter::once(handle.clone()),
                        );
                    }
                }
            }
        }
        Self {
            state,
            config,
            window_start,
            child_ids,
            child_revisions,
            row_focus_handles,
            seen_rows: HashSet::new(),
        }
    }

    fn child_at(&self, logical_index: usize) -> Option<u64> {
        logical_index
            .checked_sub(self.window_start)
            .and_then(|offset| self.child_ids.get(offset).copied())
    }

    fn logical_index_of(&self, child_id: u64) -> Option<usize> {
        self.child_ids
            .iter()
            .position(|id| *id == child_id)
            .map(|offset| self.window_start + offset)
    }

    fn sync(
        &mut self,
        config: VirtualListConfig,
        window_start: usize,
        child_ids: Vec<u64>,
        child_revisions: Vec<u64>,
        focusable_rows: &HashSet<u64>,
        cx: &mut gpui::Context<GpuixView>,
    ) {
        let focus_unchanged = self.child_ids == child_ids
            && self.row_focus_handles.len() == child_ids.len()
            && self
                .child_ids
                .iter()
                .zip(&self.row_focus_handles)
                .all(|(id, handle)| handle.is_some() == focusable_rows.contains(id));
        if self.config == config
            && self.window_start == window_start
            && focus_unchanged
            && self.child_revisions == child_revisions
        {
            return;
        }

        let old_rows: HashMap<u64, (u64, Option<gpui::FocusHandle>)> = self
            .child_ids
            .iter()
            .copied()
            .zip(self.child_revisions.iter().copied())
            .zip(self.row_focus_handles.iter().cloned())
            .map(|((id, revision), focus_handle)| (id, (revision, focus_handle)))
            .collect();
        let row_focus_handles: Vec<Option<gpui::FocusHandle>> = child_ids
            .iter()
            .map(|id| {
                focusable_rows.contains(id).then(|| {
                    old_rows
                        .get(id)
                        .and_then(|(_, focus_handle)| focus_handle.clone())
                        .unwrap_or_else(|| cx.focus_handle())
                })
            })
            .collect();
        if self.config != config {
            let scroll_top = self.state.logical_scroll_top();
            let should_follow =
                config.follow_tail && (!self.config.follow_tail || self.state.is_following_tail());
            let mut replacement = Self::new(
                config,
                window_start,
                child_ids,
                child_revisions,
                row_focus_handles,
            );
            replacement.seen_rows = std::mem::take(&mut self.seen_rows);
            replacement
                .seen_rows
                .retain(|id| replacement.child_ids.contains(id));
            if !should_follow {
                replacement.state.scroll_to(scroll_top);
            }
            *self = replacement;
            return;
        }

        // gpui anchors a list on a logical item, so splicing rows in at the
        // front keeps the rows already on screen and pushes the new ones above
        // the viewport. A browser anchors too, but suppresses it at scrollTop 0,
        // so a prepend is visible. Match the browser: remember a list pinned to
        // the top and put it back after the splice.
        //
        // While the content is shorter than the viewport gpui re-anchors to
        // item 0 every layout, so the drift only appears once the list
        // overflows. That is why `example-app` looked stuck at two rows.
        //
        // The guard is `is_following_tail()`, not `config.follow_tail`: a
        // following list that does not fill its viewport also ends layout
        // anchored at {0, 0}, and `scroll_to` would call `stop_following` on it.
        // Once the user scrolls up to the top, following is already stopped, so
        // a top-aligned `followTail` list still gets the browser behaviour.
        let top = self.state.logical_scroll_top();
        let was_pinned_to_top = matches!(config.alignment, gpui::ListAlignment::Top)
            && !self.state.is_following_tail()
            && top.item_ix == 0
            && top.offset_in_item <= gpui::px(0.0);

        // A windowed list's children are a sliding viewport. Splicing by
        // child position would treat a scroll as a rewrite of items 0..N.
        if config.item_count.is_none() && self.child_ids != child_ids {
            let prefix = self
                .child_ids
                .iter()
                .zip(&child_ids)
                .take_while(|(old, new)| old == new)
                .count();
            let suffix = self.child_ids[prefix..]
                .iter()
                .rev()
                .zip(child_ids[prefix..].iter().rev())
                .take_while(|(old, new)| old == new)
                .count();
            self.state.splice_focusable(
                prefix..self.child_ids.len().saturating_sub(suffix),
                row_focus_handles[prefix..row_focus_handles.len().saturating_sub(suffix)]
                    .iter()
                    .cloned(),
            );
            if let Some(height) = config.estimated_item_height {
                self.state = self
                    .state
                    .clone()
                    .with_uniform_item_height(gpui::px(height));
            }
        }

        for (offset, (&id, focus_handle)) in child_ids.iter().zip(&row_focus_handles).enumerate() {
            let logical = window_start + offset;
            let focusability_changed = old_rows
                .get(&id)
                .is_some_and(|(_, old_handle)| old_handle.is_some() != focus_handle.is_some());
            if focusability_changed {
                self.state
                    .splice_focusable(logical..logical + 1, std::iter::once(focus_handle.clone()));
            }
        }

        let mut changed_start = None;
        for (offset, (&id, &revision)) in child_ids.iter().zip(&child_revisions).enumerate() {
            let logical = window_start + offset;
            let changed = old_rows
                .get(&id)
                .is_some_and(|(old_revision, _)| *old_revision != revision);
            match (changed_start, changed) {
                (None, true) => changed_start = Some(logical),
                (Some(start), false) => {
                    self.state.remeasure_items(start..logical);
                    changed_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = changed_start {
            self.state
                .remeasure_items(start..window_start + child_ids.len());
        }
        self.remeasure_unknown_rows(window_start, &child_ids, &old_rows);
        if was_pinned_to_top {
            self.state.scroll_to(gpui::ListOffset::default());
        }

        self.window_start = window_start;
        self.child_ids = child_ids;
        self.child_revisions = child_revisions;
        self.row_focus_handles = row_focus_handles;
    }

    fn remeasure_unknown_rows(
        &mut self,
        window_start: usize,
        child_ids: &[u64],
        known: &HashMap<u64, (u64, Option<gpui::FocusHandle>)>,
    ) {
        let mut range_start = None;
        for (offset, id) in child_ids.iter().enumerate() {
            let logical = window_start + offset;
            let is_new = !known.contains_key(id);
            match (range_start, is_new) {
                (None, true) => range_start = Some(logical),
                (Some(start), false) => {
                    self.state.remeasure_items(start..logical);
                    range_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = range_start {
            self.state
                .remeasure_items(start..window_start + child_ids.len());
        }
    }
}

impl GpuixView {
    pub(crate) fn request_focus(
        &mut self,
        id: u64,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        self.reveal_virtual_list_ancestor(id);
        if let Some(handle) = self.focus_handles.get(&id) {
            self.pending_focus_element = None;
            handle.focus(window, cx);
        } else {
            self.pending_focus_element = Some(PendingFocus::new(id, window, cx));
        }
        cx.notify();
    }

    pub(crate) fn focused_element_id(&self, window: &gpui::Window) -> Option<u64> {
        self.focus_handles.iter().find_map(|(id, handle)| {
            handle.is_focused(window).then_some(*id)
        })
    }

    /// Hit-test a window point against an ordered set of native inputs in one
    /// UI-thread visit. The nearest painted rectangle wins, so gaps between
    /// Markdown blocks extend naturally to their closest text row.
    pub(crate) fn input_text_hit(
        &mut self,
        ids: &[u64],
        x: f32,
        y: f32,
        cx: &gpui::App,
    ) -> Option<(u64, usize)> {
        let mut best: Option<(u64, usize, f32)> = None;
        for id in ids {
            let Some(entity) = self.custom_registry.editor_entity(*id) else {
                continue;
            };
            let input = entity.read(cx);
            let Some(score) = input.window_distance_squared(x, y) else {
                continue;
            };
            let Some(offset) = input.utf16_index_for_window_point(x, y) else {
                continue;
            };
            if best.is_none_or(|(_, _, best_score)| score < best_score) {
                best = Some((*id, offset, score));
            }
        }
        best.map(|(id, offset, _)| (id, offset))
    }

    /// Reveal the current caret through the nearest retained-tree ancestor
    /// with a vertical ScrollHandle. Inputs sized to their full content have
    /// no internal vertical range, so keyboard navigation must move the one
    /// outer document scroller instead.
    pub(crate) fn scroll_input_caret_into_view(
        &mut self,
        id: u64,
        cx: &gpui::App,
    ) -> bool {
        let Some(entity) = self.custom_registry.editor_entity(id) else {
            return false;
        };
        let Some(caret) = entity.read(cx).window_caret_bounds() else {
            return false;
        };
        let ancestors = {
            let tree = self.tree.lock().unwrap();
            let mut ids = Vec::new();
            let mut current = tree.elements.get(&id).and_then(|element| element.parent);
            while let Some(ancestor) = current {
                ids.push(ancestor);
                current = tree
                    .elements
                    .get(&ancestor)
                    .and_then(|element| element.parent);
            }
            ids
        };

        let caret_top = f32::from(caret.top());
        let caret_bottom = f32::from(caret.bottom());
        for ancestor in ancestors {
            let Some(handle) = self.scroll_handles.get(&ancestor) else {
                continue;
            };
            let max_y = f32::from(handle.max_offset().y);
            // Horizontal-only scrollers also own a ScrollHandle. Skip them so
            // the enclosing document scroller remains the vertical owner.
            if max_y <= 0.0 {
                continue;
            }
            let viewport = handle.bounds();
            let viewport_top = f32::from(viewport.top());
            let viewport_bottom = f32::from(viewport.bottom());
            let delta = if caret_top < viewport_top {
                viewport_top - caret_top
            } else if caret_bottom > viewport_bottom {
                viewport_bottom - caret_bottom
            } else {
                0.0
            };
            if delta == 0.0 {
                return false;
            }

            let offset = handle.offset();
            let current_y = f32::from(offset.y);
            let next_y = (current_y + delta).clamp(-max_y, 0.0);
            let applied = next_y - current_y;
            if applied == 0.0 {
                return false;
            }
            handle.set_offset(gpui::point(offset.x, gpui::px(next_y)));
            return true;
        }
        false
    }

    fn descendant_ids(&self, ancestor: u64) -> HashSet<u64> {
        let tree = self.tree.lock().unwrap();
        let mut ids = HashSet::new();
        fn walk(tree: &RetainedTree, id: u64, ids: &mut HashSet<u64>) {
            ids.insert(id);
            let Some(element) = tree.elements.get(&id) else {
                return;
            };
            for child in &element.children {
                walk(tree, *child, ids);
            }
        }
        walk(&tree, ancestor, &mut ids);
        ids
    }

    fn focus_among(
        &self,
        ancestor: u64,
        forward: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        let ids = self.descendant_ids(ancestor);
        let allowed: HashSet<gpui::FocusId> = self
            .focus_handles
            .iter()
            .filter_map(|(id, handle)| ids.contains(id).then_some(handle.id()))
            .collect();
        if forward {
            window.focus_next_among(|id| allowed.contains(id), cx);
        } else {
            window.focus_prev_among(|id| allowed.contains(id), cx);
        }
    }

    pub(crate) fn focus_next_within(
        &self,
        ancestor: u64,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        self.focus_among(ancestor, true, window, cx);
    }

    pub(crate) fn focus_previous_within(
        &self,
        ancestor: u64,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        self.focus_among(ancestor, false, window, cx);
    }

    fn on_selection_mouse_move(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.selection.lock().is_dragging() {
            self.stop_selection_scroll();
            return;
        }
        let list_id = self
            .selection_scroll_list
            .filter(|id| {
                self.virtual_lists.get(id).is_some_and(|entry| {
                    let bounds = entry.state.viewport_bounds();
                    position.x >= bounds.left() && position.x <= bounds.right()
                })
            })
            .or_else(|| {
                self.virtual_lists
                    .iter()
                    .find(|(_, entry)| entry.state.viewport_bounds().contains(&position))
                    .map(|(id, _)| *id)
            });
        let Some(list_id) = list_id else {
            self.stop_selection_scroll();
            return;
        };
        self.selection_drag_position = Some(position);
        self.selection_scroll_list = Some(list_id);
        self.schedule_selection_scroll(cx);
    }

    fn stop_selection_scroll(&mut self) {
        self.selection_drag_position = None;
        self.selection_scroll_list = None;
        self.selection_scroll_task = None;
    }

    fn schedule_selection_scroll(&mut self, cx: &mut gpui::Context<Self>) {
        if self.selection_scroll_task.is_some() || !self.selection.lock().is_dragging() {
            return;
        }
        let (Some(position), Some(list_id)) =
            (self.selection_drag_position, self.selection_scroll_list)
        else {
            return;
        };
        let Some(entry) = self.virtual_lists.get(&list_id) else {
            return;
        };
        if selection_scroll_step(entry.state.viewport_bounds(), position) == 0.0 {
            return;
        }
        self.selection_scroll_task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SELECTION_SCROLL_TICK_MS))
                .await;
            if let Err(error) = view.update(cx, |view, cx| {
                view.selection_scroll_task = None;
                view.step_selection_scroll(cx);
            }) {
                log::debug!("selection scroll stopped after view teardown: {error}");
            }
        }));
    }

    fn step_selection_scroll(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.selection.lock().is_dragging() {
            self.stop_selection_scroll();
            return;
        }
        let (Some(position), Some(list_id)) =
            (self.selection_drag_position, self.selection_scroll_list)
        else {
            return;
        };
        let Some(entry) = self.virtual_lists.get(&list_id) else {
            self.stop_selection_scroll();
            return;
        };
        let step = selection_scroll_step(entry.state.viewport_bounds(), position);
        if step == 0.0 {
            return;
        }

        let before = entry.state.logical_scroll_top();
        let selection_moved =
            crate::text::paint::update_drag_at(&self.paint_state, &self.selection, position);
        entry.state.scroll_by(gpui::px(step));
        let after = entry.state.logical_scroll_top();
        let list_moved =
            after.item_ix != before.item_ix || after.offset_in_item != before.offset_in_item;
        if !selection_moved && !list_moved {
            self.stop_selection_scroll();
            return;
        }
        cx.notify();
        self.schedule_selection_scroll(cx);
    }

    /// The control holding keyboard focus while the user navigates with the
    /// keyboard, and its ancestors, or None. Text fields do not count: typing
    /// is keyboard input too, and dimming the window while someone types is
    /// noise. A mouse move or a focus change refreshes the window, so the path
    /// is recomputed each frame.
    fn keyboard_focus_path(
        &self,
        tree: &RetainedTree,
        window: &gpui::Window,
        cx: &gpui::App,
    ) -> Option<std::sync::Arc<[u64]>> {
        if !tree.keyboard_focus_dim() || !window.last_input_was_keyboard() {
            return None;
        }
        let focused = window.focused(cx)?.id();
        let (&id, _) = self
            .focus_handles
            .iter()
            .find(|(_, handle)| handle.id() == focused)?;
        let element = tree.elements.get(&id)?;
        if matches!(element.element_type.as_str(), "input" | "textarea") {
            return None;
        }
        let path: Vec<u64> = std::iter::successors(Some(id), |id| {
            tree.elements.get(id).and_then(|element| element.parent)
        })
        .collect();
        Some(path.into())
    }

    /// Sync focus handles with the current element tree.
    /// Creates handles for new focusable elements, subscribes on_focus/on_blur,
    /// and cleans up handles for destroyed elements.
    fn sync_focus_handles(
        &mut self,
        tree: &RetainedTree,
        callback: &Option<EventCallback>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        // A click or Tab after the request wins, even if the target's focus
        // handle appears later. Check before autoFocus in this frame so an
        // explicit request still beats autoFocus on a newly mounted element.
        if self.pending_focus_element.is_some_and(|pending| {
            window.focused(cx).map(|handle| handle.id()) != pending.focused_at_request
        }) {
            self.pending_focus_element = None;
        }
        // Only the focusable elements are visited. This runs every frame, and
        // the rest of the tree is orders of magnitude larger.
        //
        // Create handles for elements that need focus but don't have one yet.
        for &id in &tree.focusable_ids {
            let Some(element) = tree.elements.get(&id) else {
                continue;
            };
            let tab_index = element.tab_index().or_else(|| {
                matches!(element.element_type.as_str(), "input" | "textarea").then_some(0)
            });

            if !self.focus_handles.contains_key(&id) {
                let handle = match tab_index {
                    Some(index) => cx.focus_handle().tab_index(index).tab_stop(index >= 0),
                    None => cx.focus_handle(),
                };
                // Focus once, at creation. Re-focusing every frame would
                // steal focus back from whatever the user clicked next.
                if element.auto_focus {
                    handle.focus(window, cx);
                }
                self.focus_handles.insert(id, handle);
            } else if let (Some(handle), Some(index)) =
                (self.focus_handles.get(&id).cloned(), tab_index)
            {
                self.focus_handles
                    .insert(id, handle.tab_index(index).tab_stop(index >= 0));
            } else if let Some(handle) = self.focus_handles.get(&id).cloned() {
                self.focus_handles.insert(id, handle.tab_stop(false));
            }
        }

        // A render may happen before the mutation batch creates the target.
        // Keep the request until its focus handle actually exists.
        if let Some(handle) = self
            .pending_focus_element
            .and_then(|pending| self.focus_handles.get(&pending.id).cloned())
        {
            handle.focus(window, cx);
            self.pending_focus_element = None;
        }

        self.focus_subscriptions.retain(|(id, event), _| {
            tree.elements
                .get(id)
                .is_some_and(|element| element.events().contains(event))
        });
        for &id in &tree.focusable_ids {
            let (Some(element), Some(handle)) =
                (tree.elements.get(&id), self.focus_handles.get(&id).cloned())
            else {
                continue;
            };
            let focus_key = (id, "focus".to_string());
            if element.events().contains("focus")
                && !self.focus_subscriptions.contains_key(&focus_key)
            {
                let callback = callback.clone();
                let subscription = cx.on_focus(&handle, window, move |_this, _window, _cx| {
                    emit_event_full(&callback, id, "focus", |_| {});
                });
                self.focus_subscriptions.insert(focus_key, subscription);
            }
            let blur_key = (id, "blur".to_string());
            if element.events().contains("blur") && !self.focus_subscriptions.contains_key(&blur_key)
            {
                let callback = callback.clone();
                let subscription = cx.on_blur(&handle, window, move |_this, _window, _cx| {
                    emit_event_full(&callback, id, "blur", |_| {});
                });
                self.focus_subscriptions.insert(blur_key, subscription);
            }
        }

        // Clean up handles for elements that no longer exist.
        self.focus_handles
            .retain(|id, _| tree.focusable_ids.contains(id));
    }
}

/// A focus request waiting for a focus handle. A later user focus move
/// invalidates it so the late element cannot steal focus.
#[derive(Clone, Copy)]
struct PendingFocus {
    id: u64,
    focused_at_request: Option<gpui::FocusId>,
}

impl PendingFocus {
    fn new(id: u64, window: &gpui::Window, cx: &gpui::App) -> Self {
        Self {
            id,
            focused_at_request: window.focused(cx).map(|handle| handle.id()),
        }
    }
}

impl gpui::Render for GpuixView {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::IntoElement;

        // Everything the paint hooks record this frame (automation bounds,
        // selection registry, paint logs) belongs to this window.
        crate::text::paint::set_current_paint_state(&self.paint_state);

        window.set_window_title(&self.window_title);

        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        if let Some(id) = PENDING_FOCUS_ELEMENT.with(|pending| pending.borrow_mut().take()) {
            self.pending_focus_element = Some(PendingFocus::new(id, window, cx));
        }

        // Free atlas tiles orphaned by canvas resizes or element
        // destruction. Content flushes rewrite tiles in place (stable
        // `RenderImage` ids), so they no longer pass through here.
        let surfaces = self.canvas_surfaces.clone();
        surfaces.drain_retired(|image| {
            let _ = window.drop_image(image);
        });

        // Clone Arc so we don't borrow self.tree — frees self for focus_handles access.
        let tree_arc = self.tree.clone();
        let tree = tree_arc.lock().unwrap();
        let callback = self.event_callback.clone();

        // Sync focus handles before building elements.
        self.sync_focus_handles(&tree, &callback, window, cx);

        // Ensure custom element instances are destroyed when their IDs disappear.
        self.custom_registry
            .prune_missing(|id| tree.elements.contains_key(&id), window);

        // Clean up scroll handles for destroyed elements (IDs removed from tree).
        // Scrollability-based cleanup (element still exists but style changed
        // from scroll to non-scroll) is handled inside build_host_container().
        self.scroll_handles
            .retain(|id, _| tree.elements.contains_key(id));
        self.virtual_lists
            .retain(|id, _| tree.elements.contains_key(id));
        // Highlight entries own joined text and matches. Removing a subtree
        // (or its declaration) must release those along with its host nodes.
        self.highlights.retain(|id, _| {
            tree.elements
                .get(id)
                .is_some_and(|element| element.custom_props().contains_key("highlight"))
        });
        // Pruned by listener, not existence: dropping `onLayout` and adding it
        // back reports the size again, like a fresh observer. The same holds
        // for `onScrollChange`, whose baseline resets with its listener.
        {
            let mut reports = self.paint_reports.borrow_mut();
            if !reports.sizes.is_empty() {
                reports.sizes.retain(|id, _| {
                    tree.elements
                        .get(id)
                        .is_some_and(|element| element.events().contains("layout"))
                });
            }
            if !reports.scrolls.is_empty() {
                reports.scrolls.retain(|id, _| {
                    tree.elements
                        .get(id)
                        .is_some_and(|element| element.events().contains("scrollChange"))
                });
            }
        }

        // Build the element tree. custom_registry, focus_handles, and scroll_handles
        // are different fields of self, so Rust allows borrowing all simultaneously.
        let theme = Theme::dark();
        let now = self.clock.now();
        let (motion_active, motion_settled) =
            sync_motion_states(&tree, &mut self.motion_states, now);
        let mut highlight_events = Vec::new();
        let keyboard_focus = self.keyboard_focus_path(&tree, window, cx);
        self.text_layouts.begin_frame();
        let result = match tree.root_id {
            Some(root_id) => {
                let mut ctx = BuildCtx {
                    tree: &tree,
                    event_callback: &callback,
                    focus_handles: &self.focus_handles,
                    scroll_handles: &mut self.scroll_handles,
                    custom_registry: &mut self.custom_registry,
                    canvas_surfaces: &self.canvas_surfaces,
                    pointer_capture_target: self.pointer_capture_target,
                    virtual_lists: &mut self.virtual_lists,
                    pending_list_scrolls: &mut self.pending_list_scrolls,
                    motion_states: &mut self.motion_states,
                    now,
                    selection: self.selection.clone(),
                    inherited: Inherited::root(&theme),
                    highlights: &mut self.highlights,
                    highlight_events: &mut highlight_events,
                    paint_reports: &self.paint_reports,
                    keyboard_focus,
                    text_layouts: &mut self.text_layouts,
                };
                let built = build_element(root_id, &mut ctx, window, cx);
                emit_highlight_events(&callback, &highlight_events);
                emit_motion_settled(&callback, &tree, &motion_settled);
                self.emit_selection_change(&callback);
                built
            }
            None => gpui::Empty.into_any_element(),
        };

        // The frame reset must paint BEFORE any text, so it is the first child of
        // the root wrapper. Without it the selection registry accumulates stale
        // entries across frames and a drag resolves against elements that are no
        // longer on screen.
        let result = {
            use gpui::prelude::*;
            let drag_move_view = cx.weak_entity();
            let drag_end_view = drag_move_view.clone();
            let root = gpui::div().size_full();
            with_window_menu_actions(root)
                .child(window_key_events(
                    callback.clone(),
                    self.window_key_down,
                    self.window_key_up,
                    self.window_key_event_id,
                ))
                .child(selection_frame_reset(
                    self.selection.clone(),
                    move |position, app| {
                        // AppKit (and a11y clicks) dispatch with GpuixView leased.
                        // Defer until that lease returns or a nested update panics.
                        let drag_move_view = drag_move_view.clone();
                        app.defer(move |app| {
                            drag_move_view
                                .update(app, |view, cx| {
                                    view.on_selection_mouse_move(position, cx)
                                })
                                .ok();
                        });
                    },
                    move |app| {
                        let drag_end_view = drag_end_view.clone();
                        app.defer(move |app| {
                            drag_end_view
                                .update(app, |view, _cx| view.stop_selection_scroll())
                                .ok();
                        });
                    },
                ))
                .child(crate::automation::bounds_frame_reset())
                .child(result)
                .children(self.painted_frame.clone().map(|frame| {
                    crate::automation::bounds_frame_publish(frame, self.paint_state.clone())
                }))
                .into_any_element()
        };

        // One-shot: a queued scroll for a list that did not build this frame
        // would otherwise fire on some later frame, against child indices that
        // no longer match what JS meant.
        self.pending_list_scrolls.clear();

        if motion_active {
            window.request_animation_frame();
        }

        result
    }
}

// ── Element builders ─────────────────────────────────────────────────

pub(crate) fn build_element(
    id: u64,
    ctx: &mut BuildCtx,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<GpuixView>,
) -> gpui::AnyElement {
    use gpui::IntoElement;

    let Some(element) = ctx.tree.elements.get(&id) else {
        return gpui::Empty.into_any_element();
    };

    // Motion states are advanced once per frame by `sync_motion_states`
    // before the build; here the precomputed visible style is applied.
    let animated_style = if element.custom_props().contains_key("motion") {
        ctx.motion_states
            .get(&id)
            .and_then(|state| state.visible_style(ctx.now))
            .map(|style| {
                // `Arc<StyleDesc>` is shared, so the animated frame is applied to a
                // copy. Mutating through the pointer would restyle every element
                // that declared the same style.
                let mut resolved = element.style.as_deref().cloned().unwrap_or_default();
                style.apply_to(&mut resolved);
                resolved
            })
    } else {
        None
    };
    let style = animated_style.as_ref().or(element.style.as_deref());

    // Inheritable style resolves once here so both built-ins and custom
    // elements see the same cascade.
    let parent_inherited = ctx.inherited.clone();
    ctx.inherited = parent_inherited.clone().descend(style);
    if element.custom_props()
        .get("__gpuivPassThrough")
        .and_then(|value| value.as_bool())
        == Some(true)
    {
        ctx.inherited.pass_through = true;
    }

    // A `highlight` here replaces any ancestor's: the nearest declaration wins,
    // and `GroupList::collect` skips nested declarations so an ancestor never
    // resolves or counts matches that will not paint.
    if let Some(value) = element.custom_props().get("highlight") {
        let has_listener = element.events().contains("highlight");
        let resolved =
            resolve_highlight(ctx.highlights, ctx.tree, id, value, &Theme::dark(), has_listener);
        if let Some((_, Some(total))) = &resolved {
            ctx.highlight_events.push((id, *total));
        }
        ctx.inherited.highlight = resolved.map(|(context, _)| context);
    }

    let built = match element.element_type.as_str() {
        // `<text>` is a `<div>` that happens to carry a string. Giving it its
        // own builder meant every interaction prop on the shared `Props` type
        // (onClick, hover, focus, tabIndex) type-checked, registered a JS
        // listener, and then silently did nothing.
        "div" | "text" => {
            ctx.custom_registry.destroy(id);
            match plain_text_instance(element, style, ctx) {
                Some(content) => {
                    // A host `div` with no style removes any scroll handle it
                    // once owned; an instance never has one, but keep the
                    // invariant that a non-scroller holds no handle.
                    ctx.scroll_handles.remove(&id);
                    text_content(element, content, ctx)
                        .record_bounds_as(id)
                        .into_any_element()
                }
                None => build_host_container(element, style, ctx, window, cx),
            }
        }
        "virtual-list" => {
            ctx.custom_registry.destroy(id);
            build_virtual_list(element, ctx, window, cx)
        }
        "canvas" => {
            ctx.custom_registry.destroy(id);
            crate::canvas::build_canvas(
                element,
                style,
                ctx.canvas_surfaces,
                ctx.event_callback,
                ctx.pointer_capture_target == Some(id),
            )
        }

        // Polymorphic dispatch for all custom elements.
        custom_type => {
            let custom_children: Vec<gpui::AnyElement> = element
                .children
                .iter()
                .copied()
                .filter(|child_id| ctx.tree.elements.contains_key(child_id))
                .map(|child_id| build_element(child_id, ctx, window, cx))
                .collect();
            let inherited = ctx.inherited.clone();
            let render_ctx = CustomRenderContext {
                id,
                events: &element.events(),
                event_callback: ctx.event_callback,
                focus_handle: ctx.focus_handles.get(&id),
                keyboard_focus: ctx.keyboard_focus.clone(),
                style,
                children: custom_children,
                selection: ctx.selection.clone(),
                selectable: inherited.selectable,
                selection_wash: inherited.selection_wash,
                highlight_set: inherited.highlight.clone(),
                props: &element.custom_props(),
            };
            ctx.custom_registry
                .render(custom_type, &element.custom_props(), render_ctx, window, cx)
        }
    };

    ctx.inherited = parent_inherited;
    built
}

fn build_virtual_list(
    element: &crate::retained_tree::RetainedElement,
    ctx: &mut BuildCtx,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<GpuixView>,
) -> gpui::AnyElement {
    use gpui::prelude::*;

    let child_ids: Vec<u64> = element
        .children
        .iter()
        .copied()
        .filter(|child_id| ctx.tree.elements.contains_key(child_id))
        .collect();
    let child_revisions: Vec<u64> = child_ids
        .iter()
        .filter_map(|child_id| {
            ctx.tree
                .elements
                .get(child_id)
                .map(|child| child.subtree_revision)
        })
        .collect();
    let focusable_rows: HashSet<u64> = ctx
        .focus_handles
        .keys()
        .filter_map(|element_id| virtual_row_ancestor(ctx.tree, element.id, *element_id))
        .collect();
    let focused_row = ctx
        .focus_handles
        .iter()
        .find_map(|(element_id, handle)| {
            handle
                .is_focused(window)
                .then(|| virtual_row_ancestor(ctx.tree, element.id, *element_id))
                .flatten()
        })
        .or_else(|| {
            ctx.focus_handles.keys().find_map(|element_id| {
                ctx.tree
                    .elements
                    .get(element_id)
                    .is_some_and(|element| element.auto_focus)
                    .then(|| virtual_row_ancestor(ctx.tree, element.id, *element_id))
                    .flatten()
            })
        });
    let config = VirtualListConfig::from_element(element);
    let window_start = if config.item_count.is_some() {
        window_start_from_element(element)
    } else {
        0
    };
    let list_state = match ctx.virtual_lists.entry(element.id) {
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            entry.get_mut().sync(
                config,
                window_start,
                child_ids.clone(),
                child_revisions,
                &focusable_rows,
                cx,
            );
            let entry = entry.into_mut();
            if let Some(row_id) = focused_row.filter(|row_id| !entry.seen_rows.contains(row_id)) {
                if let Some(index) = entry.logical_index_of(row_id) {
                    entry.state.scroll_to(gpui::ListOffset {
                        item_ix: index,
                        offset_in_item: gpui::px(0.0),
                    });
                }
            }
            entry.state.clone()
        }
        std::collections::hash_map::Entry::Vacant(entry) => {
            let row_focus_handles = child_ids
                .iter()
                .map(|id| focusable_rows.contains(id).then(|| cx.focus_handle()))
                .collect();
            let entry = entry.insert(VirtualListEntry::new(
                config,
                window_start,
                child_ids.clone(),
                child_revisions,
                row_focus_handles,
            ));
            if let Some(row_id) = focused_row {
                if let Some(index) = entry.logical_index_of(row_id) {
                    entry.state.scroll_to(gpui::ListOffset {
                        item_ix: index,
                        offset_in_item: gpui::px(0.0),
                    });
                }
            }
            entry.state.clone()
        }
    };

    // Queued scrolls apply here, after `sync` spliced this frame's child
    // changes, so the indices JS computed against its committed child list are
    // the indices the splice-adjusted ListState sees.
    if let Some(offset) = ctx.pending_list_scrolls.remove(&element.id) {
        list_state.scroll_to(offset);
    }

    if element.events().contains("visibleRange") {
        let callback = ctx.event_callback.clone();
        let list_id = element.id;
        list_state.set_scroll_handler(move |event, _window, _cx| {
            emit_event_full(&callback, list_id, "visibleRange", |payload| {
                payload.start_index = Some(event.visible_range.start as f64);
                payload.end_index = Some(event.visible_range.end as f64);
            });
        });
    }

    // Track the list state separately: `gpui::list` consumes it, and the
    // scrollbar overlay reads the same totals the list scrolls by.
    let scroll_state = list_state.clone();
    let list_id = element.id;
    let inherited = ctx.inherited.clone();
    let render_item = cx.processor(move |view, index: usize, window, cx| {
        let Some(entry) = view.virtual_lists.get(&list_id) else {
            return unmounted_virtual_row(1.0);
        };
        let Some(child_id) = entry.child_at(index) else {
            // Empty measures as 0 and poisons ListState. Keep the estimate.
            return unmounted_virtual_row(entry.config.estimated_item_height.unwrap_or(1.0));
        };
        view.build_virtual_child(list_id, index, child_id, inherited.clone(), window, cx)
    });
    let mut list = gpui::list(list_state, render_item)
        .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
        .id(gpui::ElementId::Name(gpui::SharedString::from(format!(
            "__gpuix_virtual_list_{}",
            element.id
        ))));
    if let Some(style) = element.style.as_deref() {
        list = apply_styles(list, style);
    }
    let list = apply_accessibility(list, &element.custom_props(), None).into_any_element();
    match element
        .style
        .as_deref()
        .and_then(|style| ThumbStyle::of(style, false, true))
    {
        Some(thumbs) => ListWithScrollbar {
            list,
            state: scroll_state,
            thumbs,
        }
        .into_any_element(),
        None => list,
    }
}

fn unmounted_virtual_row(height: f32) -> gpui::AnyElement {
    use gpui::prelude::*;
    gpui::div()
        .h(gpui::px(height.max(1.0)))
        .w_full()
        .into_any()
}

fn virtual_row_ancestor(tree: &RetainedTree, list_id: u64, element_id: u64) -> Option<u64> {
    let mut current = element_id;
    loop {
        let parent = tree.elements.get(&current)?.parent?;
        if parent == list_id {
            return Some(current);
        }
        current = parent;
    }
}

fn joined_text_content(
    tree: &RetainedTree,
    element: &crate::retained_tree::RetainedElement,
) -> Option<String> {
    if let Some(content) = element.content.as_deref().filter(|value| !value.is_empty()) {
        return Some(content.to_string());
    }
    let mut parts = Vec::new();
    for child_id in &element.children {
        let Some(child) = tree.elements.get(child_id) else {
            continue;
        };
        if child.element_type == "text" {
            if let Some(content) = child.content.as_deref() {
                parts.push(content);
            }
        }
    }
    let joined = parts.concat();
    (!joined.is_empty()).then_some(joined)
}

/// The one builder for `<div>` and `<text>`.
///
/// Both get the same stable GPUI id, so gpui keeps their interactive element
/// state (hover, active, pointer capture, scroll, accessibility node) across
/// frames, and both wire the whole shared `Props` surface.
pub(crate) fn build_host_container(
    element: &crate::retained_tree::RetainedElement,
    style: Option<&StyleDesc>,
    ctx: &mut BuildCtx,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<GpuixView>,
) -> gpui::AnyElement {
    use gpui::prelude::*;

    // `ElementId::Integer` rather than a formatted name: host ids are already
    // unique per renderer, and every `<div>` and `<text>` builds one of these on
    // every frame, so the string allocation was pure overhead. Custom elements
    // use `ElementId::Name`, which is a different variant and cannot collide.
    let mut el = gpui::div().id(gpui::ElementId::Integer(element.id));

    let pass_through = ctx.inherited.pass_through;
    let visual_style = if pass_through {
        style.cloned().map(|mut style| {
            // Hover, active, and cursor styles cause GPUI to insert a hitbox
            // even without listeners. The overlay keeps only its base paint.
            style.hover = None;
            style.active = None;
            style.cursor = None;
            style
        })
    } else {
        None
    };
    let style = visual_style.as_ref().or(style);

    if let Some(style) = style {
        el = apply_interactive_styles(el, style);

        if !pass_through && crate::style::should_occlude(style) {
            // BlockMouse (occlude) stops the hit test. The parent scroller
            // then never sees the wheel. In-flow fills must use
            // BlockMouseExceptScroll. Keep occlude for overlays that steal
            // the pointer: absolute, fixed, or pointerEvents: "auto".
            let steal_scroll =
                matches!(style.position.as_deref(), Some("absolute") | Some("fixed"))
                    || style.pointer_events.as_deref() == Some("auto");
            el = if steal_scroll {
                el.occlude()
            } else {
                el.block_mouse_except_scroll()
            };
        }
    }

    // ── Overflow: scroll ─────────────────────────────────────────────
    // overflow_scroll() requires StatefulInteractiveElement (only on Stateful<Div>),
    // so we handle it here rather than in apply_styles (which takes E: Styled).
    //
    // CSS precedence: axis-specific props (overflowX/Y) override the shorthand
    // (overflow). E.g. { overflow: "scroll", overflowY: "hidden" } → scroll X only.
    //
    // overflow-x only works as a flex viewport. Default display is Block, so a
    // wide child fills the parent instead of overflowing. Zed's code-block path:
    // flex + min_w_0 on the scroller, flex_none on the child.
    let mut overflow_x_only = false;
    if let Some(style) = style {
        // Resolve each axis: axis-specific overrides shorthand.
        let resolved_x = style.overflow_x.as_deref().or(style.overflow.as_deref());
        let resolved_y = style.overflow_y.as_deref().or(style.overflow.as_deref());

        // A pinned visual header never owns a wheel target, even if its
        // rendered content declares overflow scrolling.
        let needs_scroll_x = !pass_through && resolved_x == Some("scroll");
        let needs_scroll_y = !pass_through && resolved_y == Some("scroll");

        if needs_scroll_x && needs_scroll_y {
            el = el.overflow_scroll();
        } else if needs_scroll_x {
            overflow_x_only = true;
            el = el
                .flex()
                .min_w_0()
                .overflow_x_scroll()
                .restrict_scroll_to_axis();
        } else if needs_scroll_y {
            el = el.overflow_y_scroll();
        }

        // Attach a persistent ScrollHandle when scrolling is enabled.
        // The handle persists across renders (stored in GpuixView::scroll_handles)
        // so GPUI maintains the scroll offset between frames.
        if needs_scroll_x || needs_scroll_y {
            let handle = ctx
                .scroll_handles
                .entry(element.id)
                .or_insert_with(gpui::ScrollHandle::new);
            el = el.track_scroll(handle);
        } else {
            // Element is no longer scrollable — remove stale handle.
            ctx.scroll_handles.remove(&element.id);
        }
    } else {
        // No style at all — remove stale handle if it existed.
        ctx.scroll_handles.remove(&element.id);
    }

    // If a FocusHandle was pre-created for this element (by sync_focus_handles),
    // attach it via track_focus. This makes the element focusable — clicking it
    // or tabbing to it gives it keyboard focus. The handle persists across renders
    // because it's stored in GpuixView::focus_handles.
    if style.and_then(|style| style.position.as_deref()).is_none() {
        el = el.relative();
    }

    if !pass_through {
        if let Some(handle) = ctx.focus_handles.get(&element.id) {
            el = el.track_focus(handle);
            el = apply_focus_visible(el, element.id, style, ctx.keyboard_focus.as_deref());
        }
        if let Some(tab_index) = element.custom_props()
            .get("tabIndex")
            .and_then(|value| value.as_i64())
            .and_then(|index| isize::try_from(index).ok())
        {
            el = el.tab_index(tab_index).tab_stop(tab_index >= 0);
        }
    }

    // Vue text instances (`createText`) are also type `text` and hold
    // `content`. Only the host `<text>` (no content of its own) gets
    // Label. The inner nodes stay out of the AX tree so VoiceOver does not
    // hear the same string twice.
    let is_text_host = element.element_type == "text" && element.content.is_none();
    let runs_prop = if is_text_host {
        element.custom_props().get("runs").filter(|value| value.is_array())
    } else {
        None
    };
    let default_role = is_text_host.then_some(gpui::Role::Label);
    el = apply_accessibility(el, &element.custom_props(), default_role);
    if is_text_host && element.custom_props().get("aria-valuetext").is_none() {
        let content = if let Some(runs) = runs_prop {
            Some(crate::text::runs::host_runs_text(runs).unwrap_or_default())
        } else {
            joined_text_content(ctx.tree, element)
        };
        if let Some(content) = content {
            el = el.aria_value(content);
        }
    }

    // Wire up events. The wiring is shared with `<canvas>`: every stateful
    // root gets the same event surface via wire_host_events.
    if !pass_through {
        el = wire_host_events(
            el,
            element,
            ctx.event_callback,
            ctx.pointer_capture_target == Some(element.id),
        );
    }

    // Text content — selectable, same as a <text> leaf. An empty string is
    // not painted text: Vue compiles `{items.map(…)}` sitting among JSX
    // siblings into a Fragment wrapped in empty text anchors, and shaping ""
    // would still occupy a full line height (26px at the default font), so
    // the anchor gets no child and collapses to zero size like a DOM empty
    // text node.
    //
    // A `runs` prop replaces the plain string with styled segments; the
    // element's own font family/weight/colour resolve the unset attributes.
    // The base style is only computed when the prop is present, so plain
    // text pays nothing for it.
    let host_runs = runs_prop.and_then(|value| {
        let theme = Theme::dark();
        let mut font = theme.sans_font();
        let mut color = theme.text;
        if let Some(style) = style {
            if let Some(family) = &style.font_family {
                font.family = family.clone().into();
            }
            if let Some(weight) = &style.font_weight {
                font.weight = parse_font_weight(weight);
            }
            if let Some(parsed) = style.color.as_deref().and_then(crate::color::parse_color_rgba) {
                color = parsed.into();
            }
        }
        crate::text::runs::parse_host_runs(value, font, color)
    });
    if let Some(runs) = host_runs {
        el = el.child(text_runs_element(element.id, &runs, ctx));
    } else if let Some(content) = element.content.as_ref().filter(|c| !c.is_empty()) {
        el = el.child(text_content(element, content, ctx));
    }

    // Children
    let child_ids: Vec<u64> = element.children.clone();
    for child_id in child_ids {
        if runs_prop.is_some()
            && ctx.tree.elements.get(&child_id).is_some_and(|child| {
                child.element_type == "text" && child.content.is_some()
            })
        {
            // Vue keeps the original text instance in the retained tree; the
            // runs replace its paint and accessibility text while present.
            continue;
        }
        let child = build_element(child_id, ctx, window, cx);
        el = if overflow_x_only {
            el.child(gpui::div().flex_none().child(child))
        } else {
            el.child(child)
        };
    }

    // The host's own `on_painted` records its border box (see
    // `track_host_bounds`) — no canvas child, so gpui indexes a scroll
    // container's children for `ScrollHandle::scroll_to_item` exactly by the
    // retained-tree user children our `scroll_target` hands it.
    el = crate::automation::track_host_bounds(
        el,
        element.id,
        selection_start_flag(style),
        paint_reporter(element.id, &element.events(), ctx),
        style.as_ref().and_then(|s| s.transform.clone()),
    );

    // Last, so the thumb paints over the content.
    if let (Some(style), Some(handle)) = (style, ctx.scroll_handles.get(&element.id)) {
        if let Some(thumbs) = ThumbStyle::of(
            style,
            style.overflow_x.as_deref().or(style.overflow.as_deref()) == Some("scroll"),
            style.overflow_y.as_deref().or(style.overflow.as_deref()) == Some("scroll"),
        ) {
            el = el.child(scrollbar_overlay(handle.clone(), thumbs));
        }
    }

    el.into_any_element()
}

/// A classic scrollbar's default thickness.
const SCROLLBAR_WIDTH: f32 = 6.0;
/// The shortest a thumb gets, however long the content.
const MIN_SCROLLBAR_THUMB: f32 = 20.0;

/// Where a thumb starts and how long it is along one axis, in the track's own
/// coordinates. `track` is the viewport's extent, `max_scroll` how far the
/// content can move, and `offset` how far it has (zero or negative). `None`
/// when the content fits, so there is nothing to show.
fn scrollbar_thumb(track: f32, max_scroll: f32, offset: f32) -> Option<(f32, f32)> {
    if track <= 0.0 || max_scroll <= 1.0 {
        return None;
    }
    let length =
        (track * track / (track + max_scroll)).clamp(MIN_SCROLLBAR_THUMB.min(track), track);
    let progress = (-offset / max_scroll).clamp(0.0, 1.0);
    Some((progress * (track - length), length))
}

/// What a scroller asks its thumbs to look like, and along which axes it has any.
#[derive(Clone, Copy)]
struct ThumbStyle {
    color: gpui::Hsla,
    thickness: f32,
    horizontal: bool,
    vertical: bool,
}

impl ThumbStyle {
    /// `None` unless the style names a `scrollbarColor` that parses.
    fn of(style: &StyleDesc, horizontal: bool, vertical: bool) -> Option<Self> {
        let color = style
            .scrollbar_color
            .as_deref()
            .and_then(crate::color::parse_color_rgba)?;
        Some(Self {
            color: color.into(),
            thickness: style.scrollbar_width.unwrap_or(SCROLLBAR_WIDTH as f64) as f32,
            horizontal,
            vertical,
        })
    }
}

/// Paints the thumbs of a viewport at `origin` with `size`. `max` is how far
/// its content can move and `offset` how far it has (zero or negative).
fn paint_scrollbars(
    window: &mut gpui::Window,
    origin: gpui::Point<gpui::Pixels>,
    size: gpui::Size<gpui::Pixels>,
    max: gpui::Point<gpui::Pixels>,
    offset: gpui::Point<gpui::Pixels>,
    thumbs: ThumbStyle,
) {
    let ThumbStyle {
        color,
        thickness,
        horizontal,
        vertical,
    } = thumbs;
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    let along = |show: bool, track: f32, max_scroll: gpui::Pixels, offset: gpui::Pixels| {
        show.then(|| scrollbar_thumb(track, f32::from(max_scroll), f32::from(offset)))
            .flatten()
    };
    let mut across = along(vertical, height, max.y, offset.y);
    let mut sideways = along(horizontal, width, max.x, offset.x);
    if across.is_some() && sideways.is_some() {
        // Leave the corner to whichever thumb reaches it first.
        across = along(vertical, height - thickness, max.y, offset.y);
        sideways = along(horizontal, width - thickness, max.x, offset.x);
    }
    let paint = |window: &mut gpui::Window, x: f32, y: f32, w: f32, h: f32| {
        // Whole pixels, so a thumb is as crisp as a browser's.
        let rect = gpui::Bounds::new(
            gpui::point(
                origin.x + gpui::px(x.round()),
                origin.y + gpui::px(y.round()),
            ),
            gpui::size(gpui::px(w.round()), gpui::px(h.round())),
        );
        window.paint_quad(gpui::quad(
            rect,
            gpui::px(thickness / 2.0),
            color,
            gpui::px(0.0),
            gpui::transparent_black(),
            gpui::BorderStyle::default(),
        ));
    };
    if let Some((start, length)) = across {
        paint(window, width - thickness, start, thickness, length);
    }
    if let Some((start, length)) = sideways {
        paint(window, start, height - thickness, length, thickness);
    }
}

/// The thumbs of a scroll container, painted from its own scroll offset in the
/// frame the content moves in, so a wheel tick costs nothing beyond that frame.
///
/// It is the container's last child, absolutely placed over its padding box.
/// Children of a scroller are painted shifted by the scroll offset, so the
/// viewport is this box moved back by it. It has no hitbox and takes no input.
fn scrollbar_overlay(handle: gpui::ScrollHandle, thumbs: ThumbStyle) -> gpui::AnyElement {
    use gpui::prelude::*;

    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let offset = handle.offset();
            paint_scrollbars(
                window,
                bounds.origin - offset,
                bounds.size,
                handle.max_offset(),
                offset,
                thumbs,
            );
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

/// How far a virtual list can scroll and has, for `paint_scrollbars`. Rows the
/// list has not measured count as the average measured row, not as the single
/// `estimatedItemHeight`, which a list of tall rows would otherwise miss by
/// a few times. Before any row is measured the list's own totals stand.
fn list_scroll_extent(
    state: &gpui::ListState,
) -> (gpui::Point<gpui::Pixels>, gpui::Point<gpui::Pixels>) {
    match state.averaged_scroll_extent() {
        Some((max, offset)) => (
            gpui::point(gpui::px(0.0), max),
            gpui::point(gpui::px(0.0), -offset),
        ),
        None => (
            state.max_offset_for_scrollbar(),
            state.scroll_px_offset_for_scrollbar(),
        ),
    }
}

/// A virtual list with its thumb painted over it.
///
/// A list element takes no children, and wrapping it in a box would change the
/// layout its style asks for. This lays out, prepaints and paints as the list
/// does (it answers with the list's own layout node), then draws the thumb in
/// the list's bounds from what its `ListState` has measured: the same totals
/// the list scrolls by, so the thumb and the scroll position cannot disagree.
struct ListWithScrollbar {
    list: gpui::AnyElement,
    state: gpui::ListState,
    thumbs: ThumbStyle,
}

impl gpui::IntoElement for ListWithScrollbar {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for ListWithScrollbar {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        (self.list.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        self.list.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        self.list.paint(window, cx);
        let (max, offset) = list_scroll_extent(&self.state);
        paint_scrollbars(window, bounds.origin, bounds.size, max, offset, self.thumbs);
    }
}

#[cfg(test)]
mod scrollbar_tests {
    use super::scrollbar_thumb;

    #[test]
    fn a_thumb_is_the_viewports_share_of_the_content() {
        // 100 of 300: a third of the track.
        let (start, length) = scrollbar_thumb(100.0, 200.0, 0.0).unwrap();
        assert_eq!(start, 0.0);
        assert!((length - 100.0 / 3.0).abs() < 0.01);
    }

    #[test]
    fn a_thumb_runs_the_whole_track_as_the_content_runs_its_distance() {
        let (_, length) = scrollbar_thumb(100.0, 200.0, 0.0).unwrap();
        let (start, same_length) = scrollbar_thumb(100.0, 200.0, -200.0).unwrap();
        assert_eq!(length, same_length);
        assert!(
            (start + length - 100.0).abs() < 0.01,
            "ends at the end of the track"
        );
        let (halfway, _) = scrollbar_thumb(100.0, 200.0, -100.0).unwrap();
        assert!((halfway - (100.0 - length) / 2.0).abs() < 0.01);
    }

    #[test]
    fn a_thumb_stays_inside_the_track_when_the_offset_overshoots() {
        let (start, length) = scrollbar_thumb(100.0, 200.0, -450.0).unwrap();
        assert!((start + length - 100.0).abs() < 0.01);
        assert_eq!(scrollbar_thumb(100.0, 200.0, 30.0).unwrap().0, 0.0);
    }

    #[test]
    fn a_thumb_is_never_shorter_than_a_grabbable_length_nor_longer_than_the_track() {
        assert_eq!(scrollbar_thumb(100.0, 100_000.0, 0.0).unwrap().1, 20.0);
        assert_eq!(scrollbar_thumb(10.0, 100_000.0, 0.0).unwrap().1, 10.0);
    }

    #[test]
    fn content_that_fits_has_no_thumb() {
        assert_eq!(scrollbar_thumb(100.0, 0.0, 0.0), None);
        assert_eq!(
            scrollbar_thumb(100.0, 0.5, 0.0),
            None,
            "a fraction of a pixel is rounding"
        );
        assert_eq!(scrollbar_thumb(0.0, 200.0, 0.0), None);
    }
}

/// Wire the JS-declared event surface onto any stateful element root.
///
/// Shared by `<div>`/`<text>` (`build_host_container`) and `<canvas>`
/// (`build_canvas`) so a host element and a leaf canvas expose exactly the
/// same events. `force_pointer_capture` arms gpui pointer capture even when
/// the element does not listen for both `mouseDown` and `mouseMove` — the
/// `setPointerCapture` napi command sets it for the next press.
pub(crate) fn wire_host_events<E: gpui::StatefulInteractiveElement>(
    mut el: E,
    element: &crate::retained_tree::RetainedElement,
    event_callback: &Option<EventCallback>,
    force_pointer_capture: bool,
) -> E {
    if element.custom_props()
        .get("windowDragRegion")
        .and_then(|value| value.as_bool())
        == Some(true)
    {
        // Windows uses GPUI's native non-client hit test (HTCAPTION), including
        // snapping and double-click maximize. macOS/Linux need the move call
        // during the native press, not after a JS/FFI round trip: AppKit uses
        // currentEvent and Wayland uses the seat's press serial. This is the
        // same translation as gpui/examples/window_shadow.rs.
        el = el.window_control_area(gpui::WindowControlArea::Drag);
        #[cfg(not(target_os = "windows"))]
        {
            el = el.on_mouse_down(gpui::MouseButton::Left, |event, window, cx| {
                if event.click_count == 2 {
                    #[cfg(target_os = "macos")]
                    window.titlebar_double_click();
                    #[cfg(not(target_os = "macos"))]
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
                cx.stop_propagation();
            });
        }
    }

    // `stopWheelPropagation` is the DOM `preventDefault()` +
    // `stopPropagation()` pair for wheel zoom over a canvas: the FFI boundary
    // is async, so JS cannot cancel a wheel event synchronously the way a
    // browser handler would. Stopping propagation at this element keeps
    // ancestor scrollers from reacting to the same gesture. It works with or
    // without a JS `scroll` listener — a canvas usually wants neither event.
    let stop_wheel_propagation = element.custom_props()
        .get("stopWheelPropagation")
        .is_some_and(|value| value.as_bool() == Some(true));

    // Wire up events.
    // Some events (on_hover, on_aux_click) require a stateful element (.id()),
    // which we already set above. Others (on_mouse_down, on_key_down) work
    // on any InteractiveElement.
    if element.events().contains("click") {
        let id = element.id;
        let callback = event_callback.clone();
        // GPUI's higher-level on_click gesture is not finalized by the
        // embedded macOS pump. Bubble listeners run in reverse registration
        // order, so attach click first to keep onMouseUp ahead of onClick.
        el = el.on_mouse_up(gpui::MouseButton::Left, move |mouse_event, _window, _cx| {
            emit_event_full(&callback, id, "click", |p| {
                let (x, y) = point_to_xy(mouse_event.position);
                p.x = Some(x);
                p.y = Some(y);
                p.button = Some(0);
                p.modifiers = Some(mouse_event.modifiers.into());
                p.click_count = Some(mouse_event.click_count as u32);
                p.is_right_click = Some(false);
            });
        });
        el = apply_a11y_click(el, &element.events(), element.id, event_callback);
    }

    for event_type in element.events() {
        let id = element.id;
        let callback = event_callback.clone();
        match event_type.as_str() {
            // ── Aux click (non-primary), like the DOM `auxclick` ──
            // Primary clicks are wired above from primary mouse-up.
            "auxClick" => {
                el = el.on_aux_click(move |click_event, _window, _cx| {
                    emit_event_full(&callback, id, "auxClick", |p| {
                        let (x, y) = point_to_xy(click_event.position());
                        p.x = Some(x);
                        p.y = Some(y);
                        p.modifiers = Some(click_event.modifiers().into());
                        p.click_count = Some(click_event.click_count() as u32);
                        p.is_right_click = Some(click_event.is_right_click());
                    });
                });
            }

            // ── Mouse down (all buttons) ─────────────────────────
            "mouseDown" => {
                // Wire all three buttons so JS gets right-click, middle-click, etc.
                for &button in &[
                    gpui::MouseButton::Left,
                    gpui::MouseButton::Middle,
                    gpui::MouseButton::Right,
                ] {
                    let callback = callback.clone();
                    el = el.on_mouse_down(button, move |mouse_event, _window, _cx| {
                        emit_event_full(&callback, id, "mouseDown", |p| {
                            let (x, y) = point_to_xy(mouse_event.position);
                            p.x = Some(x);
                            p.y = Some(y);
                            p.button = Some(mouse_button_to_u32(mouse_event.button));
                            p.click_count = Some(mouse_event.click_count as u32);
                            p.modifiers = Some(mouse_event.modifiers.into());
                        });
                    });
                }
            }

            // ── Mouse up (all buttons) ───────────────────────────
            "mouseUp" => {
                for &button in &[
                    gpui::MouseButton::Left,
                    gpui::MouseButton::Middle,
                    gpui::MouseButton::Right,
                ] {
                    let callback = callback.clone();
                    el = el.on_mouse_up(button, move |mouse_event, _window, _cx| {
                        emit_event_full(&callback, id, "mouseUp", |p| {
                            let (x, y) = point_to_xy(mouse_event.position);
                            p.x = Some(x);
                            p.y = Some(y);
                            p.button = Some(mouse_button_to_u32(mouse_event.button));
                            p.click_count = Some(mouse_event.click_count as u32);
                            p.modifiers = Some(mouse_event.modifiers.into());
                        });
                    });
                }
            }

            // ── Context menu ─────────────────────────────────────
            // The DOM `contextmenu` event: on macOS it fires on right-button
            // RELEASE, so a right-button drag never triggers it. Right-button
            // presses already reach `onMouseDown` with button: 2.
            "contextMenu" => {
                el = el.on_mouse_up(gpui::MouseButton::Right, move |mouse_event, _window, _cx| {
                    emit_event_full(&callback, id, "contextMenu", |p| {
                        let (x, y) = point_to_xy(mouse_event.position);
                        p.x = Some(x);
                        p.y = Some(y);
                        p.button = Some(mouse_button_to_u32(mouse_event.button));
                        p.is_right_click = Some(true);
                        p.modifiers = Some(mouse_event.modifiers.into());
                    });
                });
            }

            // ── Mouse move ───────────────────────────────────────
            "mouseMove" => {
                el = el.on_mouse_move(move |mouse_event, _window, _cx| {
                    emit_event_full(&callback, id, "mouseMove", |p| {
                        let (x, y) = point_to_xy(mouse_event.position);
                        p.x = Some(x);
                        p.y = Some(y);
                        p.modifiers = Some(mouse_event.modifiers.into());
                        p.pressed_button = mouse_event.pressed_button.map(mouse_button_to_u32);
                    });
                });
            }

            // ── Hover (mouseEnter + mouseLeave) ──────────────────
            // GPUI's on_hover fires with true on enter, false on leave.
            // We split into two distinct event types for the React side.
            "mouseEnter" | "mouseLeave" => {
                // Only wire once even if both mouseEnter and mouseLeave are registered.
                // Check if we already wired on_hover via the other event.
                let has_enter = element.events().contains("mouseEnter");
                let has_leave = element.events().contains("mouseLeave");
                // Wire on first encounter (mouseEnter sorts before mouseLeave).
                if event_type.as_str() == "mouseEnter" || !has_enter {
                    let callback_enter = if has_enter {
                        event_callback.clone()
                    } else {
                        None
                    };
                    let callback_leave = if has_leave {
                        event_callback.clone()
                    } else {
                        None
                    };
                    el = el.on_hover(move |&is_hovered, _window, _cx| {
                        if is_hovered {
                            emit_event_full(&callback_enter, id, "mouseEnter", |p| {
                                p.hovered = Some(true);
                            });
                        } else {
                            emit_event_full(&callback_leave, id, "mouseLeave", |p| {
                                p.hovered = Some(false);
                            });
                        }
                    });
                }
            }

            // ── Mouse down outside ───────────────────────────────
            // Fires when the user clicks OUTSIDE this element.
            // Critical for "click outside to close" pattern (dropdowns, modals).
            "mouseDownOutside" => {
                el = el.on_mouse_down_out(move |mouse_event, _window, _cx| {
                    emit_event_full(&callback, id, "mouseDownOutside", |p| {
                        let (x, y) = point_to_xy(mouse_event.position);
                        p.x = Some(x);
                        p.y = Some(y);
                        p.button = Some(mouse_button_to_u32(mouse_event.button));
                        p.modifiers = Some(mouse_event.modifiers.into());
                    });
                });
            }

            // ── File drop (Finder / OS paths) ────────────────────
            "fileDrop" => {
                el = el.on_drop(move |dropped: &gpui::ExternalPaths, window, _cx| {
                    emit_file_drop(&callback, id, dropped, window.mouse_position());
                });
            }

            // ── Scroll wheel ─────────────────────────────────────
            "scroll" => {
                el = el.on_scroll_wheel(move |scroll_event, window, cx| {
                    if stop_wheel_propagation {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                    emit_event_full(&callback, id, "scroll", |p| {
                        let (x, y) = point_to_xy(scroll_event.position);
                        p.x = Some(x);
                        p.y = Some(y);
                        p.modifiers = Some(scroll_event.modifiers.into());
                        p.precise = Some(scroll_event.delta.precise());

                        // Convert ScrollDelta to pixel values.
                        // For Lines delta, we use a default line height of 20px.
                        let line_height = gpui::px(20.0);
                        let pixel_delta = scroll_event.delta.pixel_delta(line_height);
                        p.delta_x = Some(f64::from(f32::from(pixel_delta.x)));
                        p.delta_y = Some(f64::from(f32::from(pixel_delta.y)));

                        p.touch_phase = Some(match scroll_event.touch_phase {
                            gpui::TouchPhase::Started => "started".to_string(),
                            gpui::TouchPhase::Moved => "moved".to_string(),
                            gpui::TouchPhase::Ended => "ended".to_string(),
                            gpui::TouchPhase::Cancelled => "cancelled".to_string(),
                        });
                    });
                });
            }

            // ── Pinch (trackpad zoom, touchscreen pinch) ────────
            "pinch" => {
                el = el.on_pinch(move |pinch_event, _window, _cx| {
                    emit_event_full(&callback, id, "pinch", |p| {
                        let (x, y) = point_to_xy(pinch_event.position);
                        p.x = Some(x);
                        p.y = Some(y);
                        p.modifiers = Some(pinch_event.modifiers.into());
                        p.zoom_delta = Some(f64::from(pinch_event.delta));
                        p.touch_phase = Some(match pinch_event.phase {
                            gpui::TouchPhase::Started => "started".to_string(),
                            gpui::TouchPhase::Moved => "moved".to_string(),
                            gpui::TouchPhase::Ended => "ended".to_string(),
                            gpui::TouchPhase::Cancelled => "cancelled".to_string(),
                        });
                    });
                });
            }

            // ── Key down ─────────────────────────────────────────
            // Requires .focusable() (set above). Element must be focused
            // (clicked or tabbed to) for these to fire.
            "keyDown" => {
                el = el.on_key_down(move |key_event, _window, _cx| {
                    emit_key_event(
                        &callback,
                        id,
                        "keyDown",
                        &key_event.keystroke,
                        Some(key_event.is_held),
                    );
                });
            }

            // ── Key up ───────────────────────────────────────────
            "keyUp" => {
                el = el.on_key_up(move |key_event, _window, _cx| {
                    emit_key_event(&callback, id, "keyUp", &key_event.keystroke, None);
                });
            }

            // ── Focus / Blur ─────────────────────────────────────
            // Event emission is handled by FocusHandle subscriptions
            // set up in GpuixView::sync_focus_handles(). The handle is
            // attached to this element via .track_focus() above.
            "focus" | "blur" => {}

            _ => {}
        }
    }

    // Mouse capture is armed by the press. An element that listens for both
    // `mouseDown` and `mouseMove` captures implicitly, like HTML's automatic
    // capture on press; `setPointerCapture` forces it for any element.
    if (element.events().contains("mouseDown") && element.events().contains("mouseMove"))
        || force_pointer_capture
    {
        el = el.capture_pointer();
    }

    // A wheel-consuming element with no JS scroll listener still needs the
    // gesture stopped before an ancestor scroller takes it.
    if stop_wheel_propagation && !element.events().contains("scroll") {
        el = el.on_scroll_wheel(move |_scroll_event, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        });
    }

    el
}

/// A selectable text run owned by `element`. Runs are left to gpui so the
/// text keeps inheriting colour, weight and family from ancestor styles.
///
/// The retained content is already a `SharedString` and the selection key is
/// cached on the node, so a frame clones two refcounts here, not two strings.
fn text_content(
    element: &crate::retained_tree::RetainedElement,
    content: &gpui::SharedString,
    ctx: &mut BuildCtx,
) -> crate::text::paint::TextRunElement {
    let layout = ctx.text_layouts.layout_for(element.id);
    if !ctx.inherited.selectable {
        // Still logged: `getPaintedText()` promises every painted string, and a
        // `userSelect: "none"` label is exactly the chrome tests want to assert.
        return crate::text::paint::chrome_text_run(content.clone(), None, Some(layout));
    }
    crate::text::paint::selectable_text_run(crate::text::SelectableText {
        layout: Some(layout),
        highlight: ctx
            .inherited
            .highlight
            .clone()
            .map(crate::text::HighlightSource::Resolved),
        key: element.text_key.clone(),
        ..crate::text::SelectableText::new(
            element.id,
            0,
            content.clone(),
            None,
            ctx.selection.clone(),
            ctx.inherited.selection_wash,
        )
    })
}

/// The retained text instance a string child becomes (Vue `createText`, or
/// `setElementText` on a host `<text>`): type `text`, non-empty content of its
/// own, and nothing a host `div` would act on.
///
/// Such a node used to get the full `build_host_container` treatment — a
/// stateful gpui `div` with its own Taffy node — around its one text run.
/// That `div` carried no style, listener, focus, role (so no AX node: gpui
/// only emits one for an explicit role) or children; its only output was the
/// automation bounds `track_host_bounds` records, which equal the run's own
/// box (a block wrapper around one auto-sized leaf adds no geometry). The run
/// now records those bounds itself and is the node's only element.
fn plain_text_instance<'a>(
    element: &'a crate::retained_tree::RetainedElement,
    style: Option<&StyleDesc>,
    ctx: &BuildCtx,
) -> Option<&'a gpui::SharedString> {
    let content = element.content.as_ref().filter(|content| !content.is_empty())?;
    (element.element_type == "text"
        && style.is_none()
        && element.children.is_empty()
        && element.events().is_empty()
        && element.custom_props().is_empty()
        && element.test_id.is_none()
        && !element.auto_focus
        && !ctx.focus_handles.contains_key(&element.id)
        && ctx.pointer_capture_target != Some(element.id))
    .then_some(content)
}

/// Styled segments of a host `<text runs={…}>`. The runs already carry their
/// own font/colour, so nothing is inherited from ancestor text styles —
/// `parse_host_runs` resolved the unset attributes against the element's
/// own style up front. Selection, search and copy keep working because
/// they key off the concatenated string.
fn text_runs_element(
    element_id: u64,
    host_runs: &crate::text::runs::HostTextRuns,
    ctx: &BuildCtx,
) -> gpui::AnyElement {
    let text = gpui::SharedString::from(host_runs.text.clone());
    let runs = host_runs.runs.clone();
    if !ctx.inherited.selectable {
        return crate::text::chrome_text(text, Some(runs));
    }
    selectable_text(crate::text::SelectableText {
        highlight: ctx
            .inherited
            .highlight
            .clone()
            .map(crate::text::HighlightSource::Resolved),
        ..crate::text::SelectableText::new(
            element_id,
            0,
            text,
            Some(runs),
            ctx.selection.clone(),
            ctx.inherited.selection_wash,
        )
    })
}

/// Explicit `userSelect` on this node. `None` means inherit; the ancestor
/// that set the value already owns the start region.
fn selection_start_flag(style: Option<&StyleDesc>) -> Option<bool> {
    match style.and_then(|style| style.user_select.as_deref()) {
        Some("none") => Some(false),
        Some("text") | Some("auto") => Some(true),
        _ => None,
    }
}

// ── Style application ────────────────────────────────────────────────

pub(crate) fn apply_width<E: gpui::Styled>(el: E, dim: &crate::style::DimensionValue) -> E {
    match dim {
        crate::style::DimensionValue::Pixels(v) => el.w(gpui::px(*v as f32)),
        crate::style::DimensionValue::Percentage(v) if *v >= 0.999 => el.w_full(),
        crate::style::DimensionValue::Percentage(v) => el.w(gpui::relative(*v as f32)),
        crate::style::DimensionValue::Auto => el,
    }
}

pub(crate) fn apply_height<E: gpui::Styled>(el: E, dim: &crate::style::DimensionValue) -> E {
    match dim {
        crate::style::DimensionValue::Pixels(v) => el.h(gpui::px(*v as f32)),
        crate::style::DimensionValue::Percentage(v) if *v >= 0.999 => el.h_full(),
        crate::style::DimensionValue::Percentage(v) => el.h(gpui::relative(*v as f32)),
        crate::style::DimensionValue::Auto => el,
    }
}

/// Base styles plus gpui's `hover` and `active` refinements.
///
/// Every stateful GPUI root must go through this, never `apply_styles` alone.
/// `StyleDesc` carries `hover` and `active` for every element type, so a custom
/// element that only applied the base styles accepted the prop, serialized it,
/// and dropped it. gpui reads both refinements from the element state behind the
/// element's `ElementId`, so the caller must have called `.id(..)` first.
/// Opacity multiplier for every other focusable element while a control has
/// keyboard focus. Paint only, so it moves nothing.
const KEYBOARD_FOCUS_DIM: f32 = 0.4;

/// Keyboard focus look for a focusable element, applied right after
/// `track_focus` (gpui applies focus refinements only to a tracked element).
///
/// Two independent states. `focusVisible` styles the element while it has
/// keyboard focus, like CSS `:focus-visible`. While another control has
/// keyboard focus, the element dims unless its style sets
/// `keyboardFocusDim: false`; that also shows at a glance where Tab can go.
pub(crate) fn apply_focus_visible<E: gpui::InteractiveElement + gpui::Styled>(
    mut el: E,
    id: u64,
    style: Option<&StyleDesc>,
    keyboard_focus: Option<&[u64]>,
) -> E {
    // gpui runs the refinement eagerly, so borrowing the style is fine.
    if let Some(declared) = style.and_then(|style| style.focus_visible.as_deref()) {
        el = el.focus_visible(|refinement| apply_styles(refinement, declared));
    }
    let opted_out = style.and_then(|style| style.keyboard_focus_dim) == Some(false);
    match keyboard_focus {
        // Opacity applies to the subtree, so the focused element's own
        // focusable ancestors must stay at full opacity too.
        Some(path) if !opted_out && !path.contains(&id) => {
            let base = style.and_then(|style| style.opacity).unwrap_or(1.0) as f32;
            el.opacity(base * KEYBOARD_FOCUS_DIM)
        }
        _ => el,
    }
}

pub(crate) fn apply_interactive_styles<E>(mut el: E, style: &StyleDesc) -> E
where
    E: gpui::Styled + gpui::StatefulInteractiveElement,
{
    el = apply_styles(el, style);
    if let Some(hover_style) = style.hover.as_deref() {
        el = el.hover(|refinement| apply_styles(refinement, hover_style));
    }
    if let Some(active_style) = style.active.as_deref() {
        el = el.active(|refinement| apply_styles(refinement, active_style));
    }
    // `focusVisible` needs the focus handle, so `apply_focus_visible` applies
    // it where the element calls track_focus.
    el
}

pub(crate) fn apply_styles<E: gpui::Styled>(mut el: E, style: &StyleDesc) -> E {
    match style.display.as_deref() {
        Some("none") => el = el.hidden(),
        Some("flex") => el = el.flex(),
        Some("grid") => el = el.grid(),
        _ => {}
    }
    if let Some(cols) = style.grid_template_columns {
        let count = cols.round().clamp(1.0, 64.0) as u16;
        el = match style.grid_column_min.as_deref() {
            Some("min-content") => el.grid_cols_min_content(count),
            Some("max-content") => el.grid_cols_max_content(count),
            _ => el.grid_cols(count),
        };
    }
    if let Some(rows) = style.grid_template_rows {
        let count = rows.round().clamp(1.0, 64.0) as u16;
        el = match style.grid_row_min.as_deref() {
            Some("min-content") => el.grid_rows_min_content(count),
            Some("max-content") => el.grid_rows_max_content(count),
            _ => el.grid_rows(count),
        };
    }
    if style.flex_direction.as_deref() == Some("column") {
        el = el.flex_col();
    }
    if style.flex_direction.as_deref() == Some("row") {
        el = el.flex_row();
    }
    match style.flex_wrap.as_deref() {
        Some("wrap") => el = el.flex_wrap(),
        Some("wrap-reverse") => el = el.flex_wrap_reverse(),
        Some("nowrap") => el = el.flex_nowrap(),
        _ => {}
    }
    if let Some(grow) = style.flex_grow {
        el.style().flex_grow = Some(grow as f32);
    }
    if let Some(shrink) = style.flex_shrink {
        el.style().flex_shrink = Some(shrink as f32);
    }
    if let Some(basis) = style.flex_basis {
        el = el.flex_basis(gpui::px(basis as f32));
    }
    match style.align_items.as_deref() {
        Some("center") => el = el.items_center(),
        Some("start") | Some("flex-start") => el = el.items_start(),
        Some("end") | Some("flex-end") => el = el.items_end(),
        Some("stretch") => el = el.items_stretch(),
        Some("baseline") => el = el.items_baseline(),
        _ => {}
    }
    match style.align_content.as_deref() {
        Some("center") => el = el.content_center(),
        Some("start") | Some("flex-start") => el = el.content_start(),
        Some("end") | Some("flex-end") => el = el.content_end(),
        Some("between") | Some("space-between") => el = el.content_between(),
        Some("around") | Some("space-around") => el = el.content_around(),
        Some("evenly") | Some("space-evenly") => el = el.content_evenly(),
        Some("stretch") => el = el.content_stretch(),
        Some("normal") => el = el.content_normal(),
        _ => {}
    }
    match style.justify_content.as_deref() {
        Some("center") => el = el.justify_center(),
        Some("start") | Some("flex-start") => el = el.justify_start(),
        Some("end") | Some("flex-end") => el = el.justify_end(),
        Some("between") | Some("space-between") => el = el.justify_between(),
        Some("around") | Some("space-around") => el = el.justify_around(),
        Some("evenly") | Some("space-evenly") => el = el.justify_evenly(),
        _ => {}
    }
    match style.align_self.as_deref() {
        Some("center") => {
            el.style().align_self = Some(gpui::AlignItems::Center);
        }
        Some("start") | Some("flex-start") => {
            el.style().align_self = Some(gpui::AlignItems::FlexStart);
        }
        Some("end") | Some("flex-end") => {
            el.style().align_self = Some(gpui::AlignItems::FlexEnd);
        }
        Some("stretch") => {
            el.style().align_self = Some(gpui::AlignItems::Stretch);
        }
        Some("baseline") => {
            el.style().align_self = Some(gpui::AlignItems::Baseline);
        }
        _ => {}
    }
    if let Some(gap) = style.gap {
        el = el.gap(gpui::px(gap as f32));
    }
    // Per-axis gaps were in the style type and implemented nowhere. They come
    // after `gap` so the axis value wins, matching CSS shorthand order.
    if let Some(gap) = style.row_gap {
        el = el.gap_y(gpui::px(gap as f32));
    }
    if let Some(gap) = style.column_gap {
        el = el.gap_x(gpui::px(gap as f32));
    }
    if let Some(ref w) = style.width {
        el = apply_width(el, w);
    }
    if let Some(ref h) = style.height {
        el = apply_height(el, h);
    }
    if let Some(ref min_w) = style.min_width {
        match min_w {
            crate::style::DimensionValue::Pixels(v) => el = el.min_w(gpui::px(*v as f32)),
            crate::style::DimensionValue::Percentage(v) => el = el.min_w(gpui::relative(*v as f32)),
            crate::style::DimensionValue::Auto => {}
        }
    }
    if let Some(ref min_h) = style.min_height {
        match min_h {
            crate::style::DimensionValue::Pixels(v) => el = el.min_h(gpui::px(*v as f32)),
            crate::style::DimensionValue::Percentage(v) => el = el.min_h(gpui::relative(*v as f32)),
            crate::style::DimensionValue::Auto => {}
        }
    }
    if let Some(ref max_w) = style.max_width {
        match max_w {
            crate::style::DimensionValue::Pixels(v) => el = el.max_w(gpui::px(*v as f32)),
            crate::style::DimensionValue::Percentage(v) => el = el.max_w(gpui::relative(*v as f32)),
            crate::style::DimensionValue::Auto => {}
        }
    }
    if let Some(ref max_h) = style.max_height {
        match max_h {
            crate::style::DimensionValue::Pixels(v) => el = el.max_h(gpui::px(*v as f32)),
            crate::style::DimensionValue::Percentage(v) => el = el.max_h(gpui::relative(*v as f32)),
            crate::style::DimensionValue::Auto => {}
        }
    }
    if let Some(p) = style.padding {
        el = el.p(gpui::px(p as f32));
    }
    if let Some(pt) = style.padding_top {
        el = el.pt(gpui::px(pt as f32));
    }
    if let Some(pr) = style.padding_right {
        el = el.pr(gpui::px(pr as f32));
    }
    if let Some(pb) = style.padding_bottom {
        el = el.pb(gpui::px(pb as f32));
    }
    if let Some(pl) = style.padding_left {
        el = el.pl(gpui::px(pl as f32));
    }
    if let Some(m) = style.margin {
        el = el.m(gpui::px(m as f32));
    }
    if let Some(mt) = style.margin_top {
        el = el.mt(gpui::px(mt as f32));
    }
    if let Some(mr) = style.margin_right {
        el = el.mr(gpui::px(mr as f32));
    }
    if let Some(mb) = style.margin_bottom {
        el = el.mb(gpui::px(mb as f32));
    }
    if let Some(ml) = style.margin_left {
        el = el.ml(gpui::px(ml as f32));
    }
    match style.position.as_deref() {
        Some("absolute") => el = el.absolute(),
        Some("relative") => el = el.relative(),
        _ => {}
    }
    if let Some(top) = style.top {
        el = el.top(gpui::px(top as f32));
    }
    if let Some(right) = style.right {
        el = el.right(gpui::px(right as f32));
    }
    if let Some(bottom) = style.bottom {
        el = el.bottom(gpui::px(bottom as f32));
    }
    if let Some(left) = style.left {
        el = el.left(gpui::px(left as f32));
    }
    if let Some(ratio) = style.aspect_ratio {
        if ratio > 0.0 && ratio.is_finite() {
            el = el.aspect_ratio(ratio as f32);
        }
    }
    if let Some(background) = style.resolved_background() {
        el = el.bg(background);
    }
    if let Some(ref color) = style.color {
        if let Some(color) = crate::color::parse_color_rgba(color) {
            el = el.text_color(color);
        }
    }
    if let Some(size) = style.font_size {
        el = el.text_size(gpui::px(size as f32));
    }
    if let Some(ref family) = style.font_family {
        el = el.font_family(family.clone());
    }
    if let Some(ref weight) = style.font_weight {
        el = el.font_weight(parse_font_weight(weight));
    }
    // `textAlign` was in the style type but implemented nowhere.
    match style.text_align.as_deref() {
        Some("center") => el = el.text_center(),
        Some("right") => el = el.text_right(),
        Some("left") | Some("start") => el = el.text_left(),
        _ => {}
    }
    match style.white_space.as_deref() {
        Some("nowrap") => el = el.whitespace_nowrap(),
        Some("normal") => el = el.whitespace_normal(),
        _ => {}
    }
    match style.text_overflow.as_deref() {
        Some("ellipsis") => el = el.text_ellipsis(),
        Some("ellipsis-start") => el = el.text_ellipsis_start(),
        _ => {}
    }
    if let Some(clamp) = style.line_clamp {
        if clamp >= 1.0 {
            el = el.line_clamp(clamp as usize);
        }
    }
    // `line_height` was accepted by the style type but never applied, so
    // multi-line text always used gpui's default leading.
    if let Some(line_height) = style.line_height {
        if line_height > 0.0 {
            el = el.line_height(gpui::px(line_height as f32));
        }
    }
    if let Some(radius) = style.border_radius {
        el = el.rounded(gpui::px(radius as f32));
    }
    // Apply corner longhands after the shorthand so the explicit corner wins.
    if let Some(radius) = style.border_top_left_radius {
        el = el.rounded_tl(gpui::px(radius as f32));
    }
    if let Some(radius) = style.border_top_right_radius {
        el = el.rounded_tr(gpui::px(radius as f32));
    }
    if let Some(radius) = style.border_bottom_left_radius {
        el = el.rounded_bl(gpui::px(radius as f32));
    }
    if let Some(radius) = style.border_bottom_right_radius {
        el = el.rounded_br(gpui::px(radius as f32));
    }
    // `borderWidth: 0` must clear a border, not be ignored: an element that
    // draws its own border needs a way for the caller to remove it.
    if let Some(width) = style.border_width {
        el = el.border(gpui::px(width.max(0.0) as f32));
    }
    if let Some(width) = style.border_top_width {
        el = el.border_t(gpui::px(width.max(0.0) as f32));
    }
    if let Some(width) = style.border_right_width {
        el = el.border_r(gpui::px(width.max(0.0) as f32));
    }
    if let Some(width) = style.border_bottom_width {
        el = el.border_b(gpui::px(width.max(0.0) as f32));
    }
    if let Some(width) = style.border_left_width {
        el = el.border_l(gpui::px(width.max(0.0) as f32));
    }
    if let Some(ref color) = style.border_color {
        if let Some(color) = crate::color::parse_color_rgba(color) {
            el = el.border_color(color);
        }
    }
    match style.border_style.as_deref() {
        Some("dashed") => el = el.border_dashed(),
        Some("solid") => el.style().border_style = Some(gpui::BorderStyle::Solid),
        _ => {}
    }
    if let Some(ref shadow) = style.box_shadow {
        if let Some(shadows) = shadow.resolved_shadows() {
            el = el.shadow(shadows);
        }
    }
    if let Some(ref outline) = style.outline {
        if let Some(color) = crate::color::parse_color_rgba(&outline.color) {
            let outline = gpui::Outline {
                width: gpui::px(outline.width.max(0.0) as f32),
                color: color.into(),
                offset: gpui::px(outline.offset as f32),
            };
            el = el.outline(outline);
        }
    }
    if style.visibility.as_deref() == Some("hidden") {
        el = el.invisible();
    }
    if let Some(opacity) = style.opacity {
        el = el.opacity(opacity as f32);
    }
    if let Some(transform) = &style.transform {
        el = el.transform(transform.to_element_transform());
    }
    if let Some(value) = style.cursor.as_deref() {
        match crate::style::parse_cursor_style(value) {
            Some(cursor) => el = el.cursor(cursor),
            None => {
                crate::style::warn_unsupported_cursor(value);
            }
        }
    }
    // Overflow: hidden is on the Styled trait, so we handle it here.
    // overflow: "scroll" requires StatefulInteractiveElement — handled in build_host_container().
    // CSS precedence: axis-specific (overflowX/Y) overrides the shorthand (overflow).
    {
        let resolved_x = style.overflow_x.as_deref().or(style.overflow.as_deref());
        let resolved_y = style.overflow_y.as_deref().or(style.overflow.as_deref());
        // Only apply hidden here — scroll is handled in build_host_container.
        if resolved_x == Some("hidden") && resolved_y == Some("hidden") {
            el = el.overflow_hidden();
        } else if resolved_x == Some("hidden") {
            el = el.overflow_x_hidden();
        } else if resolved_y == Some("hidden") {
            el = el.overflow_y_hidden();
        }
    }

    el
}

// ── Event emission ───────────────────────────────────────────────────

/// Helper to convert a GPUI Point<Pixels> to (f64, f64).
pub(crate) fn point_to_xy(p: gpui::Point<gpui::Pixels>) -> (f64, f64) {
    (f64::from(f32::from(p.x)), f64::from(f32::from(p.y)))
}

/// Paths that are valid UTF-8, or None when the drop is empty or not Unicode.
/// `to_string_lossy` would invent a path that does not exist on disk.
fn file_drop_paths(dropped: &gpui::ExternalPaths) -> Option<Vec<String>> {
    let paths = dropped.paths();
    if paths.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        out.push(path.to_str()?.to_string());
    }
    Some(out)
}

pub(crate) fn emit_file_drop(
    callback: &Option<EventCallback>,
    element_id: u64,
    dropped: &gpui::ExternalPaths,
    position: gpui::Point<gpui::Pixels>,
) {
    let Some(paths) = file_drop_paths(dropped) else {
        return;
    };
    emit_event_full(callback, element_id, "fileDrop", |payload| {
        let (x, y) = point_to_xy(position);
        payload.x = Some(x);
        payload.y = Some(y);
        payload.paths = Some(paths);
    });
}


/// Convert GPUI MouseButton to our u32 encoding: 0=left, 1=middle, 2=right.
pub(crate) fn mouse_button_to_u32(button: gpui::MouseButton) -> u32 {
    match button {
        gpui::MouseButton::Left => 0,
        gpui::MouseButton::Middle => 1,
        gpui::MouseButton::Right => 2,
        gpui::MouseButton::Navigate(_) => 3,
    }
}

/// General-purpose event emitter. Builds a default EventPayload, lets the
/// caller customize it via a closure, then sends it through the callback.
/// Production: queues on Node.js event loop via ThreadsafeFunction.
/// Tests: pushes to a synchronous Vec for drainEvents().
pub fn emit_event_full(
    callback: &Option<EventCallback>,
    element_id: u64,
    event_type: &str,
    build: impl FnOnce(&mut EventPayload),
) {
    if let Some(cb) = callback {
        let mut payload = EventPayload {
            element_id: element_id as f64,
            event_type: event_type.to_string(),
            ..Default::default()
        };
        build(&mut payload);
        cb(payload);
    }
}

thread_local! {
    /// Bumped once per GPUI key dispatch, before any key listener runs.
    static KEYSTROKE_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Emit a key event stamped with the current dispatch's keystroke id.
///
/// JS handlers run after GPUI finished dispatching (the event callback is
/// non-blocking), so they cannot stop GPUI propagation. The id lets the JS host
/// group one keystroke's element events and its trailing window event, and
/// apply `preventDefault` / `stopPropagation` across them.
pub(crate) fn emit_key_event(
    callback: &Option<EventCallback>,
    element_id: u64,
    event_type: &str,
    keystroke: &gpui::Keystroke,
    is_held: Option<bool>,
) {
    let keystroke_id = KEYSTROKE_ID.with(|id| id.get());
    emit_event_full(callback, element_id, event_type, |payload| {
        payload.key = Some(keystroke.key.clone());
        payload.key_char = keystroke.key_char.clone();
        payload.code = keystroke.code.clone();
        payload.is_held = is_held;
        payload.modifiers = Some(keystroke.modifiers.into());
        payload.keystroke_id = Some(keystroke_id as f64);
    });
}

fn next_keystroke_id() {
    KEYSTROKE_ID.with(|id| id.set(id.get() + 1));
}

/// The paint-driven events of one element, as one reporter for the bounds
/// tracker's paint.
///
/// `onLayout`: its border box after the first paint with the listener, then
/// again each time its size changes. A move without a resize reports nothing,
/// so scrolling a list does not queue an event per row.
///
/// `onScrollChange`: its scroll offset each time it differs from the last
/// paint, whatever moved it. The wheel is only one cause; a scrollbar drag or
/// `scrollTo` moves it too, and gpui raises no event for those.
///
/// Events are queued after the paint that saw the change, never from inside
/// it: a handler that sets state would re-enter the frame being painted.
fn paint_reporter(
    id: u64,
    events: &std::collections::HashSet<String>,
    ctx: &BuildCtx,
) -> Option<crate::automation::PaintReporter> {
    let layout = events.contains("layout");
    let scroll = events
        .contains("scrollChange")
        .then(|| ctx.scroll_handles.get(&id).cloned())
        .flatten();
    if !layout && scroll.is_none() {
        return None;
    }
    let callback = ctx.event_callback.clone()?;
    let reports = ctx.paint_reports.clone();
    Some(Rc::new(move |bounds, cx| {
        if layout {
            report_layout(id, bounds, &reports, &callback, cx);
        }
        if let Some(handle) = &scroll {
            report_scroll(id, handle.offset(), &reports, &callback, cx);
        }
    }))
}

fn report_layout(
    id: u64,
    bounds: gpui::Bounds<gpui::Pixels>,
    reports: &SharedPaintReports,
    callback: &EventCallback,
    cx: &mut gpui::App,
) {
    let size = (
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    );
    {
        let mut reports = reports.borrow_mut();
        let unchanged = reports.sizes.get(&id).is_some_and(|last| {
            (last.0 - size.0).abs() < PAINT_REPORT_EPSILON
                && (last.1 - size.1).abs() < PAINT_REPORT_EPSILON
        });
        if unchanged {
            return;
        }
        reports.sizes.insert(id, size);
    }
    let callback = callback.clone();
    cx.defer(move |_| {
        emit_event_full(&Some(callback), id, "layout", |payload| {
            payload.x = Some(f64::from(f32::from(bounds.origin.x)));
            payload.y = Some(f64::from(f32::from(bounds.origin.y)));
            payload.width = Some(f64::from(size.0));
            payload.height = Some(f64::from(size.1));
        });
    });
}

fn report_scroll(
    id: u64,
    offset: gpui::Point<gpui::Pixels>,
    reports: &SharedPaintReports,
    callback: &EventCallback,
    cx: &mut gpui::App,
) {
    let offset = (f32::from(offset.x), f32::from(offset.y));
    {
        let mut reports = reports.borrow_mut();
        match reports.scrolls.get(&id).copied() {
            // The first paint only sets the baseline.
            None => {
                reports.scrolls.insert(id, offset);
                return;
            }
            Some(last)
                if (last.0 - offset.0).abs() < PAINT_REPORT_EPSILON
                    && (last.1 - offset.1).abs() < PAINT_REPORT_EPSILON =>
            {
                return;
            }
            Some(_) => {
                reports.scrolls.insert(id, offset);
            }
        }
    }
    let callback = callback.clone();
    cx.defer(move |_| {
        emit_event_full(&Some(callback), id, "scrollChange", |payload| {
            payload.scroll_x = Some(f64::from(offset.0));
            payload.scroll_y = Some(f64::from(offset.1));
        });
    });
}

/// Values closer than this are the same value. Layout is deterministic, so
/// this only absorbs float noise from fractional scale factors.
const PAINT_REPORT_EPSILON: f32 = 0.01;

// ── Batch processing ─────────────────────────────────────────────

/// Parsed batch operation — typed enum for atomic validation.
/// All ops are parsed and validated BEFORE any tree mutation occurs.
/// This prevents partial application on malformed batches.
enum BatchOp<'a> {
    CreateElement {
        id: u64,
        element_type: String,
    },
    DestroyElement {
        id: u64,
    },
    AppendChild {
        parent_id: u64,
        child_id: u64,
    },
    InsertBefore {
        parent_id: u64,
        child_id: u64,
        before_id: u64,
    },
    /// The payload stays as raw JSON until apply time.
    ///
    /// Two reasons. A parsed `StyleDesc` is ~1.4 KB, and a `Vec<BatchOp>` is as
    /// wide as its widest variant, so inlining one made a 220k-op mount reserve
    /// over 300 MB before it parsed a single op. And the tree hash-conses
    /// styles by content, so it needs the bytes: hashing ~110 bytes is far
    /// cheaper than building 80 `Option` fields and throwing 99.8% of them away.
    SetStyle {
        id: u64,
        style: &'a serde_json::value::RawValue,
    },
    SetText {
        id: u64,
        content: String,
    },
    SetEventListener {
        id: u64,
        event_type: String,
        has_handler: bool,
    },
    SetRoot {
        id: u64,
    },
    SetKeyboardFocusDim {
        enabled: bool,
    },
    SetCustomProp {
        id: u64,
        key: String,
        value: serde_json::Value,
    },
}

/// A batch failure. The message names the op index, so it survives the trip
/// back to JS as a plain `Error`.
pub type BatchResult<T> = std::result::Result<T, String>;

/// Decode the batch straight from its JSON bytes into `Vec<BatchOp>`.
///
/// There is deliberately no `Vec<serde_json::Value>` in between. That tree cost
/// a `String` per key and per value, every payload was then deep-cloned out of
/// it, and `from_value` parsed the clone a second time, so one style was
/// allocated three times. A 220k-op mount made 1.5M allocations that way.
///
/// Everything the `Value` version guaranteed still holds, and each one is
/// load-bearing:
///
/// * an unknown opcode is a hard error, not a skipped op. Silently ignoring one
///   would let a JS/Rust version skew desync the tree instead of throwing
/// * ids go through `raw_element_id`, so non-finite, negative, fractional and
///   out-of-safe-range values are still rejected
/// * `hasHandler` is accepted as a bool or a number
/// * errors still name the op index. `serde_json` reports a byte offset, which
///   is useless when you are chasing a desync
fn parse_batch_ops(bytes: &[u8]) -> BatchResult<Vec<BatchOp<'_>>> {
    serde_json::from_slice::<BatchOps>(bytes)
        .map(|batch| batch.0)
        .map_err(|error| format!("Failed to parse batch: {error}"))
}

struct BatchOps<'a>(Vec<BatchOp<'a>>);

impl<'de> serde::Deserialize<'de> for BatchOps<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct OpsVisitor;

        impl<'de> serde::de::Visitor<'de> for OpsVisitor {
            type Value = BatchOps<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array of mutation tuples")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<BatchOps<'de>, A::Error> {
                let mut ops = Vec::with_capacity(seq.size_hint().unwrap_or(64));
                loop {
                    // The index is attached here because this is the only place
                    // that knows it.
                    let index = ops.len();
                    match seq.next_element::<BatchOp<'de>>() {
                        Ok(Some(op)) => ops.push(op),
                        Ok(None) => break,
                        Err(error) => {
                            return Err(serde::de::Error::custom(format!(
                                "Batch op {index}: {error}"
                            )))
                        }
                    }
                }
                Ok(BatchOps(ops))
            }
        }

        deserializer.deserialize_seq(OpsVisitor)
    }
}

/// A string argument, borrowed from the input when the JSON has no escapes.
///
/// The owned copy happens exactly once, on the way into the `BatchOp`. The
/// `Value` path allocated twice: into `Value::String`, then into the op.
struct StrArg<'a>(std::borrow::Cow<'a, str>);

impl<'de> serde::Deserialize<'de> for StrArg<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        use std::borrow::Cow;
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = StrArg<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string")
            }
            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                v: &'de str,
            ) -> std::result::Result<StrArg<'de>, E> {
                Ok(StrArg(Cow::Borrowed(v)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<StrArg<'de>, E> {
                Ok(StrArg(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(
                self,
                v: String,
            ) -> std::result::Result<StrArg<'de>, E> {
                Ok(StrArg(Cow::Owned(v)))
            }
        }
        deserializer.deserialize_str(V)
    }
}

fn next_arg<'de, A, T>(seq: &mut A, what: &str) -> std::result::Result<T, A::Error>
where
    A: serde::de::SeqAccess<'de>,
    T: serde::Deserialize<'de>,
{
    seq.next_element()?
        .ok_or_else(|| serde::de::Error::custom(format!("missing {what}")))
}

/// Read an element id. Ids cross napi as JS numbers, so they are read as `f64`
/// and validated exactly as `batch_id` did.
fn next_id<'de, A: serde::de::SeqAccess<'de>>(
    seq: &mut A,
    what: &str,
) -> std::result::Result<u64, A::Error> {
    let raw: f64 = next_arg(seq, what)?;
    raw_element_id(raw).map_err(serde::de::Error::custom)
}

impl<'de> serde::Deserialize<'de> for BatchOp<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct V;

        impl<'de> serde::de::Visitor<'de> for V {
            type Value = BatchOp<'de>;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a [opcode, ...args] mutation tuple")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<BatchOp<'de>, A::Error> {
                let name: StrArg<'de> = next_arg(&mut seq, "op name")?;
                let op = match name.0.as_ref() {
                    "createElement" => BatchOp::CreateElement {
                        id: next_id(&mut seq, "id")?,
                        element_type: next_arg::<A, StrArg>(&mut seq, "element type")?
                            .0
                            .into_owned(),
                    },
                    "destroyElement" => BatchOp::DestroyElement {
                        id: next_id(&mut seq, "id")?,
                    },
                    "appendChild" => BatchOp::AppendChild {
                        parent_id: next_id(&mut seq, "parent id")?,
                        child_id: next_id(&mut seq, "child id")?,
                    },
                    "insertBefore" => BatchOp::InsertBefore {
                        parent_id: next_id(&mut seq, "parent id")?,
                        child_id: next_id(&mut seq, "child id")?,
                        before_id: next_id(&mut seq, "before id")?,
                    },
                    "setStyle" => BatchOp::SetStyle {
                        id: next_id(&mut seq, "id")?,
                        style: next_arg(&mut seq, "style")?,
                    },
                    "setText" => BatchOp::SetText {
                        id: next_id(&mut seq, "id")?,
                        content: next_arg::<A, StrArg>(&mut seq, "text")?.0.into_owned(),
                    },
                    "setEventListener" => BatchOp::SetEventListener {
                        id: next_id(&mut seq, "id")?,
                        event_type: next_arg::<A, StrArg>(&mut seq, "event type")?.0.into_owned(),
                        has_handler: next_arg(&mut seq, "hasHandler")?,
                    },
                    "setRoot" => BatchOp::SetRoot {
                        id: next_id(&mut seq, "id")?,
                    },
                    "setKeyboardFocusDim" => BatchOp::SetKeyboardFocusDim {
                        enabled: next_arg(&mut seq, "enabled")?,
                    },
                    "setCustomProp" => BatchOp::SetCustomProp {
                        id: next_id(&mut seq, "id")?,
                        key: next_arg::<A, StrArg>(&mut seq, "prop key")?.0.into_owned(),
                        value: next_arg(&mut seq, "custom prop value")?,
                    },
                    other => {
                        return Err(serde::de::Error::custom(format!(
                            "unknown operation: {other:?}"
                        )))
                    }
                };
                // Trailing arguments are tolerated, as they were when the op was
                // an indexed array.
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(op)
            }
        }

        deserializer.deserialize_seq(V)
    }
}

/// Turn one raw `setStyle` payload into a shared style.
///
fn intern_style_payload(
    styles: &mut StyleTable,
    payload: &serde_json::value::RawValue,
) -> BatchResult<Arc<StyleDesc>> {
    let raw = payload.get().trim();
    styles.intern(raw.as_bytes())
}

/// Resolve every `setStyle` payload in the batch, in op order.
///
/// This is the last fallible step, so it runs before the apply loop and borrows
/// only the style table. The borrow checker then proves no element was touched
/// when it returns `Err`, which is what makes a batch atomic. An earlier
/// version interned inside the apply loop, so a malformed style at the end of a
/// batch left everything before it applied and then threw.
fn resolve_styles(styles: &mut StyleTable, ops: &[BatchOp<'_>]) -> BatchResult<Vec<Arc<StyleDesc>>> {
    let mut resolved = Vec::new();
    for (index, op) in ops.iter().enumerate() {
        if let BatchOp::SetStyle { style, .. } = op {
            let shared = intern_style_payload(styles, style)
                .map_err(|error| format!("Batch op {index} setStyle parse error: {error}"))?;
            resolved.push(shared);
        }
    }
    Ok(resolved)
}

/// Apply a batch of mutation tuples to a RetainedTree.
/// Shared between GpuixRenderer::apply_batch and TestGpuixRenderer::apply_batch.
/// Returns accumulated destroyed IDs (as f64) from all destroyElement ops.
///
/// ATOMIC: the batch is decoded and every style is resolved before a single
/// element is touched. If any op is malformed the tree is left unchanged and an
/// error is returned. Nothing after that point can fail, so JS and Rust cannot
/// desync when a batch is retried.
///
/// Batch format: JSON array of tuples [opcode, ...args].
/// See GpuixRenderer::apply_batch for opcode documentation.
///
/// Public so `examples/bench_serde.rs` times this exact function. A replica in
/// the bench would drift, and the numbers would then describe code nobody runs.
pub fn apply_batch_to_tree(tree: &mut RetainedTree, bytes: &[u8]) -> BatchResult<Vec<f64>> {
    // Phase 1: decode. No mutation.
    let parsed = parse_batch_ops(bytes)?;

    // Phase 2: resolve styles. Touches the style table only; a failure here
    // sweeps back out whatever this call interned.
    let styles = resolve_styles(&mut tree.styles, &parsed)
        .inspect_err(|_| tree.styles.sweep())?;
    let mut styles = styles.into_iter();

    // Phase 3: apply. Cannot fail.
    let mut destroyed_ids: Vec<f64> = Vec::new();
    // Consecutive destroys (a cleared list sends one per row) are applied
    // together: `destroy_elements` unlinks each parent in one pass instead of
    // one scan of its children per destroyed row. Same result as one at a
    // time; any other op flushes them first, so ordering is preserved.
    let mut pending_destroys: Vec<u64> = Vec::new();
    fn flush_destroys(tree: &mut RetainedTree, pending: &mut Vec<u64>, destroyed_ids: &mut Vec<f64>) {
        if !pending.is_empty() {
            let destroyed = tree.destroy_elements(pending);
            destroyed_ids.extend(destroyed.iter().map(|&id| id as f64));
            pending.clear();
        }
    }
    for batch_op in parsed {
        if let BatchOp::DestroyElement { id } = batch_op {
            pending_destroys.push(id);
            continue;
        }
        flush_destroys(tree, &mut pending_destroys, &mut destroyed_ids);
        match batch_op {
            BatchOp::CreateElement { id, element_type } => {
                tree.create_element(id, element_type);
            }
            BatchOp::DestroyElement { .. } => unreachable!("destroys are collected above"),
            BatchOp::AppendChild {
                parent_id,
                child_id,
            } => {
                tree.append_child(parent_id, child_id);
            }
            BatchOp::InsertBefore {
                parent_id,
                child_id,
                before_id,
            } => {
                tree.insert_before(parent_id, child_id, before_id);
            }
            BatchOp::SetStyle { id, .. } => {
                let shared = styles.next().expect("one resolved style per setStyle op");
                tree.set_style(id, shared);
            }
            BatchOp::SetText { id, content } => {
                tree.set_text(id, content);
            }
            BatchOp::SetEventListener {
                id,
                event_type,
                has_handler,
            } => {
                tree.set_event_listener(id, event_type, has_handler);
            }
            BatchOp::SetRoot { id } => {
                tree.set_root(id);
            }
            BatchOp::SetKeyboardFocusDim { enabled } => {
                tree.set_keyboard_focus_dim(enabled);
            }
            BatchOp::SetCustomProp { id, key, value } => {
                tree.set_custom_prop(id, key, value);
            }
        }
    }

    flush_destroys(tree, &mut pending_destroys, &mut destroyed_ids);

    // Release styles nothing references any more. Without this a dragged
    // element, which produces a distinct style every frame, would grow the
    // table for as long as the app runs. The element count is what catches the
    // opposite case, a batch that destroyed most of the tree.
    let live_elements = tree.elements.len();
    tree.styles.maybe_sweep(live_elements);

    Ok(destroyed_ids)
}

/// The bytes of the clipboard's image entry, in whatever format the platform
/// stored them (PNG on every platform we ship); null when there is none.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "freebsd"))]
fn clipboard_image_bytes(cx: &gpui::App) -> Option<Vec<u8>> {
    cx.read_from_clipboard().and_then(|item| {
        item.entries
            .into_iter()
            .find_map(|entry| match entry {
                gpui::ClipboardEntry::Image(image) => Some(image.bytes),
                _ => None,
            })
    })
}

pub(crate) fn encode_rgba_png(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let expected = width as usize * height as usize * 4;
    if data.len() != expected {
        return Err(Error::from_reason(format!(
            "expected {width}x{height} RGBA pixels ({expected} bytes), got {} bytes",
            data.len()
        )));
    }
    let image = image::RgbaImage::from_raw(width, height, data.to_vec())
        .ok_or_else(|| Error::from_reason("image buffer allocation failed"))?;
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| Error::from_reason(format!("PNG encode failed: {error}")))?;
    Ok(png)
}

pub(crate) fn decode_clipboard_image(png: Option<Vec<u8>>) -> Result<Option<ClipboardImage>> {
    let Some(png) = png else {
        return Ok(None);
    };
    let decoded = image::load_from_memory(&png).map_err(|error| {
        Error::from_reason(format!("clipboard image decode failed: {error}"))
    })?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Some(ClipboardImage {
        data: Buffer::from(rgba.into_raw()),
        width,
        height,
    }))
}

// ── Types ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct WindowSize {
    pub width: f64,
    pub height: f64,
}

/// A clipboard image decoded to straight-alpha RGBA.
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct ClipboardImage {
    pub data: Buffer,
    pub width: u32,
    pub height: u32,
}

/// Options for the platform file-selection dialog (`promptForPaths`).
#[derive(Debug, Clone)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct PathPromptOptionsDesc {
    pub files: bool,
    pub directories: bool,
    pub multiple: bool,
    pub prompt: Option<String>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "freebsd"))]
impl PathPromptOptionsDesc {
    fn to_gpui(&self) -> gpui::PathPromptOptions {
        gpui::PathPromptOptions {
            files: self.files,
            directories: self.directories,
            multiple: self.multiple,
            prompt: self.prompt.as_deref().map(gpui::SharedString::from),
        }
    }
}

/// Outcome of `promptForPaths` — `paths` is `null` when the dialog was
/// cancelled.
#[derive(Debug, Clone)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct PathPromptOutcome {
    pub paths: Option<Vec<String>>,
}

/// Outcome of `promptForNewPath` — `path` is `null` when the dialog was
/// cancelled.
#[derive(Debug, Clone)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct NewPathPromptOutcome {
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct EdgeInsets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct WindowInsets {
    pub safe_area: EdgeInsets,
    pub ime: EdgeInsets,
    pub effective: EdgeInsets,
}

impl WindowInsets {
    fn from_gpui(insets: gpui::WindowInsets) -> Self {
        let effective = insets.effective();
        Self {
            safe_area: EdgeInsets::from_gpui(insets.safe_area),
            ime: EdgeInsets::from_gpui(insets.ime),
            effective: EdgeInsets::from_gpui(effective),
        }
    }
}

impl EdgeInsets {
    fn from_gpui(insets: gpui::Edges<gpui::Pixels>) -> Self {
        Self {
            top: f32::from(insets.top) as f64,
            right: f32::from(insets.right) as f64,
            bottom: f32::from(insets.bottom) as f64,
            left: f32::from(insets.left) as f64,
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn edge_insets_js(
    insets: gpui::Edges<gpui::Pixels>,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    let object = js_sys::Object::new();
    for (key, value) in [
        ("top", insets.top),
        ("right", insets.right),
        ("bottom", insets.bottom),
        ("left", insets.left),
    ] {
        js_sys::Reflect::set(
            &object,
            &wasm_bindgen::JsValue::from_str(key),
            &wasm_bindgen::JsValue::from_f64(f32::from(value) as f64),
        )?;
    }
    Ok(object.into())
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn window_insets_js(
    insets: gpui::WindowInsets,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    let effective = insets.effective();
    let object = js_sys::Object::new();
    for (key, value) in [
        ("safeArea", edge_insets_js(insets.safe_area)?),
        ("ime", edge_insets_js(insets.ime)?),
        ("effective", edge_insets_js(effective)?),
    ] {
        js_sys::Reflect::set(&object, &wasm_bindgen::JsValue::from_str(key), &value)?;
    }
    Ok(object.into())
}

/// Last painted box for a host element.
#[derive(Debug, Clone)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct ElementBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ElementBounds {
    pub(crate) fn from_painted(bounds: crate::automation::ElementBounds) -> Self {
        Self {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width,
            height: bounds.height,
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn element_bounds_js(
    bounds: crate::automation::ElementBounds,
) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue> {
    let object = js_sys::Object::new();
    for (key, value) in [
        ("x", bounds.x),
        ("y", bounds.y),
        ("width", bounds.width),
        ("height", bounds.height),
    ] {
        js_sys::Reflect::set(
            &object,
            &wasm_bindgen::JsValue::from_str(key),
            &wasm_bindgen::JsValue::from_f64(value),
        )?;
    }
    Ok(object.into())
}

/// Recorded draw times from the debug frame overlay.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Debug, Clone)]
#[napi(object)]
pub struct DebugFrameOverlayStats {
    pub current_ms: Option<f64>,
    pub p90_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub frames: f64,
    pub samples: f64,
}

/// Wayland `wlr-layer-shell` surface options. Linux/Wayland only; ignored on
/// every other platform. When present on `WindowOptions`, the window is opened
/// as a compositor-anchored surface (a bar, dock, notification overlay or
/// wallpaper) with no native titlebar instead of a normal floating window.
/// `width` / `height` then only constrain the axis the surface is not
/// stretched along by its `anchor`.
#[derive(Debug, Clone, Default)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct LayerShellOptions {
    /// Compositor surface namespace, used for window rules. Cannot be changed
    /// after the surface is created. Defaults to the empty string.
    pub namespace: Option<String>,
    /// `"background"` | `"bottom"` | `"top"` | `"overlay"`. Defaults to `"top"`.
    pub layer: Option<String>,
    /// Screen edges to anchor to: any combination of `"top"`, `"bottom"`,
    /// `"left"`, `"right"`. Anchoring two opposite edges stretches the surface
    /// across that axis. Defaults to `["top", "left", "right"]` (a top bar).
    pub anchor: Option<Vec<String>>,
    /// Logical pixels to reserve along the anchored edge so other windows do
    /// not overlap the surface. `0` lets the compositor decide, a negative
    /// value asks it not to reserve any space.
    pub exclusive_zone: Option<f64>,
    /// Which edge the exclusive zone applies to when it cannot be inferred from
    /// a single-edge `anchor`. Same values as one `anchor` entry.
    pub exclusive_edge: Option<String>,
    /// Gap between the surface and its anchor edge(s), in CSS order:
    /// `[top, right, bottom, left]`. Must have exactly four entries or it is
    /// ignored.
    pub margin: Option<Vec<f64>>,
    /// `"none"` | `"on-demand"` | `"exclusive"`. Defaults to `"none"`: a bar or
    /// overlay that never takes keyboard focus.
    pub keyboard_interactivity: Option<String>,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct WindowOptions {
    pub title: Option<String>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub min_width: Option<f64>,
    pub min_height: Option<f64>,
    pub resizable: Option<bool>,
    pub fullscreen: Option<bool>,
    /// Plain alpha transparency. Prefer `window_background` when you need blur.
    pub transparent: Option<bool>,
    /// Hide the native titlebar so the app can draw chrome under the traffic lights.
    pub titlebar_transparent: Option<bool>,
    /// `"opaque"` | `"transparent"` | `"blurred"`. `transparent: true` is the
    /// same as `"transparent"` when this is unset.
    pub window_background: Option<String>,
    pub traffic_light_x: Option<f64>,
    pub traffic_light_y: Option<f64>,
    /// Give the window key focus when it opens. `false` opens it behind the
    /// active app, like `open -g`. Ignored on Linux.
    pub focus: Option<bool>,
    /// Show the window when it opens. `false` opens it hidden; call
    /// `activateWindow()` to reveal it. Ignored on Linux.
    pub show: Option<bool>,
    /// Open at this position instead of centered: the window's top-left
    /// corner in screen coordinates (logical points, origin at the main
    /// display's top-left). Pair with `getWindowBounds()` to restore a saved
    /// position across launches. Ignored for a `layerShell` surface.
    pub x: Option<f64>,
    pub y: Option<f64>,
    /// The name macOS shows in the application menu, and in its "Hide" and
    /// "Quit" items. Defaults to `title`.
    pub app_name: Option<String>,
    /// Application id: Wayland `app_id` / X11 `WM_CLASS`. Desktop environments
    /// use it to group windows and match window rules. Required in practice for
    /// a `layerShell` surface a compositor is meant to target by rule.
    pub app_id: Option<String>,
    /// Open the window as a Wayland `wlr-layer-shell` surface instead of a
    /// normal window. Linux/Wayland only; ignored elsewhere.
    pub layer_shell: Option<LayerShellOptions>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            title: Some("GPUIX".to_string()),
            width: Some(800.0),
            height: Some(600.0),
            min_width: None,
            min_height: None,
            resizable: Some(true),
            fullscreen: Some(false),
            transparent: Some(false),
            titlebar_transparent: Some(false),
            window_background: None,
            traffic_light_x: None,
            traffic_light_y: None,
            x: None,
            y: None,
            focus: Some(true),
            show: Some(true),
            app_name: None,
            app_id: None,
            layer_shell: None,
        }
    }
}

#[cfg(target_os = "linux")]
fn layer_shell_anchor_bit(name: &str) -> gpui::layer_shell::Anchor {
    use gpui::layer_shell::Anchor;
    match name.trim().to_ascii_lowercase().as_str() {
        "top" => Anchor::TOP,
        "bottom" => Anchor::BOTTOM,
        "left" => Anchor::LEFT,
        "right" => Anchor::RIGHT,
        _ => Anchor::empty(),
    }
}

#[cfg(target_os = "linux")]
fn to_layer_shell_options(options: &LayerShellOptions) -> gpui::layer_shell::LayerShellOptions {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer};

    let layer = match options.layer.as_deref() {
        Some("background") => Layer::Background,
        Some("bottom") => Layer::Bottom,
        Some("overlay") => Layer::Overlay,
        _ => Layer::Top,
    };
    let anchor = match options.anchor.as_deref() {
        Some(names) if !names.is_empty() => names
            .iter()
            .fold(Anchor::empty(), |acc, name| acc | layer_shell_anchor_bit(name)),
        _ => Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
    };
    let keyboard_interactivity = match options.keyboard_interactivity.as_deref() {
        Some("on-demand") => KeyboardInteractivity::OnDemand,
        Some("exclusive") => KeyboardInteractivity::Exclusive,
        _ => KeyboardInteractivity::None,
    };
    let margin = options.margin.as_ref().and_then(|m| match m.as_slice() {
        [top, right, bottom, left] => Some((
            gpui::px(*top as f32),
            gpui::px(*right as f32),
            gpui::px(*bottom as f32),
            gpui::px(*left as f32),
        )),
        _ => None,
    });

    gpui::layer_shell::LayerShellOptions {
        namespace: options.namespace.clone().unwrap_or_default(),
        layer,
        anchor,
        exclusive_zone: options.exclusive_zone.map(|z| gpui::px(z as f32)),
        exclusive_edge: options
            .exclusive_edge
            .as_deref()
            .map(layer_shell_anchor_bit),
        margin,
        keyboard_interactivity,
    }
}

fn to_gpui_window_options(
    options: &WindowOptions,
    bounds: gpui::Bounds<gpui::Pixels>,
) -> gpui::WindowOptions {
    let title = options.title.clone().unwrap_or_else(|| "GPUIX".to_string());
    let titlebar_transparent = options.titlebar_transparent.unwrap_or(false);
    let traffic_light_position = match (options.traffic_light_x, options.traffic_light_y) {
        (Some(x), Some(y)) => Some(gpui::point(gpui::px(x as f32), gpui::px(y as f32))),
        _ => None,
    };
    let window_background = match options.window_background.as_deref() {
        Some("transparent") => gpui::WindowBackgroundAppearance::Transparent,
        Some("blurred") => gpui::WindowBackgroundAppearance::Blurred,
        Some("opaque") => gpui::WindowBackgroundAppearance::Opaque,
        _ if options.transparent.unwrap_or(false) => gpui::WindowBackgroundAppearance::Transparent,
        _ => gpui::WindowBackgroundAppearance::Opaque,
    };
    let window_min_size = match (options.min_width, options.min_height) {
        (Some(width), Some(height)) => {
            Some(gpui::size(gpui::px(width as f32), gpui::px(height as f32)))
        }
        _ => None,
    };
    let window_bounds = if options.fullscreen.unwrap_or(false) {
        gpui::WindowBounds::Fullscreen(bounds)
    } else {
        gpui::WindowBounds::Windowed(bounds)
    };
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut gpui_options = gpui::WindowOptions {
        window_bounds: Some(window_bounds),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: titlebar_transparent,
            traffic_light_position,
        }),
        is_resizable: options.resizable.unwrap_or(true),
        window_background,
        window_min_size,
        focus: options.focus.unwrap_or(true),
        show: options.show.unwrap_or(true),
        app_id: options.app_id.clone(),
        ..Default::default()
    };

    // A layer-shell surface has no titlebar and is placed by the compositor
    // from its anchor, not by `window_bounds.origin`. The `WindowKind` variant
    // only exists on a Wayland-enabled Linux gpui build.
    #[cfg(target_os = "linux")]
    if let Some(layer_shell) = &options.layer_shell {
        gpui_options.titlebar = None;
        gpui_options.kind = gpui::WindowKind::LayerShell(to_layer_shell_options(layer_shell));
    }

    gpui_options
}

#[cfg(test)]
mod window_options_tests {
    use super::*;

    fn mapped(options: WindowOptions) -> gpui::WindowOptions {
        let bounds = gpui::Bounds {
            origin: gpui::point(gpui::px(0.0), gpui::px(0.0)),
            size: gpui::size(gpui::px(800.0), gpui::px(600.0)),
        };
        to_gpui_window_options(&options, bounds)
    }

    #[test]
    fn defaults_open_a_focused_visible_window() {
        let gpui_options = mapped(WindowOptions::default());
        assert!(gpui_options.focus);
        assert!(gpui_options.show);
    }

    #[test]
    fn a_complete_xy_pair_names_the_opening_origin() {
        let origin = requested_window_origin(Some(120.0), Some(-40.0)).unwrap();
        assert_eq!(f32::from(origin.x), 120.0);
        assert_eq!(f32::from(origin.y), -40.0);
    }

    #[test]
    fn a_half_present_xy_pair_is_ignored() {
        assert!(requested_window_origin(Some(120.0), None).is_none());
        assert!(requested_window_origin(None, Some(-40.0)).is_none());
        assert!(requested_window_origin(None, None).is_none());
    }

    #[test]
    fn unset_focus_and_show_still_default_to_true() {
        let gpui_options = mapped(WindowOptions {
            focus: None,
            show: None,
            ..WindowOptions::default()
        });
        assert!(gpui_options.focus);
        assert!(gpui_options.show);
    }

    #[test]
    fn focus_false_leaves_the_window_visible() {
        let gpui_options = mapped(WindowOptions {
            focus: Some(false),
            ..WindowOptions::default()
        });
        assert!(!gpui_options.focus);
        assert!(gpui_options.show);
    }

    #[test]
    fn show_false_keeps_focus_independent() {
        let gpui_options = mapped(WindowOptions {
            show: Some(false),
            ..WindowOptions::default()
        });
        assert!(!gpui_options.show);
        assert!(gpui_options.focus);
    }

    #[test]
    fn existing_options_are_still_mapped() {
        let gpui_options = mapped(WindowOptions {
            title: Some("Background".to_string()),
            resizable: Some(false),
            window_background: Some("blurred".to_string()),
            min_width: Some(320.0),
            min_height: Some(240.0),
            focus: Some(false),
            ..WindowOptions::default()
        });
        let titlebar = gpui_options.titlebar.expect("titlebar options");
        assert_eq!(titlebar.title.as_deref(), Some("Background"));
        assert!(!gpui_options.is_resizable);
        assert_eq!(
            gpui_options.window_background,
            gpui::WindowBackgroundAppearance::Blurred
        );
        assert_eq!(
            gpui_options.window_min_size,
            Some(gpui::size(gpui::px(320.0), gpui::px(240.0)))
        );
    }

    #[test]
    fn app_id_is_forwarded() {
        let gpui_options = mapped(WindowOptions {
            app_id: Some("kite-panel".to_string()),
            ..WindowOptions::default()
        });
        assert_eq!(gpui_options.app_id.as_deref(), Some("kite-panel"));
    }

    #[test]
    fn without_layer_shell_the_window_is_normal_with_a_titlebar() {
        let gpui_options = mapped(WindowOptions::default());
        assert_eq!(gpui_options.kind, gpui::WindowKind::Normal);
        assert!(gpui_options.titlebar.is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn layer_shell_options_map_to_a_layer_shell_window_kind() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer};

        let gpui_options = mapped(WindowOptions {
            app_id: Some("kite-panel".to_string()),
            layer_shell: Some(LayerShellOptions {
                namespace: Some("kite-panel".to_string()),
                layer: Some("top".to_string()),
                anchor: Some(vec![
                    "top".to_string(),
                    "left".to_string(),
                    "right".to_string(),
                ]),
                exclusive_zone: Some(34.0),
                exclusive_edge: Some("top".to_string()),
                margin: Some(vec![0.0, 0.0, 0.0, 0.0]),
                keyboard_interactivity: Some("none".to_string()),
            }),
            ..WindowOptions::default()
        });

        assert!(gpui_options.titlebar.is_none());
        match gpui_options.kind {
            gpui::WindowKind::LayerShell(opts) => {
                assert_eq!(opts.namespace, "kite-panel");
                assert_eq!(opts.layer, Layer::Top);
                assert_eq!(opts.anchor, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
                assert_eq!(opts.exclusive_zone, Some(gpui::px(34.0)));
                assert_eq!(opts.exclusive_edge, Some(Anchor::TOP));
                assert_eq!(
                    opts.margin,
                    Some((gpui::px(0.0), gpui::px(0.0), gpui::px(0.0), gpui::px(0.0)))
                );
                assert_eq!(
                    opts.keyboard_interactivity,
                    KeyboardInteractivity::None
                );
            }
            other => panic!("expected a layer-shell window kind, got {other:?}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn layer_shell_anchor_defaults_to_a_top_bar() {
        use gpui::layer_shell::Anchor;

        let gpui_options = mapped(WindowOptions {
            layer_shell: Some(LayerShellOptions::default()),
            ..WindowOptions::default()
        });
        match gpui_options.kind {
            gpui::WindowKind::LayerShell(opts) => {
                assert_eq!(opts.anchor, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
            }
            other => panic!("expected a layer-shell window kind, got {other:?}"),
        }
    }
}

/// The `applyBatch` protocol. This is the surface JS talks to, so every rule it
/// relies on is asserted here against real JSON bytes rather than through a
/// hand-built `Vec<BatchOp>`.
#[cfg(test)]
mod batch_tests {
    use super::*;

    fn apply(tree: &mut RetainedTree, json: &str) -> BatchResult<Vec<f64>> {
        apply_batch_to_tree(tree, json.as_bytes())
    }

    /// Everything a mutation can reach, so an unwanted partial apply shows up
    /// as a diff instead of hiding in a field the test forgot to read.
    fn describe(tree: &RetainedTree) -> String {
        let mut ids: Vec<_> = tree.elements.keys().copied().collect();
        ids.sort_unstable();
        let mut out = format!("root={:?}\n", tree.root_id);
        for id in ids {
            let element = &tree.elements[&id];
            let mut events: Vec<_> = element.events().iter().cloned().collect();
            events.sort();
            let mut props: Vec<_> = element.custom_props().iter().collect();
            props.sort_by(|(a, _), (b, _)| a.cmp(b));
            out += &format!(
                "{id} type={} text={:?} style={:?} children={:?} parent={:?} events={events:?} props={props:?} rev={}/{}\n",
                element.element_type,
                element.content,
                element.style.as_deref(),
                element.children,
                element.parent,
                element.subtree_revision,
                element.search_revision,
            );
        }
        out
    }

    /// The regression test for batch atomicity. `intern_style_payload` used to
    /// run inside the apply loop, so this batch created the element, set its
    /// text, and only then threw — leaving JS to retry against a tree that had
    /// already moved.
    #[test]
    fn a_malformed_style_applies_nothing_at_all() {
        let mut tree = RetainedTree::new();
        apply(&mut tree, r#"[["createElement",1,"div"],["setRoot",1]]"#).expect("valid batch");
        let before = describe(&tree);
        let styles_before = tree.styles.len();

        let error = apply(
            &mut tree,
            r#"[["createElement",2,"div"],["setText",2,"changed"],["setStyle",2,123]]"#,
        )
        .expect_err("a malformed style must reject the batch");

        assert_eq!(describe(&tree), before, "the tree must be untouched");
        assert_eq!(
            tree.styles.len(),
            styles_before,
            "the failed batch must not leave styles interned"
        );
        assert!(error.contains("setStyle"), "{error}");
    }

    /// Whether the batch left something a frame would draw differently. The
    /// window is only woken for these, so a wrong `false` is a stale screen and
    /// a wrong `true` is a wasted frame.
    fn dirty_after(tree: &mut RetainedTree, json: &str) -> bool {
        apply(tree, json).expect("valid batch");
        tree.take_dirty()
    }

    const MOUNT: &str = r##"[
        ["createElement",1,"div"],["createElement",2,"text"],["createElement",3,"div"],
        ["appendChild",1,2],["appendChild",1,3],["setRoot",1],
        ["setStyle",1,{"width":100,"backgroundColor":"#112233"}],
        ["setStyle",3,{"height":10}],
        ["setText",2,"hello"],
        ["setEventListener",3,"click",true],
        ["setCustomProp",3,"aria-label","row"],
        ["setCustomProp",3,"testId","row"],
        ["setCustomProp",3,"autoFocus",true]
    ]"##;

    #[test]
    fn mounting_marks_the_tree_dirty() {
        let mut tree = RetainedTree::new();
        assert!(dirty_after(&mut tree, MOUNT));
    }

    #[test]
    fn resending_everything_unchanged_is_not_dirty() {
        let mut tree = RetainedTree::new();
        apply(&mut tree, MOUNT).expect("valid batch");
        tree.take_dirty();

        // The same ops again, with the style keys reordered: interning keys on
        // raw bytes, so this reaches `set_style` as a different `Arc`.
        let resend = r##"[
            ["setRoot",1],
            ["setStyle",1,{"backgroundColor":"#112233","width":100}],
            ["setStyle",3,{"height":10}],
            ["setText",2,"hello"],
            ["setEventListener",3,"click",true],
            ["setCustomProp",3,"aria-label","row"],
            ["setCustomProp",3,"testId","row"],
            ["setCustomProp",3,"autoFocus",true],
            ["setCustomProp",3,"missing",null]
        ]"##;
        assert!(!dirty_after(&mut tree, resend));
    }

    #[test]
    fn each_kind_of_change_is_dirty() {
        let changes = [
            r#"[["setStyle",3,{"height":11}]]"#,
            r#"[["setText",2,"changed"]]"#,
            r#"[["setEventListener",3,"click",false]]"#,
            r#"[["setEventListener",3,"mouseDown",true]]"#,
            r#"[["setCustomProp",3,"aria-label","other"]]"#,
            r#"[["setCustomProp",3,"aria-label",null]]"#,
            r#"[["setCustomProp",3,"testId","other"]]"#,
            r#"[["setCustomProp",3,"autoFocus",false]]"#,
            r#"[["createElement",4,"div"]]"#,
            r#"[["destroyElement",3]]"#,
            r#"[["insertBefore",1,3,2]]"#,
            r#"[["setRoot",3]]"#,
        ];
        for change in changes {
            let mut tree = RetainedTree::new();
            apply(&mut tree, MOUNT).expect("valid batch");
            tree.take_dirty();
            assert!(dirty_after(&mut tree, change), "{change} must repaint");
        }
    }

    #[test]
    fn a_rejected_batch_does_not_leave_the_tree_dirty() {
        let mut tree = RetainedTree::new();
        apply(&mut tree, MOUNT).expect("valid batch");
        tree.take_dirty();

        apply(&mut tree, r#"[["setText",2,"changed"],["setStyle",2,123]]"#)
            .expect_err("malformed style");

        assert!(!tree.take_dirty());
    }

    /// A style that fails halfway through a long batch is unfindable without
    /// its index; serde reports a byte offset, which names nothing.
    #[test]
    fn a_style_error_names_its_op_index() {
        let mut tree = RetainedTree::new();
        let error = apply(
            &mut tree,
            r#"[["createElement",1,"div"],["setStyle",1,{"color":"red"}],["setStyle",1,{"color":5}]]"#,
        )
        .expect_err("a bad style rejects the batch");
        assert!(
            error.starts_with("Batch op 2 setStyle parse error:"),
            "{error}"
        );
    }

    /// `null` is not "no style". Treating it as `{}` would silently clear every
    /// declared property instead of telling JS it sent something wrong.
    #[test]
    fn a_null_style_is_an_error() {
        let mut tree = RetainedTree::new();
        let error = apply(&mut tree, r#"[["createElement",1,"div"],["setStyle",1,null]]"#)
            .expect_err("null is not a style");
        assert!(error.contains("Batch op 1 setStyle parse error:"), "{error}");
        assert!(tree.elements.is_empty(), "and the batch stays atomic");
    }

    /// Skipping an unknown opcode would let a JS/Rust version skew desync the
    /// tree quietly. It has to throw.
    #[test]
    fn an_unknown_opcode_is_an_error() {
        let mut tree = RetainedTree::new();
        let error = apply(&mut tree, r#"[["teleportElement",1]]"#).expect_err("unknown opcode");
        assert!(error.contains("unknown operation"), "{error}");
        assert!(tree.elements.is_empty());
    }

    /// Every op that takes an id must validate it. A fractional or oversized id
    /// would truncate into a *different* element, which is a silent desync.
    #[test]
    fn an_invalid_id_is_rejected_in_every_id_position() {
        let templates = [
            r#"[["createElement",ID,"div"]]"#,
            r#"[["destroyElement",ID]]"#,
            r#"[["appendChild",ID,2]]"#,
            r#"[["appendChild",1,ID]]"#,
            r#"[["insertBefore",ID,2,3]]"#,
            r#"[["insertBefore",1,ID,3]]"#,
            r#"[["insertBefore",1,2,ID]]"#,
            r#"[["setStyle",ID,{}]]"#,
            r#"[["setText",ID,"x"]]"#,
            r#"[["setEventListener",ID,"click",true]]"#,
            r#"[["setRoot",ID]]"#,
            r#"[["setCustomProp",ID,"k",1]]"#,
        ];
        // 1e999 overflows f64, 9007199254740992 is Number.MAX_SAFE_INTEGER + 1.
        let bad_ids = ["-1", "1.5", "9007199254740992", "1e999"];

        for template in templates {
            for bad in bad_ids {
                let json = template.replace("ID", bad);
                let mut tree = RetainedTree::new();
                let error = apply(&mut tree, &json).expect_err(&format!("{json} must be rejected"));
                assert!(error.contains("Batch op 0"), "{json}: {error}");
                assert!(tree.elements.is_empty(), "{json} mutated the tree");
                assert_eq!(tree.root_id, None, "{json} mutated the root");
            }
        }
    }

    #[test]
    fn has_handler_requires_a_bool() {
        for (payload, expected) in [("true", true), ("false", false)] {
            let mut tree = RetainedTree::new();
            let json = format!(
                r#"[["createElement",1,"div"],["setEventListener",1,"click",{payload}]]"#
            );
            apply(&mut tree, &json).expect("boolean handler state");
            assert_eq!(
                tree.elements[&1].events().contains("click"),
                expected,
                "hasHandler {payload}"
            );
        }

        for payload in ["0", "1", "0.5", r#""true""#] {
            let mut tree = RetainedTree::new();
            let json = format!(
                r#"[["createElement",1,"div"],["setEventListener",1,"click",{payload}]]"#
            );
            apply(&mut tree, &json).expect_err(&format!("hasHandler {payload} is not a boolean"));
        }
    }

    #[test]
    fn a_malformed_op_tuple_is_an_error() {
        let cases = [
            (r#"[42]"#, "a non-array op"),
            (r#"[["createElement",1]]"#, "a missing argument"),
            (r#"[[7,1,"div"]]"#, "a non-string op name"),
        ];
        for (json, what) in cases {
            let mut tree = RetainedTree::new();
            let error = apply(&mut tree, json).expect_err(what);
            assert!(error.starts_with("Failed to parse batch:"), "{what}: {error}");
            assert!(tree.elements.is_empty(), "{what} mutated the tree");
        }
    }

    /// Interning keys on raw bytes, so re-ordered keys are two `Arc`s. They are
    /// still the same style, and a repaint per key order would be a real cost
    /// on any app that builds style objects conditionally.
    #[test]
    fn a_reordered_style_does_not_repaint() {
        let mut tree = RetainedTree::new();
        apply(
            &mut tree,
            r#"[["createElement",1,"div"],["setStyle",1,{"color":"red","left":10}]]"#,
        )
        .expect("valid batch");
        let revision = tree.elements[&1].subtree_revision;

        apply(&mut tree, r#"[["setStyle",1,{"left":10,"color":"red"}]]"#).expect("valid batch");
        assert_eq!(
            tree.elements[&1].subtree_revision, revision,
            "the same style in another key order is not a change"
        );
    }

    /// Three ways an interned style loses its last element reference.
    #[test]
    fn a_style_is_released_when_nothing_references_it() {
        let mut tree = RetainedTree::new();
        apply(&mut tree, r#"[["createElement",1,"div"]]"#).expect("valid batch");

        // Set on an id that does not exist: nothing keeps the style alive.
        apply(&mut tree, r#"[["setStyle",99,{"color":"red"}]]"#).expect("missing ids are ignored");
        tree.styles.sweep();
        assert_eq!(tree.styles.len(), 0, "a style nobody took must be released");

        apply(&mut tree, r#"[["setStyle",1,{"color":"red"}]]"#).expect("valid batch");
        tree.styles.sweep();
        assert_eq!(tree.styles.len(), 1);

        // Replaced.
        apply(&mut tree, r#"[["setStyle",1,{"color":"blue"}]]"#).expect("valid batch");
        tree.styles.sweep();
        assert_eq!(tree.styles.len(), 1, "the replaced style must be released");

        // Destroyed.
        apply(&mut tree, r#"[["destroyElement",1]]"#).expect("valid batch");
        tree.styles.sweep();
        assert_eq!(tree.styles.len(), 0);
    }

    #[test]
    fn keyboard_focus_dim_flips_the_flag_and_marks_the_frame_dirty() {
        let mut tree = RetainedTree::new();
        assert!(tree.keyboard_focus_dim(), "on by default");
        assert!(!tree.take_dirty(), "a fresh tree has nothing to draw");

        apply(&mut tree, r#"[["setKeyboardFocusDim",false]]"#).expect("valid batch");
        assert!(!tree.keyboard_focus_dim());
        assert!(tree.take_dirty(), "the dim change must repaint");

        // An identical resend is not a change.
        apply(&mut tree, r#"[["setKeyboardFocusDim",false]]"#).expect("valid batch");
        assert!(!tree.take_dirty(), "an unchanged dim flag is not a change");

        apply(&mut tree, r#"[["setKeyboardFocusDim",true]]"#).expect("valid batch");
        assert!(tree.keyboard_focus_dim());
        assert!(tree.take_dirty());
    }

    #[test]
    fn a_malformed_keyboard_focus_dim_op_rejects_the_batch() {
        let mut tree = RetainedTree::new();
        apply(&mut tree, r#"[["setKeyboardFocusDim",true]]"#).expect("valid batch");
        assert!(tree.keyboard_focus_dim());

        let error = apply(&mut tree, r#"[["setKeyboardFocusDim","yes"]]"#);
        assert!(error.is_err(), "a non-bool enabled must reject the batch");
        assert!(tree.keyboard_focus_dim(), "the tree must be untouched");
    }

    #[test]
    fn focus_styles_decode_onto_the_element() {
        let mut tree = RetainedTree::new();
        apply(
            &mut tree,
            r##"[["createElement",1,"div"],["setStyle",1,{"focusVisible":{"outline":{"width":2,"color":"#89b4fa"}},"keyboardFocusDim":false}]]"##,
        )
        .expect("valid batch");
        let style = tree.elements[&1].style.as_deref().unwrap();
        let focus_visible = style.focus_visible.as_deref().expect("focusVisible decoded");
        let outline = focus_visible.outline.as_ref().expect("outline decoded");
        assert_eq!(outline.width, 2.0);
        assert_eq!(outline.color, "#89b4fa");
        assert_eq!(style.keyboard_focus_dim, Some(false));
    }
}

#[cfg(test)]
mod automation_bounds_tests {
    use std::{cell::Cell, rc::Rc};

    struct BoundsProbe {
        top: Rc<Cell<f32>>,
        painted: Rc<Cell<Option<f32>>>,
    }

    impl gpui::Render for BoundsProbe {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{InteractiveElement as _, ParentElement as _, Styled as _};
            let painted = self.painted.clone();
            gpui::div().size_full().child(
                gpui::div()
                    .id("automation_bounds_probe")
                    .absolute()
                    .left(gpui::px(10.0))
                    .top(gpui::px(self.top.get()))
                    .w(gpui::px(40.0))
                    .h(gpui::px(30.0))
                    .bg(gpui::rgb(0xffeea0))
                    .on_painted(move |bounds, _, _| {
                        painted.set(Some(f32::from(bounds.origin.y)));
                    }),
            )
        }
    }

    #[test]
    fn automation_bounds_reply_follows_the_requested_layout_paint() {
        let mut app = gpui::TestAppContext::single();
        let top = Rc::new(Cell::new(120.0));
        let painted = Rc::new(Cell::new(None));
        let window = app.add_window({
            let top = top.clone();
            let painted = painted.clone();
            move |_, _| BoundsProbe { top, painted }
        });
        // Match GPUI's platform frame callback using only its public test
        // support APIs: callbacks run first, then the complete layout/paint.
        // AnyWindowHandle avoids leasing the root view while drawing it.
        let frame = |app: &mut gpui::TestAppContext| {
            gpui::AnyWindowHandle::from(window)
                .update(app, |_, window, cx| {
                    window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                })
                .unwrap();
        };
        frame(&mut app);
        assert_eq!(painted.get(), Some(120.0));

        let reply = Rc::new(Cell::new(None));
        window
            .update(&mut app, {
                let painted = painted.clone();
                let reply = reply.clone();
                move |view, window, cx| {
                    view.top.set(220.0);
                    cx.notify();
                    window.refresh();
                    super::after_requested_paint(window, move |_, _| reply.set(painted.get()));
                }
            })
            .unwrap();

        // GPUI runs next-frame callbacks before drawing this frame. Replying
        // from that first callback would expose the old y=120 snapshot.
        frame(&mut app);
        assert_eq!(painted.get(), Some(220.0));
        assert_eq!(
            reply.get(),
            None,
            "the first frame must paint before the reply"
        );
        frame(&mut app);
        assert_eq!(reply.get(), Some(220.0));
        app.quit();
    }
}

/// Rejects fonts GPUI's text system cannot load. It unwraps the family, full and
/// PostScript name records and aborts the whole process when one is missing, and
/// skips a font without an "m" glyph, which would leave the family unresolvable.
pub(crate) fn check_font(bytes: &[u8]) -> std::result::Result<(), String> {
    use ttf_parser::name_id::{FAMILY, FULL_NAME, POST_SCRIPT_NAME};

    let face = ttf_parser::Face::parse(bytes, 0)
        .map_err(|error| format!("not a TrueType or OpenType font: {error}"))?;
    for (id, what) in [
        (FAMILY, "family"),
        (FULL_NAME, "full name"),
        (POST_SCRIPT_NAME, "PostScript"),
    ] {
        let named = face
            .names()
            .into_iter()
            .any(|name| name.name_id == id && name.to_string().is_some());
        if !named {
            return Err(format!("font has no {what} name"));
        }
    }
    if face.glyph_index('m').is_none() {
        return Err("font has no glyph for \"m\"".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod font_tests {
    use super::check_font;

    #[test]
    fn check_font_accepts_a_usable_font_and_rejects_the_rest() {
        let square = include_bytes!("../fixtures/gpuix-test-square.ttf");
        assert!(check_font(square).is_ok());

        let error = check_font(&[1, 2, 3, 4]).unwrap_err();
        assert!(error.contains("not a TrueType"), "{error}");

        // GPUI's text system unwraps the name records; a font without them
        // would abort the process instead of failing the load.
        let nameless = include_bytes!("../fixtures/gpuix-test-nameless.ttf");
        let error = check_font(nameless).unwrap_err();
        assert!(error.contains("full name"), "{error}");
    }
}
