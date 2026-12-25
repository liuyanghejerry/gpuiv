import type { ComponentInternalInstance } from "vue"
import type { EventPayload } from "@gpuiv/native"

export type DimensionValue = number | string

export interface MotionStyle {
  width?: number
  height?: number
  opacity?: number
  top?: number
  right?: number
  bottom?: number
  left?: number
  borderRadius?: number
  /** Color tracks interpolate in premultiplied sRGB. Null restores the base style. */
  backgroundColor?: string | null
  color?: string | null
  borderColor?: string | null
  /** An empty list clears shadows; missing layers fade to transparent. */
  boxShadow?: BoxShadow | BoxShadow[]
  /** Image filter list; matching lists interpolate natively on `<img>`. */
  filter?: string
}

export type MotionEase =
  | "linear"
  | "ease"
  | "easeIn"
  | "easeOut"
  | "easeInOut"
  | [number, number, number, number]

export interface MotionTransition {
  /** Duration in seconds. */
  duration?: number
  /** Delay in seconds. */
  delay?: number
  ease?: MotionEase
}

export interface MotionProps {
  initial?: MotionStyle | false
  animate: MotionStyle
  /** Target applied while this node is leaving `AnimatePresence`. */
  exit?: MotionStyle
  transition?: MotionTransition
}

export interface BoxShadow {
  offsetX: number
  offsetY: number
  blurRadius: number
  spreadRadius: number
  color: string
  /** Paint inside the rounded element bounds; omitted means a drop shadow. */
  inset?: boolean
}

/** One styled segment of a `<text runs={…}>` element. Attributes left unset
 *  fall back to the element's own `fontFamily` / `fontWeight` / `color`. */
export interface TextRun {
  text: string
  color?: string
  fontWeight?: string | number
  fontStyle?: "normal" | "italic"
  fontFamily?: string
  /** `true` paints a 1px line in the run colour; an object refines it. */
  underline?: boolean | { color?: string; thickness?: number; wavy?: boolean }
  strikethrough?: boolean | { color?: string; thickness?: number }
  backgroundColor?: string
}

/** CSS `outline`: a line outside the border box that takes no layout space. */
export interface Outline {
  width: number
  color: string
  /** Gap between the border box and the line. Negative draws it inside. */
  offset?: number
}

/** Post-layout translation and scale (`StyleDesc.transform`), matching GPUI's
 *  `ElementTransform` model. No rotation: quads and shadows only transform
 *  their bounds. Layout is untouched; paint, clipping and hit testing move
 *  together. */
export interface TransformStyle {
  /** Horizontal offset in pixels. Default 0. */
  translateX?: number
  /** Vertical offset in pixels. Default 0. */
  translateY?: number
  /** Horizontal scale factor. Default 1. */
  scaleX?: number
  /** Vertical scale factor. Default 1. */
  scaleY?: number
  /** Origin x as a fraction of element width (0 = left, 0.5 = center). Default 0. */
  originX?: number
  /** Origin y as a fraction of element height (0 = top, 0.5 = center). Default 0. */
  originY?: number
}

export interface LinearGradientStop {
  color: string
  /** Position along the gradient from 0 to 1. */
  position: number
}

export interface LinearGradientBackground {
  type: "linear-gradient"
  /** CSS angle in degrees. 0 points up and values increase clockwise. */
  angle: number
  stops: [LinearGradientStop, LinearGradientStop]
  colorSpace?: "srgb" | "oklab"
}

/** CSS cursor keywords gpuiv maps onto gpui's cursor styles. Unsupported
 *  keywords (`none`, `url(..)`, `wait`, `progress`, `help`, `cell`, `zoom-in`,
 *  `zoom-out`) log a one-time dev warning and are ignored. */
export type CursorStyle =
  | "auto"
  | "default"
  | "pointer"
  | "text"
  | "vertical-text"
  | "crosshair"
  | "grab"
  | "grabbing"
  | "move"
  | "all-scroll"
  | "context-menu"
  | "not-allowed"
  | "no-drop"
  | "alias"
  | "copy"
  | "col-resize"
  | "row-resize"
  | "ew-resize"
  | "ns-resize"
  | "nesw-resize"
  | "nwse-resize"
  | "n-resize"
  | "e-resize"
  | "s-resize"
  | "w-resize"
  | "ne-resize"
  | "nw-resize"
  | "se-resize"
  | "sw-resize"

/** Last painted box for a host element, in window pixels. */
export interface ElementBounds {
  x: number
  y: number
  width: number
  height: number
}

export interface StyleDesc {
  display?: string
  visibility?: string
  flexDirection?: string
  flexWrap?: string
  flexGrow?: number
  flexShrink?: number
  flexBasis?: number
  alignItems?: string
  alignSelf?: string
  alignContent?: string
  justifyContent?: string
  gap?: number
  rowGap?: number
  columnGap?: number
  gridTemplateColumns?: number
  gridTemplateRows?: number
  gridColumnMin?: "zero" | "min-content" | "max-content"
  gridRowMin?: "zero" | "min-content" | "max-content"

  width?: DimensionValue
  height?: DimensionValue
  /** Width divided by height; fills in whichever axis has no definite size. */
  aspectRatio?: number
  minWidth?: DimensionValue
  minHeight?: DimensionValue
  maxWidth?: DimensionValue
  maxHeight?: DimensionValue

  padding?: number
  paddingTop?: number
  paddingRight?: number
  paddingBottom?: number
  paddingLeft?: number

  margin?: number
  marginTop?: number
  marginRight?: number
  marginBottom?: number
  marginLeft?: number

  position?: string
  top?: number
  right?: number
  bottom?: number
  left?: number

  background?: string | LinearGradientBackground
  backgroundColor?: string
  color?: string
  opacity?: number
  /** Post-layout pan/zoom of a `div` or `text` subtree (translate, then scale). */
  transform?: TransformStyle
  /** CSS filter list. Currently consumed by `<img>`; other elements ignore it. */
  filter?: string

  borderWidth?: number
  borderTopWidth?: number
  borderRightWidth?: number
  borderBottomWidth?: number
  borderLeftWidth?: number
  borderColor?: string
  /** Applies to every side. */
  borderStyle?: "solid" | "dashed"
  borderRadius?: number
  borderTopLeftRadius?: number
  borderTopRightRadius?: number
  borderBottomLeftRadius?: number
  borderBottomRightRadius?: number
  /** One shadow or GPUI's ordered shadow stack; [] explicitly clears it. */
  boxShadow?: BoxShadow | BoxShadow[]
  outline?: Outline

  /** Styled segments for a `<text>` element — inline runs in one node.
   *  Replaces the element's string children when present. */
  runs?: TextRun[]

  fontSize?: number
  fontFamily?: string
  fontWeight?: string | number
  textAlign?: string
  lineHeight?: number
  whiteSpace?: "normal" | "nowrap"
  textOverflow?: "ellipsis" | "ellipsis-start"
  lineClamp?: number

  overflow?: string
  overflowX?: string
  overflowY?: string
  /** Colour of the scrollbar thumb. Setting it paints a native thumb over a
   *  container that scrolls (`overflow: "scroll"`) and over a
   *  `<virtual-list>`, on each axis that has more to show. The thumb follows
   *  the scroll offset in the frame it paints, and takes no pointer input. */
  scrollbarColor?: string
  /** Thickness of that thumb in px. Defaults to 6. */
  scrollbarWidth?: number

  cursor?: CursorStyle
  /** `"auto"` blocks hits behind this element. `"none"` never does. Unset blocks when the element paints a fill or is absolutely positioned. */
  pointerEvents?: "auto" | "none"

  /** "none" opts this element and its subtree out of text selection.
   *  Inherited like the CSS property, so a toolbar can disable it once. */
  userSelect?: "text" | "none" | "auto"
  /** Selection wash colour for this subtree. Defaults to the theme accent at 35%. */
  selectionColor?: string

  // Pseudo-selector styles — applied by GPUI natively (no JS round-trip).
  // Nesting is one level deep: a state style cannot contain another.
  hover?: StateStyleDesc
  active?: StateStyleDesc
  /** While focused after keyboard input (Tab), like CSS `:focus-visible`.
   *  A mouse press never shows it. Needs a focusable element. */
  focusVisible?: StateStyleDesc
  /** `false` keeps this focusable element at full opacity while another
   *  control has keyboard focus. Default dims it. Not inherited. */
  keyboardFocusDim?: boolean
}

/** One nested pseudo-selector state: `hover`, `active`, `focusVisible`.
 *  A state style cannot contain another state style. */
export type StateStyleDesc = Omit<
  StyleDesc,
  "hover" | "active" | "focusVisible" | "keyboardFocusDim"
>

// Element types supported by GPUIX
export type ElementType =
  | "div"
  | "text"
  | "img"
  | "svg"
  | "canvas"
  | "input"
  | "textarea"
  | "anchored"
  | "code"
  | "diff"
  | "markdown"
  | "virtual-list"

// ── Theme ────────────────────────────────────────────────────────────

/** Colours for one syntax capture class each. Every field is a CSS colour. */
export interface SyntaxTheme {
  comment?: string
  keyword?: string
  string?: string
  stringSpecial?: string
  escape?: string
  number?: string
  boolean?: string
  typeName?: string
  typeBuiltin?: string
  constructor?: string
  function?: string
  functionBuiltin?: string
  macroName?: string
  property?: string
  constant?: string
  variable?: string
  variableSpecial?: string
  parameter?: string
  operator?: string
  punctuation?: string
  tag?: string
  attribute?: string
  label?: string
  invalid?: string
}

/**
 * Every number that decides layout in the native text components.
 *
 * These live in the theme, not in Rust constants, so tuning a row height or a
 * heading scale is a re-render and needs no native rebuild.
 */
export interface GpuixMetrics {
  // Code blocks. Shared by <code> and the markdown fenced block.
  codeTextSize?: number
  codeLineHeight?: number
  codeGutterDigitWidth?: number
  codeGutterPaddingRight?: number
  codeGutterMinWidth?: number

  /**
   * The fenced-block card. `<code>` paints no card, so these are
   * markdown-only: style a `<code>` block with its own `style` prop instead.
   */
  mdCodePaddingX?: number
  mdCodePaddingY?: number
  mdCodeRadius?: number
  mdCodeHeaderPaddingY?: number
  mdCodeHeaderTextSize?: number

  // Diffs
  diffTextSize?: number
  diffLineHeight?: number
  diffFileHeaderHeight?: number
  diffHunkHeaderHeight?: number
  diffNoticeHeight?: number
  diffBodyBottomPad?: number
  diffGutterWidth?: number
  diffMarkerWidth?: number
  diffAccentBarWidth?: number
  diffRowPaddingX?: number

  // Markdown
  mdTextSize?: number
  mdLineHeight?: number
  mdBlockGap?: number
  /** `[h1, h2, h3, h4to6]`. A shorter array leaves the rest at their defaults. */
  mdHeadingSizes?: number[]
  mdHeadingLineHeights?: number[]
  mdTableCellPadding?: number
  mdTableMinColumnWidth?: number
  mdTableMinColumnContent?: number
  mdInlineCodeRadius?: number
}

/**
 * Theme tokens for the native text components. Every field is optional and
 * layers on top of the built-in dark theme (or light, via `appearance`).
 */
export interface GpuixTheme {
  appearance?: "dark" | "light"
  bg?: string
  border?: string
  text?: string
  textMuted?: string
  textFaint?: string
  textDim?: string
  accent?: string
  caret?: string
  codeText?: string
  codeWash?: string
  diffAdd?: string
  diffDel?: string
  diffHunkBg?: string
  fontSans?: string
  fontMono?: string
  /** Fallback families tried after `fontSans` for glyphs it lacks. Empty or
   *  absent keeps the platform's own cascade; set it to pin CJK/emoji
   *  coverage on Windows and Linux. */
  fontSansFallbacks?: string[]
  /** Fallback families tried after `fontMono`. */
  fontMonoFallbacks?: string[]
  syntax?: SyntaxTheme
  metrics?: GpuixMetrics
}

// ── Text search highlight ────────────────────────────────────────────

/** One `highlight` entry. Spread from `useTextSearch().props` or hand-written. */
export interface HighlightSpec {
  /**
   * Substring to match. Case-insensitive unless `caseSensitive` is set.
   *
   * A match never crosses a line, exactly like browser find. It DOES cross the
   * several host nodes the renderer makes for one interpolated line, so
   * `<text>Hello {name}!</text>` matches `Hello Tommy`.
   */
  query?: string
  caseSensitive?: boolean
  /** Only match when neither neighbour is alphanumeric or `_`. */
  wholeWord?: boolean
  /**
   * Explicit `[start, end)` pairs in UTF-16 code units, the units `indexOf` and
   * `RegExp.exec` return. They index the declaring subtree's text, with a
   * newline between lines.
   *
   * A pair that splits a surrogate pair is rejected, not snapped. Native text
   * (`<code>`, `<markdown>`, `<diff>`) is not part of that text; use `query`.
   */
  ranges?: Array<[number, number]>
  /** Any CSS colour. Defaults to the theme accent at 30% alpha. */
  color?: string
  /** Colour for the match at `activeIndex`. Defaults to accent at 65%. */
  activeColor?: string
  /** Index of the match to highlight differently, for a find-bar cursor. */
  activeIndex?: number
  /**
   * How many MATCHES come before this subtree in your document, so `activeIndex`
   * is compared against `matchIndexOffset + n` for the nth match here.
   *
   * It is a match count, not a row index. Rows hold different numbers of
   * matches, so a row index cannot stand in for it.
   *
   * Only needed for virtualized content: a `<virtual-list>` mounts a window of
   * its rows, so native can only number what that window contains. Sum
   * `findRanges` over the rows before `windowStart`. Defaults to 0.
   *
   * A negative or fractional value is refused and the whole spec is dropped,
   * because a bad offset silently marks the wrong match.
   */
  matchIndexOffset?: number
  /** Corner radius of the wash. Defaults to 2. */
  radius?: number
}

// ── Element props ────────────────────────────────────────────────────

export type AriaPropValue = string | number | boolean | undefined

// Props that are handled by the renderer directly (not forwarded as custom props).
export interface ElementProps {
  style?: StyleDesc | Record<string, unknown>
  children?: unknown
  /** Native titlebar drag surface. Use a separate spacer/title element;
   *  place buttons and inputs beside it, not inside it. No JS handler needed. */
  windowDragRegion?: boolean

  // ── Mouse events ───────────────────────────────────────────────
  /** Primary button only, like the DOM. Use `onAuxClick` for the others. */
  onClick?: (event: EventPayload) => void
  /** Non-primary click, like the DOM `auxclick`. `isRightClick` says which. */
  onAuxClick?: (event: EventPayload) => void
  onMouseDown?: (event: EventPayload) => void
  onMouseUp?: (event: EventPayload) => void
  onMouseEnter?: (event: EventPayload) => void
  onMouseLeave?: (event: EventPayload) => void
  onMouseMove?: (event: EventPayload) => void
  /** Fires when user clicks OUTSIDE this element. Use for "click outside to close". */
  onMouseDownOutside?: (event: EventPayload) => void
  /** The DOM `contextmenu` event: fires on right-button release, like macOS.
   *  Right-button presses still reach `onMouseDown` with `button: 2`. */
  onContextMenu?: (event: EventPayload) => void

  // ── File drop (Finder / OS paths) ───────────────────────────────
  /** Fires when the user drops files from Finder / the OS onto this element.
   *  `paths` carries absolute filesystem paths; drops with empty or
   *  non-Unicode paths never fire. Desktop only. */
  onFileDrop?: (event: EventPayload) => void

  // ── Image decoding ────────────────────────────────────────────
  /** `<img>` decoded successfully. `value` is JSON containing `src`,
   *  `generation`, `naturalWidth` and `naturalHeight` in decoded bitmap pixels
   *  (GPUI SVG rasterization uses 2x pixels). Fires once per source
   *  generation, including cached images; empty sources stay idle. */
  onLoad?: (event: EventPayload) => void
  /** `<img>` source could not be decoded. `value` is JSON containing `src`,
   *  `generation` and `error`. GPU upload errors remain GPUI diagnostics;
   *  invalid live-upload arguments throw synchronously instead. */
  onError?: (event: EventPayload) => void

  // ── Text search ────────────────────────────────────────────────────
  /**
   * Wash matches under this subtree. Scoped by tree position: the nearest
   * declaration wins and nested declarations are skipped by the resolver.
   * Usually spread from `useTextSearch().props`.
   */
  highlight?: HighlightSpec | null
  /** Fires after the build that resolved `highlight`, with `matchCount`. */
  onHighlight?: (event: EventPayload) => void
  /** A native `motion` track reached its current target. The payload's
   *  `motionGeneration` identifies the logical target that settled. */
  onMotionComplete?: (event: EventPayload) => void

  // ── Keyboard events (need focus: autoFocus, or a click on the element) ──
  /** Fires on the focused element, then on ancestors that declare it. */
  onKeyDown?: (event: KeyEvent) => void
  onKeyUp?: (event: KeyEvent) => void

  // ── Focus events ───────────────────────────────────────────────
  onFocus?: (event: EventPayload) => void
  onBlur?: (event: EventPayload) => void

  // ── Scroll events ──────────────────────────────────────────────
  onScroll?: (event: EventPayload) => void
  /** The scroll offset of an `overflow: "scroll"` element changed, however it
   *  moved: wheel, scrollbar drag, `scrollTo`, `scrollIntoView`, or content
   *  that shrank under the offset. `scrollX`/`scrollY` are the pair
   *  `getScrollOffset` returns; only movement after the first paint is
   *  reported. Not for `<virtual-list>` — use `onVisibleRange`. */
  onScrollChange?: (event: EventPayload) => void

  // ── Layout events ──────────────────────────────────────────────
  /** The element's border box, reported after the first paint that has the
   *  listener and again each time its size changes: `width` and `height`,
   *  plus `x` and `y` in window coordinates. Moving without resizing reports
   *  nothing; a hidden element is never painted, so it reports nothing until
   *  shown. `<div>` and `<text>` only. */
  onLayout?: (event: EventPayload) => void

  // ── Pinch (trackpad zoom, touchscreen pinch) ────────────────────
  /** One step of a pinch gesture. `zoomDelta` is the per-step zoom delta
   *  (0.1 ≈ +10%); accumulate it into a scale like a browser zoom handler.
   *  `touchPhase` brackets the gesture: "started" → "moved"* → "ended". */
  onPinch?: (event: EventPayload) => void

  // ── Text editor events ─────────────────────────────────────────
  /** Native single-line editor mode. Password changes display only; editing
   *  and event values retain the real buffer and UTF-16 selection offsets. */
  type?: "text" | "password"
  /** Native input/textarea placeholder ink; default #8f8f8f. */
  placeholderColor?: string
  onChange?: (event: EventPayload) => void
  /** `onInput` is an alias for `onChange` in Vue (`v-model` friendly). */
  onInput?: (event: EventPayload) => void
  /** Enter on `<input>`, or Enter on `<textarea>` when this listener is set. */
  onSubmit?: (event: EventPayload) => void
  /** Fires while a native input drag is active, even after the pointer leaves
   *  that input. Coordinates are window-space; start/end are UTF-16
   *  anchor/head offsets in the input where the drag began. */
  onSelectionDrag?: (event: EventPayload) => void

  // ── Native component events ─────────────────────────────────────
  onToggleFile?: (event: EventPayload) => void
  onShowMore?: (event: EventPayload) => void
  onLineClick?: (event: EventPayload) => void
  onLinkClick?: (event: EventPayload) => void
  /** A `<markdown>` task checkbox was clicked. `value` is `"true"`/`"false"`
   *  for the marker's rendered state; `startIndex`/`endIndex` are its source
   *  byte offsets, so the app can rewrite `[ ]`↔`[x]` in place. */
  onTaskToggle?: (event: EventPayload) => void
  onVisibleRange?: (event: EventPayload) => void

  // ── Markdown math ────────────────────────────────────────────────
  /** Pre-rendered display formulas for `<markdown>`, keyed by TeX source.
   *  Produce with `renderMathMap` from `@gpuiv/vue/math`; mapped `$$…$$`
   *  blocks paint as centered SVG images, everything else falls back to
   *  the literal TeX. */
  math?: Record<string, { src: string; width: number; height: number; depth?: number }>

  // ── Markdown diagrams ─────────────────────────────────────────────
  /** Pre-rendered mermaid diagrams for `<markdown>`, keyed by the fence's
   *  source with outer whitespace trimmed. GPUIV ships no diagram renderer
   *  (mermaid needs a real browser layout); produce entries app-side (a
   *  headless browser, a build step, a remote renderer) and mapped fences
   *  paint as images, everything else degrades to a labelled code card. */
  mermaid?: Record<string, { src: string }>

  // ── Focus props ────────────────────────────────────────────────
  /** Take keyboard focus when the element first mounts. Required for `<input>`:
   *  without it, or a click, the field never receives key events. */
  autoFocus?: boolean
  /** Native GPUI tab order. Use 0 for normal keyboard focus. */
  tabIndex?: number
  /**
   * AccessKit role, as an ARIA token (`"button"`, `"heading"`).
   * A node is in the accessibility tree only with both an id (always set)
   * and a role. `"none"` / `"presentation"` produce no node.
   */
  role?: string
  /** Accessible name. Maps to GPUI `aria_label`. */
  "aria-label"?: string
  /** Extra description announced after name, role, and value. */
  "aria-description"?: string
  /** Author id exposed as `AXIdentifier` / UIA AutomationId. */
  "aria-id"?: string
  "aria-expanded"?: boolean
  "aria-selected"?: boolean
  "aria-checked"?: boolean | "mixed"
  "aria-pressed"?: boolean | "mixed"
  "aria-valuenow"?: number
  "aria-valuemin"?: number
  "aria-valuemax"?: number
  "aria-orientation"?: "horizontal" | "vertical"
  /** String value reported to assistive technology. */
  "aria-valuetext"?: string
  /** Heading level, 1-based. */
  "aria-level"?: number
  /** Other ARIA attributes are forwarded; unsupported attributes are ignored. */
  [aria: `aria-${string}`]: AriaPropValue
  /** Stable locator id for automation. */
  testId?: string
  /** Internal native animation description used by motion components. */
  motion?: MotionProps
}

// ── Virtual list props ───────────────────────────────────────────────

type VirtualListShared = {
  /** No `hover` or `active`: gpui's `List` has no pressed or hovered style
   *  state. Put those on a wrapping `<div>` instead. */
  style?: Omit<StyleDesc, "hover" | "active"> | Record<string, unknown>
  children?: unknown
  alignment?: "top" | "bottom"
  followTail?: boolean
  overdraw?: number
  onVisibleRange?: (event: EventPayload) => void
  role?: string
  "aria-label"?: string
  "aria-description"?: string
  "aria-id"?: string
  "aria-expanded"?: boolean
  "aria-selected"?: boolean
  "aria-checked"?: boolean | "mixed"
  "aria-pressed"?: boolean | "mixed"
  "aria-valuenow"?: number
  "aria-valuemin"?: number
  "aria-valuemax"?: number
  "aria-orientation"?: "horizontal" | "vertical"
  "aria-valuetext"?: string
  "aria-level"?: number
  [aria: `aria-${string}`]: AriaPropValue
  testId?: string
}

/** A variable-height list that builds only rows near its viewport.
 * `estimatedItemHeight` is required with `itemCount`: windowed mode needs a
 * height hint for rows Vue has not mounted. Native ignores `itemCount` when
 * the estimate is missing, so the list stays on mounted children only. */
export type VirtualListProps =
  | (VirtualListShared & {
      estimatedItemHeight?: number
      itemCount?: never
      windowStart?: never
    })
  | (VirtualListShared & {
      itemCount: number
      estimatedItemHeight: number
      windowStart?: number
    })

// ── Host node type ───────────────────────────────────────────────────

/**
 * The "DOM node" of the GPUIX host — a lightweight JS handle whose real
 * element state lives in Rust's RetainedTree.
 *
 * `id` is null only for comment nodes (used as anchors by Vue) and the
 * container sentinel; those never reach Rust.
 */
export interface HostNode {
  id: number | null
  /** Element type ("div", "svg", ...) or "#text" / "#comment" / "#container". */
  type: string
  text: string
  props: Record<string, unknown>
  parent: HostNode | null
  children: HostNode[]
  /** Whether createElement has been sent to Rust for this node. */
  created: boolean
  /** Component whose patch registered this node's event handlers — the
   *  `parentComponent` patchProp receives. Kept so the deferred materialize()
   *  can still wrap handlers with the owning instance. */
  eventOwner?: ComponentInternalInstance | null
  /** Scroll this node's nearest overflow parent or `<virtual-list>` until it
   *  is visible. Present on element nodes; comment/container nodes lack it. */
  scrollIntoView?(): void
}

/** Byte order of packed live image pixels. Alpha is straight in both. */
export type ImagePixelFormat = "rgba" | "bgra"

export interface ImagePixelsOptions {
  /** Defaults to RGBA. BGRA matches GPUI's native image byte order. */
  format?: ImagePixelFormat
}

/** An `<img>` host ref. Live uploads bypass `src` and the JSON mutation
 *  protocol: bytes/pixels go straight to the GPU image. */
export interface ImgHostNode extends HostNode {
  type: "img"
  /** Decode encoded bytes (PNG, JPEG, WebP, GIF, SVG, BMP, TIFF, ICO, or
   *  Netpbm) onto this node. */
  setImage?(bytes: Uint8Array): void
  /** Paint packed straight-alpha RGBA or BGRA pixels onto this node. `width`/`height`
   *  are bitmap pixels, not the layout box — upload a 2x bitmap into a 1x box
   *  on retina. There is no density argument. The default format is RGBA. */
  setImagePixels?(
    width: number,
    height: number,
    pixels: Uint8Array,
    options?: ImagePixelsOptions
  ): void
}

/// Native renderer transport. The Vue host config sends one atomic batch per
/// commit. Implemented by the real napi GpuixRenderer and by TestRenderer
/// (which delegates to native TestGpuixRenderer for tests).
export interface NativeRenderer {
  /** Apply one commit. Returns every element id destroyed by the batch. */
  applyBatch(json: string): Array<number>

  // ── Focus API ──────────────────────────────────────────────────
  focusElement?(elementId: number): void
  blur?(): void
  /** Move focus to the next / previous GPUI tab stop — the primitives behind
   *  the Tab / Shift+Tab defaults. */
  focusNext?(): void
  focusPrevious?(): void
  /** Host id of the focused element, or null when nothing is focused. */
  getFocusedElementId?(): number | null
  /** Move focus to the next / previous tab stop inside a subtree, wrapping in
   *  that subtree only — the primitive behind modal focus traps. */
  focusNextWithin?(elementId: number): void
  focusPreviousWithin?(elementId: number): void
  /** Arm window-level key events belonging to `eventId`; disarm with
   *  `false, false`. Roots arm key-down always: the Tab and Escape defaults
   *  run on the window event. */
  setWindowKeyEvents?(keyDown: boolean, keyUp: boolean, eventId: number): void
  /** Arm or disarm the window close and reopen observers. Both emit on the
   *  same event id as the window key events. */
  setWindowObservers?(shouldClose: boolean, reopen: boolean, eventId: number): void
  /** Arm or disarm the window-level `selectionChange` event on its own
   *  event id. */
  setWindowSelectionChange?(enabled: boolean, eventId: number): void
  /** Close the window for real, past an armed `onWindowShouldClose` veto.
   *  Closing the last window quits the app. */
  closeWindow?(): void

  // ── Scroll API ─────────────────────────────────────────────────
  /** Set the scroll offset of a scrollable element (overflow: "scroll").
   *  x and y are negative pixel values (scroll down = more negative y). */
  scrollTo?(elementId: number, x: number, y: number): void
  /** Reveal an input's current caret line through its nearest scroll ancestor. */
  scrollInputCaretIntoView?(elementId: number): void
  /** Scroll a child into view by its index in the children list.
   *  `offsetInItem` is in pixels; a negative value anchors the viewport top
   *  above the item, resolved against measured row heights at layout time. */
  scrollToItem?(elementId: number, index: number, offsetInItem?: number): void
  /** Get the current scroll offset [x, y] or null if element is not scrollable. */
  getScrollOffset?(elementId: number): Array<number> | null
  /** The logical scroll anchor of a `<virtual-list>`:
   *  `[itemIndex, offsetInItemPx, viewportHeightPx]`, or null for anything
   *  else. `itemIndex == item count` is gpui's at-end sentinel. */
  getListScrollTop?(elementId: number): Array<number> | null
  /** Sticky-header geometry for one item of a `<virtual-list>`:
   *  `[anchorIndex, viewportX, viewportY, viewportWidth, viewportHeight]`,
   *  plus `[itemX, itemY, itemW, itemH]` (window pixels) when the item is at
   *  or below the scroll anchor and measured. Null when the element is not a
   *  mounted virtual list. */
  getVirtualListGeometry?(elementId: number, index: number): Array<number> | null

  // ── Selection API ──────────────────────────────────────────────
  /** The current text selection joined in document order, or null. */
  getSelectedText?(): string | null
  /** Drop the current selection. */
  clearSelection?(): void
  /** Last painted window-space bounds for an element. Pass `forceRender` when
   *  the read must include mutations that have not painted yet. */
  getElementBounds?(
    elementId: number,
    forceRender?: boolean
  ): { x: number; y: number; width: number; height: number } | null
  /** Ids of elements under a window point, topmost first, from the last painted
   *  frame. Clipping and `pointerEvents` are honored. */
  getElementsAt?(x: number, y: number, forceRender?: boolean): number[]
  /** Closest UTF-16 text offset for a window-space point in an input. */
  getInputTextOffset?(elementId: number, x: number, y: number): number
  /** `[elementId, utf16Offset]` for the closest painted input candidate. */
  getInputTextHit?(elementIds: number[], x: number, y: number): number[]

  // ── Canvas API ─────────────────────────────────────────────────
  /** Upload a full RGBA pixel buffer for a `<canvas>` element and repaint.
   *  `pixels.length` must be `width * height * 4`. Pixels never travel through
   *  `applyBatch` — they would be escaped and re-parsed as JSON. The optional
   *  `dirty` rect (`[x, y, w, h]` in buffer pixels) restricts the GPU upload
   *  to the tiles it intersects; omit it to replace the whole canvas. */
  uploadCanvasPixels?(
    elementId: number,
    width: number,
    height: number,
    pixels: Uint8Array,
    dirty?: [number, number, number, number],
  ): void
  /** Upload a `<canvas>` element's pixels straight from its 2D context core
   *  (Rust to Rust — no byte round-trip through JS) and repaint. The core
   *  materializes its pending display list and splices only the dirty region
   *  into the store's mirror, so the upload cost tracks the dirty area, not
   *  the canvas size; this is the path the `CanvasRenderingContext2D` facade
   *  flushes on. */
  uploadCanvasFromContext?(elementId: number, ctx: unknown): void
  /** Read back the last uploaded buffer as RGBA, or null if nothing uploaded. */
  readCanvasPixels?(elementId: number): Uint8Array | null
  /** The last uploaded buffer encoded as PNG bytes, or null if nothing
   *  uploaded. The `toDataURL` / `toBlob` export path. */
  canvasToPng?(elementId: number): Uint8Array | null

  // ── Pointer capture API ────────────────────────────────────────
  /** Arm pointer capture on the element from its next press on: mouse move
   *  and up keep targeting it after the pointer leaves its bounds. Releases
   *  on mouse up, when the element stops painting, or via
   *  `releasePointerCapture`. Elements listening for both `onMouseDown` and
   *  `onMouseMove` capture without this. */
  setPointerCapture?(elementId: number): void
  /** Release any active pointer capture now. */
  releasePointerCapture?(): void

  // ── Window API ─────────────────────────────────────────────────
  getWindowSize?(forceRender?: boolean): { width: number; height: number }
  /** Request a content-viewport size in logical pixels, excluding the titlebar.
   *  Dimensions must be positive and finite. The platform applies the request
   *  asynchronously and owns constraints; observe `getWindowSize` / `useWindowSize`
   *  for the resulting size. Targets this renderer's window. */
  resizeWindow?(width: number, height: number): void
  /** The window's frame on screen: logical points, origin at the main
   *  display's top-left, including the native titlebar where present
   *  (`getWindowSize` reports the content viewport). Note: the Windows
   *  platform window currently reports physical pixels — a GPUI platform
   *  divergence. Save it and pass it back as the `x`/`y` window options to
   *  restore the position on the next launch. */
  getWindowBounds?(): { x: number; y: number; width: number; height: number }
  getWindowInsets?(): NativeWindowInsets
  setWindowTitle?(title: string): void
  /** Scroll an element's nearest overflow parent or `<virtual-list>` until the
   *  element is visible. */
  scrollIntoView?(elementId: number): void
  /** Push encoded image bytes (PNG, JPEG, WebP, GIF, SVG, BMP, TIFF, ICO, or
   *  Netpbm) onto an `<img>` host node. */
  setImage?(elementId: number, bytes: Uint8Array): void
  /** Push packed straight-alpha RGBA (default) or BGRA pixels onto an `<img>` host node.
   *  `width`/`height` are bitmap pixels; the layout box comes from style. */
  setImagePixels?(
    elementId: number,
    width: number,
    height: number,
    pixels: Uint8Array,
    format?: ImagePixelFormat
  ): void
  /** Bring the window forward and focus it. Reveals a `show: false` window. */
  activateWindow?(): void
  setDebugFrameOverlay?(mode: DebugFrameOverlayMode): string
  getDebugFrameOverlay?(): string
  cycleDebugFrameOverlay?(): string
  resetDebugFrameOverlayStats?(): void
  getDebugFrameOverlayStats?(): DebugFrameOverlayStats

  /** Toggle the window between normal and fullscreen. */
  toggleFullscreen?(): void
  /** Whether the window is currently fullscreen. */
  isFullscreen?(): boolean
  /** Minimize the window to the taskbar / Dock. */
  minimizeWindow?(): void
  /** Toggle platform zoom / maximize-restore. Separate from fullscreen. */
  zoomWindow?(): void

  /** Hand a URL to the user's default browser / handler. */
  openUrl?(url: string): void

  /** Set the label on the macOS Dock icon badge, or clear it with `null`.
   *  A no-op on other platforms. Apps without a Dock icon (accessory
   *  activation policy) have nowhere to draw it. */
  setDockBadge?(label: string | null): void

  /** Replace the application menu bar at runtime (macOS only). `onAction`
   *  receives `(null, id)` when a JS item fires. A menu named "Window"
   *  receives the window list, exactly like the default bar. */
  setMenus?(
    menus: MenuBarMenu[],
    onAction: (error: Error | null, id: string) => void
  ): void

  // ── Clipboard ──────────────────────────────────────────────────
  /** Put a straight-alpha RGBA image on the clipboard as PNG. */
  writeClipboardImage?(data: Uint8Array, width: number, height: number): void
  /** Read an image from the clipboard as straight-alpha RGBA. Returns null
   *  when the clipboard holds no image. */
  readClipboardImage?(): ClipboardImage | null
  /** Put text on the clipboard. */
  writeClipboardText?(text: string): void
  /** Read text from the clipboard. Returns null when the clipboard holds
   *  no text. */
  readClipboardText?(): string | null

  // ── Fonts ──────────────────────────────────────────────────────
  /** Register a `.ttf`/`.otf` file with the text system. Call early — a
   *  family already typeset with fallback fonts stays cached. */
  loadFont?(path: string): void
  /** Register a font from raw `.ttf`/`.otf` bytes, like `loadFont` but for
   *  bundled or downloaded fonts. */
  loadFontBytes?(data: Uint8Array): void

  // ── File dialogs ───────────────────────────────────────────────
  /** Open the platform file-selection dialog. The callback receives
   *  `(error, outcome)`; `outcome.paths` is null when the user cancelled. */
  promptForPaths?(
    options: PathPromptOptions,
    callback: (error: Error | null, outcome: PathPromptOutcome) => void
  ): void
  /** Open the platform save dialog starting in `directory` (defaults to the
   *  working directory). The callback receives `(error, outcome)`;
   *  `outcome.path` is undefined when the user cancelled. */
  promptForNewPath?(
    directory: string | undefined | null,
    suggestedName: string | undefined | null,
    callback: (error: Error | null, outcome: NewPathPromptOutcome) => void
  ): void

  // ── System notifications ───────────────────────────────────────
  /** Set the app's process-wide identity and user-visible name. Call once,
   *  early: Windows attributes toasts to the AppUserModelID, and the OS
   *  presents `name` wherever it names the app. */
  setAppIdentity?(identifier: string, name: string): void
  /** Post a notification to the OS notification center. Returns the
   *  effective tag: the described one, or a generated tag when omitted.
   *  Same-tag notifications replace each other where the platform
   *  supports it. */
  showSystemNotification?(notification: SystemNotificationOptions): string
  /** Remove the delivered or pending notification with this tag.
   *  Best-effort: platforms that cannot retract a notification let it age
   *  out instead. */
  dismissSystemNotification?(tag: string): void
  /** Register the handler for notification activations — the body or an
   *  action button. Replaces any earlier handler. The callback receives
   *  `(null, response)`. */
  onSystemNotificationResponse?(
    callback: (error: Error | null, response: SystemNotificationResponse) => void
  ): void

  // ── Deep links ─────────────────────────────────────────────────
  /** Register the handler invoked when the platform asks the app to open
   *  one or more URLs — deep links and friends. Replaces any earlier
   *  handler and replays queued batches in order. Pass null to unregister;
   *  deliveries queue until the next registration. Process-wide. */
  onOpenUrls?(callback: ((error: Error | null, urls: string[]) => void) | null): void
  /** Register the app as the handler for a URL scheme (e.g. `"myapp"` for
   *  `myapp://` URLs). The callback receives `(null)` on success or the
   *  failure reason — macOS requires 12+, a bundle id, and an installed
   *  app; Windows registers per-user candidate keys (the default-protocol
   *  claim stays the user's confirmation), Linux installs a per-user
   *  desktop entry claimed through `xdg-mime`. */
  registerUrlScheme?(
    scheme: string,
    callback: (error: Error | null) => void
  ): void

  // ── Tray ──────────────────────────────────────────────────────
  /** Install the process tray (macOS status item, Windows notify icon).
   *  One tray per process: a second call replaces the first. `onClick`
   *  fires on a tray click. macOS and Windows; Linux reports unsupported. */
  setTray?(
    desc: {
      iconPath: string
      tooltip?: string | null
      template?: boolean | null
    },
    onClick: (() => void) | null,
    callback: (error: Error | null) => void
  ): void
  /** Replace the installed tray's popup menu. Null or an empty list removes
   *  it. `onAction` receives `(null, id)` for normal enabled items. */
  setTrayMenu?(
    items: TrayMenuItem[] | null,
    onAction: ((error: Error | null, id: string) => void) | null,
    callback: (error: Error | null) => void
  ): void
  /** Remove the tray installed by `setTray`. */
  clearTray?(callback: (error: Error | null) => void): void

  // ── Global shortcuts ──────────────────────────────────────────
  /** Arm a system-wide hotkey; the same accelerator replaces its earlier
   *  registration. `onTrigger` fires whenever the combination is pressed
   *  anywhere in the OS. Accelerators: `'+'`-separated modifiers (`ctrl`,
   *  `alt`/`option`, `shift`, `cmd`/`win`/`super`) then one key (`a`–`z`,
   *  `0`–`9`, `f1`–`f12`). macOS and Windows; Linux reports unsupported. */
  registerGlobalShortcut?(
    request: { accelerator: string },
    onTrigger: (() => void) | null,
    callback: (error: Error | null) => void
  ): void
  /** Remove a hotkey registered by `registerGlobalShortcut`. */
  unregisterGlobalShortcut?(
    accelerator: string,
    callback: (error: Error | null) => void
  ): void
}

/** One entry of a tray popup menu. A normal item needs a stable id and label;
 *  a separator has only `separator: true`. */
export interface TrayMenuItem {
  label?: string
  id?: string
  /** Gray the item out and suppress its action. */
  disabled?: boolean
  /** A horizontal rule instead of an actionable item. */
  separator?: boolean
}

/** One entry of a [`MenuBarMenu`]. Exactly one of `separator`, `submenu`, or
 *  (`id` | `system`) applies; `label` is the displayed title. */
export interface MenuItemSpec {
  label?: string
  /** Stable id delivered to the `setMenus` callback when the item fires. */
  id?: string
  /** A built-in behavior instead of a JS callback, so a replaced menu bar can
   *  keep Quit and friends. */
  system?:
    | "quit"
    | "hide"
    | "hideOthers"
    | "showAll"
    | "minimizeWindow"
    | "zoomWindow"
    | "closeWindow"
  /** Key equivalent, e.g. `"cmd-,"`; displayed in the menu. */
  keystroke?: string
  /** Show a checkmark beside the item. */
  checked?: boolean
  /** Gray the item out. */
  disabled?: boolean
  /** A horizontal rule instead of an entry. */
  separator?: boolean
  /** Nested menu; the item becomes a submenu root. */
  submenu?: MenuItemSpec[]
}

/** A top-level menu of the application menu bar, as described from JS. */
export interface MenuBarMenu {
  /** Displayed menu title. The first menu is the macOS application menu. */
  name: string
  items?: MenuItemSpec[]
  /** Gray the whole menu out. */
  disabled?: boolean
}

/** A button offered on a system notification. */
export interface SystemNotificationAction {
  /** Identifies the action in the response's `actionId` when pressed. */
  id: string
  /** The button's user-visible label. */
  label: string
}

/** A notification posted to the OS notification center. */
export interface SystemNotificationOptions {
  /** Stable identity: posting again with the same tag replaces the earlier
   *  notification where the platform supports it, and responses carry the
   *  tag back. Omit for an independent notification. */
  tag?: string
  /** The notification's headline. */
  title: string
  /** Additional text displayed below the title. */
  body?: string
  /** Action buttons; platforms without button support show the body alone. */
  actions?: SystemNotificationAction[]
}

/** The user's activation of a system notification. */
export interface SystemNotificationResponse {
  /** The `tag` of the activated notification. */
  tag: string
  /** The pressed action button's id; absent when the body itself was
   *  clicked. */
  actionId?: string | undefined
}

/** A clipboard image decoded to straight-alpha RGBA. */
export interface ClipboardImage {
  data: Uint8Array
  width: number
  height: number
}

/** Options for the platform file-selection dialog. */
export interface PathPromptOptions {
  /** Allow selecting files. */
  files: boolean
  /** Allow selecting directories. */
  directories: boolean
  /** Allow selecting more than one entry. */
  multiple: boolean
  /** Label for the confirm button, where the platform supports one. */
  prompt?: string | undefined
}

/** Outcome of a file-selection dialog. */
export interface PathPromptOutcome {
  /** Selected paths, or absent when the dialog was cancelled. */
  paths?: string[] | undefined
}

/** Options for the platform save dialog. */
export interface NewPathPromptOptions {
  /** Directory the dialog opens in. Defaults to the working directory. */
  directory?: string | undefined
  /** Name pre-filled in the save field. */
  suggestedName?: string | undefined
}

/** Outcome of a save dialog. */
export interface NewPathPromptOutcome {
  /** The chosen path, or absent when the dialog was cancelled. */
  path?: string | undefined
}

/** Commit-phase facade used only by the Vue host config. */
export interface MutationRenderer {
  createElement(id: number, elementType: string): void
  destroyElement(id: number): Array<number>
  appendChild(parentId: number, childId: number): void
  insertBefore(parentId: number, childId: number, beforeId: number): void
  setStyle(id: number, style: object): void
  setText(id: number, content: string): void
  setEventListener(id: number, eventType: string, hasHandler: boolean): void
  setRoot(id: number): void
  /** Window-wide keyboard focus dim. Enqueued once per root creation, so a
   *  remount without the option restores the default (true). */
  setKeyboardFocusDim(enabled: boolean): void
  setCustomProp(id: number, key: string, value: object | string | number | boolean | null): void
  flushMutations(): void
}

export type DebugFrameOverlayMode = "hidden" | "minimal" | "full"

export interface EdgeInsets {
  top: number
  right: number
  bottom: number
  left: number
}

export interface NativeWindowInsets {
  safeArea: EdgeInsets
  ime: EdgeInsets
  effective: EdgeInsets
}

export interface DebugFrameOverlayStats {
  currentMs?: number
  p90Ms?: number
  p99Ms?: number
  maxMs?: number
  frames: number
  samples: number
}

export type EventHandlerMap = Map<
  number,
  Map<string, (event: EventPayload) => void>
>

export interface ElementIdAllocator {
  nextElementId: number
}

/**
 * A `keyDown` / `keyUp` event. Element handlers and the window handler of one
 * keystroke share the flags, like one DOM event bubbling to `window`.
 */
export interface KeyEvent extends EventPayload {
  /** True after any handler of this keystroke called `preventDefault()`. */
  readonly defaultPrevented: boolean
  /** Cancel the default action, for example Tab moving focus. */
  preventDefault(): void
  /** Skip ancestor `onKeyDown` handlers and the window handler. The default
   *  action still runs, like the DOM. */
  stopPropagation(): void
}

/** Render-level key observers handed to createApp / createTestApp. */
export interface WindowKeyEventHandlers {
  onKeyDown?: (event: KeyEvent) => void
  onKeyUp?: (event: KeyEvent) => void
  /** Veto-and-observe window closing: while set, an OS close attempt (red
   *  button, ⌘W path) is cancelled and delivered here; call
   *  `renderer.closeWindow()` to close for real. */
  onWindowShouldClose?: (event: EventPayload) => void
  /** A Dock-icon relaunch of the running process (macOS). */
  onReopen?: (event: EventPayload) => void
  /** Window-level text selection. Fires when the selected ranges change;
   *  `value` is the joined selected text, omitted when the selection is
   *  empty. An unchanged frame does not fire. */
  onSelectionChange?: (event: EventPayload) => void
  /**
   * Tab and Shift+Tab move focus through `tabIndex` elements. Defaults to
   * true. Call `event.preventDefault()` in any `onKeyDown` to keep one Tab.
   */
  tabNavigation?: boolean
  /**
   * While a control has keyboard focus, every other focusable element dims.
   * Defaults to true. Set false to draw your own focus look with
   * `focusVisible`. Per element, use `style.keyboardFocusDim: false`.
   */
  keyboardFocusDim?: boolean
}

// One renderer root. Event handlers stay on this object so two live roots
// can both use id 1. Ids come from an allocator that lives with the
// NativeRenderer, so a remount on the same renderer cannot reuse them.
export interface Container {
  renderer: MutationRenderer
  ids: ElementIdAllocator
  eventHandlers: EventHandlerMap
  /** Render-level observer bound to the owning root; only sees events a live
   *  handler consumed. Replaced by each createApp call. */
  onEvent?: (event: EventPayload) => void
  /** Window-level key observers + the generation their native listeners
   *  belong to. A queued event from an old root cannot enter its
   *  replacement. */
  windowKeyEventHandlers: WindowKeyEventHandlers
  windowKeyEventId: number
  /** `render({ tabNavigation })` of the owning root; read at dispatch time. */
  tabNavigation?: boolean
  /** Separate generation for `selectionChange`; a queued event from an old
   *  root cannot enter its replacement either. */
  windowSelectionEventId: number
}
