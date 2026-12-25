/// GPUIX Vue TestRenderer — thin wrapper over the native TestGpuixRenderer.
///
/// All state lives in Rust's RetainedTree. All mutations go directly to
/// the native renderer via napi. Inspection methods (findByType, getAllText,
/// toJSON, etc.) query the Rust tree via napi — no JS-side shadow copy.
///
/// All event simulation goes through the native GPUI pipeline (coordinate-based
/// hit testing, GPUI dispatch, emit_event_full). The nativeSimulate* methods
/// flush the tree, dispatch through GPUI, drain events, and feed them into
/// the event registry via handleGpuixEvent.
///
/// Unlike React (sync commit), Vue updates flush on a microtask, so after an
/// event simulation call `await app.settle()` before asserting on the tree.

import { spawnSync } from "node:child_process"
import type { Component } from "vue"
import type { App } from "vue"
import { nextTick } from "vue"
import type { EventPayload, HighlightMatch, InputDecorationInfo, InputRunInfo, TestResourceStats as NativeTestResourceStats } from "@gpuiv/native"
import type {
  DebugFrameOverlayMode,
  DebugFrameOverlayStats,
  ElementBounds,
  HostNode,
  ImagePixelFormat,
  MenuBarMenu,
  NativeRenderer,
  NewPathPromptOutcome,
  PathPromptOptions,
  PathPromptOutcome,
  SystemNotificationOptions,
  SystemNotificationResponse,
  TrayMenuItem,
  WindowKeyEventHandlers,
} from "./types.js"
export type { ElementBounds }
import { createGpuivRendererHost } from "./reconciler/vue-renderer.js"
import {
  handleGpuixEvent,
  containerForRenderer,
  idAllocatorFor,
  nextWindowKeyEventId,
  nextWindowSelectionEventId,
} from "./reconciler/event-registry.js"
import { GPUIV_CONTEXT } from "./hooks/use-gpuix.js"

/** A notification recorded by the native test bridge, with optional fields
 *  resolved to their effective values. */
interface RecordedNotification {
  tag: string
  title: string
  body: string
  actions: { id: string; label: string }[]
}

interface NativeTestRendererApi extends NativeRenderer {
  flush(): void
  drainEvents(): EventPayload[]
  simulateKeystrokes(keystrokes: string): void
  focusElement(elementId: number): void
  simulateKeyDown(keystroke: string, isHeld?: boolean): void
  simulateKeyUp(keystroke: string): void
  simulateClick(x: number, y: number, button?: number, modifiers?: string): void
  simulateScrollWheel(
    x: number,
    y: number,
    deltaX: number,
    deltaY: number,
    modifiers?: string
  ): void
  simulatePinch(
    x: number,
    y: number,
    delta: number,
    phase?: string,
    modifiers?: string
  ): void
  simulateMouseMove(x: number, y: number, pressedButton?: number, modifiers?: string): void
  simulateMouseExit(x: number, y: number): void
  simulateMouseDown(x: number, y: number, button: number, modifiers?: string): void
  simulateMouseUp(x: number, y: number, button: number, modifiers?: string): void
  simulateFileDrop(x: number, y: number, paths: string[]): void
  getTreeJson(): string
  getA11yTree(): string
  getAutomationTree(): string
  getElementBounds(elementId: number): ElementBounds | null
  getPublishedElementBounds(elementId: number): ElementBounds | null
  getElementsAt(x: number, y: number): number[]
  getRetainedElementCount(): number
  getResourceStats(): NativeTestResourceStats
  captureEntityLeakBaseline(): void
  assertNoNewEntityLeaks(): void
  scrollIntoView(elementId: number): void
  setImage(elementId: number, bytes: Uint8Array): void
  loadFontBytes(bytes: Uint8Array): void
  setImagePixels(
    elementId: number,
    width: number,
    height: number,
    pixels: Uint8Array,
    format?: ImagePixelFormat
  ): void
  clockPause(): number
  clockSet(nowMs: number): number
  clockFastForward(deltaMs: number): number
  clockResume(): number
  advanceTime(milliseconds: number): void
  getRootId(): number | null
  getAllText(): string[]
  focusNext(): void
  focusPrevious(): void
  getFocusedElementId(): number | null
  focusNextWithin(elementId: number): void
  focusPreviousWithin(elementId: number): void
  setWindowKeyEvents(keyDown: boolean, keyUp: boolean, eventId: number): void
  setWindowObservers(shouldClose: boolean, reopen: boolean, eventId: number): void
  setWindowSelectionChange(enabled: boolean, eventId: number): void
  attemptWindowClose(): boolean
  simulateAppReopen(): void
  closeWindow(): void
  getWindowCloseCount(): number
  simulateMarkedText(
    elementId: number,
    text: string,
    selectedStart?: number,
    selectedEnd?: number
  ): void
  simulateImeCommit(elementId: number, text: string): void
  simulateImeCancel(elementId: number): void
  scrollTo(elementId: number, x: number, y: number): void
  scrollInputCaretIntoView(elementId: number): void
  scrollToItem(elementId: number, index: number, offsetInItem?: number): void
  getScrollOffset(elementId: number): number[] | null
  getListScrollTop(elementId: number): number[] | null
  getVirtualListGeometry(elementId: number, index: number): number[] | null
  setDebugFrameOverlay(mode: DebugFrameOverlayMode): string
  getDebugFrameOverlay(): string
  cycleDebugFrameOverlay(): string
  resetDebugFrameOverlayStats(): void
  getDebugFrameOverlayStats(): DebugFrameOverlayStats
  dragSelect(x1: number, y1: number, x2: number, y2: number): void
  getSelectedText(): string | null
  getPaintedText(): string[]
  getPaintedHighlights(): HighlightMatch[]
  getPaintedInputRuns(elementId: number): InputRunInfo[]
  getInputDecorations(elementId: number): InputDecorationInfo[]
  getInputTextPosition(elementId: number, offset: number): number[]
  getInputTextOffset(elementId: number, x: number, y: number): number
  getInputTextHit(elementIds: number[], x: number, y: number): number[]
  getSyntaxCacheStats(): number[]
  clearSelection(): void
  captureScreenshot(path: string): void
  openUrl(url: string): void
  getLastOpenedUrl(): string | null
  setMenus(
    menus: MenuBarMenu[],
    onAction: (error: Error | null, id: string) => void
  ): void
  getLastMenus(): { name: string; items: unknown[] }[] | null
  fireMenuAction(id: string): void
  writeClipboardImage(data: Uint8Array, width: number, height: number): void
  readClipboardImage(): { data: Uint8Array; width: number; height: number } | null
  writeClipboardText(text: string): void
  readClipboardText(): string | null
  promptForPaths(
    options: PathPromptOptions,
    callback: (error: Error | null, outcome: PathPromptOutcome) => void
  ): void
  promptForNewPath(
    directory: string | null,
    suggestedName: string | undefined,
    callback: (error: Error | null, outcome: NewPathPromptOutcome) => void
  ): void
  setNextPathPromptResponse(paths: string[] | null): void
  getLastPathPromptOptions(): PathPromptOptions | null
  setNextNewPathResponse(path: string | null): void
  getLastNewPathPrompt(): { directory: string; suggestedName: string | undefined } | null
}

interface NativeTestRendererConstructor {
  new (width?: number, height?: number): NativeTestRendererApi
}

// Real on macOS (Metal), Windows (DirectX) and Linux (Vulkan/wgpu) test-support
// builds; a throwing stub without test-support, so the class existing is not
// availability.
let NativeTestRenderer: NativeTestRendererConstructor | null = null
try {
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const native = require("@gpuiv/native") as {
    TestGpuixRenderer?: NativeTestRendererConstructor
    hasTestGpuixRenderer?: () => boolean
  }
  if (native.TestGpuixRenderer && (native.hasTestGpuixRenderer?.() ?? true)) {
    NativeTestRenderer = native.TestGpuixRenderer
  }
} catch {
  // Native module not available — native simulation methods will throw.
}

/** Whether the native TestGpuixRenderer is available (for conditional test registration). */
export const hasNativeTestRenderer = NativeTestRenderer != null

export const MAC_CPU_THROTTLES = ["utility", "background", "maintenance"] as const

export type MacCpuThrottle = (typeof MAC_CPU_THROTTLES)[number]

function isMacCpuThrottle(value: string): value is MacCpuThrottle {
  for (const clamp of MAC_CPU_THROTTLES) {
    if (clamp === value) return true
  }
  return false
}

export function readMacCpuThrottle(): MacCpuThrottle | null {
  const raw = (process.env.THROTTLE ?? "").trim().toLowerCase()
  if (!raw) return null
  if (!isMacCpuThrottle(raw)) {
    throw new Error(
      `THROTTLE=${raw} is invalid. Use utility, background, or maintenance.`,
    )
  }
  return raw
}

/** Re-exec under `taskpolicy -c`. Call from the process entry, not a vitest worker. */
export function applyMacCpuThrottleFromEnv(): MacCpuThrottle | null {
  const mode = readMacCpuThrottle()
  if (!mode) return null
  if (process.env.GPUIX_CPU_THROTTLE_APPLIED === mode) return mode
  if (process.platform !== "darwin") {
    throw new Error(`THROTTLE=${mode} needs macOS taskpolicy`)
  }
  if (process.argv.some((arg) => arg.includes("vitest/dist/workers"))) {
    throw new Error(
      `THROTTLE=${mode} must wrap the vitest process. Use examples/vitest.config.ts.`,
    )
  }
  console.log(`[throttle] taskpolicy -c ${mode}`)
  const result = spawnSync("taskpolicy", ["-c", mode, ...process.argv], {
    stdio: "inherit",
    env: { ...process.env, GPUIX_CPU_THROTTLE_APPLIED: mode },
  })
  process.exit(result.status ?? 1)
}

// ── Test element tree ────────────────────────────────────────────────

export interface TestElement {
  id: number
  type: string
  style: Record<string, unknown>
  text: string | null
  events: Set<string>
  children: number[]
  parentId: number | null
  customProps?: Record<string, unknown>
  testId?: string | null
}

/** GPUI `debug_a11y_tree_json` dump. Node keys are ephemeral (`a`, `b`, …). */
export interface A11yTreeNode {
  aria?: {
    role?: string
    label?: string
    description?: string
    value?: string
    author_id?: string
    expanded?: boolean
    selected?: boolean
    toggled?: "True" | "False" | "Mixed"
    numeric_value?: number
    min_numeric_value?: number
    max_numeric_value?: number
    orientation?: string
    level?: number
    on_action?: string[]
  }
}

export interface A11yTreeDump {
  root?: string
  nodes?: Record<string, A11yTreeNode>
}

// ── TestRenderer ─────────────────────────────────────────────────────

/** Offscreen window size for a test renderer. Defaults to 1280x800 in native. */
export interface TestRendererOptions {
  width?: number
  height?: number
}

export type TestWindowOptions = TestRendererOptions & WindowKeyEventHandlers

/** Live ownership counts. Interned styles and syntax documents are bounded
 * caches; other counts should return to the empty-root baseline after paint. */
export interface TestResourceStats extends NativeTestResourceStats {
  eventHandlerNodes: number
  eventHandlers: number
}

export class TestRenderer implements NativeRenderer {
  /** Native TestGpuixRenderer — all state lives here in Rust's RetainedTree. */
  private native: NativeTestRendererApi
  readonly applyBatch: NativeRenderer["applyBatch"]
  readonly focusNext: () => void
  readonly focusPrevious: () => void
  readonly getFocusedElementId: () => number | null
  readonly focusNextWithin: (elementId: number) => void
  readonly focusPreviousWithin: (elementId: number) => void
  readonly setWindowKeyEvents: (
    keyDown: boolean,
    keyUp: boolean,
    eventId: number
  ) => void
  readonly setWindowObservers: (
    shouldClose: boolean,
    reopen: boolean,
    eventId: number
  ) => void
  readonly setWindowSelectionChange: (enabled: boolean, eventId: number) => void

  constructor(options: TestWindowOptions = {}) {
    if (!NativeTestRenderer) {
      throw new Error(
        "Native TestGpuixRenderer not available. Build with test-support to run tests."
      )
    }
    this.native = new NativeTestRenderer(options.width, options.height)
    this.applyBatch = this.native.applyBatch.bind(this.native)
    this.focusNext = this.native.focusNext.bind(this.native)
    this.focusPrevious = this.native.focusPrevious.bind(this.native)
    this.getFocusedElementId = this.native.getFocusedElementId.bind(this.native)
    this.focusNextWithin = this.native.focusNextWithin.bind(this.native)
    this.focusPreviousWithin = this.native.focusPreviousWithin.bind(this.native)
    this.setWindowKeyEvents = this.native.setWindowKeyEvents.bind(this.native)
    this.setWindowObservers = this.native.setWindowObservers.bind(this.native)
    this.setWindowSelectionChange = this.native.setWindowSelectionChange.bind(this.native)
  }

  // ── Window close / reopen (veto bridge) ──────────────────────────

  /** Reveal an element in its nearest overflow parent or `<virtual-list>`.
   *  Flushes first so the element exists in Rust when the scroll resolves. */
  scrollIntoView(elementId: number): void {
    this.flush()
    this.native.scrollIntoView(elementId)
  }

  /** Push encoded image bytes onto an `<img>` node. Flushes around the call
   *  so the node exists in Rust and the frame paints the new bitmap. */
  setImage(elementId: number, bytes: Uint8Array): void {
    this.flush()
    this.native.setImage(elementId, bytes)
    this.flush()
  }

  /** Register a `.ttf`/`.otf` font from raw bytes so `fontFamily` can name the
   *  family it declares, then repaint. */
  loadFontBytes(bytes: Uint8Array): void {
    this.native.loadFontBytes(bytes)
    this.flush()
  }

  /** Push packed RGBA (default) or BGRA pixels onto an `<img>` node, flushing around it. */
  setImagePixels(
    elementId: number,
    width: number,
    height: number,
    pixels: Uint8Array,
    format?: ImagePixelFormat
  ): void {
    this.flush()
    this.native.setImagePixels(elementId, width, height, pixels, format)
    this.flush()
  }

  /** Simulate an OS close attempt. False means the attempt was vetoed and
   *  `onWindowShouldClose` fired; true means the window would have closed. */
  attemptWindowClose(): boolean {
    return this.native.attemptWindowClose()
  }

  /** Simulate a Dock-icon relaunch; fires `onReopen` while armed. */
  simulateAppReopen(): void {
    this.native.simulateAppReopen()
  }

  /** The confirmed close — assert with `getWindowCloseCount`. */
  closeWindow(): void {
    this.native.closeWindow()
  }

  getWindowCloseCount(): number {
    return this.native.getWindowCloseCount()
  }

  // ── IME composition (direct editor drive) ────────────────────────

  /** Drive `setMarkedText`: the platform call behind a candidate update.
   *  Emits compositionStart (first) then compositionUpdate. */
  simulateMarkedText(
    elementId: number,
    text: string,
    selectedStart?: number,
    selectedEnd?: number
  ): void {
    this.native.simulateMarkedText(elementId, text, selectedStart, selectedEnd)
  }

  /** Drive a composition commit: compositionEnd + change. */
  simulateImeCommit(elementId: number, text: string): void {
    this.native.simulateImeCommit(elementId, text)
  }

  /** Drive a composition cancel: the marked text is reverted and
   *  compositionEnd fires. */
  simulateImeCancel(elementId: number): void {
    this.native.simulateImeCancel(elementId)
  }

  // ── File dialogs (canned by the native test renderer) ───────────

  promptForPaths(
    options: PathPromptOptions,
    callback: (error: Error | null, outcome: PathPromptOutcome) => void
  ): void {
    this.native.promptForPaths(options, callback)
  }

  promptForNewPath(
    directory: string | null,
    suggestedName: string | undefined,
    callback: (error: Error | null, outcome: NewPathPromptOutcome) => void
  ): void {
    this.native.promptForNewPath(directory, suggestedName, callback)
  }

  /** Queue the next `promptForPaths` answer; `null` means cancelled. */
  setNextPathPromptResponse(paths: string[] | null): void {
    this.native.setNextPathPromptResponse(paths)
  }

  /** The options the last `promptForPaths` call received. */
  getLastPathPromptOptions(): PathPromptOptions | null {
    return this.native.getLastPathPromptOptions()
  }

  /** Queue the next `promptForNewPath` answer; `null` means cancelled. */
  setNextNewPathResponse(path: string | null): void {
    this.native.setNextNewPathResponse(path)
  }

  /** The request the last `promptForNewPath` call received. */
  getLastNewPathPrompt(): { directory: string; suggestedName: string | undefined } | null {
    return this.native.getLastNewPathPrompt()
  }

  // ── GPUI pipeline methods ───────────────────────────────────────

  /** Trigger the real GPUI rendering pipeline (GpuixView::render() →
   *  build_element() → apply_styles() → layout). */
  flush(): void {
    this.native.flush()
  }

  /** Drain events collected by the native GPUI event handlers. */
  drainEvents(): EventPayload[] {
    return this.native.drainEvents()
  }

  // ── Native end-to-end simulation ────────────────────────────────
  // These methods go through the full GPUI pipeline:
  //   native simulate → GPUI dispatch → hit test → event handler →
  //   emit_event_full → drainEvents → handleGpuixEvent → Vue handler

  /** Drain events from the native GPUI pipeline and feed them into the
   *  event registry, triggering Vue state updates. Vue updates apply on a
   *  microtask — await `app.settle()` (or `nextTick`) before asserting. */
  dispatchNativeEvents(): void {
    for (;;) {
      const events = this.native.drainEvents()
      if (events.length === 0) break
      for (const event of events) {
        handleGpuixEvent(event, this)
      }
    }
  }

  /** Send keystrokes to whatever currently holds focus.
   *
   *  Unlike `nativeSimulateKeystrokes`, this focuses nothing first, which is
   *  the only way to test that `autoFocus` (or a click) actually moved focus. */
  simulateKeystrokes(keystrokes: string): void {
    this.native.flush()
    this.native.simulateKeystrokes(keystrokes)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  nativeSimulateKeystrokes(elementId: number, keystrokes: string): void {
    this.native.flush()
    this.native.focusElement(elementId)
    this.native.simulateKeystrokes(keystrokes)
    this.dispatchNativeEvents()
  }

  /** Focus a host element by id (through its GPUI FocusHandle) and dispatch
   *  the resulting focus/blur events to the registry. */
  focusElement(elementId: number): void {
    this.native.focusElement(elementId)
    this.dispatchNativeEvents()
  }

  /** End-to-end: focus element → simulate a single key down through GPUI →
   *  dispatch resulting events to the registry. Unlike nativeSimulateKeystrokes,
   *  this dispatches ONLY a KeyDownEvent — no automatic KeyUpEvent follows. */
  nativeSimulateKeyDown(elementId: number, keystroke: string, isHeld?: boolean): void {
    this.native.flush()
    this.native.focusElement(elementId)
    this.native.simulateKeyDown(keystroke, isHeld)
    this.dispatchNativeEvents()
  }

  /** End-to-end: focus element → simulate a single key up through GPUI →
   *  dispatch resulting events to the registry. Pairs with nativeSimulateKeyDown. */
  nativeSimulateKeyUp(elementId: number, keystroke: string): void {
    this.native.flush()
    this.native.focusElement(elementId)
    this.native.simulateKeyUp(keystroke)
    this.dispatchNativeEvents()
  }

  /** End-to-end: simulate a click through GPUI hit testing →
   *  dispatch resulting events to the registry.
   *  @param button - 0=left (default), 1=middle, 2=right. Non-left fires
   *  `auxClick` on the element, not `click`.
   *  @param modifiers - held modifiers in `press()` syntax: "cmd", "cmd-shift". */
  nativeSimulateClick(
    x: number,
    y: number,
    button?: number,
    modifiers?: string
  ): void {
    this.native.flush()
    this.native.simulateClick(x, y, button, modifiers)
    this.dispatchNativeEvents()
    // Flush again after Rust ops (queued by Vue) have been applied by the
    // microtask batch flush — repaint the current tree before any screenshot.
    this.native.flush()
  }

  /** End-to-end: simulate scroll wheel through GPUI →
   *  dispatch resulting events to the registry. */
  nativeSimulateScrollWheel(
    x: number,
    y: number,
    deltaX: number,
    deltaY: number,
    modifiers?: string
  ): void {
    this.native.flush()
    this.native.simulateScrollWheel(x, y, deltaX, deltaY, modifiers)
    this.dispatchNativeEvents()
  }

  /** End-to-end: simulate one pinch step through GPUI → dispatch resulting
   *  events to the registry. `delta` is the zoom delta (0.1 ≈ +10%); `phase`
   *  defaults to "moved"; send "started"/"ended" to bracket a gesture. */
  nativeSimulatePinch(
    x: number,
    y: number,
    delta: number,
    phase?: string,
    modifiers?: string
  ): void {
    this.native.flush()
    this.native.simulatePinch(x, y, delta, phase, modifiers)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  /** End-to-end: Finder-style file drop through GPUI → `onFileDrop`.
   *  Dispatches FileDrop Entered then Submit at the given window coordinates. */
  nativeSimulateFileDrop(x: number, y: number, paths: string[]): void {
    this.native.flush()
    this.native.simulateFileDrop(x, y, paths)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  dispatchScrollWheel(
    x: number,
    y: number,
    deltaX: number,
    deltaY: number,
    modifiers?: string
  ): void {
    this.native.simulateScrollWheel(x, y, deltaX, deltaY, modifiers)
    this.dispatchNativeEvents()
  }

  /** End-to-end: simulate mouse move through GPUI →
   *  dispatch resulting events to the registry.
   *  @param pressedButton - optional button held during move (0=left, 1=middle, 2=right) for drag simulation */
  nativeSimulateMouseMove(
    x: number,
    y: number,
    pressedButton?: number,
    modifiers?: string
  ): void {
    this.native.flush()
    this.native.simulateMouseMove(x, y, pressedButton, modifiers)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  /** End-to-end: the pointer leaves the window at (x, y), the way the platform
   *  reports it, with no mouse move after the last position inside. */
  nativeSimulateMouseExit(x: number, y: number): void {
    this.native.flush()
    this.native.simulateMouseExit(x, y)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  /** End-to-end: simulate mouse down through GPUI hit testing →
   *  dispatch resulting events to the registry.
   *  @param button - 0=left (default), 1=middle, 2=right */
  nativeSimulateMouseDown(
    x: number,
    y: number,
    button?: number,
    modifiers?: string
  ): void {
    this.native.flush()
    this.native.simulateMouseDown(x, y, button ?? 0, modifiers)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  /** End-to-end: simulate mouse up through GPUI hit testing →
   *  dispatch resulting events to the registry.
   *  @param button - 0=left (default), 1=middle, 2=right */
  nativeSimulateMouseUp(
    x: number,
    y: number,
    button?: number,
    modifiers?: string
  ): void {
    this.native.flush()
    this.native.simulateMouseUp(x, y, button ?? 0, modifiers)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  // ── Tree inspection (queries Rust RetainedTree via napi) ────────

  /** Build a flat map of TestElements from the native tree JSON.
   *  One FFI call to get the full tree, then parse into TestElement objects. */
  private buildElementMap(): Map<number, TestElement> {
    const json = JSON.parse(this.native.getTreeJson())
    const map = new Map<number, TestElement>()
    const walk = (node: any, parentId: number | null) => {
      if (!node) return
      map.set(node.id, {
        id: node.id,
        type: node.type,
        style: node.style ?? {},
        text: node.text ?? null,
        events: new Set(node.events ?? []),
        children: (node.children ?? []).map((c: any) => c.id),
        parentId,
        ...(node.customProps ? { customProps: node.customProps } : {}),
        testId: node.testId ?? null,
      })
      for (const child of node.children ?? []) {
        walk(child, node.id)
      }
    }
    walk(json, null)
    return map
  }

  /** Get the root element. */
  getRoot(): TestElement | undefined {
    const rootId = this.native.getRootId()
    if (rootId == null) return undefined
    return this.buildElementMap().get(rootId)
  }

  /** Get an element by ID. */
  getElement(id: number): TestElement | undefined {
    return this.buildElementMap().get(id)
  }

  /** Find elements by type (e.g. "div", "text"). */
  findByType(type: string): TestElement[] {
    return [...this.buildElementMap().values()].filter((el) => el.type === type)
  }

  /** Find the first text element containing the given string. */
  findByText(text: string): TestElement | undefined {
    return [...this.buildElementMap().values()].find(
      (el) => el.text != null && el.text.includes(text)
    )
  }

  /** Find the first element with the given testId. */
  findByTestId(testId: string): TestElement | undefined {
    return [...this.buildElementMap().values()].find((el) => el.testId === testId)
  }

  /** Get all text content in the tree (depth-first). */
  getAllText(): string[] {
    return this.native.getAllText()
  }

  /** Print the tree structure for debugging. Only includes non-empty fields. */
  toJSON(): unknown {
    return JSON.parse(this.native.getTreeJson())
  }

  getAutomationTree(): string {
    return this.native.getAutomationTree()
  }

  /** GPUI accessibility dump from the last painted frame. */
  getA11yTree(): A11yTreeDump {
    return JSON.parse(this.native.getA11yTree()) as A11yTreeDump
  }

  getElementBounds(elementId: number): ElementBounds | null {
    return this.native.getElementBounds(elementId)
  }

  /** Bounds from the last published frame, with no new paint. This is what
   *  `getElementBounds` reads on a live Windows or Linux renderer. */
  getPublishedElementBounds(elementId: number): ElementBounds | null {
    return this.native.getPublishedElementBounds(elementId)
  }

  /** Ids of the elements under the window point, topmost first. */
  getElementsAt(x: number, y: number): number[] {
    return this.native.getElementsAt(x, y)
  }

  /** How many elements the retained tree holds, reachable from the root or
   *  not — the only way a test can prove a removal actually freed a node. */
  getRetainedElementCount(): number {
    return this.native.getRetainedElementCount()
  }

  /** Inspect native ownership and JS handlers without flushing or cleanup. */
  getResourceStats(): TestResourceStats {
    const handlers = containerForRenderer(this)?.eventHandlers
    return {
      ...this.native.getResourceStats(),
      eventHandlerNodes: handlers?.size ?? 0,
      eventHandlers: handlers ? [...handlers.values()].reduce((sum, node) => sum + node.size, 0) : 0,
    }
  }

  /** Capture before mounting the tested subtree on this renderer. */
  captureEntityLeakBaseline(): void {
    this.native.captureEntityLeakBaseline()
  }

  /** Check after empty frames release input handlers and deferred entities.
   * Set LEAK_BACKTRACE=1 before launch to include GPUI allocation traces. */
  assertNoNewEntityLeaks(): void {
    this.native.assertNoNewEntityLeaks()
  }

  clockPause(): number {
    return this.native.clockPause()
  }

  clockSet(nowMs: number): number {
    return this.native.clockSet(nowMs)
  }

  clockFastForward(deltaMs: number): number {
    return this.native.clockFastForward(deltaMs)
  }

  clockResume(): number {
    return this.native.clockResume()
  }

  /** Advance GPUI's test dispatcher and run due timers.
   *  This is not `clockFastForward`. That moves the motion clock only.
   *  Use this for caret blink, input drag autoscroll, and list edge scroll. */
  advanceTime(milliseconds: number): void {
    this.native.advanceTime(milliseconds)
    this.dispatchNativeEvents()
  }

  // ── Scroll API ──────────────────────────────────────────────────

  /** Set the scroll offset of a scrollable element (overflow: "scroll").
   *  x and y are negative pixel values (scroll down = more negative y).
   *  Call flush() internally to apply. */
  scrollTo(elementId: number, x: number, y: number): void {
    this.native.flush()
    this.native.scrollTo(elementId, x, y)
    // Flush again to re-render with the new offset
    this.native.flush()
  }

  /** Reveal an input's current caret line through its nearest scroll ancestor. */
  scrollInputCaretIntoView(elementId: number): void {
    this.native.flush()
    this.native.scrollInputCaretIntoView(elementId)
    this.native.flush()
  }

  /** Scroll a child into view by its index in the children list.
   *
   *  `offsetInItem` is in pixels. A negative value anchors the viewport top
   *  above the item, resolved against measured row heights at layout time, so
   *  a row stays pixel-stable while unmeasured rows are spliced in above it. */
  scrollToItem(elementId: number, index: number, offsetInItem?: number): void {
    this.native.flush()
    this.native.scrollToItem(elementId, index, offsetInItem)
    this.dispatchNativeEvents()
    this.native.flush()
  }

  /** Get the current scroll offset [x, y] or null if element is not scrollable. */
  getScrollOffset(elementId: number): [number, number] | null {
    this.native.flush()
    const result = this.native.getScrollOffset(elementId)
    if (!result) return null
    return [result[0], result[1]]
  }

  /** The logical scroll anchor of a `<virtual-list>`:
   *  `[itemIndex, offsetInItemPx, viewportHeightPx]`, or null for anything
   *  else. `itemIndex == item count` is gpui's at-end sentinel. Exact even
   *  while row heights are still estimates, because it is the anchor gpui
   *  itself scrolls by. */
  getListScrollTop(elementId: number): [number, number, number] | null {
    this.native.flush()
    const result = this.native.getListScrollTop(elementId)
    if (!result) return null
    return [result[0], result[1], result[2]]
  }

  /** Sticky-header geometry for a `<virtual-list>` item:
   *  `[anchorIndex, viewportX, viewportY, viewportWidth, viewportHeight]`,
   *  plus `[itemX, itemY, itemW, itemH]` when the item is at or below the
   *  scroll anchor and measured. Null when the element is not a mounted
   *  virtual list. */
  getVirtualListGeometry(elementId: number, index: number): number[] | null {
    this.native.flush()
    return this.native.getVirtualListGeometry(elementId, index)
  }

  // ── Canvas API ──────────────────────────────────────────────────

  /** Upload a full RGBA buffer for a `<canvas>` element and repaint. The
   *  native side validates the length and flushes the frame itself. The
   *  optional `dirty` rect (`[x, y, w, h]` in buffer pixels) restricts the
   *  GPU upload to the tiles it intersects. */
  uploadCanvasPixels(
    elementId: number,
    width: number,
    height: number,
    pixels: Uint8Array | Uint8ClampedArray,
    dirty?: [number, number, number, number],
  ): void {
    // ImageData.data is Uint8ClampedArray; native takes a plain Uint8Array.
    const bytes =
      pixels instanceof Uint8ClampedArray
        ? new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength)
        : pixels
    this.native.uploadCanvasPixels?.(elementId, width, height, bytes, dirty)
  }

  /** Upload a `<canvas>` element's pixels straight from its 2D context core
   *  (Rust to Rust) and repaint — the path the context facade flushes on.
   *  Only the core's pending dirty region crosses into the store. */
  uploadCanvasFromContext(elementId: number, ctx: unknown): void {
    this.native.uploadCanvasFromContext?.(elementId, ctx)
  }

  /** The last uploaded buffer as RGBA, or null before the first upload.
   *  A bridge round-trip, not a GPU readback. */
  readCanvasPixels(elementId: number): Uint8Array | null {
    return this.native.readCanvasPixels?.(elementId) ?? null
  }

  /** The last uploaded buffer as PNG bytes, or null before the first
   *  upload — same store the production renderer reads. */
  canvasToPng(elementId: number): Uint8Array | null {
    return this.native.canvasToPng?.(elementId) ?? null
  }

  toggleFullscreen(): void {
    this.native.toggleFullscreen?.()
  }

  isFullscreen(): boolean {
    return this.native.isFullscreen?.() ?? false
  }

  minimizeWindow(): void {
    this.native.minimizeWindow?.()
  }

  getMinimizeCalls(): number {
    return (this.native as { getMinimizeCalls?(): number }).getMinimizeCalls?.() ?? 0
  }

  zoomWindow(): void {
    this.native.zoomWindow?.()
  }

  resizeWindow(width: number, height: number): void {
    this.native.resizeWindow?.(width, height)
  }

  /** Last validated request; the offscreen bridge records resizing just as it
   *  records zoom. Live automation verifies actual viewport changes. */
  getLastWindowResize(): { width: number; height: number } | null {
    return (this.native as { getLastWindowResize?(): { width: number; height: number } | null }).getLastWindowResize?.() ?? null
  }

  setDockBadge(label: string | null): void {
    this.native.setDockBadge?.(label)
  }

  getDockBadge(): string | null {
    return (this.native as { getDockBadge?(): string | null }).getDockBadge?.() ?? null
  }

  getWindowSize(): { width: number; height: number } {
    return this.native.getWindowSize?.() ?? { width: 0, height: 0 }
  }

  getZoomCalls(): number {
    return (this.native as { getZoomCalls?(): number }).getZoomCalls?.() ?? 0
  }

  /** The test window's frame through the same `Window::bounds()` the
   *  production renderer reads. The visual test window opens offscreen at
   *  (-10000, -10000). */
  getWindowBounds(): { x: number; y: number; width: number; height: number } {
    return this.native.getWindowBounds?.() ?? { x: 0, y: 0, width: 0, height: 0 }
  }

  /** Hand a URL to the default handler. The test bridge records it; assert
   *  with `getLastOpenedUrl`. */
  openUrl(url: string): void {
    this.native.openUrl?.(url)
  }

  getLastOpenedUrl(): string | null {
    return this.native.getLastOpenedUrl?.() ?? null
  }

  /** Install the menu bar. The test bridge records it; assert with
   *  `getLastMenus` and drive clicks with `fireMenuAction`. */
  setMenus(menus: MenuBarMenu[], onAction: (error: Error | null, id: string) => void): void {
    this.native.setMenus?.(menus, onAction)
  }

  getLastMenus(): { name: string; items: unknown[] }[] | null {
    const native = this.native as { getLastMenus?(): { name: string; items: unknown[] }[] | null }
    return native.getLastMenus?.() ?? null
  }

  fireMenuAction(id: string): void {
    const native = this.native as { fireMenuAction?(id: string): void }
    native.fireMenuAction?.(id)
  }

  /** Set the app identity. The notification test bridge is a no-op until
   *  this ran, mirroring gpui's test platform. */
  setAppIdentity(identifier: string, name: string): void {
    this.native.setAppIdentity?.(identifier, name)
  }

  getAppIdentity(): { identifier: string; name: string } | null {
    const native = this.native as {
      getAppIdentity?(): { identifier: string; name: string } | null
    }
    return native.getAppIdentity?.() ?? null
  }

  /** Post a system notification. The test bridge records it; assert with
   *  `getShownSystemNotifications` / `getDeliveredSystemNotifications`. */
  showSystemNotification(notification: SystemNotificationOptions): string {
    return this.native.showSystemNotification?.(notification) ?? ""
  }

  /** Dismiss a recorded notification by tag. */
  dismissSystemNotification(tag: string): void {
    this.native.dismissSystemNotification?.(tag)
  }

  /** Arm the notification activation handler. */
  onSystemNotificationResponse(
    handler: (error: Error | null, response: SystemNotificationResponse) => void
  ): void {
    this.native.onSystemNotificationResponse?.(handler)
  }

  /** Deliver a notification activation to the armed handler, the way the OS
   *  would. */
  fireSystemNotificationResponse(tag: string, actionId: string | null): void {
    const native = this.native as {
      fireSystemNotificationResponse?(tag: string, actionId: string | null): void
    }
    native.fireSystemNotificationResponse?.(tag, actionId)
  }

  getShownSystemNotifications() {
    const native = this.native as {
      getShownSystemNotifications?(): RecordedNotification[]
    }
    return native.getShownSystemNotifications?.() ?? []
  }

  getDeliveredSystemNotifications() {
    const native = this.native as {
      getDeliveredSystemNotifications?(): RecordedNotification[]
    }
    return native.getDeliveredSystemNotifications?.() ?? []
  }

  getDismissedSystemNotifications(): string[] {
    const native = this.native as { getDismissedSystemNotifications?(): string[] }
    return native.getDismissedSystemNotifications?.() ?? []
  }

  /** Arm the deep link handler. The test bridge records it; drive URLs with
   *  `fireOpenUrls`. */
  onOpenUrls(handler: ((error: Error | null, urls: string[]) => void) | null): void {
    this.native.onOpenUrls?.(handler)
  }

  /** Register a URL scheme. The test bridge records the scheme and answers
   *  from the canned queue; an empty queue answers success. */
  registerUrlScheme(scheme: string, callback: (error: Error | null) => void): void {
    this.native.registerUrlScheme?.(scheme, callback)
  }

  /** Deliver opened URLs to the armed `onOpenUrls` handler, the way the OS
   *  would on a deep link. */
  fireOpenUrls(urls: string[]): void {
    const native = this.native as { fireOpenUrls?(urls: string[]): void }
    native.fireOpenUrls?.(urls)
  }

  getLastUrlScheme(): string | null {
    const native = this.native as { getLastUrlScheme?(): string | null }
    return native.getLastUrlScheme?.() ?? null
  }

  /** Queue the next answer for `registerUrlScheme`: the error message, or
   *  null for success. */
  setNextUrlSchemeError(error: string | null): void {
    const native = this.native as { setNextUrlSchemeError?(error: string | null): void }
    native.setNextUrlSchemeError?.(error)
  }

  /** Install the tray through the test bridge: records the descriptor and
   *  the click callback instead of touching the OS status area. */
  setTray(
    desc: { iconPath: string; tooltip?: string | null; template?: boolean | null },
    onClick: (() => void) | null,
    callback: (error: Error | null) => void
  ): void {
    this.native.setTray?.(desc, onClick, callback)
  }

  /** Replace the recorded tray menu through the test bridge. */
  setTrayMenu(
    items: TrayMenuItem[] | null,
    onAction: ((error: Error | null, id: string) => void) | null,
    callback: (error: Error | null) => void
  ): void {
    this.native.setTrayMenu?.(items, onAction, callback)
  }

  /** Remove the tray through the test bridge. */
  clearTray(callback: (error: Error | null) => void): void {
    this.native.clearTray?.(callback)
  }

  /** The descriptor of the live tray, if `setTray` ran (test bridge). */
  getTrayDesc(): { iconPath: string; tooltip?: string | null; template?: boolean | null } | null {
    const native = this.native as {
      getTrayDesc?(): { iconPath: string; tooltip?: string | null; template?: boolean | null } | null
    }
    return native.getTrayDesc?.() ?? null
  }

  /** The current tray menu, if one is installed (test bridge). */
  getTrayMenu(): TrayMenuItem[] | null {
    const native = this.native as { getTrayMenu?(): TrayMenuItem[] | null }
    return native.getTrayMenu?.() ?? null
  }

  /** Fire the recorded tray click callback, as the OS tray would. */
  simulateTrayClick(): void {
    const native = this.native as { simulateTrayClick?(): void }
    native.simulateTrayClick?.()
  }

  /** Fire a normal enabled item in the recorded tray menu. */
  simulateTrayMenuAction(id: string): void {
    const native = this.native as { simulateTrayMenuAction?(id: string): void }
    native.simulateTrayMenuAction?.(id)
  }

  /** Register a hotkey through the test bridge: validates via the real
   *  parser, records the trigger, answers from the canned queue. */
  registerGlobalShortcut(
    request: { accelerator: string },
    onTrigger: (() => void) | null,
    callback: (error: Error | null) => void
  ): void {
    this.native.registerGlobalShortcut?.(request, onTrigger, callback)
  }

  /** Unregister a hotkey through the test bridge. */
  unregisterGlobalShortcut(accelerator: string, callback: (error: Error | null) => void): void {
    this.native.unregisterGlobalShortcut?.(accelerator, callback)
  }

  /** Whether the test bridge currently holds this accelerator. */
  hasGlobalShortcut(accelerator: string): boolean {
    const native = this.native as { hasGlobalShortcut?(accelerator: string): boolean }
    return native.hasGlobalShortcut?.(accelerator) ?? false
  }

  /** Fire the recorded trigger, as the OS would. */
  fireGlobalShortcut(accelerator: string): void {
    const native = this.native as { fireGlobalShortcut?(accelerator: string): void }
    native.fireGlobalShortcut?.(accelerator)
  }

  /** Queue the next answer for `registerGlobalShortcut`: the error
   *  message, or null for success. */
  setNextHotkeyError(error: string | null): void {
    const native = this.native as { setNextHotkeyError?(error: string | null): void }
    native.setNextHotkeyError?.(error)
  }

  /** Put a straight-alpha RGBA image on the platform's in-memory test
   *  clipboard, mirroring the production encoder path. */
  writeClipboardImage(data: Uint8Array, width: number, height: number): void {
    this.native.writeClipboardImage?.(data, width, height)
  }

  /** Read an image from the test clipboard, decoded to RGBA — a real round
   *  trip through the `ClipboardEntry::Image` the platform stored. */
  readClipboardImage(): { data: Uint8Array; width: number; height: number } | null {
    return this.native.readClipboardImage?.() ?? null
  }

  /** Put text on the in-memory test clipboard. */
  writeClipboardText(text: string): void {
    this.native.writeClipboardText?.(text)
  }

  /** Read text from the test clipboard — a real round trip through the
   *  `ClipboardEntry::String` the platform stored. */
  readClipboardText(): string | null {
    return this.native.readClipboardText?.() ?? null
  }

  /** Bytes built into canvas tile images so far — the upload cost the GPU
   *  renderer pays. Test-renderer only; lets tests pin upload bytes to the
   *  dirty area instead of wall-clock time. */
  canvasUploadedBytes(): number {
    const native = this.native as { canvasUploadedBytes?(): number }
    return native.canvasUploadedBytes?.() ?? 0
  }

  // ── Pointer capture API ─────────────────────────────────────────

  /** Arm pointer capture on the element from its next press on: move and up
   *  keep targeting it after the pointer leaves its bounds. */
  setPointerCapture(elementId: number): void {
    this.native.setPointerCapture?.(elementId)
    this.native.flush()
    this.dispatchNativeEvents()
  }

  /** Release any active pointer capture now. */
  releasePointerCapture(): void {
    this.native.releasePointerCapture?.()
    this.native.flush()
    this.dispatchNativeEvents()
  }

  // ── Selection API ───────────────────────────────────────────────

  /** Drag-select from (x1,y1) to (x2,y2) and return the selected text.
   *
   *  Selection listeners are registered during **paint**, so the native helper
   *  flushes between every step. Calling simulateMouseDown/Move/Up by hand
   *  without those flushes selects nothing. */
  dragSelect(x1: number, y1: number, x2: number, y2: number): string | null {
    this.native.dragSelect(x1, y1, x2, y2)
    return this.native.getSelectedText()
  }

  /** The current selection joined in document order, or null. */
  getSelectedText(): string | null {
    return this.native.getSelectedText()
  }

  /** Every string painted in the last frame, in paint order.
   *
   *  `getAllText()` only sees `<text>` nodes in the retained tree. Native
   *  elements like `<code>` and `<diff>` paint their text inside GPUI, so this
   *  is the only way to assert on what they rendered. */
  getPaintedText(): string[] {
    return this.native.getPaintedText()
  }

  /** Every highlight wash painted in the last frame, in paint order. The only
   *  way to assert on `highlight` without a screenshot. */
  getPaintedHighlights(): HighlightMatch[] {
    return this.native.getPaintedHighlights()
  }

  /** The styled runs an `<input>`/`<textarea>` laid out in the last frame —
   *  the `spans` prop resolved to concrete text/style pairs. The only way to
   *  assert inline styling without a screenshot. */
  getPaintedInputRuns(elementId: number): InputRunInfo[] {
    return this.native.getPaintedInputRuns(elementId)
  }

  /** Where the `decorations` prop of an editor landed (pixel rects). */
  getInputDecorations(elementId: number): InputDecorationInfo[] {
    return this.native.getInputDecorations(elementId)
  }

  /** Window-space caret position `[x, y]` for a UTF-16 offset, or `[]`. */
  getInputTextPosition(elementId: number, offset: number): number[] {
    return this.native.getInputTextPosition(elementId, offset)
  }

  /** Closest UTF-16 offset for a window-space point, or -1. */
  getInputTextOffset(elementId: number, x: number, y: number): number {
    return this.native.getInputTextOffset(elementId, x, y)
  }

  getInputTextHit(elementIds: number[], x: number, y: number): number[] {
    return this.native.getInputTextHit(elementIds, x, y)
  }

  /** Syntax-cache counters as `[hits, misses, documents]`. */
  getSyntaxCacheStats(): [number, number, number] {
    const [hits, misses, documents] = this.native.getSyntaxCacheStats()
    return [hits, misses, documents]
  }

  clearSelection(): void {
    this.native.clearSelection()
    this.native.flush()
  }

  setDebugFrameOverlay(mode: DebugFrameOverlayMode): string {
    return this.native.setDebugFrameOverlay(mode)
  }

  getDebugFrameOverlay(): string {
    return this.native.getDebugFrameOverlay()
  }

  cycleDebugFrameOverlay(): string {
    return this.native.cycleDebugFrameOverlay()
  }

  resetDebugFrameOverlayStats(): void {
    this.native.resetDebugFrameOverlayStats()
  }

  getDebugFrameOverlayStats(): DebugFrameOverlayStats {
    return this.native.getDebugFrameOverlayStats()
  }

  /** Capture a screenshot of the current rendered UI and save as PNG.
   *  macOS only — requires Metal GPU rendering via VisualTestAppContext. */
  captureScreenshot(path: string): void {
    this.native.flush()
    this.native.captureScreenshot(path)
  }

  /** Whether the native GPUI test renderer is available. Always true. */
  get hasNative(): boolean {
    return true
  }
}

// ── Test app helper ─────────────────────────────────────────────────

export interface TestApp {
  app: App<HostNode>
  container: HostNode
  renderer: TestRenderer
  /**
   * Flush Vue's scheduler, apply pending mutations to Rust, and repaint.
   * Call after simulating input (Vue updates are microtask-based).
   */
  settle: () => Promise<void>
  /** Apply queued host-config mutations to the Rust tree WITHOUT repainting.
   *  settle() paints immediately; this split exists for tests that must act
   *  between the tree update and the next frame — e.g. a focus request that
   *  must land before the element's focus handle is painted into existence. */
  flushMutations: () => void
  unmount: () => void
}

/**
 * Create a test app for rendering Vue components on the native
 * TestGpuixRenderer. All mutations go to the real GPUI pipeline.
 *
 * Pass `width` / `height` to size the offscreen window. The 1280x800 default
 * is wide enough to keep a centered max-width column capped, so a layout test
 * that needs to observe re-wrapping must ask for a narrower window.
 */
export function createTestApp(
  rootComponent: Component,
  options: TestWindowOptions = {},
): TestApp {
  const renderer = new TestRenderer(options)
  // The allocator lives in the reload-proof registry state so a renderer
  // reused across createTestApp calls never restarts ids at 0.
  const windowKeyEventId = nextWindowKeyEventId(renderer)
  const windowSelectionEventId = nextWindowSelectionEventId(renderer)
  const gpuivHost = createGpuivRendererHost(
    renderer,
    idAllocatorFor(renderer),
    {
      onKeyDown: options.onKeyDown,
      onKeyUp: options.onKeyUp,
      onWindowShouldClose: options.onWindowShouldClose,
      onReopen: options.onReopen,
      onSelectionChange: options.onSelectionChange,
    },
    windowKeyEventId,
    windowSelectionEventId
  )
  // Key-down always on, like mountTree: the Tab and Escape defaults run on
  // the window event even without a render-level observer.
  renderer.setWindowKeyEvents(
    true,
    Boolean(options.onKeyUp),
    windowKeyEventId
  )
  renderer.setWindowObservers(
    Boolean(options.onWindowShouldClose),
    Boolean(options.onReopen),
    windowKeyEventId
  )
  renderer.setWindowSelectionChange(
    Boolean(options.onSelectionChange),
    windowSelectionEventId
  )
  containerForRenderer(renderer)!.tabNavigation = options.tabNavigation
  // Always sent, so a remount without the option restores the default.
  containerForRenderer(renderer)!.renderer.setKeyboardFocusDim(options.keyboardFocusDim !== false)
  const app = gpuivHost.vue.createApp(rootComponent)
  // App code only ever sees application commands — never the commit facade —
  // so provide the raw renderer.
  app.provide(GPUIV_CONTEXT, { renderer })
  app.mount(gpuivHost.container)
  // No Vue scheduler job runs for the initial mount — flush synchronously.
  gpuivHost.flushMutations()
  renderer.flush()

  return {
    app,
    container: gpuivHost.container,
    renderer,
    settle: async () => {
      await nextTick()
      gpuivHost.flushMutations()
      renderer.flush()
      // The flush can itself produce events — a `highlight` resolve reports
      // its match count during the build — so deliver them before the caller
      // asserts. Idempotent when the queue is empty.
      renderer.dispatchNativeEvents()
    },
    flushMutations: gpuivHost.flushMutations,
    unmount: () => {
      app.unmount()
      // Only the live root may turn its window listeners off.
      if (gpuivHost.detach()) {
        renderer.setWindowKeyEvents(false, false, windowKeyEventId)
        renderer.setWindowObservers(false, false, windowKeyEventId)
        renderer.setWindowSelectionChange(false, windowSelectionEventId)
      }
      renderer.flush()
    },
  }
}
