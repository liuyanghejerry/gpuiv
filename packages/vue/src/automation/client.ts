/// Playwright-like automation client for GPUIX.
///
/// In-process tests talk to TestRenderer through the same typed method catalog
/// as a live app on SSE stdin/stdout. Locators query the retained tree.

import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process"
import { mkdir, mkdtemp, rm } from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import {
  AutomationError,
  createSseDecoder,
  encodeSse,
  methods,
  parseResponse,
  parseWireMessage,
  PROTOCOL_VERSION,
  type AutomationRequest,
  type AutomationResponse,
  type AutomationServerEvent,
  type ComponentTreeNode,
  type ElementBounds,
  type MethodName,
  type ParamsOf,
  type ResultOf,
  type TreeNode,
} from "./protocol.js"

/** Extra addressing for one automation call. */
export interface AutomationCallContext {
  /** Window index in a multi-window process: 0 is the main window,
   *  `createWindow` windows follow in creation order. In-process backends
   *  drive one renderer and ignore it. */
  window?: number
}

export interface AutomationBackend {
  call<M extends MethodName>(
    method: M,
    params: ParamsOf<M>,
    context?: AutomationCallContext
  ): Promise<ResultOf<M>>
  close(): Promise<void>
}

abstract class ValidatedAutomationBackend implements AutomationBackend {
  private closed = false

  async call<M extends MethodName>(
    method: M,
    params: ParamsOf<M>,
    context?: AutomationCallContext
  ): Promise<ResultOf<M>> {
    if (this.closed) {
      throw new AutomationError("Closed", "Automation session is closed")
    }
    const parsedParams = methods[method].params.parse(params) as ParamsOf<M>
    const result = await this.request(method, parsedParams, context)
    return methods[method].result.parse(result) as ResultOf<M>
  }

  protected closeSession(): boolean {
    if (this.closed) return false
    this.closed = true
    return true
  }

  protected abstract request<M extends MethodName>(
    method: M,
    params: ParamsOf<M>,
    context?: AutomationCallContext
  ): unknown | Promise<unknown>

  abstract close(): Promise<void>
}

/** Component-state views for the automation protocol. Built with
 *  `createComponentInspector(app)`; optional on every backend. */
export interface ComponentInspector {
  /** The component tree, or null when Vue's internals are not walkable. */
  getComponentTree(): ComponentTreeNode[] | null
  /** The component that rendered this host element, or null. */
  getComponentState(elementId: number): ComponentTreeNode | null
}

export interface TestAutomationRenderer {  nativeSimulateClick(
    x: number,
    y: number,
    button?: number,
    modifiers?: string
  ): void
  nativeSimulateMouseDown(x: number, y: number, button?: number, modifiers?: string): void
  nativeSimulateMouseUp(x: number, y: number, button?: number, modifiers?: string): void
  nativeSimulateMouseMove(
    x: number,
    y: number,
    pressedButton?: number,
    modifiers?: string
  ): void
  nativeSimulateScrollWheel(
    x: number,
    y: number,
    deltaX: number,
    deltaY: number,
    modifiers?: string
  ): void
  nativeSimulatePinch(
    x: number,
    y: number,
    delta: number,
    phase?: string,
    modifiers?: string
  ): void
  simulateKeystrokes(keystrokes: string): void
  nativeSimulateKeystrokes(elementId: number, keystrokes: string): void
  nativeSimulateKeyDown(
    elementId: number,
    keystroke: string,
    isHeld?: boolean
  ): void
  nativeSimulateKeyUp(elementId: number, keystroke: string): void
  scrollTo(elementId: number, x: number, y: number): void
  scrollIntoView(elementId: number): void
  getScrollOffset(elementId: number): [number, number] | null
  getAllText(): string[]
  getPaintedText(): string[]
  getSelectedText(): string | null
  clearSelection(): void
  captureScreenshot(path: string): void
  getAutomationTree(forceRender?: boolean): string
  getElementBounds(elementId: number, forceRender?: boolean): ElementBounds | null
  getElementsAt?(x: number, y: number): number[]
  clockPause(): number
  clockSet(nowMs: number): number
  clockFastForward(deltaMs: number): number
  clockResume(): number
  focusElement?(elementId: number): void
  blur?(): void
}

type HandlerMap = {
  [M in MethodName]: (params: ParamsOf<M>) => ResultOf<M> | Promise<ResultOf<M>>
}

export class InProcessBackend extends ValidatedAutomationBackend {
  constructor(
    private readonly renderer: TestAutomationRenderer,
    private readonly settle?: () => Promise<void>,
    private components?: ComponentInspector
  ) {
    super()
  }

  /** Late-attach a component inspector. The live app calls this after the
   *  Vue tree mounts, which can be after the stdio server has started. */
  setComponentInspector(components: ComponentInspector): void {
    this.components = components
  }

  private requireComponents(): ComponentInspector {
    if (!this.components) {
      throw new AutomationError(
        "Unsupported",
        "this session has no component inspector (pass one to connectTest, or retry after the app mounts)"
      )
    }
    return this.components
  }

  protected request<M extends MethodName>(
    method: M,
    params: ParamsOf<M>,
    _context?: AutomationCallContext
  ): unknown | Promise<unknown> {
    return this.handlers[method](params as never)
  }

  async close(): Promise<void> {
    this.closeSession()
  }

  private readonly handlers: HandlerMap = {
    initialize: () => ({
      protocolVersion: PROTOCOL_VERSION,
      pid: process.pid,
      capabilities: ["input", "screenshot", "clock", "tree", "components"],
      window: { width: 800, height: 600 },
    }),
    cancel: () => ({ ok: true as const }),
    click: async (params) => {
      this.renderer.nativeSimulateClick(params.x, params.y, params.button, params.modifiers)
      await this.settle?.()
      return { ok: true as const }
    },
    mouseDown: async (params) => {
      this.renderer.nativeSimulateMouseDown(params.x, params.y, params.button, params.modifiers)
      await this.settle?.()
      return { ok: true as const }
    },
    mouseUp: async (params) => {
      this.renderer.nativeSimulateMouseUp(params.x, params.y, params.button, params.modifiers)
      await this.settle?.()
      return { ok: true as const }
    },
    mouseMove: async (params) => {
      this.renderer.nativeSimulateMouseMove(
        params.x,
        params.y,
        params.pressedButton,
        params.modifiers
      )
      await this.settle?.()
      return { ok: true as const }
    },
    scrollWheel: async (params) => {
      this.renderer.nativeSimulateScrollWheel(
        params.x,
        params.y,
        params.deltaX,
        params.deltaY,
        params.modifiers
      )
      await this.settle?.()
      return { ok: true as const }
    },
    pinch: async (params) => {
      this.renderer.nativeSimulatePinch(
        params.x,
        params.y,
        params.delta,
        params.phase,
        params.modifiers
      )
      await this.settle?.()
      return { ok: true as const }
    },
    keystrokes: async (params) => {
      if (params.elementId == null) {
        this.renderer.simulateKeystrokes(params.keys)
      } else {
        this.renderer.nativeSimulateKeystrokes(params.elementId, params.keys)
      }
      await this.settle?.()
      return { ok: true as const }
    },
    keyDown: async (params) => {
      this.renderer.nativeSimulateKeyDown(
        params.elementId ?? 0,
        params.key,
        params.isHeld
      )
      await this.settle?.()
      return { ok: true as const }
    },
    keyUp: async (params) => {
      this.renderer.nativeSimulateKeyUp(params.elementId ?? 0, params.key)
      await this.settle?.()
      return { ok: true as const }
    },
    focus: (params) => {
      this.renderer.focusElement?.(params.elementId)
      return { ok: true as const }
    },
    blur: () => {
      this.renderer.blur?.()
      return { ok: true as const }
    },
    scrollTo: (params) => {
      this.renderer.scrollTo(params.elementId, params.x, params.y)
      return { ok: true as const }
    },
    scrollIntoView: (params) => {
      this.renderer.scrollIntoView(params.elementId)
      return { ok: true as const }
    },
    getScrollOffset: (params) => ({
      offset: this.renderer.getScrollOffset(params.elementId),
    }),
    getTree: () => {
      const raw = JSON.parse(this.renderer.getAutomationTree(true)) as unknown
      return { tree: raw === null ? null : (raw as TreeNode) }
    },
    getComponentTree: () => ({
      components: this.requireComponents().getComponentTree(),
    }),
    getComponentState: (params) => ({
      component: this.requireComponents().getComponentState(params.elementId),
    }),
    getPaintedText: () => ({ text: this.renderer.getPaintedText() }),
    getAllText: () => ({ text: this.renderer.getAllText() }),
    getBounds: (params) => {
      return { bounds: this.renderer.getElementBounds(params.elementId, true) ?? null }
    },
    getSelectedText: () => ({ text: this.renderer.getSelectedText() }),
    clearSelection: () => {
      this.renderer.clearSelection()
      return { ok: true as const }
    },
    screenshot: (params) => {
      this.renderer.captureScreenshot(params.path)
      return { path: params.path }
    },
    clockPause: () => ({ nowMs: this.renderer.clockPause() }),
    clockSet: (params) => ({ nowMs: this.renderer.clockSet(params.nowMs) }),
    clockFastForward: (params) => ({
      nowMs: this.renderer.clockFastForward(params.deltaMs),
    }),
    clockResume: () => ({ nowMs: this.renderer.clockResume() }),
  }
}

class PendingAutomationResponse {
  readonly promise: Promise<AutomationResponse>
  readonly resolve: (response: AutomationResponse) => void
  readonly reject: (error: unknown) => void

  constructor() {
    let resolveResponse!: (response: AutomationResponse) => void
    let rejectResponse!: (error: unknown) => void
    this.promise = new Promise<AutomationResponse>((resolve, reject) => {
      resolveResponse = resolve
      rejectResponse = reject
    })
    this.resolve = resolveResponse
    this.reject = rejectResponse
  }
}

export class SseBackend extends ValidatedAutomationBackend {
  private nextId = 1
  private readonly pending = new Map<number, PendingAutomationResponse>()

  constructor(
    private readonly write: (chunk: string) => void,
    feed: (listener: (chunk: string) => void) => void,
    private readonly onClose?: () => Promise<void>
  ) {
    super()
    const decoder = createSseDecoder((message) => {
      if ("method" in message) return
      if ("event" in message) return
      const waiter = this.pending.get(message.id)
      if (!waiter) return
      this.pending.delete(message.id)
      waiter.resolve(message)
    })
    feed((chunk) => decoder.feed(chunk))
  }

  protected async request<M extends MethodName>(
    method: M,
    params: ParamsOf<M>,
    context?: AutomationCallContext
  ): Promise<unknown> {
    const id = this.nextId++
    const request = {
      id,
      method,
      params,
      ...(context?.window === undefined ? {} : { window: context.window }),
    } as AutomationRequest
    const pending = new PendingAutomationResponse()
    this.pending.set(id, pending)
    try {
      this.write(encodeSse(request))
    } catch (error) {
      this.pending.delete(id)
      pending.reject(error)
    }

    const response = await pending.promise
    if ("error" in response) {
      throw new AutomationError(
        response.error.code,
        response.error.message,
        response.error.data
      )
    }
    return response.result
  }

  async close(): Promise<void> {
    if (!this.closeSession()) return
    for (const [id, waiter] of this.pending) {
      waiter.reject(new AutomationError("Closed", `Request ${id} cancelled`))
    }
    this.pending.clear()
    await this.onClose?.()
  }
}

function toKeystrokes(text: string): string {
  return [...text]
    .map((ch) => {
      if (ch === " ") return "space"
      if (ch === "\n") return "enter"
      if (ch === "\t") return "tab"
      return ch
    })
    .join(" ")
}

interface Selector {
  testId?: string
  text?: string
  type?: string
  parent?: Selector
}

function matches(node: TreeNode, selector: Selector): boolean {
  if (selector.testId != null && node.testId !== selector.testId) return false
  if (selector.type != null && node.type !== selector.type) return false
  if (selector.text != null && !(node.text ?? "").includes(selector.text)) {
    return false
  }
  return true
}

function collect(node: TreeNode | null, selector: Selector): TreeNode[] {
  if (!node) return []
  const roots = selector.parent
    ? collect(node, selector.parent)
    : [node]
  const found: TreeNode[] = []
  // Overlapping parent matches walk a shared subtree once: without the visit
  // set, a nested parent selector lists descendants twice and `element()`
  // reports a false ambiguity. Depth-first order is preserved.
  const visited = new Set<number>()
  const walk = (current: TreeNode) => {
    if (visited.has(current.id)) return
    visited.add(current.id)
    if (matches(current, selector)) found.push(current)
    for (const child of current.children ?? []) walk(child)
  }
  for (const root of roots) {
    if (selector.parent) {
      for (const child of root.children ?? []) walk(child)
    } else {
      walk(root)
    }
  }
  return found
}

/** A window-space point, or a locator resolved to the centre of its bounds. */
export type PointTarget = { x: number; y: number } | Locator

export interface MouseOptions {
  /** 0 = left (default), 1 = middle, 2 = right. */
  button?: number
  /** Held modifiers in `press()` syntax: `"cmd"`, `"cmd-shift"`, `"alt"`. */
  modifiers?: string
}

export interface DragOptions extends MouseOptions {
  /**
   * Move events sent between the press and the release. Default 8.
   *
   * One jump would test nothing that matters: snapping, live previews and
   * per-move commits only appear when the pointer actually travels.
   */
  steps?: number
  /** Pixels from the source centre where the press lands. */
  offset?: { x: number; y: number }
}

/** Phase of a simulated pinch step. A gesture is "started", several "moved",
 *  then "ended" (or "cancelled"). */
export type PinchPhase = "started" | "moved" | "ended" | "cancelled"

export interface PinchOptions {
  phase?: PinchPhase
  /** Held modifiers in `press()` syntax: `"cmd"`, `"cmd-shift"`, `"alt"`. */
  modifiers?: string
}

function centerOf(bounds: ElementBounds): { x: number; y: number } {
  return { x: bounds.x + bounds.width / 2, y: bounds.y + bounds.height / 2 }
}

function collectText(node: TreeNode): string {
  let text = node.text ?? ""
  for (const child of node.children ?? []) text += collectText(child)
  return text
}

export class Locator {
  constructor(
    private readonly app: App,
    private readonly selector: Selector
  ) {}

  getByTestId(testId: string): Locator {
    return new Locator(this.app, { testId, parent: this.selector })
  }

  getByText(text: string): Locator {
    return new Locator(this.app, { text, parent: this.selector })
  }

  getByType(type: string): Locator {
    return new Locator(this.app, { type, parent: this.selector })
  }

  async all(): Promise<TreeNode[]> {
    const { tree } = await this.app.call("getTree", {})
    return collect(tree, this.selector)
  }

  async count(): Promise<number> {
    return (await this.all()).length
  }

  async element(): Promise<TreeNode> {
    const found = await this.all()
    if (found.length === 0) {
      throw new AutomationError("NotFound", "Locator did not match any element")
    }
    if (found.length > 1) {
      throw new AutomationError(
        "Ambiguous",
        `Locator matched ${found.length} elements`
      )
    }
    return found[0]
  }

  async bounds(): Promise<ElementBounds> {
    const node = await this.element()
    if (node.bounds) return node.bounds
    const { bounds } = await this.app.call("getBounds", { elementId: node.id })
    if (!bounds) {
      throw new AutomationError("NotFound", "Element has no painted bounds")
    }
    return bounds
  }

  /** The centre of the last painted bounds, in window coordinates. */
  async center(): Promise<{ x: number; y: number }> {
    return centerOf(await this.bounds())
  }

  async click(options: MouseOptions = {}): Promise<void> {
    const point = await this.center()
    await this.app.call("click", { ...point, ...options })
  }

  /** Move the pointer to the centre, so hover styles and tooltips fire. */
  async hover(options: MouseOptions = {}): Promise<void> {
    await this.app.mouse.move(await this.center(), options)
  }

  /** Send one wheel event over the centre of this element. */
  async wheel(deltaX: number, deltaY: number, options: MouseOptions = {}): Promise<void> {
    await this.app.mouse.wheel(await this.center(), deltaX, deltaY, options)
  }

  /** Reveal this element through its nearest scroll parent, without requiring
   *  painted bounds before the scroll. */
  async scrollIntoView(): Promise<void> {
    const node = await this.element()
    await this.app.call("scrollIntoView", { elementId: node.id })
  }

  /** Send one pinch step over the centre of this element. Send a "started"
   *  step, several plain steps, then an "ended" step for a full gesture. */
  async pinch(delta: number, options: PinchOptions = {}): Promise<void> {
    await this.app.mouse.pinch(await this.center(), delta, options)
  }

  /** Press on this element, travel to `target`, release there. */
  async dragTo(target: PointTarget, options: DragOptions = {}): Promise<void> {
    await this.app.mouse.drag(this, target, options)
  }

  /** Press on this element and release `dx`/`dy` pixels away. */
  async dragBy(dx: number, dy: number, options: DragOptions = {}): Promise<void> {
    const start = await this.center()
    const offset = options.offset ?? { x: 0, y: 0 }
    await this.app.mouse.drag(
      this,
      { x: start.x + offset.x + dx, y: start.y + offset.y + dy },
      options
    )
  }

  async fill(text: string): Promise<void> {
    const node = await this.element()
    const selectAll = process.platform === "darwin" ? "cmd-a" : "ctrl-a"
    const replacement = text.length === 0 ? "backspace" : toKeystrokes(text)
    await this.app.call("keystrokes", {
      elementId: node.id,
      keys: `${selectAll} ${replacement}`,
    })
  }

  async press(key: string): Promise<void> {
    const node = await this.element()
    await this.app.call("keystrokes", {
      elementId: node.id,
      keys: key,
    })
  }

  /**
   * Own text plus every descendant's, concatenated in document order, like
   * DOM `textContent`. `<text>{value}</text>` puts the string on a child node,
   * so reading only `node.text` returned an empty string for every wrapper.
   */
  async textContent(): Promise<string> {
    return collectText(await this.element())
  }

  async waitFor(options: { timeoutMs?: number } = {}): Promise<TreeNode> {
    const timeoutMs = options.timeoutMs ?? 5000
    const started = Date.now()
    for (;;) {
      const found = await this.all()
      if (found.length === 1) return found[0]
      if (Date.now() - started >= timeoutMs) {
        throw new AutomationError(
          found.length === 0 ? "Timeout" : "Ambiguous",
          `waitFor timed out after ${timeoutMs}ms`
        )
      }
      await new Promise((resolve) => setTimeout(resolve, 16))
    }
  }
}

export class App {
  readonly clock: {
    pause: () => Promise<number>
    set: (nowMs: number) => Promise<number>
    fastForward: (deltaMs: number) => Promise<number>
    resume: () => Promise<number>
  }

  /** Component-state views. Requires a session opened with an inspector. */
  readonly components: {
    tree: () => Promise<ComponentTreeNode[] | null>
    state: (elementId: number) => Promise<ComponentTreeNode | null>
  }

  /**
   * Raw pointer input in window coordinates. Prefer a locator when the target
   * is an element; use this for empty space, marquee selection, and gestures
   * that end outside every hitbox.
   */
  readonly mouse: {
    move: (target: PointTarget, options?: MouseOptions & { pressedButton?: number }) => Promise<void>
    down: (target: PointTarget, options?: MouseOptions) => Promise<void>
    up: (target: PointTarget, options?: MouseOptions) => Promise<void>
    click: (target: PointTarget, options?: MouseOptions) => Promise<void>
    wheel: (
      target: PointTarget,
      deltaX: number,
      deltaY: number,
      options?: MouseOptions
    ) => Promise<void>
    pinch: (
      target: PointTarget,
      delta: number,
      options?: PinchOptions
    ) => Promise<void>
    drag: (from: PointTarget, to: PointTarget, options?: DragOptions) => Promise<void>
  }

  constructor(
    private readonly backend: AutomationBackend,
    private readonly windowIndex = 0
  ) {
    this.clock = {
      pause: async () => (await this.call("clockPause", {})).nowMs,
      set: async (nowMs) => (await this.call("clockSet", { nowMs })).nowMs,
      fastForward: async (deltaMs) =>
        (await this.call("clockFastForward", { deltaMs })).nowMs,
      resume: async () => (await this.call("clockResume", {})).nowMs,
    }
    this.components = {
      tree: async () => (await this.call("getComponentTree", {})).components,
      state: async (elementId) =>
        (await this.call("getComponentState", { elementId })).component,
    }
    this.mouse = {
      move: async (target, options = {}) => {
        const point = await this.resolvePoint(target)
        await this.call("mouseMove", {
          ...point,
          pressedButton: options.pressedButton,
          modifiers: options.modifiers,
        })
      },
      down: async (target, options = {}) => {
        const point = await this.resolvePoint(target)
        await this.call("mouseDown", { ...point, ...options })
      },
      up: async (target, options = {}) => {
        const point = await this.resolvePoint(target)
        await this.call("mouseUp", { ...point, ...options })
      },
      click: async (target, options = {}) => {
        const point = await this.resolvePoint(target)
        await this.call("click", { ...point, ...options })
      },
      wheel: async (target, deltaX, deltaY, options = {}) => {
        const point = await this.resolvePoint(target)
        await this.call("scrollWheel", {
          ...point,
          deltaX,
          deltaY,
          modifiers: options.modifiers,
        })
      },
      pinch: async (target, delta, options = {}) => {
        const point = await this.resolvePoint(target)
        await this.call("pinch", {
          ...point,
          delta,
          phase: options.phase,
          modifiers: options.modifiers,
        })
      },
      drag: async (from, to, options = {}) => {
        const offset = options.offset ?? { x: 0, y: 0 }
        const origin = await this.resolvePoint(from)
        const start = { x: origin.x + offset.x, y: origin.y + offset.y }
        // Resolve the destination before the press. A locator target can move
        // under a live preview, and the caller means where it is now.
        const end = await this.resolvePoint(to)
        const button = options.button ?? 0
        const modifiers = options.modifiers
        const steps = Math.max(1, Math.floor(options.steps ?? 8))

        await this.call("mouseMove", { ...start, modifiers })
        await this.call("mouseDown", { ...start, button, modifiers })
        for (let step = 1; step <= steps; step += 1) {
          const t = step / steps
          await this.call("mouseMove", {
            x: start.x + (end.x - start.x) * t,
            y: start.y + (end.y - start.y) * t,
            pressedButton: button,
            modifiers,
          })
        }
        await this.call("mouseUp", { ...end, button, modifiers })
      },
    }
  }

  private async resolvePoint(target: PointTarget): Promise<{ x: number; y: number }> {
    return target instanceof Locator ? target.center() : target
  }

  /** A view of another window in the same process. Window 0 is the main
   *  window; `createWindow` windows follow in creation order. Every locator
   *  created on the returned view addresses that window's tree. */
  window(index: number): App {
    if (!Number.isInteger(index) || index < 0) {
      throw new AutomationError("Protocol", "window index must be a non-negative integer")
    }
    return new App(this.backend, index)
  }

  call<M extends MethodName>(
    method: M,
    params: ParamsOf<M>
  ): Promise<ResultOf<M>> {
    return this.backend.call(method, params, { window: this.windowIndex })
  }

  getByTestId(testId: string): Locator {
    return new Locator(this, { testId })
  }

  getByText(text: string): Locator {
    return new Locator(this, { text })
  }

  getByType(type: string): Locator {
    return new Locator(this, { type })
  }

  async screenshot(options: { path: string }): Promise<string> {
    const { path: saved } = await this.call("screenshot", { path: options.path })
    return saved
  }

  async captureFrames(
    dir: string,
    timesMs: readonly number[]
  ): Promise<string[]> {
    await mkdir(dir, { recursive: true })
    await this.clock.pause()
    const paths: string[] = []
    for (const nowMs of timesMs) {
      await this.clock.set(nowMs)
      const file = path.join(dir, `t${nowMs}.png`)
      await this.screenshot({ path: file })
      paths.push(file)
    }
    return paths
  }

  /** Record a video on the paused clock. Every frame is a screenshot taken at
   *  an exact timestamp, so the result is smooth at any `fps` no matter how
   *  long a frame takes to render. */
  async recordVideo(options: { path: string; fps?: number }): Promise<VideoRecording> {
    const fps = options.fps ?? 60
    if (!Number.isFinite(fps) || fps <= 0) {
      throw new AutomationError("Protocol", `fps must be positive and finite, got ${fps}`)
    }
    const framesDir = await mkdtemp(path.join(os.tmpdir(), "gpuiv-video-"))
    const startMs = await this.clock.pause()
    const recording = new VideoRecording({
      app: this,
      path: options.path,
      fps,
      startMs,
      framesDir,
    })
    await recording.frame()
    return recording
  }

  async close(): Promise<void> {
    await this.backend.close()
  }
}

/** A video in progress. Created by `app.recordVideo()`. */
export class VideoRecording {
  readonly path: string
  readonly fps: number
  private frames = 0
  private stopped = false
  private readonly app: App
  private readonly startMs: number
  private readonly framesDir: string

  constructor(options: {
    app: App
    path: string
    fps: number
    startMs: number
    framesDir: string
  }) {
    this.app = options.app
    this.path = options.path
    this.fps = options.fps
    this.startMs = options.startMs
    this.framesDir = options.framesDir
  }

  /** Clock time of the next frame, in ms. */
  get nowMs(): number {
    return this.startMs + (this.frames * 1000) / this.fps
  }

  /** Set the clock to the next frame time and capture it. */
  async frame(): Promise<void> {
    if (this.stopped) {
      throw new AutomationError("Closed", "Video recording already stopped")
    }
    await this.app.clock.set(this.nowMs)
    const name = `frame-${String(this.frames).padStart(6, "0")}.png`
    await this.app.screenshot({ path: path.join(this.framesDir, name) })
    this.frames += 1
  }

  /** Record `ms` of video, one frame per `1000 / fps` ms of clock time. */
  async wait(ms: number): Promise<void> {
    const count = Math.round((ms * this.fps) / 1000)
    for (let index = 0; index < count; index += 1) await this.frame()
  }

  /** Encode the frames with ffmpeg, delete them, and resume the clock. */
  async stop(): Promise<string> {
    if (this.stopped) return this.path
    this.stopped = true
    try {
      await mkdir(path.dirname(path.resolve(this.path)), { recursive: true })
      const extension = path.extname(this.path).toLowerCase()
      const codec =
        extension === ".webm"
          ? ["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", "20"]
          : extension === ".gif"
            ? []
            : ["-c:v", "libx264", "-crf", "14", "-pix_fmt", "yuv420p",
               "-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2"]
      const args = [
        "-y", "-v", "error",
        "-framerate", String(this.fps),
        "-i", path.join(this.framesDir, "frame-%06d.png"),
        ...codec,
        this.path,
      ]
      await new Promise<void>((resolve, reject) => {
        const child = spawn("ffmpeg", args, { stdio: ["ignore", "ignore", "pipe"] })
        let stderr = ""
        child.stderr.on("data", (chunk: Buffer) => {
          stderr += chunk.toString("utf8")
        })
        child.on("error", (error) => {
          reject(
            new AutomationError(
              "Unsupported",
              `recordVideo needs ffmpeg on PATH: ${error.message}`
            )
          )
        })
        child.on("close", (code) => {
          if (code === 0) resolve()
          else reject(new AutomationError("Protocol", `ffmpeg exited with ${code}: ${stderr}`))
        })
      })
    } finally {
      await rm(this.framesDir, { recursive: true, force: true })
      await this.app.clock.resume()
    }
    return this.path
  }
}

export interface LiveAutomationRenderer {
  simulateClick(x: number, y: number, button?: number, modifiers?: string): void
  simulateMouseDown(x: number, y: number, button?: number, modifiers?: string): void
  simulateMouseUp(x: number, y: number, button?: number, modifiers?: string): void
  simulateMouseMove(
    x: number,
    y: number,
    pressedButton?: number,
    modifiers?: string
  ): void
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
  simulateKeystrokes?(keystrokes: string): void
  simulateKeyDown?(keystroke: string, isHeld?: boolean): void
  simulateKeyUp?(keystroke: string): void
  tick?(): void
  focusElement(elementId: number): void
  blur(): void
  scrollTo(elementId: number, x: number, y: number): void
  scrollIntoView(elementId: number): void
  getScrollOffset(elementId: number): number[] | null
  getAllText(): string[]
  getPaintedText(): string[]
  getSelectedText(): string | null
  clearSelection(): void
  captureScreenshot(path: string): void
  getAutomationTree(forceRender?: boolean): string
  getElementBounds(elementId: number, forceRender?: boolean): ElementBounds | null
  clockPause(): number
  clockSet(nowMs: number): number
  clockFastForward(deltaMs: number): number
  clockResume(): number
}

export function liveRendererAsTest(
  renderer: LiveAutomationRenderer
): TestAutomationRenderer {
  const afterInput = (): void => {
    renderer.tick?.()
  }
  return {
    nativeSimulateClick(x, y, button, modifiers) {
      renderer.simulateClick(x, y, button, modifiers)
      afterInput()
    },
    nativeSimulateMouseDown(x, y, button, modifiers) {
      renderer.simulateMouseDown(x, y, button, modifiers)
      afterInput()
    },
    nativeSimulateMouseUp(x, y, button, modifiers) {
      renderer.simulateMouseUp(x, y, button, modifiers)
      afterInput()
    },
    nativeSimulateMouseMove(x, y, pressedButton, modifiers) {
      renderer.simulateMouseMove(x, y, pressedButton, modifiers)
      afterInput()
    },
    nativeSimulateScrollWheel(x, y, deltaX, deltaY, modifiers) {
      renderer.simulateScrollWheel(x, y, deltaX, deltaY, modifiers)
      afterInput()
    },
    nativeSimulatePinch(x, y, delta, phase, modifiers) {
      renderer.simulatePinch(x, y, delta, phase, modifiers)
      afterInput()
    },
    simulateKeystrokes(keys) {
      if (!renderer.simulateKeystrokes) {
        throw new AutomationError("Unsupported", "keystrokes are not live yet")
      }
      renderer.simulateKeystrokes(keys)
      afterInput()
    },
    nativeSimulateKeystrokes(elementId, keys) {
      if (!renderer.simulateKeystrokes) {
        throw new AutomationError("Unsupported", "keystrokes are not live yet")
      }
      renderer.focusElement(elementId)
      renderer.simulateKeystrokes(keys)
      afterInput()
    },
    nativeSimulateKeyDown(elementId, key, isHeld) {
      if (!renderer.simulateKeyDown) {
        throw new AutomationError("Unsupported", "keyDown is not live yet")
      }
      if (elementId > 0) renderer.focusElement(elementId)
      renderer.simulateKeyDown(key, isHeld)
      afterInput()
    },
    nativeSimulateKeyUp(elementId, key) {
      if (!renderer.simulateKeyUp) {
        throw new AutomationError("Unsupported", "keyUp is not live yet")
      }
      if (elementId > 0) renderer.focusElement(elementId)
      renderer.simulateKeyUp(key)
      afterInput()
    },
    scrollTo: (id, x, y) => renderer.scrollTo(id, x, y),
    scrollIntoView: (id) => renderer.scrollIntoView(id),
    getScrollOffset: (id) => {
      const offset = renderer.getScrollOffset(id)
      return offset ? [offset[0], offset[1]] : null
    },
    getAllText: () => renderer.getAllText(),
    getPaintedText: () => renderer.getPaintedText(),
    getSelectedText: () => renderer.getSelectedText(),
    clearSelection: () => renderer.clearSelection(),
    captureScreenshot: (file) => renderer.captureScreenshot(file),
    getAutomationTree: (forceRender) => renderer.getAutomationTree(forceRender),
    getElementBounds: (id, forceRender) => renderer.getElementBounds(id, forceRender),
    clockPause: () => renderer.clockPause(),
    clockSet: (nowMs) => renderer.clockSet(nowMs),
    clockFastForward: (deltaMs) => renderer.clockFastForward(deltaMs),
    clockResume: () => renderer.clockResume(),
    focusElement: (id) => renderer.focusElement(id),
    blur: () => renderer.blur(),
  }
}

export async function connectTest(
  renderer: TestAutomationRenderer,
  settle?: () => Promise<void>,
  components?: ComponentInspector
): Promise<App> {
  const app = new App(new InProcessBackend(renderer, settle, components))
  await app.call("initialize", {
    protocolVersion: PROTOCOL_VERSION,
    client: "@gpuiv/vue/automation",
  })
  return app
}

export async function connectStdio(options: {
  write: (chunk: string) => void
  feed: (listener: (chunk: string) => void) => void
  close?: () => Promise<void>
}): Promise<App> {
  const app = new App(
    new SseBackend(options.write, options.feed, options.close)
  )
  await app.call("initialize", {
    protocolVersion: PROTOCOL_VERSION,
    client: "@gpuiv/vue/automation",
  })
  return app
}

export async function launch(options: {
  command: string
  args?: string[]
  cwd?: string
  env?: NodeJS.ProcessEnv
}): Promise<App> {
  const child: ChildProcessWithoutNullStreams = spawn(
    options.command,
    options.args ?? [],
    {
      cwd: options.cwd,
      env: {
        ...process.env,
        ...options.env,
      },
      stdio: ["pipe", "pipe", "pipe"],
    }
  )
  const app = await connectStdio({
    write: (chunk) => {
      child.stdin.write(chunk)
    },
    feed: (listener) => {
      child.stdout.on("data", (buf: Buffer) => listener(buf.toString("utf8")))
    },
    close: async () => {
      child.kill()
    },
  })
  // The child's stderr carries its own console output (frame-loop passes,
  // runtime errors). Without this it vanished into an unread pipe, so a
  // misbehaving live child was invisible in test output.
  child.stderr.pipe(process.stderr)
  return app
}

export function handleAutomationRequest(
  raw: unknown,
  backend: AutomationBackend
): Promise<string> {
  const request = parseWireMessage(raw)
  if (!("method" in request)) {
    throw new AutomationError("Protocol", "Server expected a request")
  }
  return backend.call(request.method, request.params as never).then(
    (result) => encodeSse({ id: request.id, result } as AutomationResponse),
    (error) => {
      const failure =
        error instanceof AutomationError
          ? error
          : new AutomationError("Protocol", String(error))
      return encodeSse({
        id: request.id,
        error: {
          code: failure.code,
          message: failure.message,
          data: failure.data,
        },
      })
    }
  )
}

let stdioServerInstalled = false
const stdioBackends: AutomationBackend[] = []

/** Serve automation commands on stdin/stdout for every window's backend.
 *
 * One process has one stdin, so the bus routes rather than multiplexes I/O:
 * each renderer registers its backend here in creation order, and requests
 * carry a `window` index (0 = main window, the default) selecting which
 * backend answers. An index with no backend yet gets a NotFound reply instead
 * of a hang. */
export function serveAutomationStdio(backend: AutomationBackend): void {
  stdioBackends.push(backend)
  if (stdioServerInstalled) return
  stdioServerInstalled = true
  const decoder = createSseDecoder((message) => {
    if (!("method" in message)) return
    const window = message.window ?? 0
    const target = stdioBackends[window]
    const reply =
      target != null
        ? handleAutomationRequest(message, target)
        : Promise.resolve(
            encodeSse({
              id: message.id,
              error: {
                code: "NotFound",
                message: `window ${window} is not open (${stdioBackends.length} window(s) registered)`,
              },
            })
          )
    void reply.then((encoded) => {
      process.stdout.write(encoded)
    })
  })
  process.stdin.setEncoding("utf8")
  process.stdin.on("data", (chunk: string) => {
    decoder.feed(chunk)
  })
}

export function isServerEvent(
  message: unknown
): message is AutomationServerEvent {
  return (
    typeof message === "object" &&
    message !== null &&
    "event" in message &&
    !("method" in message)
  )
}
