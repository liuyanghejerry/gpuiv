/// Event types for Rust → JS communication.
/// Element IDs are f64 (JS numbers) — lossless for integers up to 2^53.
///
/// EventPayload is the single struct sent across the napi boundary for ALL
/// event types. Fields are optional — each event type populates only the
/// fields it needs. This avoids N different napi structs while keeping the
/// FFI surface small.
use napi_derive::napi;

/// Event payload sent back to JS when a user interacts with an element.
#[derive(Debug, Clone)]
#[napi(object)]
pub struct EventPayload {
    /// Numeric element ID (matches the ID assigned in JS via createElement).
    pub element_id: f64,

    /// Event type string. The JS handler prop is `on` + this name capitalized:
    /// "click" → `onClick`, "mouseDown" → `onMouseDown`.
    /// e.g. "click", "mouseDown", "mouseEnter", "keyDown", "scroll", etc.
    pub event_type: String,

    // ── Mouse position ───────────────────────────────────────────────
    /// Mouse X position in window coordinates (pixels). Populated for mouse
    /// events and input `selectionDrag`.
    pub x: Option<f64>,
    /// Mouse Y position in window coordinates (pixels). Populated for mouse
    /// events and input `selectionDrag`.
    pub y: Option<f64>,

    // ── Mouse button ─────────────────────────────────────────────────
    /// Which mouse button: 0=left, 1=middle, 2=right.
    /// Populated for: mouseDown, mouseUp, click, mouseDownOutside, contextMenu.
    pub button: Option<u32>,

    /// Number of consecutive clicks (1=single, 2=double, 3=triple).
    /// Populated for: mouseDown, mouseUp, click.
    pub click_count: Option<u32>,

    /// Whether this is a right-click (convenience for click events).
    /// true when button==2 or ClickEvent::is_right_click().
    pub is_right_click: Option<bool>,

    /// Which mouse button is currently held during a mouseMove.
    /// Same encoding as `button`: 0=left, 1=middle, 2=right.
    /// Populated for: mouseMove.
    pub pressed_button: Option<u32>,

    // ── Keyboard ─────────────────────────────────────────────────────
    /// Key name, e.g. "a", "enter", "escape", "down", "left", "f1".
    /// Populated for: keyDown, keyUp.
    pub key: Option<String>,

    /// The character produced by the key press (e.g. "ß" for option-s).
    /// May differ from `key` when modifiers are active.
    /// Populated for: keyDown, keyUp.
    pub key_char: Option<String>,

    /// Layout-independent physical key in DOM `KeyboardEvent.code` spelling
    /// (e.g. "KeyS", "Digit1", "ArrowLeft"), unlike `key` which follows the
    /// layout. Absent for synthesized keystrokes and when the platform cannot
    /// report one.
    /// Populated for: keyDown, keyUp, windowKeyDown, windowKeyUp.
    pub code: Option<String>,

    /// Whether this is a key-repeat event (key held down).
    /// Populated for: keyDown.
    pub is_held: Option<bool>,

    /// Id of the GPUI key dispatch that produced this event. Every element
    /// `keyDown` and the trailing `windowKeyDown` of one keystroke share it, so
    /// JS can apply `preventDefault` / `stopPropagation` across them.
    /// Populated for: keyDown, keyUp, windowKeyDown, windowKeyUp.
    pub keystroke_id: Option<f64>,

    // ── Scroll ───────────────────────────────────────────────────────
    /// Scroll delta on the X axis (pixels or lines, see `precise`).
    /// Populated for: scroll.
    pub delta_x: Option<f64>,

    /// Scroll delta on the Y axis (pixels or lines, see `precise`).
    /// Populated for: scroll.
    pub delta_y: Option<f64>,

    /// true = pixel-precise (trackpad), false = line-based (mouse wheel).
    /// Populated for: scroll.
    pub precise: Option<bool>,

    /// Touch phase for scroll: "started", "moved", "ended".
    /// Populated for: scroll (trackpad gestures), pinch.
    pub touch_phase: Option<String>,

    // ── Pinch ────────────────────────────────────────────────────────
    /// Zoom delta of one pinch step: positive zooms in, negative zooms out
    /// (0.1 ≈ a 10% zoom-in). Accumulate it into a scale factor, like a
    /// browser wheel-zoom handler does.
    /// Populated for: pinch.
    pub zoom_delta: Option<f64>,

    // ── Hover ────────────────────────────────────────────────────────
    /// true = mouse entered element, false = mouse left element.
    /// Populated for: mouseEnter, mouseLeave.
    pub hovered: Option<bool>,

    // ── Custom element payloads ──────────────────────────────────────
    /// Element-defined string payload.
    /// Populated for: `<diff>` toggleFile (the file path), showMore (the
    /// hidden line count), and lineClick (the line text); `<markdown>`
    /// linkClick (the URL) and taskToggle (`"true"`/`"false"` — the marker's
    /// rendered state; pair with `start_index`/`end_index`); input
    /// selectionDrag (`"end"` on release); window-level
    /// `windowSelectionChange` (joined selected text, or absent when the
    /// selection is empty).
    pub value: Option<String>,

    /// Line number on the pre-change side. Populated for: `<diff>` lineClick.
    pub old_line: Option<f64>,

    /// Line number on the post-change side. Populated for: `<diff>` lineClick.
    pub new_line: Option<f64>,

    /// First visible logical index, a text selection's UTF-16 anchor, or the
    /// `<markdown>` taskToggle marker's source byte start.
    /// Populated for: visibleRange, selectionChange, selectionDrag, taskToggle.
    pub start_index: Option<f64>,

    /// Exclusive visible index, a text selection's UTF-16 head, or the
    /// `<markdown>` taskToggle marker's exclusive source byte end.
    /// Populated for: visibleRange, selectionChange, selectionDrag, taskToggle.
    pub end_index: Option<f64>,

    /// Border-box size of the element, in pixels. With `x` and `y`, its
    /// position in window coordinates. Populated for: layout.
    pub width: Option<f64>,
    pub height: Option<f64>,

    /// Scroll offset of the element, the pair `getScrollOffset` returns: 0 at
    /// the start and negative as the content moves. Populated for:
    /// scrollChange.
    pub scroll_x: Option<f64>,
    pub scroll_y: Option<f64>,

    /// Matches found by this element's `highlight` prop. Counted once per match
    /// even when it is split across several painted runs, and it counts every
    /// retained match, not only the ones currently on screen.
    /// Populated for: highlight.
    pub match_count: Option<f64>,

    /// Logical native motion target that reached completion.
    /// Populated for: motionComplete.
    pub motion_generation: Option<f64>,

    /// Absolute filesystem paths from a Finder / OS file drop.
    /// Populated for: fileDrop.
    pub paths: Option<Vec<String>>,

    /// Any JSON value, like the DOM's `CustomEvent.detail`. For elements added
    /// with `register_custom_element`, whose data fits no field above.
    pub detail: Option<serde_json::Value>,

    // ── Modifiers ────────────────────────────────────────────────────
    pub modifiers: Option<EventModifiers>,
}

impl Default for EventPayload {
    fn default() -> Self {
        Self {
            element_id: 0.0,
            event_type: String::new(),
            x: None,
            y: None,
            button: None,
            click_count: None,
            is_right_click: None,
            pressed_button: None,
            key: None,
            key_char: None,
            code: None,
            is_held: None,
            keystroke_id: None,
            delta_x: None,
            delta_y: None,
            precise: None,
            touch_phase: None,
            zoom_delta: None,
            hovered: None,
            value: None,
            old_line: None,
            new_line: None,
            start_index: None,
            end_index: None,
            width: None,
            height: None,
            scroll_x: None,
            scroll_y: None,
            match_count: None,
            motion_generation: None,
            paths: None,
            detail: None,
            modifiers: None,
        }
    }
}

#[derive(Debug, Clone)]
#[napi(object)]
pub struct EventModifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

impl Default for EventModifiers {
    fn default() -> Self {
        Self {
            shift: false,
            ctrl: false,
            alt: false,
            cmd: false,
        }
    }
}

/// One highlight wash painted in the last frame, with the boxes it drew.
///
/// The rects matter: a quad never lands in `getPaintedText()`, and a match that
/// soft-wraps must produce one box per visual row. Without the geometry the only
/// way to assert either is a screenshot.
#[derive(Debug, Clone)]
#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown"),
    derive(serde::Serialize)
)]
#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown"),
    serde(rename_all = "camelCase")
)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct HighlightMatch {
    /// Numeric id of the element that painted the run.
    pub element_id: f64,
    /// Index of the run within that element. 0 for a plain `<text>`.
    pub sub: f64,
    /// The full string of the run, so `text.slice(start, end)` is the match.
    pub text: String,
    /// UTF-16 code-unit offsets into `text`, the units JS strings use.
    pub start: f64,
    pub end: f64,
    pub active: bool,
    pub rects: Vec<HighlightRect>,
}

#[derive(Debug, Clone)]
#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown"),
    derive(serde::Serialize)
)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), napi(object))]
pub struct HighlightRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl From<crate::text::PaintedHighlight> for HighlightMatch {
    fn from(painted: crate::text::PaintedHighlight) -> Self {
        Self {
            element_id: painted.element_id as f64,
            sub: painted.sub as f64,
            text: painted.text.to_string(),
            start: painted.start as f64,
            end: painted.end as f64,
            active: painted.active,
            rects: painted
                .rects
                .into_iter()
                .map(|(x, y, width, height)| HighlightRect {
                    x: x as f64,
                    y: y as f64,
                    width: width as f64,
                    height: height as f64,
                })
                .collect(),
        }
    }
}

/// Convert GPUI Modifiers → our napi EventModifiers.
impl From<gpui::Modifiers> for EventModifiers {
    fn from(m: gpui::Modifiers) -> Self {
        Self {
            shift: m.shift,
            ctrl: m.control,
            alt: m.alt,
            cmd: m.platform, // platform = Cmd on macOS, Win on Windows
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_payload_defaults_are_inert() {
        let payload = EventPayload::default();
        assert_eq!(payload.element_id, 0.0);
        assert_eq!(payload.event_type, "");
        assert!(payload.x.is_none());
        assert!(payload.code.is_none());
        assert!(payload.detail.is_none());
        assert!(payload.modifiers.is_none());
        let modifiers = EventModifiers::default();
        assert!(!(modifiers.shift || modifiers.ctrl || modifiers.alt || modifiers.cmd));
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[test]
    fn emit_key_event_copies_keystroke_code() {
        let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = received.clone();
        let callback = Some(std::sync::Arc::new(move |payload: EventPayload| {
            sink.lock().unwrap().push(payload);
        }) as crate::renderer::EventCallback);

        let physical = gpui::Keystroke {
            key: "s".to_string(),
            key_char: Some("ß".to_string()),
            code: Some("KeyS".to_string()),
            ..Default::default()
        };
        crate::renderer::emit_key_event(&callback, 7, "keyDown", &physical, Some(false));

        let synthesized = gpui::Keystroke {
            key: "enter".to_string(),
            code: None,
            ..Default::default()
        };
        crate::renderer::emit_key_event(&callback, 7, "windowKeyDown", &synthesized, None);

        let payloads = received.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0].key.as_deref(), Some("s"));
        assert_eq!(payloads[0].key_char.as_deref(), Some("ß"));
        assert_eq!(payloads[0].code.as_deref(), Some("KeyS"));
        assert_eq!(payloads[1].key.as_deref(), Some("enter"));
        assert_eq!(payloads[1].code, None);
    }

    #[test]
    fn modifiers_convert_from_gpui() {
        let converted = EventModifiers::from(gpui::Modifiers {
            control: true,
            alt: true,
            ..Default::default()
        });
        assert!(converted.ctrl && converted.alt && !converted.shift && !converted.cmd);
    }

    #[test]
    fn highlight_matches_convert_from_painted_highlights() {
        let painted = crate::text::PaintedHighlight {
            element_id: 7,
            sub: 1,
            text: "needle".into(),
            start: 2,
            end: 5,
            active: true,
            rects: vec![(1.0, 2.0, 3.0, 4.0)],
        };
        let converted = HighlightMatch::from(painted);
        assert_eq!(converted.element_id, 7.0);
        assert_eq!(converted.sub, 1.0);
        assert_eq!(converted.text, "needle");
        assert_eq!((converted.start, converted.end), (2.0, 5.0));
        assert!(converted.active);
        let rect = &converted.rects[0];
        assert_eq!((rect.x, rect.y, rect.width, rect.height), (1.0, 2.0, 3.0, 4.0));
        assert_eq!(converted.rects.len(), 1);
    }
}
