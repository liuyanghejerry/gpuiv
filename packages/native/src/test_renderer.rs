/// TestGpuixRenderer — GPU-backed GPUI test renderer exposed to Node.js via napi.
///
/// Uses gpui::VisualTestAppContext (Metal on macOS, DirectX on Windows, Vulkan
/// via wgpu on Linux) with TestDispatcher for deterministic scheduling. Runs
/// the SAME GpuixView, build_element(), apply_styles(), and event handlers as
/// production.
///
/// Windows are positioned offscreen at (-10000, -10000) — invisible but fully
/// rendered by the GPU. This enables capture_screenshot() for visual test
/// validation.
///
/// VisualTestAppContext is !Send, so it is stored in thread-local state.
/// All napi calls happen on the JS main thread.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;

use gpui::AppContext as _;

use crate::element_tree::EventPayload;
use crate::renderer::{
    apply_batch_to_tree, debug_frame_overlay_mode_name, debug_frame_overlay_stats_js,
    parse_debug_frame_overlay_mode, parse_dirty_rect, to_element_id, DebugFrameOverlayStats,
    EventCallback, GpuixView, NewPathPromptOutcome, PathPromptOptionsDesc, PathPromptOutcome,
    decode_clipboard_image, encode_rgba_png,
};
use crate::retained_tree::RetainedTree;

/// One styled run of an editor element, as laid out in the last frame.
#[derive(Debug, Clone)]
#[napi(object)]
pub struct InputRunInfo {
    pub text: String,
    pub color: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub background: Option<String>,
    pub font_family: Option<String>,
}

/// A pixel rect of one editor decoration.
#[derive(Debug, Clone)]
#[napi(object)]
pub struct InputDecorationRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Where one `decorations` range of an editor landed on screen.
#[derive(Debug, Clone)]
#[napi(object)]
pub struct InputDecorationInfo {
    pub start: f64,
    pub end: f64,
    pub color: String,
    pub rects: Vec<InputDecorationRect>,
}

fn rgba_hex(value: u32) -> String {
    format!("#{:08x}", value)
}

/// The request the last test `promptForNewPath` call received.
#[derive(Debug, Clone)]
#[napi(object)]
pub struct NewPathPromptRequest {
    pub directory: String,
    pub suggested_name: Option<String>,
}

// ── Thread-local storage for !Send GPUI types ────────────────────────

/// Bundles VisualTestAppContext + window handle + view entity.
/// Stored in thread_local because VisualTestAppContext is !Send (Rc<AppCell>).
/// Field order is load-bearing: Rust drops fields in declaration order, and
/// gpui panics at app teardown if an `Entity` handle outlives its `App`.
/// `view` must therefore be declared before `cx`.
struct VisualTestState {
    view: gpui::Entity<GpuixView>,
    window: gpui::AnyWindowHandle,
    cx: gpui::VisualTestAppContext,
    #[cfg(target_os = "linux")]
    platform: std::rc::Rc<dyn gpui::Platform>,
    leak_baseline: Option<gpui::LeakDetectorSnapshot>,
}

thread_local! {
    static TEST_STATE: RefCell<Option<VisualTestState>> = const { RefCell::new(None) };
    // LinuxPlatform is process-lifetime by design (its calloop channel sources
    // and background executor threads belong to platform.run()). Reuse one per
    // thread here, matching TEST_STATE's single-context-per-thread model.
    #[cfg(target_os = "linux")]
    static TEST_LINUX_PLATFORM: RefCell<Option<std::rc::Rc<dyn gpui::Platform>>> = const { RefCell::new(None) };
}

/// Release every `Entity` handle the view is holding, while the `App` is alive.
///
/// The test build enables gpui's leak detector, which panics if a handle
/// outlives its `App`. `<input>` keeps an `Entity<TextEditorState>` in the
/// view's custom element registry, so that panic fires from a thread-local
/// destructor at process exit. macOS never runs this destructor, so the panic
/// only appeared once Windows started running the suite: every test file
/// passed and then the vitest worker died with "Worker exited unexpectedly".
impl Drop for VisualTestState {
    fn drop(&mut self) {
        let view = self.view.clone();
        // Unmount, exactly as a framework would: empty the tree, then paint one
        // more frame. The registry is not the only owner of the entity. `<input>`
        // installs an `ElementInputHandler` during paint, and a clone of that
        // lives in the window's rendered frame and in the platform window. A
        // frame with nothing in it is what drops those, and it has to happen
        // while the `App` is still alive.
        self.cx.update(|cx| {
            view.update(cx, |view, cx| {
                if let Ok(mut tree) = view.tree.lock() {
                    tree.root_id = None;
                }
                view.custom_registry.destroy_all();
                view.focus_subscriptions.clear();
                view.focus_handles.clear();
                cx.notify();
            });
        });
        // Err only means the window is already gone, which is the state this
        // is trying to reach.
        self.cx
            .update_window(self.window, |_, window, _| window.refresh())
            .ok();
        self.cx.run_until_parked();
        #[cfg(target_os = "linux")]
        {
            // X11Window::drop defers its close/drop_window cleanup onto Linux's
            // native foreground loop (LinuxDispatcher), which visual tests never
            // run via platform.run(). Close windows and drain that loop or each
            // context leaves its wgpu renderer, Vulkan buffers and X11 window alive.
            self.cx.update(|app| app.shutdown());
            self.platform.drain_foreground_for_visual_test();
            self.cx.run_until_parked();
        }
    }
}

/// Access VisualTestAppContext + window + view mutably within thread_local.
/// The closure receives (&mut cx, window_handle, &view_entity).
/// Returns Err if no TestGpuixRenderer has been created on this thread.
fn with_test_state<R>(
    f: impl FnOnce(
        &mut gpui::VisualTestAppContext,
        gpui::AnyWindowHandle,
        &gpui::Entity<GpuixView>,
    ) -> Result<R>,
) -> Result<R> {
    TEST_STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let state = borrow
            .as_mut()
            .ok_or_else(|| Error::from_reason("TestGpuixRenderer not initialized"))?;
        f(&mut state.cx, state.window, &state.view)
    })
}

/// Convert JS button number (0=left, 1=middle, 2=right) to GPUI MouseButton.
fn u32_to_mouse_button(button: u32) -> gpui::MouseButton {
    match button {
        1 => gpui::MouseButton::Middle,
        2 => gpui::MouseButton::Right,
        _ => gpui::MouseButton::Left,
    }
}

/// Dispatch input the way AppKit does: `WindowHandle<GpuixView>::update` leases
/// the root view for the whole event. `AnyWindowHandle::update` does not, so a
/// nested `GpuixView` update would pass here and abort a live window.
fn simulate_event_with_view_lease(
    cx: &mut gpui::VisualTestAppContext,
    window: gpui::AnyWindowHandle,
    event: impl gpui::InputEvent,
) {
    cx.update_window(window, |root_view, window, cx| {
        let view = root_view
            .downcast::<GpuixView>()
            .expect("test window root is GpuixView");
        view.update(cx, |_view, cx| {
            window.dispatch_event(event.to_platform_input(), cx);
        });
    })
    .ok();
    cx.run_until_parked();
}

/// Same SVG the JS img tests write to disk. VisualTestAppContext starts with
/// a 404 FakeHttpClient, and a real ReqwestClient would leave the GPUI
/// test dispatcher parked while Tokio fetches. This answers every request
/// immediately so `<img src="https://…">` exercises GPUI's URI loader.
const TEST_IMAGE_SVG: &str = concat!(
    r##"<svg xmlns="http://www.w3.org/2000/svg" width="240" height="140" viewBox="0 0 240 140">"##,
    r##"<rect x="0" y="0" width="240" height="140" fill="#1e2d59"/>"##,
    r##"<rect x="16" y="16" width="208" height="108" rx="14" fill="#5ca9ff"/>"##,
    r##"<circle cx="68" cy="70" r="24" fill="#ffd166"/>"##,
    r##"<rect x="112" y="50" width="88" height="14" rx="7" fill="#20304f"/>"##,
    r##"<rect x="112" y="74" width="70" height="12" rx="6" fill="#2a3c61"/>"##,
    "</svg>",
);

fn install_test_image_http_client(cx: &mut gpui::App) {
    let body = TEST_IMAGE_SVG.as_bytes().to_vec();
    let client = gpui::http_client::FakeHttpClient::create(move |_req| {
        let body = body.clone();
        async move {
            Ok(gpui::http_client::Response::builder()
                .status(200)
                .header("content-type", "image/svg+xml")
                .body(body.into())
                .unwrap())
        }
    });
    cx.set_http_client(client);
}

// ── TestGpuixRenderer ────────────────────────────────────────────────

/// Default offscreen test window: 1280x800. Wide enough that a centered
/// max-width column stays capped whether a sidebar is open or closed. A test
/// that needs to observe re-wrapping must pass a narrower width explicitly.
const DEFAULT_WINDOW_WIDTH: f64 = 1280.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 800.0;

/// Validate a caller-supplied window dimension, falling back to `default`.
///
/// Checks the value *after* the `f32` cast: a finite `f64` such as `1e300`
/// saturates to `f32::INFINITY`, which would open a window with no usable size.
fn window_dimension(value: Option<f64>, default: f64, label: &str) -> Result<f32> {
    let Some(value) = value else {
        return Ok(default as f32);
    };
    let pixels = value as f32;
    if !pixels.is_finite() || pixels <= 0.0 {
        return Err(Error::from_reason(format!(
            "TestGpuixRenderer {label} must be a positive, finite number, got {value}"
        )));
    }
    Ok(pixels)
}

/// GPU-backed GPUI test renderer. Uses VisualTestAppContext (Metal on macOS,
/// DirectX on Windows, Vulkan/wgpu on Linux) with TestDispatcher for
/// deterministic scheduling. Same GpuixView and rendering pipeline as
/// production.
///
/// Usage from JS:
///   const r = new TestGpuixRenderer()
///   r.applyBatch('[["createElement",1,"div"],["setRoot",1]]')
///   r.flush()                  // triggers GpuixView::render() via Metal
///   r.simulateClick(50, 50)    // dispatches through GPUI hit testing
///   const events = r.drainEvents()
///   r.captureScreenshot("/tmp/test.png")  // saves rendered UI as PNG
#[napi]
pub struct TestGpuixRenderer {
    tree: Arc<Mutex<RetainedTree>>,
    events: Arc<Mutex<Vec<EventPayload>>>,
    /// Same handle GpuixView paints against, so tests can assert on the live
    /// selection after simulating a drag.
    selection: crate::text::SharedSelection,
    /// Uploaded `<canvas>` pixel buffers, shared with `GpuixView`.
    canvas_surfaces: crate::canvas::CanvasStore,
    /// Completed-frame snapshot matching the threaded production renderer.
    painted_frame: crate::automation::SharedPaintedFrame,
    /// Window-control requests the bridge records instead of driving: the
    /// offscreen platform window applies fullscreen through async AppKit
    /// animation and does not implement minimize.
    fullscreen: RefCell<bool>,
    minimize_calls: RefCell<usize>,
    zoom_calls: RefCell<usize>,
    last_window_resize: RefCell<Option<crate::renderer::WindowSize>>,
    /// The last URL handed to `openUrl`. The test platform records its own
    /// copy where the bridge cannot read it (`pub(crate)`), so tests assert
    /// here.
    last_opened_url: RefCell<Option<String>>,
    dock_badge: RefCell<Option<String>>,
    /// Canned answers for `promptForPaths`: each call pops one; an empty
    /// queue answers "cancelled". The real platform queue behind GPUI's test
    /// platform is `pub(crate)`, so the bridge keeps its own.
    path_prompt_answers: RefCell<VecDeque<Option<Vec<String>>>>,
    last_path_prompt_options: RefCell<Option<crate::renderer::PathPromptOptionsDesc>>,
    last_menus: RefCell<Option<Vec<crate::app_menu::RecordedMenu>>>,
    menu_action_handler: RefCell<Option<ThreadsafeFunction<String>>>,
    window_close_count: RefCell<u32>,
    new_path_prompt_answers: RefCell<VecDeque<Option<String>>>,
    last_new_path_prompt: RefCell<Option<(String, Option<String>)>>,
    /// Notification records mirroring gpui's TestPlatform fake: showing is a
    /// no-op until an app identity is set, and a same-tag notification
    /// replaces the delivered one.
    app_identity: RefCell<Option<(String, String)>>,
    shown_notifications: RefCell<Vec<crate::notifications::RecordedSystemNotification>>,
    delivered_notifications: RefCell<Vec<crate::notifications::RecordedSystemNotification>>,
    dismissed_notifications: RefCell<Vec<String>>,
    notification_response_handler:
        RefCell<Option<ThreadsafeFunction<crate::notifications::SystemNotificationResponseJs>>>,
    open_urls_handler: RefCell<crate::open_urls::OpenUrls>,
    last_url_scheme: RefCell<Option<String>>,
    url_scheme_errors: RefCell<VecDeque<Option<String>>>,
    tray: RefCell<Option<crate::tray::TrayDesc>>,
    tray_click: RefCell<Option<ThreadsafeFunction<()>>>,
    tray_menu: RefCell<Option<Vec<crate::tray::TrayMenuItemDesc>>>,
    tray_menu_action: RefCell<Option<ThreadsafeFunction<String>>>,
    hotkeys: RefCell<std::collections::HashMap<String, Option<ThreadsafeFunction<()>>>>,
    hotkey_errors: RefCell<VecDeque<Option<String>>>,
}

#[napi]
impl TestGpuixRenderer {
    #[napi(constructor)]
    pub fn new(width: Option<f64>, height: Option<f64>) -> Result<Self> {
        let window_size = gpui::size(
            gpui::px(window_dimension(width, DEFAULT_WINDOW_WIDTH, "width")?),
            gpui::px(window_dimension(height, DEFAULT_WINDOW_HEIGHT, "height")?),
        );
        // Same reason as GpuixRenderer::new — pay the one-time Syntect
        // grammar-set load here instead of inside the first test frame.
        crate::syntax::warmup();
        let tree = Arc::new(Mutex::new(RetainedTree::new()));
        let events: Arc<Mutex<Vec<EventPayload>>> = Arc::new(Mutex::new(Vec::new()));

        // Event callback: push to Vec instead of ThreadsafeFunction.
        let events_clone = events.clone();
        let event_callback: Option<EventCallback> = Some(Arc::new(move |payload: EventPayload| {
            events_clone.lock().unwrap().push(payload);
        }));

        let tree_clone = tree.clone();
        let callback_clone = event_callback.clone();
        let selection = crate::text::SharedSelection::default();
        let selection_clone = selection.clone();
        let canvas_surfaces = crate::canvas::CanvasStore::default();
        let painted_frame = crate::automation::SharedPaintedFrame::default();
        let painted_frame_clone = painted_frame.clone();

        // Create VisualTestAppContext with the host's real GPU renderer (Metal
        // on macOS, DirectX on Windows, Vulkan/wgpu on Linux) + TestDispatcher
        // for deterministic scheduling.
        #[cfg(target_os = "linux")]
        let platform = TEST_LINUX_PLATFORM.with(|cell| {
            let mut slot = cell.borrow_mut();
            slot.get_or_insert_with(|| gpui_platform::current_platform(false))
                .clone()
        });
        #[cfg(not(target_os = "linux"))]
        let platform = gpui_platform::current_platform(false);
        let mut cx = gpui::VisualTestAppContext::new(platform.clone());
        cx.update(|cx| {
            crate::custom_elements::input::init(cx);
            install_test_image_http_client(cx);
        });

        // Open an offscreen window at (-10000, -10000) — invisible but fully
        // rendered by the GPU. Uses the same GpuixView as production.
        let window_handle = cx
            .open_offscreen_window(window_size, |_window, app| {
                app.new(|_cx| {
                    let mut view = GpuixView::new(
                        tree_clone,
                        callback_clone,
                        "GPUIX Test".to_string(),
                        selection_clone,
                        canvas_surfaces.clone(),
                    );
                    view.painted_frame = Some(painted_frame_clone);
                    view
                })
            })
            .map_err(|e| Error::from_reason(format!("Failed to open test window: {}", e)))?;

        // Get the root entity (Entity<GpuixView>) from the window.
        let view = window_handle
            .entity(&cx)
            .map_err(|e| Error::from_reason(format!("Failed to get root view: {}", e)))?;

        // Convert typed WindowHandle<GpuixView> to AnyWindowHandle for simulation methods.
        let window: gpui::AnyWindowHandle = window_handle.into();

        // Visual tests have no VoiceOver / UIA client, so AccessKit never
        // activates. Pretend one is connected so every flush builds a tree
        // that get_a11y_tree can dump. The offscreen window is not key either;
        // mark it active inside GPUI so focus/blur observers can run without
        // taking the desktop keyboard.
        cx.update_window(window, |_, window, cx| {
            window.set_a11y_active_for_tests(true);
            window.set_active_for_tests(true, cx);
        })
        .map_err(|e| Error::from_reason(e.to_string()))?;
        cx.run_until_parked();

        // Store !Send types on the JS main thread.
        TEST_STATE.with(|cell| {
            *cell.borrow_mut() = Some(VisualTestState {
                cx,
                #[cfg(target_os = "linux")]
                platform,
                window,
                view,
                leak_baseline: None,
            });
        });

        Ok(Self {
            tree,
            events,
            selection,
            canvas_surfaces,
            painted_frame,
            fullscreen: RefCell::new(false),
            minimize_calls: RefCell::new(0),
            zoom_calls: RefCell::new(0),
            last_window_resize: RefCell::new(None),
            last_opened_url: RefCell::new(None),
            dock_badge: RefCell::new(None),
            path_prompt_answers: RefCell::new(Default::default()),
            last_path_prompt_options: RefCell::new(None),
            last_menus: RefCell::new(None),
            menu_action_handler: RefCell::new(None),
            window_close_count: RefCell::new(0),
            new_path_prompt_answers: RefCell::new(Default::default()),
            last_new_path_prompt: RefCell::new(None),
            app_identity: RefCell::new(None),
            shown_notifications: RefCell::new(Default::default()),
            delivered_notifications: RefCell::new(Default::default()),
            dismissed_notifications: RefCell::new(Default::default()),
            notification_response_handler: RefCell::new(None),
            open_urls_handler: RefCell::new(crate::open_urls::OpenUrls::new()),
            last_url_scheme: RefCell::new(None),
            url_scheme_errors: RefCell::new(Default::default()),
            tray: RefCell::new(None),
            tray_click: RefCell::new(None),
            tray_menu: RefCell::new(None),
            tray_menu_action: RefCell::new(None),
            hotkeys: RefCell::new(Default::default()),
            hotkey_errors: RefCell::new(Default::default()),
        })
    }

    /// How many elements the retained tree holds, reachable from the root or
    /// not. `getTreeJson` walks from the root, so it cannot see a node that was
    /// detached and never destroyed. This is the only way a test can prove a
    /// removal actually freed it.
    #[napi]
    pub fn get_retained_element_count(&self) -> u32 {
        self.tree.lock().unwrap().elements.len() as u32
    }

    /// Read ownership counts without painting or reclaiming resources.
    #[napi]
    pub fn get_resource_stats(&self) -> Result<crate::renderer::TestResourceStats> {
        with_test_state(|cx, _, view| Ok(cx.update(|cx| view.read(cx).resource_stats())))
    }

    /// Capture GPUI's native entity baseline for repeated mount/unmount tests.
    /// A new TestGpuixRenderer starts a new context and invalidates this baseline.
    #[napi]
    pub fn capture_entity_leak_baseline(&self) -> Result<()> {
        TEST_STATE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let state = borrow
                .as_mut()
                .ok_or_else(|| Error::from_reason("TestGpuixRenderer not initialized"))?;
            state.leak_baseline = Some(state.cx.update(|cx| cx.leak_detector_snapshot()));
            Ok(())
        })
    }

    /// Use GPUI's leak detector, including allocation traces with LEAK_BACKTRACE.
    /// Translate its assertion into a JS error rather than unwinding through FFI.
    #[napi]
    pub fn assert_no_new_entity_leaks(&self) -> Result<()> {
        TEST_STATE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let state = borrow
                .as_mut()
                .ok_or_else(|| Error::from_reason("TestGpuixRenderer not initialized"))?;
            let baseline = state
                .leak_baseline
                .as_ref()
                .ok_or_else(|| Error::from_reason("Capture an entity leak baseline first"))?;
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                state.cx.update(|cx| cx.assert_no_new_leaks(baseline));
            }))
            .map_err(|panic| {
                let message = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("GPUI entity leak assertion failed");
                Error::from_reason(message.to_owned())
            })
        })
    }

    /// Apply a batch of mutations in a single FFI call.
    /// Same format as GpuixRenderer::apply_batch (string op names).
    /// Returns accumulated destroyed IDs from all destroyElement ops.
    #[napi]
    pub fn apply_batch(&self, json: String) -> Result<Vec<f64>> {
        let mut tree = self.tree.lock().unwrap();
        let destroyed =
            apply_batch_to_tree(&mut tree, json.as_bytes()).map_err(Error::from_reason)?;
        drop(tree);
        self.canvas_surfaces.remove_destroyed(&destroyed);
        Ok(destroyed)
    }

    // ── <canvas> pixel bridge ─────────────────────────────────────────

    /// Upload a full RGBA buffer (`uploadCanvasPixels`) and repaint. The
    /// optional `dirty` rect restricts the GPU upload to the tiles it
    /// intersects.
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
        self.flush()
    }

    /// Upload a `<canvas>` element's pixels straight from its 2D context
    /// core — Rust to Rust, no byte round-trip through JS — and repaint.
    /// Mirrors `uploadCanvasPixels`; the core materializes its pending
    /// display list and splices only the dirty region into the store's
    /// mirror. A flush with nothing pending skips the repaint.
    #[napi]
    pub fn upload_canvas_from_context(
        &self,
        element_id: f64,
        ctx: &crate::canvas2d::context::GpuixCanvas2DCore,
    ) -> Result<()> {
        let id = to_element_id(element_id)?;
        if self.canvas_surfaces.upload_from_core(id, ctx).map_err(Error::from_reason)? {
            self.flush()
        } else {
            Ok(())
        }
    }

    /// Bytes built into canvas tile images so far — what the GPU renderer's
    /// atlas uploads. Lets tests pin upload cost to the dirty area instead
    /// of wall-clock time.
    #[napi]
    pub fn canvas_uploaded_bytes(&self) -> f64 {
        self.canvas_surfaces.uploaded_bytes() as f64
    }

    /// Read back the last uploaded buffer, converted to RGBA.
    #[napi]
    pub fn read_canvas_pixels(&self, element_id: f64) -> Result<Option<Buffer>> {
        let id = to_element_id(element_id)?;
        Ok(self
            .canvas_surfaces
            .read(id)
            .map(|rgba| Buffer::from(rgba)))
    }

    /// The last uploaded canvas buffer as PNG bytes, or null before the
    /// first upload — same store the production renderer reads.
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

    /// Arm gpui pointer capture on the element for its next press.
    #[napi]
    pub fn set_pointer_capture(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, _window, view| {
            let view = view.clone();
            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.pointer_capture_target = Some(id);
                    cx.notify();
                });
            });
            Ok(())
        })
    }

    /// Release any active pointer capture now.
    #[napi]
    pub fn release_pointer_capture(&self) -> Result<()> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, _| {
                window.release_pointer();
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.pointer_capture_target = None;
                    cx.notify();
                });
            });
            Ok(())
        })
    }

    /// Move focus to the next GPUI tab stop.
    #[napi]
    pub fn focus_next(&self) -> Result<()> {
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, app| window.focus_next(app))
                .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Move focus to the previous GPUI tab stop.
    #[napi]
    pub fn focus_previous(&self) -> Result<()> {
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, app| window.focus_prev(app))
                .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Arm or disarm the window close/reopen observers, mirroring the
    /// production `setWindowObservers`.
    #[napi]
    pub fn set_window_observers(
        &self,
        should_close: bool,
        reopen: bool,
        event_id: f64,
    ) -> Result<()> {
        let event_id = to_element_id(event_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.window_should_close = should_close;
                    view.app_reopen = reopen;
                    view.window_key_event_id = event_id;
                    cx.notify();
                });
                window.refresh();
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Simulate an OS close attempt through the veto path: while
    /// `windowShouldClose` is observed the attempt is vetoed and the event
    /// fires; otherwise the window would close. Returns whether the window
    /// would have closed.
    #[napi]
    pub fn attempt_window_close(&self) -> Result<bool> {
        let would_close = with_test_state(|cx, _window, view| {
            let view = view.clone();
            Ok(cx.update(|cx| {
                view.update(cx, |view, _cx| {
                    if view.window_should_close {
                        crate::renderer::emit_event_full(
                            &view.event_callback,
                            view.window_key_event_id,
                            "windowShouldClose",
                            |_| {},
                        );
                        false
                    } else {
                        true
                    }
                })
            }))
        })?;
        Ok(would_close)
    }

    /// Simulate a Dock-icon relaunch: fires `appReopen` while observed.
    #[napi]
    pub fn simulate_app_reopen(&self) -> Result<()> {
        with_test_state(|cx, _window, view| {
            let view = view.clone();
            cx.update(|cx| {
                view.update(cx, |view, _cx| {
                    if view.app_reopen {
                        crate::renderer::emit_event_full(
                            &view.event_callback,
                            view.window_key_event_id,
                            "appReopen",
                            |_| {},
                        );
                    }
                })
            });
            Ok(())
        })
    }

    /// Test stand-in for the production `closeWindow`: counts the confirmed
    /// closes instead of destroying the shared test window. Assert with
    /// `getWindowCloseCount`.
    #[napi]
    pub fn close_window(&self) -> Result<()> {
        *self.window_close_count.borrow_mut() += 1;
        Ok(())
    }

    /// How many times `closeWindow` was called.
    #[napi]
    pub fn get_window_close_count(&self) -> u32 {
        *self.window_close_count.borrow()
    }

    // ── IME composition (direct editor drive) ───────────────────────

    /// Drive `setMarkedText` on the element's editor: the platform call
    /// behind a pinyin candidate update. `selectedStart`/`selectedEnd` are
    /// UTF-16 offsets inside the marked text.
    #[napi]
    pub fn simulate_marked_text(
        &self,
        element_id: f64,
        text: String,
        selected_start: Option<f64>,
        selected_end: Option<f64>,
    ) -> Result<()> {
        use gpui::EntityInputHandler as _;
        let id = to_element_id(element_id)?;
        let selection = match (selected_start, selected_end) {
            (Some(start), Some(end)) => Some(start as usize..end as usize),
            _ => None,
        };
        self.drive_ime(id, move |state, window, cx| {
            state.replace_and_mark_text_in_range(None, &text, selection, window, cx);
        })
    }

    /// Drive a composition commit (`insertText`): fires compositionEnd and
    /// the change event, like confirming a candidate.
    #[napi]
    pub fn simulate_ime_commit(&self, element_id: f64, text: String) -> Result<()> {
        use gpui::EntityInputHandler as _;
        let id = to_element_id(element_id)?;
        self.drive_ime(id, move |state, window, cx| {
            state.replace_text_in_range(None, &text, window, cx);
        })
    }

    /// Drive a composition cancel (Esc while composing). The real platforms
    /// cancel by setting empty marked text, which also reverts the composed
    /// string; compositionEnd fires.
    #[napi]
    pub fn simulate_ime_cancel(&self, element_id: f64) -> Result<()> {
        use gpui::EntityInputHandler as _;
        let id = to_element_id(element_id)?;
        self.drive_ime(id, |state, window, cx| {
            let range = state.marked_text_range(window, cx);
            state.replace_and_mark_text_in_range(range, "", None, window, cx);
            state.unmark_text(window, cx);
        })
    }

    fn drive_ime(
        &self,
        element_id: u64,
        drive: impl FnOnce(
            &mut crate::custom_elements::input::TextEditorState,
            &mut gpui::Window,
            &mut gpui::Context<crate::custom_elements::input::TextEditorState>,
        ),
    ) -> Result<()> {
        use gpui::EntityInputHandler as _;
        with_test_state(|cx, window, view| {
            let entity = view
                .update(cx, |view, _| view.custom_registry.editor_entity(element_id))
                .ok_or_else(|| {
                    Error::from_reason(format!("element {element_id} is not a text editor"))
                })?;
            cx.update_window(window, move |_, window, app| {
                entity.update(app, |state, cx| drive(state, window, cx));
            })
            .map_err(|error| Error::from_reason(error.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Enable the window key events requested by the JS renderer.
    #[napi]
    pub fn set_window_key_events(&self, key_down: bool, key_up: bool, event_id: f64) -> Result<()> {
        let event_id = to_element_id(event_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.window_key_down = key_down;
                    view.window_key_up = key_up;
                    view.window_key_event_id = event_id;
                    cx.notify();
                });
                window.refresh();
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Enable the window selectionChange event requested by the JS renderer.
    #[napi]
    pub fn set_window_selection_change(&self, enabled: bool, event_id: f64) -> Result<()> {
        let event_id = to_element_id(event_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.set_selection_change_listener(enabled, event_id);
                    cx.notify();
                });
                window.refresh();
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    // ── File dialogs (canned) ────────────────────────────────────────

    /// Test stand-in for the production `promptForPaths`: records the options
    /// and answers with the queued response, or "cancelled" when the queue is
    /// empty. GPUI's test platform keeps its prompt queue `pub(crate)`, so the
    /// bridge cannot drive the real one.
    #[napi]
    pub fn prompt_for_paths(
        &self,
        options: PathPromptOptionsDesc,
        callback: ThreadsafeFunction<PathPromptOutcome>,
    ) -> Result<()> {
        *self.last_path_prompt_options.borrow_mut() = Some(options);
        let paths = self.path_prompt_answers.borrow_mut().pop_front().flatten();
        callback.call(
            Ok(PathPromptOutcome { paths }),
            ThreadsafeFunctionCallMode::NonBlocking,
        );
        Ok(())
    }

    /// Queue the next answer for `promptForPaths`; `null` means cancelled.
    #[napi]
    pub fn set_next_path_prompt_response(&self, paths: Option<Vec<String>>) {
        self.path_prompt_answers.borrow_mut().push_back(paths);
    }

    /// The options the last `promptForPaths` call received.
    #[napi]
    pub fn get_last_path_prompt_options(&self) -> Option<PathPromptOptionsDesc> {
        self.last_path_prompt_options.borrow().clone()
    }

    // ── Menus (recorded) ────────────────────────────────────────────

    /// Test stand-in for the production `setMenus`: records the converted
    /// menus (validating them through the production path) and arms the
    /// callback. The test platform's menu bar is a no-op, so assert with
    /// `getLastMenus` and drive clicks with `fireMenuAction`.
    #[napi]
    pub fn set_menus(
        &self,
        menus: Vec<crate::app_menu::JsMenuDesc>,
        on_action: ThreadsafeFunction<String>,
    ) -> Result<()> {
        let recorded = crate::app_menu::record_menus(menus)?;
        *self.last_menus.borrow_mut() = Some(recorded);
        *self.menu_action_handler.borrow_mut() = Some(on_action);
        Ok(())
    }

    /// The menus the last `setMenus` call installed.
    #[napi]
    pub fn get_last_menus(&self) -> Option<Vec<crate::app_menu::RecordedMenu>> {
        self.last_menus.borrow().clone()
    }

    /// Deliver a menu item click to the armed `setMenus` callback, the way
    /// the macOS menu bar would.
    #[napi]
    pub fn fire_menu_action(&self, id: String) {
        if let Some(handler) = self.menu_action_handler.borrow().as_ref() {
            handler.clone().call(Ok(id), ThreadsafeFunctionCallMode::NonBlocking);
        }
    }

    // ── System notifications (recorded) ────────────────────────────

    /// Test stand-in for the production `setAppIdentity`.
    #[napi]
    pub fn set_app_identity(&self, identifier: String, name: String) {
        *self.app_identity.borrow_mut() = Some((identifier, name));
    }

    /// The identity `setAppIdentity` installed, if any.
    #[napi]
    pub fn get_app_identity(&self) -> Option<crate::notifications::AppIdentity> {
        self.app_identity
            .borrow()
            .as_ref()
            .map(|(identifier, name)| crate::notifications::AppIdentity {
                identifier: identifier.clone(),
                name: name.clone(),
            })
    }

    /// Test stand-in for the production `showSystemNotification`: converts
    /// through the production path, then records. Like gpui's test platform,
    /// showing is a no-op until `setAppIdentity` ran. Assert with
    /// `getShownSystemNotifications` / `getDeliveredSystemNotifications` and
    /// drive activations with `fireSystemNotificationResponse`.
    #[napi]
    pub fn show_system_notification(
        &self,
        notification: crate::notifications::SystemNotificationDesc,
    ) -> Result<String> {
        let tag = notification
            .tag
            .clone()
            .unwrap_or_else(crate::notifications::next_notification_tag);
        if self.app_identity.borrow().is_none() {
            return Ok(tag);
        }
        let recorded =
            crate::notifications::RecordedSystemNotification::from(&notification.to_gpui(&tag));
        {
            let mut delivered = self.delivered_notifications.borrow_mut();
            match delivered.iter_mut().find(|shown| shown.tag == tag) {
                Some(existing) => *existing = recorded.clone(),
                None => delivered.push(recorded.clone()),
            }
        }
        self.shown_notifications.borrow_mut().push(recorded);
        Ok(tag)
    }

    /// Test stand-in for the production `dismissSystemNotification`.
    #[napi]
    pub fn dismiss_system_notification(&self, tag: String) {
        self.dismissed_notifications.borrow_mut().push(tag.clone());
        self.delivered_notifications
            .borrow_mut()
            .retain(|notification| notification.tag != tag);
    }

    /// Test stand-in for the production `onSystemNotificationResponse`.
    #[napi]
    pub fn on_system_notification_response(
        &self,
        callback: ThreadsafeFunction<crate::notifications::SystemNotificationResponseJs>,
    ) -> Result<()> {
        *self.notification_response_handler.borrow_mut() = Some(callback);
        Ok(())
    }

    /// Deliver a notification activation to the armed callback, the way the
    /// OS would. `actionId` null means the body itself was clicked.
    #[napi]
    pub fn fire_system_notification_response(&self, tag: String, action_id: Option<String>) {
        if let Some(handler) = self.notification_response_handler.borrow().as_ref() {
            handler.call(
                Ok(crate::notifications::SystemNotificationResponseJs { tag, action_id }),
                ThreadsafeFunctionCallMode::NonBlocking,
            );
        }
    }

    /// Every `showSystemNotification` call that had an identity armed, in
    /// order — including same-tag reposts.
    #[napi]
    pub fn get_shown_system_notifications(
        &self,
    ) -> Vec<crate::notifications::RecordedSystemNotification> {
        self.shown_notifications.borrow().clone()
    }

    /// The notifications currently standing in the (fake) notification
    /// center: same-tag reposts replace, dismissals remove.
    #[napi]
    pub fn get_delivered_system_notifications(
        &self,
    ) -> Vec<crate::notifications::RecordedSystemNotification> {
        self.delivered_notifications.borrow().clone()
    }

    /// The tags `dismissSystemNotification` was called with, in order.
    #[napi]
    pub fn get_dismissed_system_notifications(&self) -> Vec<String> {
        self.dismissed_notifications.borrow().clone()
    }

    // ── Deep links (recorded) ──────────────────────────────────────

    /// Test stand-in for the production `onOpenUrls`.
    #[napi]
    pub fn on_open_urls(&self, callback: Option<ThreadsafeFunction<Vec<String>>>) -> Result<()> {
        self.open_urls_handler.borrow_mut().register(callback);
        Ok(())
    }

    /// Deliver opened URLs to the armed `onOpenUrls` callback, the way the
    /// OS would on a deep link.
    #[napi]
    pub fn fire_open_urls(&self, urls: Vec<String>) {
        self.open_urls_handler.borrow_mut().emit(urls);
    }

    /// Test stand-in for the production `registerUrlScheme`: records the
    /// scheme and answers from the canned queue — an empty queue answers
    /// success, matching the platforms where registration succeeds.
    #[napi]
    pub fn register_url_scheme(
        &self,
        scheme: String,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        *self.last_url_scheme.borrow_mut() = Some(scheme);
        let outcome = match self.url_scheme_errors.borrow_mut().pop_front().flatten() {
            Some(message) => Err(Error::from_reason(message)),
            None => Ok(()),
        };
        callback.call(outcome, ThreadsafeFunctionCallMode::NonBlocking);
        Ok(())
    }

    /// The scheme the last `registerUrlScheme` call named.
    #[napi]
    pub fn get_last_url_scheme(&self) -> Option<String> {
        self.last_url_scheme.borrow().clone()
    }

    /// Queue the next answer for `registerUrlScheme`: the error message, or
    /// null for success.
    #[napi]
    pub fn set_next_url_scheme_error(&self, error: Option<String>) {
        self.url_scheme_errors.borrow_mut().push_back(error);
    }

    /// Test stand-in for the production `setTray`: records the descriptor
    /// and the click callback instead of touching the OS status area.
    #[napi]
    pub fn set_tray(
        &self,
        desc: crate::tray::TrayDesc,
        on_click: Option<ThreadsafeFunction<()>>,
        callback: ThreadsafeFunction<()>,
    ) {
        *self.tray_menu.borrow_mut() = None;
        *self.tray_menu_action.borrow_mut() = None;
        *self.tray.borrow_mut() = Some(desc);
        *self.tray_click.borrow_mut() = on_click;
        callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
    }

    /// Test stand-in for `setTrayMenu`: validates and records the menu only
    /// when a tray exists, preserving the previous menu on validation errors.
    #[napi]
    pub fn set_tray_menu(
        &self,
        items: Option<Vec<crate::tray::TrayMenuItemDesc>>,
        on_action: Option<ThreadsafeFunction<String>>,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        if self.tray.borrow().is_none() {
            callback.call(
                Err(Error::from_reason("install the tray before setting its menu")),
                ThreadsafeFunctionCallMode::NonBlocking,
            );
            return Ok(());
        }
        if let Err(error) = crate::tray::validate_menu(
            items.as_deref().unwrap_or(&[]),
            on_action.is_some(),
        ) {
            callback.call(Err(Error::from_reason(error)), ThreadsafeFunctionCallMode::NonBlocking);
            return Ok(());
        }
        let next = if items.as_ref().map_or(true, Vec::is_empty) {
            None
        } else {
            items
        };
        *self.tray_menu.borrow_mut() = next;
        *self.tray_menu_action.borrow_mut() = if self.tray_menu.borrow().is_some() {
            on_action
        } else {
            None
        };
        callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
        Ok(())
    }

    /// Test stand-in for `clearTray`.
    #[napi]
    pub fn clear_tray(&self, callback: ThreadsafeFunction<()>) {
        *self.tray.borrow_mut() = None;
        *self.tray_click.borrow_mut() = None;
        *self.tray_menu.borrow_mut() = None;
        *self.tray_menu_action.borrow_mut() = None;
        callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
    }

    /// The descriptor of the live tray, if `setTray` ran.
    #[napi]
    pub fn get_tray_desc(&self) -> Option<crate::tray::TrayDesc> {
        self.tray.borrow().clone()
    }

    /// The current tray menu, if one is installed.
    #[napi]
    pub fn get_tray_menu(&self) -> Option<Vec<crate::tray::TrayMenuItemDesc>> {
        self.tray_menu.borrow().clone()
    }

    /// Fire the recorded click callback, as the OS tray would.
    #[napi]
    pub fn simulate_tray_click(&self) {
        if let Some(callback) = self.tray_click.borrow().as_ref() {
            callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
        }
    }

    /// Fire a normal, enabled menu item with this id; unknown, disabled, and
    /// cleared items deliberately do nothing, as they cannot fire in the OS.
    #[napi]
    pub fn simulate_tray_menu_action(&self, id: String) {
        let can_fire = self.tray_menu.borrow().as_ref().is_some_and(|items| {
            items.iter().any(|item| {
                item.id.as_deref() == Some(id.as_str())
                    && !item.separator.unwrap_or(false)
                    && !item.disabled.unwrap_or(false)
            })
        });
        if !can_fire {
            return;
        }
        if let Some(callback) = self.tray_menu_action.borrow().as_ref() {
            callback.call(Ok(id), ThreadsafeFunctionCallMode::NonBlocking);
        }
    }

    /// Test stand-in for the production `registerGlobalShortcut`: validates
    /// the accelerator through the real parser, records the trigger, and
    /// answers registration through the canned queue (empty = success).
    #[napi]
    pub fn register_global_shortcut(
        &self,
        request: crate::hotkeys::HotkeyRequest,
        on_trigger: Option<ThreadsafeFunction<()>>,
        callback: ThreadsafeFunction<()>,
    ) -> Result<()> {
        let outcome = match crate::hotkeys::validate_for_tests(&request.accelerator) {
            Err(message) => Err(Error::from_reason(message)),
            Ok(()) => match self.hotkey_errors.borrow_mut().pop_front().flatten() {
                Some(message) => Err(Error::from_reason(message)),
                None => {
                    self.hotkeys
                        .borrow_mut()
                        .insert(request.accelerator.clone(), on_trigger);
                    Ok(())
                }
            },
        };
        callback.call(outcome, ThreadsafeFunctionCallMode::NonBlocking);
        Ok(())
    }

    /// Test stand-in for `unregisterGlobalShortcut`.
    #[napi]
    pub fn unregister_global_shortcut(
        &self,
        accelerator: String,
        callback: ThreadsafeFunction<()>,
    ) {
        self.hotkeys.borrow_mut().remove(&accelerator);
        callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
    }

    /// Whether a hotkey with this accelerator is currently registered.
    #[napi]
    pub fn has_global_shortcut(&self, accelerator: String) -> bool {
        self.hotkeys.borrow().contains_key(&accelerator)
    }

    /// Fire the recorded trigger for an accelerator, as the OS would.
    #[napi]
    pub fn fire_global_shortcut(&self, accelerator: String) {
        self.hotkeys.borrow().get(&accelerator).map(|trigger| {
            if let Some(callback) = trigger {
                callback.call(Ok(()), ThreadsafeFunctionCallMode::NonBlocking);
            }
        });
    }

    /// Queue the next answer for `registerGlobalShortcut`: the error
    /// message, or null for success.
    #[napi]
    pub fn set_next_hotkey_error(&self, error: Option<String>) {
        self.hotkey_errors.borrow_mut().push_back(error);
    }

    /// The offscreen test window's frame, through the same `Window::bounds()`
    /// the production renderer reads. The visual test window opens offscreen
    /// at (-10000, -10000) — assert on size, or on that sentinel origin.
    #[napi]
    pub fn get_window_bounds(&self) -> Result<crate::renderer::WindowBounds> {
        with_test_state(|cx, window, _| {
            cx.update_window(window, |_, window, _| {
                crate::renderer::window_bounds_js(window.bounds())
            })
            .map_err(|error| Error::from_reason(error.to_string()))
        })
    }

    /// The test window's content viewport in logical pixels.
    #[napi]
    pub fn get_window_size(&self) -> Result<crate::renderer::WindowSize> {
        with_test_state(|cx, window, _| {
            cx.update_window(window, |_, window, _| {
                let size = window.viewport_size();
                crate::renderer::WindowSize {
                    width: f64::from(f32::from(size.width)),
                    height: f64::from(f32::from(size.height)),
                }
            })
            .map_err(|error| Error::from_reason(error.to_string()))
        })
    }

    /// Validate and record a resize request. Like zoom/fullscreen, the native
    /// platform's async resize cannot be driven by TestDispatcher; use the live
    /// automation renderer to verify viewport changes and layout.
    #[napi]
    pub fn resize_window(&self, width: f64, height: f64) -> Result<()> {
        crate::renderer::window_resize_size(width, height)?;
        *self.last_window_resize.borrow_mut() = Some(crate::renderer::WindowSize { width, height });
        Ok(())
    }

    #[napi]
    pub fn get_last_window_resize(&self) -> Option<crate::renderer::WindowSize> {
        self.last_window_resize.borrow().clone()
    }

    /// Test stand-in for the production `promptForNewPath`.
    #[napi]
    pub fn prompt_for_new_path(
        &self,
        directory: Option<String>,
        suggested_name: Option<String>,
        callback: ThreadsafeFunction<NewPathPromptOutcome>,
    ) -> Result<()> {
        let directory = directory.unwrap_or_else(|| ".".into());
        *self.last_new_path_prompt.borrow_mut() = Some((directory.clone(), suggested_name));
        let path = self
            .new_path_prompt_answers
            .borrow_mut()
            .pop_front()
            .flatten();
        callback.call(
            Ok(NewPathPromptOutcome { path }),
            ThreadsafeFunctionCallMode::NonBlocking,
        );
        Ok(())
    }

    /// Queue the next answer for `promptForNewPath`; `null` means cancelled.
    #[napi]
    pub fn set_next_new_path_response(&self, path: Option<String>) {
        self.new_path_prompt_answers.borrow_mut().push_back(path);
    }

    /// The request the last `promptForNewPath` call received.
    #[napi]
    pub fn get_last_new_path_prompt(&self) -> Option<NewPathPromptRequest> {
        self.last_new_path_prompt
            .borrow()
            .clone()
            .map(|(directory, suggested_name)| NewPathPromptRequest {
                directory,
                suggested_name,
            })
    }

    // ── Test-specific methods ────────────────────────────────────────

    /// Toggle the window's fullscreen state. The test window is a real
    /// offscreen platform window whose fullscreen transition runs through
    /// async AppKit animation, so the bridge tracks the requested parity
    /// instead of reading it back.
    #[napi]
    pub fn toggle_fullscreen(&self) -> Result<()> {
        let mut fullscreen = self.fullscreen.borrow_mut();
        *fullscreen = !*fullscreen;
        drop(fullscreen);
        Ok(())
    }

    /// The fullscreen parity `toggleFullscreen` has requested so far.
    #[napi]
    pub fn is_fullscreen(&self) -> Result<bool> {
        Ok(*self.fullscreen.borrow())
    }

    /// Record a minimize request — the real TestWindow path would run the
    /// platform `minimize`, which the test window does not implement.
    #[napi]
    pub fn minimize_window(&self) -> Result<()> {
        *self.minimize_calls.borrow_mut() += 1;
        Ok(())
    }

    /// How many times `minimizeWindow` was called.
    #[napi]
    pub fn get_minimize_calls(&self) -> u32 {
        *self.minimize_calls.borrow() as u32
    }

    /// Record zoom requests without resizing the offscreen test window.
    #[napi]
    pub fn zoom_window(&self) {
        *self.zoom_calls.borrow_mut() += 1;
    }

    #[napi]
    pub fn get_zoom_calls(&self) -> u32 {
        *self.zoom_calls.borrow() as u32
    }

    /// Record the URL; the platform's own recorder is not reachable from
    /// the bridge, so `getLastOpenedUrl` reads this instead.
    #[napi]
    pub fn open_url(&self, url: String) -> Result<()> {
        *self.last_opened_url.borrow_mut() = Some(url);
        Ok(())
    }

    /// The last URL handed to `openUrl`.
    #[napi]
    pub fn get_last_opened_url(&self) -> Option<String> {
        self.last_opened_url.borrow().clone()
    }

    /// Record a Dock badge label (`None` clears), mirroring the macOS-only
    /// production setter without touching a test platform's Dock tile.
    #[napi]
    pub fn set_dock_badge(&self, label: Option<String>) -> Result<()> {
        *self.dock_badge.borrow_mut() = label;
        Ok(())
    }

    /// The last label recorded by `setDockBadge`, or `null` when cleared.
    #[napi]
    pub fn get_dock_badge(&self) -> Option<String> {
        self.dock_badge.borrow().clone()
    }

    /// Put a straight-alpha RGBA image on the platform's in-memory test
    /// clipboard, mirroring the production encoder path.
    #[napi]
    pub fn write_clipboard_image(&self, data: Buffer, width: u32, height: u32) -> Result<()> {
        let png = encode_rgba_png(&data, width, height)?;
        with_test_state(|cx, _window, _view| {
            cx.update(|cx| {
                let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
                cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
            });
            Ok(())
        })
    }

    /// Read an image from the test clipboard, decoded to RGBA. The round
    /// trip through the real `ClipboardItem::Image` entry is the point:
    /// production reads whatever bytes the platform stored.
    #[napi]
    pub fn read_clipboard_image(&self) -> Result<Option<crate::renderer::ClipboardImage>> {
        let png = with_test_state(|cx, _window, _view| {
            Ok(cx.update(|cx| {
                cx.read_from_clipboard().and_then(|item| {
                    item.entries.into_iter().find_map(|entry| match entry {
                        gpui::ClipboardEntry::Image(image) => Some(image.bytes),
                        _ => None,
                    })
                })
            }))
        })?;
        decode_clipboard_image(png)
    }

    /// Put text on the in-memory test clipboard, mirroring the production
    /// `ClipboardItem::String` entry.
    #[napi]
    pub fn write_clipboard_text(&self, text: String) -> Result<()> {
        with_test_state(|cx, _window, _view| {
            cx.update(|cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            });
            Ok(())
        })
    }

    /// Read text from the test clipboard, or null when it holds no text.
    #[napi]
    pub fn read_clipboard_text(&self) -> Result<Option<String>> {
        with_test_state(|cx, _window, _view| {
            Ok(cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text())))
        })
    }

    /// Notify the view entity and run GPUI until parked.
    /// This triggers GpuixView::render() → build_element() → GPUI layout.
    /// Must be called after mutations and before simulating events (GPUI's
    /// hit testing requires elements to be laid out).
    #[napi]
    pub fn flush(&self) -> Result<()> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, _window, app| {
                view.update(app, |_, cx| {
                    cx.notify();
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;

            cx.run_until_parked();
            Ok(())
        })
    }

    /// Register a font from raw `.ttf`/`.otf` bytes, like
    /// `GpuixRenderer::load_font_bytes`, and repaint.
    #[napi]
    pub fn load_font_bytes(&self, data: Buffer) -> Result<()> {
        let bytes = data.to_vec();
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| view.register_font(bytes, window, cx))
            })
            .map_err(|e| Error::from_reason(e.to_string()))?
            .map_err(Error::from_reason)?;

            cx.run_until_parked();
            Ok(())
        })
    }

    /// Simulate a click at the given window coordinates.
    /// Dispatches MouseDown + MouseUp through GPUI's input pipeline,
    /// which triggers the same event handlers as production.
    /// Button: 0=left, 1=middle, 2=right. A non-left button fires `auxClick`
    /// on the element, not `click`.
    /// IMPORTANT: Call flush() before this — hit testing requires laid-out elements.
    #[napi]
    pub fn simulate_click(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());
        with_test_state(|cx, window, _view| {
            // Not `cx.simulate_click`: that helper hard-codes the left button,
            // so a right click silently became a left click. Lease GpuixView
            // the same way AppKit does, or this path cannot catch a nested
            // root-view update.
            let position = gpui::point(gpui::px(x as f32), gpui::px(y as f32));
            let button = u32_to_mouse_button(button.unwrap_or(0));
            simulate_event_with_view_lease(
                cx,
                window,
                gpui::MouseDownEvent {
                    position,
                    button,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                },
            );
            simulate_event_with_view_lease(
                cx,
                window,
                gpui::MouseUpEvent {
                    position,
                    button,
                    modifiers,
                    click_count: 1,
                },
            );
            Ok(())
        })
    }

    /// Simulate the pointer leaving the window, as the platform reports it when
    /// the cursor crosses the window edge: there is no final mouse move.
    #[napi]
    pub fn simulate_mouse_exit(&self, x: f64, y: f64) -> Result<()> {
        with_test_state(|cx, window, _view| {
            simulate_event_with_view_lease(
                cx,
                window,
                gpui::MouseExitEvent {
                    position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)),
                    pressed_button: None,
                    modifiers: Default::default(),
                },
            );
            Ok(())
        })
    }

    /// Simulate key strokes through GPUI's input pipeline.
    /// Format: space-separated keys, e.g. "a", "enter", "cmd-shift-p".
    /// The focused element receives keyDown/keyUp events.
    #[napi]
    pub fn simulate_keystrokes(&self, keystrokes: String) -> Result<()> {
        with_test_state(|cx, window, _view| {
            cx.simulate_keystrokes(window, &keystrokes);
            Ok(())
        })
    }

    /// Simulate a single key down event through GPUI's input pipeline.
    /// Format: modifier-key string, e.g. "a", "enter", "cmd-s".
    /// Unlike simulate_keystrokes, this dispatches ONLY a KeyDownEvent —
    /// no automatic KeyUpEvent follows. Use with simulate_key_up for
    /// fine-grained key event testing.
    #[napi]
    pub fn simulate_key_down(&self, keystroke: String, is_held: Option<bool>) -> Result<()> {
        with_test_state(|cx, window, _view| {
            let parsed = gpui::Keystroke::parse(&keystroke).map_err(|e| {
                Error::from_reason(format!("Invalid keystroke '{}': {}", keystroke, e))
            })?;

            cx.simulate_event(
                window,
                gpui::KeyDownEvent {
                    keystroke: parsed,
                    is_held: is_held.unwrap_or(false),
                    prefer_character_input: false,
                },
            );

            Ok(())
        })
    }

    /// Simulate a single key up event through GPUI's input pipeline.
    /// Format: modifier-key string, e.g. "a", "enter", "cmd-s".
    /// Pairs with simulate_key_down for fine-grained key event testing.
    #[napi]
    pub fn simulate_key_up(&self, keystroke: String) -> Result<()> {
        with_test_state(|cx, window, _view| {
            let parsed = gpui::Keystroke::parse(&keystroke).map_err(|e| {
                Error::from_reason(format!("Invalid keystroke '{}': {}", keystroke, e))
            })?;

            cx.simulate_event(window, gpui::KeyUpEvent { keystroke: parsed });

            Ok(())
        })
    }

    /// Simulate a Finder-style file drop at the given window coordinates.
    /// Dispatches FileDropEvent::Entered then Submit, matching GPUI's OS drop
    /// path, so `onFileDrop` fires on the hovered hitbox.
    #[napi]
    pub fn simulate_file_drop(&self, x: f64, y: f64, paths: Vec<String>) -> Result<()> {
        with_test_state(|cx, window, _view| {
            let position = gpui::point(gpui::px(x as f32), gpui::px(y as f32));
            let paths = gpui::ExternalPaths(paths.into_iter().map(std::path::PathBuf::from).collect());
            cx.simulate_event(
                window,
                gpui::FileDropEvent::Entered { position, paths },
            );
            cx.simulate_event(window, gpui::FileDropEvent::Submit { position });
            Ok(())
        })
    }

    /// Simulate a mouse move to the given coordinates.
    /// pressed_button: optional mouse button held during move (0=left, 1=middle, 2=right).
    /// Used to simulate drag events.
    #[napi]
    pub fn simulate_mouse_move(
        &self,
        x: f64,
        y: f64,
        pressed_button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());
        with_test_state(|cx, window, _view| {
            let button: Option<gpui::MouseButton> = pressed_button.map(u32_to_mouse_button);

            simulate_event_with_view_lease(
                cx,
                window,
                gpui::MouseMoveEvent {
                    position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)),
                    modifiers,
                    pressed_button: button,
                },
            );

            Ok(())
        })
    }

    /// Focus an element by its numeric ID.
    /// If its FocusHandle is not painted yet, the request stays pending until
    /// a later frame creates it, unless another focus move happens first.
    #[napi]
    pub fn focus_element(&self, id: f64) -> Result<()> {
        let id = to_element_id(id)?;

        with_test_state(|cx, window, view| {
            let view = view.clone();

            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.request_focus(id, window, cx);
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;

            cx.run_until_parked();
            Ok(())
        })
    }

    /// Simulate a mouse down event at the given window coordinates.
    /// Button: 0=left, 1=middle, 2=right. Defaults to left (0).
    #[napi]
    pub fn simulate_mouse_down(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());
        with_test_state(|cx, window, _view| {
            simulate_event_with_view_lease(
                cx,
                window,
                gpui::MouseDownEvent {
                    position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)),
                    modifiers,
                    button: u32_to_mouse_button(button.unwrap_or(0)),
                    click_count: 1,
                    first_mouse: false,
                },
            );
            Ok(())
        })
    }

    /// Simulate a mouse up event at the given window coordinates.
    /// Button: 0=left, 1=middle, 2=right. Defaults to left (0).
    #[napi]
    pub fn simulate_mouse_up(
        &self,
        x: f64,
        y: f64,
        button: Option<u32>,
        modifiers: Option<String>,
    ) -> Result<()> {
        let modifiers = crate::automation::parse_modifiers(modifiers.as_deref());
        with_test_state(|cx, window, _view| {
            simulate_event_with_view_lease(
                cx,
                window,
                gpui::MouseUpEvent {
                    position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)),
                    modifiers,
                    button: u32_to_mouse_button(button.unwrap_or(0)),
                    click_count: 1,
                },
            );
            Ok(())
        })
    }

    /// Simulate a scroll wheel event at the given position.
    /// delta_x and delta_y are in pixels (negative = scroll up/left).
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
        with_test_state(|cx, window, _view| {
            cx.simulate_event(
                window,
                gpui::ScrollWheelEvent {
                    position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)),
                    delta: gpui::ScrollDelta::Pixels(gpui::point(
                        gpui::px(delta_x as f32),
                        gpui::px(delta_y as f32),
                    )),
                    modifiers,
                    touch_phase: gpui::TouchPhase::Moved,
                },
            );
            Ok(())
        })
    }

    /// Simulate one pinch gesture step at the given position.
    /// delta is the zoom delta (0.1 ≈ a 10% zoom-in); phase is "started",
    /// "moved", "ended" or "cancelled" (default "moved"), the same
    /// vocabulary as the pinch event payload.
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
        with_test_state(|cx, window, _view| {
            cx.simulate_event(
                window,
                gpui::PinchEvent {
                    position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)),
                    delta: delta as f32,
                    modifiers,
                    phase,
                },
            );
            Ok(())
        })
    }

    // ── Selection API ──────────────────────────────────────────────────

    /// The current text selection joined in document order, or null.
    #[napi]
    pub fn get_selected_text(&self) -> Option<String> {
        self.selection.lock().selected_text()
    }

    /// Drop the current selection.
    #[napi]
    pub fn clear_selection(&self) {
        self.selection.lock().clear();
    }

    /// Syntax-cache counters as `[hits, misses, documents]`.
    ///
    /// GPUIX rebuilds its whole element tree every frame, so a `<code>` block
    /// that misses the cache reparses at frame rate. A test can watch the hit
    /// count to catch that regression before a profiler does.
    #[napi]
    pub fn get_syntax_cache_stats(&self) -> Vec<f64> {
        let stats = crate::syntax::cache::stats();
        vec![
            stats.hits as f64,
            stats.misses as f64,
            stats.documents as f64,
            stats.stream_hits as f64,
        ]
    }

    /// Every string painted in the last frame, in paint order.
    ///
    /// `getAllText()` only sees `<text>` nodes in the retained tree. Native
    /// elements such as `<code>` and `<diff>` draw their text inside gpui, so
    /// this is the only way to assert on what they actually rendered.
    #[napi]
    pub fn get_painted_text(&self) -> Result<Vec<String>> {
        self.flush()?;
        with_test_state(|cx, _window, view| {
            Ok(view.update(cx, |view, _| view.paint_state.painted_text()))
        })
    }

    /// Every highlight wash painted in the last frame, in paint order.
    #[napi]
    pub fn get_painted_highlights(&self) -> Result<Vec<crate::element_tree::HighlightMatch>> {
        self.flush()?;
        with_test_state(|cx, _window, view| {
            Ok(view.update(cx, |view, _| {
                view.paint_state
                    .painted_highlights()
                    .into_iter()
                    .map(Into::into)
                    .collect()
            }))
        })
    }

    /// The styled runs of an `<input>`/`<textarea>` element as laid out in the
    /// last frame: the `spans` prop resolved to concrete text/style pairs.
    /// This is how WYSIWYG tests assert inline styling.
    #[napi]
    pub fn get_painted_input_runs(&self, element_id: f64) -> Result<Vec<InputRunInfo>> {
        let id = to_element_id(element_id)?;
        self.flush()?;
        with_test_state(|cx, _window, view| {
            let entity = view
                .update(cx, |view, _| view.custom_registry.editor_entity(id))
                .ok_or_else(|| {
                    Error::from_reason(format!("element {id} is not a text editor"))
                })?;
            let state = view.update(cx, |_view, cx| entity.read(cx).painted_run_snapshot());
            Ok(state
                .into_iter()
                .map(|run| InputRunInfo {
                    text: run.text,
                    color: rgba_hex(run.color),
                    bold: run.bold,
                    italic: run.italic,
                    underline: run.underline,
                    strikethrough: run.strikethrough,
                    background: run.background.map(rgba_hex),
                    font_family: run.font_family,
                })
                .collect())
        })
    }

    /// Window-space caret position `[x, y]` for a UTF-16 offset of an editor,
    /// or an empty array when the element has not been laid out. This is the
    /// position-for-offset half of the WYSIWYG measurement API;
    /// `getInputTextOffset` is the offset-for-position half.
    #[napi]
    pub fn get_input_text_position(&self, element_id: f64, offset: f64) -> Result<Vec<f64>> {
        let id = to_element_id(element_id)?;
        self.flush()?;
        with_test_state(|cx, _window, view| {
            let entity = view
                .update(cx, |view, _| view.custom_registry.editor_entity(id))
                .ok_or_else(|| {
                    Error::from_reason(format!("element {id} is not a text editor"))
                })?;
            let point = view.update(cx, |_view, cx| {
                entity.read(cx).window_point_for_utf16(offset as usize)
            });
            Ok(point
                .map(|(x, y)| vec![f64::from(x), f64::from(y)])
                .unwrap_or_default())
        })
    }

    /// The closest UTF-16 offset in an editor for a window-space point. The
    /// offset is clamped into the text, and an element that has not been laid
    /// out reports 0 — this never returns -1.
    #[napi]
    pub fn get_input_text_offset(&self, element_id: f64, x: f64, y: f64) -> Result<f64> {
        let id = to_element_id(element_id)?;
        self.flush()?;
        with_test_state(|cx, _window, view| {
            let entity = view
                .update(cx, |view, _| view.custom_registry.editor_entity(id))
                .ok_or_else(|| {
                    Error::from_reason(format!("element {id} is not a text editor"))
                })?;
            let index = view.update(cx, |_view, cx| {
                entity.read(cx).utf16_index_for_window_point(x as f32, y as f32)
            });
            Ok(index.map(|index| f64::from(index as u32)).unwrap_or(-1.0))
        })
    }

    /// `[elementId, utf16Offset]` for the closest painted input among the
    /// supplied candidates, or an empty array when none has laid out.
    #[napi]
    pub fn get_input_text_hit(&self, element_ids: Vec<f64>, x: f64, y: f64) -> Result<Vec<f64>> {
        let ids = element_ids
            .into_iter()
            .map(to_element_id)
            .collect::<Result<Vec<_>>>()?;
        self.flush()?;
        with_test_state(|cx, _window, view| {
            let hit = view.update(cx, |view, cx| {
                view.input_text_hit(&ids, x as f32, y as f32, cx)
            });
            Ok(hit
                .map(|(id, offset)| vec![id as f64, f64::from(offset as u32)])
                .unwrap_or_default())
        })
    }

    /// Where the `decorations` prop of an editor landed on screen (pixel
    /// rects), for asserting search-highlight geometry.
    #[napi]
    pub fn get_input_decorations(&self, element_id: f64) -> Result<Vec<InputDecorationInfo>> {
        let id = to_element_id(element_id)?;
        self.flush()?;
        with_test_state(|cx, _window, view| {
            let entity = view
                .update(cx, |view, _| view.custom_registry.editor_entity(id))
                .ok_or_else(|| {
                    Error::from_reason(format!("element {id} is not a text editor"))
                })?;
            let state = view.update(cx, |_view, cx| entity.read(cx).decoration_rects_snapshot());
            Ok(state
                .into_iter()
                .map(|deco| InputDecorationInfo {
                    start: deco.start as f64,
                    end: deco.end as f64,
                    color: rgba_hex(deco.color),
                    rects: deco
                        .rects
                        .into_iter()
                        .map(|bounds| InputDecorationRect {
                            x: f64::from(f32::from(bounds.origin.x)),
                            y: f64::from(f32::from(bounds.origin.y)),
                            width: f64::from(f32::from(bounds.size.width)),
                            height: f64::from(f32::from(bounds.size.height)),
                        })
                        .collect(),
                })
                .collect())
        })
    }

    /// Drag-select from one point to another: mouse down, move, up.
    ///
    /// A single helper rather than three calls because the listeners that drive
    /// selection are registered during **paint**, so a flush must sit between
    /// the down and the move. Getting that order wrong silently selects nothing,
    /// which is a miserable thing to debug from JS.
    #[napi]
    pub fn drag_select(&self, x1: f64, y1: f64, x2: f64, y2: f64) -> Result<()> {
        self.flush()?;
        self.simulate_mouse_down(x1, y1, None, None)?;
        self.flush()?;
        self.simulate_mouse_move(x2, y2, Some(0), None)?;
        self.flush()?;
        self.simulate_mouse_up(x2, y2, None, None)?;
        self.flush()?;
        Ok(())
    }

    // ── Scroll API ─────────────────────────────────────────────────────

    /// Set the scroll offset of a scrollable element.
    /// x and y are negative pixel values (scroll down = more negative y).
    /// Call flush() after to apply the offset and re-render.
    #[napi]
    pub fn scroll_to(&self, element_id: f64, x: f64, y: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, _window, app| {
                view.update(app, |view, _cx| {
                    if view.set_virtual_list_offset(id, x as f32, y as f32) {
                        return;
                    }
                    if let Some(handle) = view.scroll_handles.get(&id) {
                        handle.set_offset(gpui::point(gpui::px(x as f32), gpui::px(y as f32)));
                    }
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(())
        })
    }

    /// Scroll the nearest vertical scroll ancestor just enough to reveal the
    /// input's current caret line. Call flush() after to repaint at the offset.
    #[napi]
    pub fn scroll_input_caret_into_view(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, _window, app| {
                view.update(app, |view, cx| {
                    view.scroll_input_caret_into_view(id, cx);
                    cx.notify();
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(())
        })
    }

    /// Scroll a child into view by its index in the children list.
    /// Call flush() after to apply and re-render. For a `<virtual-list>` the
    /// scroll is queued and applied on that flush, after the child splice.
    /// `offset_in_item` is in pixels and may be negative, which anchors the
    /// viewport top above the item.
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
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, _window, app| {
                view.update(app, |view, _cx| {
                    if view.scroll_virtual_list_to_item(id, index, offset) {
                        return;
                    }
                    if let Some(handle) = view.scroll_handles.get(&id) {
                        handle.scroll_to_item(index);
                    }
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(())
        })
    }

    /// Scroll this element's nearest scroll parent until the element is visible.
    #[napi]
    pub fn scroll_into_view(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    if view.scroll_element_into_view(id) {
                        cx.notify();
                        window.refresh();
                    }
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(())
        })
    }

    /// Packed RGBA (default) or BGRA pixels onto an `<img>` host node.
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
        let width = crate::renderer::dimension_u32(width, "width")?;
        let height = crate::renderer::dimension_u32(height, "height")?;
        let format = crate::custom_elements::img::PixelFormat::parse(format.as_deref())
            .map_err(Error::from_reason)?;
        let bytes = pixels.to_vec();
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.set_image_pixels(id, width, height, bytes, format, window, cx)
                })
            })
            .map_err(|e| Error::from_reason(e.to_string()))?
            .map_err(Error::from_reason)
        })
    }

    /// Encoded image bytes onto an `<img>` host node.
    #[napi]
    pub fn set_image(&self, element_id: f64, bytes: Buffer) -> Result<()> {
        let id = to_element_id(element_id)?;
        let bytes = bytes.to_vec();
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| view.set_encoded_image(id, bytes, window, cx))
            })
            .map_err(|e| Error::from_reason(e.to_string()))?
            .map_err(Error::from_reason)
        })
    }

    /// The logical scroll anchor of a `<virtual-list>`:
    /// `[itemIndex, offsetInItemPx, viewportHeightPx]`, or null for anything
    /// else. `itemIndex == item count` is gpui's at-end sentinel.
    #[napi]
    pub fn get_list_scroll_top(&self, element_id: f64) -> Result<Option<Vec<f64>>> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let result = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, _cx| {
                        view.virtual_list_scroll_top(id).map(|top| top.to_vec())
                    })
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(result)
        })
    }

    /// Sticky-header geometry of a `<virtual-list>` item:
    /// `[anchorIndex, viewportX, viewportY, viewportWidth, viewportHeight]`,
    /// plus `[itemX, itemY, itemW, itemH]` when the item is at or below the
    /// scroll anchor and measured. Null when not a mounted virtual list.
    #[napi]
    pub fn get_virtual_list_geometry(
        &self,
        element_id: f64,
        index: f64,
    ) -> Result<Option<Vec<f64>>> {
        let id = to_element_id(element_id)?;
        let index = index as usize;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let result = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, _cx| view.virtual_list_geometry(id, index))
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(result)
        })
    }

    /// `"hidden"` | `"minimal"` | `"full"`.
    #[napi]
    pub fn set_debug_frame_overlay(&self, mode: String) -> Result<String> {
        let mode = parse_debug_frame_overlay_mode(&mode)?;
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, _app| {
                window.set_debug_frame_overlay_mode(mode);
                debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
            })
            .map_err(|e| Error::from_reason(e.to_string()))
        })
    }

    /// Hidden → minimal → full → hidden.
    #[napi]
    pub fn cycle_debug_frame_overlay(&self) -> Result<String> {
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, _app| {
                window.cycle_debug_frame_overlay_mode();
                debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
            })
            .map_err(|e| Error::from_reason(e.to_string()))
        })
    }

    #[napi]
    pub fn get_debug_frame_overlay(&self) -> Result<String> {
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, _app| {
                debug_frame_overlay_mode_name(window.debug_frame_overlay_mode()).to_string()
            })
            .map_err(|e| Error::from_reason(e.to_string()))
        })
    }

    /// Clears the last 1000 draw samples. Frame count stays.
    #[napi]
    pub fn reset_debug_frame_overlay_stats(&self) -> Result<()> {
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, _app| {
                window.reset_debug_frame_overlay_stats();
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(())
        })
    }

    /// Same numbers as the on-screen overlay: current, p90, p99, max, frames.
    #[napi]
    pub fn get_debug_frame_overlay_stats(&self) -> Result<DebugFrameOverlayStats> {
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, _app| {
                debug_frame_overlay_stats_js(window.debug_frame_overlay_stats())
            })
            .map_err(|e| Error::from_reason(e.to_string()))
        })
    }

    /// Get the current scroll offset of a scrollable element.
    /// Returns [x, y] or null if the element has no scroll handle.
    #[napi]
    pub fn get_scroll_offset(&self, element_id: f64) -> Result<Option<Vec<f64>>> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let result = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, _cx| {
                        if let Some(offset) = view.virtual_list_offset(id) {
                            return Some(offset.to_vec());
                        }
                        view.scroll_handles.get(&id).map(|handle| {
                            let offset = handle.offset();
                            vec![
                                f64::from(f32::from(offset.x)),
                                f64::from(f32::from(offset.y)),
                            ]
                        })
                    })
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            Ok(result)
        })
    }

    /// Capture a screenshot of the current rendered state and save as PNG.
    /// Metal on macOS, DirectX readback on Windows.
    #[napi]
    pub fn capture_screenshot(&self, path: String) -> Result<()> {
        with_test_state(|cx, window, view| {
            let view = view.clone();

            // Flush: notify view and run until parked so layout/rendering are current.
            cx.update_window(window, |_, _window, app| {
                view.update(app, |_, cx| {
                    cx.notify();
                });
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;

            // Force a window refresh before capture so render_to_image reads
            // the most recent frame scene.
            cx.update_window(window, |_, window, _app| {
                window.refresh();
            })
            .map_err(|e| Error::from_reason(e.to_string()))?;

            cx.run_until_parked();

            // Capture via GPUI's render_to_image (Metal texture → RgbaImage).
            let image = cx
                .capture_screenshot(window)
                .map_err(|e| Error::from_reason(format!("Screenshot capture failed: {}", e)))?;

            // Save as PNG (format inferred from file extension).
            image
                .save(&path)
                .map_err(|e| Error::from_reason(format!("Failed to save screenshot: {}", e)))?;

            Ok(())
        })
    }

    /// Return and clear all collected events since the last drain.
    /// Events are collected synchronously — no event loop queuing.
    #[napi]
    pub fn drain_events(&self) -> Vec<EventPayload> {
        let mut events = self.events.lock().unwrap();
        events.drain(..).collect()
    }

    // ── Tree inspection ──────────────────────────────────────────────

    /// Get all text content in the tree (depth-first order).
    #[napi]
    pub fn get_all_text(&self) -> Vec<String> {
        let tree = self.tree.lock().unwrap();
        let mut texts = Vec::new();
        if let Some(root_id) = tree.root_id {
            Self::collect_text(root_id, &tree, &mut texts);
        }
        texts
    }

    /// Find element IDs matching the given type (e.g. "div", "text").
    #[napi]
    pub fn find_by_type(&self, element_type: String) -> Vec<f64> {
        let tree = self.tree.lock().unwrap();
        tree.elements
            .values()
            .filter(|e| e.element_type == element_type)
            .map(|e| e.id as f64)
            .collect()
    }

    /// Check if an element has a specific event listener.
    #[napi]
    pub fn has_event_listener(&self, id: f64, event_type: String) -> Result<bool> {
        let id = to_element_id(id)?;
        let tree = self.tree.lock().unwrap();
        Ok(tree
            .elements
            .get(&id)
            .map(|e| e.events().contains(&event_type))
            .unwrap_or(false))
    }

    /// Get the text content of an element.
    #[napi]
    pub fn get_text(&self, id: f64) -> Result<Option<String>> {
        let id = to_element_id(id)?;
        let tree = self.tree.lock().unwrap();
        Ok(tree.elements.get(&id).and_then(|e| e.content.as_deref().map(str::to_string)))
    }

    /// Get the full tree as JSON for snapshot testing.
    #[napi]
    pub fn get_tree_json(&self) -> Result<String> {
        let tree = self.tree.lock().unwrap();
        let json = tree.to_json(&std::collections::HashMap::new());
        serde_json::to_string_pretty(&json)
            .map_err(|e| Error::from_reason(format!("JSON serialization failed: {}", e)))
    }

    /// Tree JSON with last-paint bounds. Used by the automation locators.
    #[napi]
    pub fn get_automation_tree(&self) -> Result<String> {
        self.flush()?;
        let bounds = with_test_state(|cx, _window, view| {
            Ok(view.update(cx, |view, _| view.paint_state.all_bounds()))
        })?;
        let tree = self.tree.lock().unwrap();
        let json = tree.to_automation_json(&bounds);
        serde_json::to_string(&json)
            .map_err(|e| Error::from_reason(format!("JSON serialization failed: {}", e)))
    }

    /// GPUI accessibility dump from the last painted frame.
    /// Empty until a11y is active; the test renderer turns that on at construct.
    #[napi(js_name = "getA11yTree")]
    pub fn get_a11y_tree(&self) -> Result<String> {
        self.flush()?;
        with_test_state(|cx, window, _view| {
            cx.update_window(window, |_, window, _| {
                window
                    .debug_a11y_tree_json()
                    .unwrap_or_else(|| "{}".to_string())
            })
            .map_err(|e| Error::from_reason(e.to_string()))
        })
    }

    /// Host id of the focused element, or null when nothing is focused.
    #[napi]
    pub fn get_focused_element_id(&self) -> Result<Option<f64>> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let id = cx
                .update_window(window, |_, window, app| {
                    view.read(app).focused_element_id(window).map(|id| id as f64)
                })
                .map_err(|error| Error::from_reason(error.to_string()))?;
            Ok(id)
        })
    }

    /// Move focus to the next tab stop inside `element_id`, wrapping in that subtree.
    #[napi]
    pub fn focus_next_within(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.focus_next_within(id, window, cx);
                    cx.notify();
                });
            })
            .map_err(|error| Error::from_reason(error.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Move focus to the previous tab stop inside `element_id`, wrapping in that subtree.
    #[napi]
    pub fn focus_previous_within(&self, element_id: f64) -> Result<()> {
        let id = to_element_id(element_id)?;
        with_test_state(|cx, window, view| {
            let view = view.clone();
            cx.update_window(window, |_, window, app| {
                view.update(app, |view, cx| {
                    view.focus_previous_within(id, window, cx);
                    cx.notify();
                });
            })
            .map_err(|error| Error::from_reason(error.to_string()))?;
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Last painted bounds for an element, or null if it was not painted.
    #[napi]
    pub fn get_element_bounds(&self, id: f64) -> Result<Option<crate::renderer::ElementBounds>> {
        let id = to_element_id(id)?;
        self.flush()?;
        let bounds = with_test_state(|cx, _window, view| {
            Ok(view.update(cx, |view, _| view.paint_state.get_bounds(id)))
        })?;
        Ok(bounds.map(crate::renderer::ElementBounds::from_painted))
    }

    /// Bounds from the last published frame, without painting a new one. This
    /// is what `GpuixRenderer.getElementBounds` returns on Windows and Linux.
    #[napi]
    pub fn get_published_element_bounds(
        &self,
        id: f64,
    ) -> Result<Option<crate::renderer::ElementBounds>> {
        let id = to_element_id(id)?;
        Ok(self
            .painted_frame
            .bounds(id)
            .map(crate::renderer::ElementBounds::from_painted))
    }

    /// Ids under the window point, topmost first. See the live renderer.
    #[napi]
    pub fn get_elements_at(&self, x: f64, y: f64) -> Result<Vec<f64>> {
        self.flush()?;
        let tree = self.tree.lock().unwrap();
        Ok(tree
            .elements_at(x, y, &|id| self.painted_frame.bounds(id))
            .into_iter()
            .map(|id| id as f64)
            .collect())
    }

    #[napi]
    pub fn clock_pause(&self) -> Result<f64> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let now_ms = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, cx| {
                        let now_ms = view.clock.pause();
                        cx.notify();
                        now_ms
                    })
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(now_ms)
        })
    }

    #[napi]
    pub fn clock_set(&self, now_ms: f64) -> Result<f64> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let now_ms = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, cx| {
                        let now_ms = view.clock.set_ms(now_ms);
                        cx.notify();
                        now_ms
                    })
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(now_ms)
        })
    }

    #[napi]
    pub fn clock_fast_forward(&self, delta_ms: f64) -> Result<f64> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let now_ms = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, cx| {
                        let now_ms = view.clock.fast_forward_ms(delta_ms);
                        cx.notify();
                        now_ms
                    })
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(now_ms)
        })
    }

    #[napi]
    pub fn clock_resume(&self) -> Result<f64> {
        with_test_state(|cx, window, view| {
            let view = view.clone();
            let now_ms = cx
                .update_window(window, |_, _window, app| {
                    view.update(app, |view, cx| {
                        let now_ms = view.clock.resume();
                        cx.notify();
                        now_ms
                    })
                })
                .map_err(|e| Error::from_reason(e.to_string()))?;
            cx.run_until_parked();
            Ok(now_ms)
        })
    }

    /// Advance GPUI's deterministic test executor and run due timers.
    #[napi]
    pub fn advance_time(&self, milliseconds: f64) -> Result<()> {
        if !milliseconds.is_finite() || milliseconds < 0.0 {
            return Err(Error::from_reason(format!(
                "advanceTime milliseconds must be finite and non-negative, got {milliseconds}"
            )));
        }
        with_test_state(|cx, _window, _view| {
            cx.advance_clock(Duration::from_secs_f64(milliseconds / 1000.0));
            cx.run_until_parked();
            Ok(())
        })
    }

    /// Get the root element ID, or null if no root is set.
    #[napi]
    pub fn get_root_id(&self) -> Option<f64> {
        self.tree.lock().unwrap().root_id.map(|id| id as f64)
    }

    // ── Private helpers ──────────────────────────────────────────────

    fn collect_text(id: u64, tree: &RetainedTree, texts: &mut Vec<String>) {
        if let Some(element) = tree.elements.get(&id) {
            if let Some(ref content) = element.content {
                texts.push(content.to_string());
            }
            for &child_id in &element.children {
                Self::collect_text(child_id, tree, texts);
            }
        }
    }
}
