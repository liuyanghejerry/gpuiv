// GPUIX Vue - Vue 3 bindings for GPUI
export { createApp, createNativeRenderer, createWindow, resetApp, startFrameLoop } from "./renderer.js"
export type { FrameLoop, GpuivAppHandle, RenderOptions } from "./renderer.js"
export { promptForPaths, promptForNewPath, setMenus } from "./dialogs.js"
export {
  dismissSystemNotification,
  onSystemNotificationResponse,
  setAppIdentity,
  showSystemNotification,
} from "./notifications.js"
export { onOpenUrls, onOpenRequests, parseOpenRequest, registerUrlScheme } from "./deep-links.js"
export { setTray, clearTray, setTrayMenu } from "./tray.js"
export type { TrayMenuItem, TrayOptions } from "./tray.js"
export { registerGlobalShortcut, unregisterGlobalShortcut } from "./hotkeys.js"
export type { OpenRequest } from "./deep-links.js"
export type {
  NewPathPromptOptions,
  NewPathPromptOutcome,
  PathPromptOptions,
  PathPromptOutcome,
  SystemNotificationAction,
  SystemNotificationOptions,
  SystemNotificationResponse,
} from "./types.js"
export type { KeyEvent } from "./types.js"
export { isPackaged, resourcesPath, resolveResourcesPath } from "./packaged.js"
export type { ResourcesPathInput } from "./packaged.js"
export { acquireSingleInstance } from "./single-instance.js"
export type { InstanceLaunch, SingleInstanceOptions, SingleInstance, PrimaryInstance, SecondaryInstance } from "./single-instance.js"
export { createUpdater } from "./updater.js"
export {
  applyDarwinSwap,
  applyWindowsHandoff,
  cleanWindowsLeftovers,
  compareVersions,
  decideUpdate,
  finishPendingWindowsUpdate,
  parseUpdatePublicKey,
  platformKey,
  verifyArtifact,
} from "./updater.js"
export type {
  ChannelPointer,
  ReleaseManifest,
  ReleasePlatformEntry,
  UpdateStatus,
  Updater,
  UpdaterEvent,
  UpdaterOptions,
} from "./updater.js"
export { GPUIV_CONTEXT, useGpuix, useGpuixRequired } from "./hooks/use-gpuix.js"
export { useWindowSize, useWindowInsets } from "./hooks/use-window-size.js"
export { useElementBounds } from "./hooks/use-element-bounds.js"
export type { ElementBounds, ElementBoundsOptions, ElementBoundsHandle } from "./hooks/use-element-bounds.js"
export { createScrollController, useScrollController } from "./scroll-controller.js"
export type { ScrollToOptions, ScrollResult } from "./scroll-controller.js"
export type { WindowSize, WindowSizeOptions, WindowInsets, WindowInsetsOptions } from "./hooks/use-window-size.js"
export { collectGarbageWhenIdle } from "./idle-gc.js"
export type { IdleGcOptions } from "./idle-gc.js"
export { findRanges, useTextSearch } from "./hooks/use-text-search.js"
export type { FindRangesOptions, TextSearch, TextSearchOptions } from "./hooks/use-text-search.js"
export type { HighlightSpec } from "./types.js"

// Components
export { motion } from "./components/motion.js"
export {
  AnimatePresence,
  useIsPresent,
  usePresence,
} from "./components/animate-presence.js"
export type {
  AnimatePresenceProps,
  ComponentKey,
  Presence,
  PresenceContextValue,
  SafeToRemove,
} from "./components/animate-presence.js"
export { AnimateHeight } from "./components/animate-height.js"
export { Collapsible, CollapsibleTrigger, CollapsiblePanel } from "./components/collapsible.js"
export type { CollapsibleProps, CollapsibleTriggerProps, CollapsiblePanelProps, CollapsibleState } from "./components/collapsible.js"
export { MarkdownEditor } from "./markdown-editor/component.js"
export type {
  MarkdownEditorSpan,
  MarkdownEditorTheme,
} from "./markdown-editor/component.js"
export { Spinner } from "./components/spinner.js"
export { AnsiLog, AnsiText } from "./components/ansi-log.js"
export { ANSI_PALETTE, createAnsiParser, parseAnsi } from "./ansi.js"
export type { AnsiOptions, AnsiParser } from "./ansi.js"
export { VirtualList } from "./components/virtual-list.js"
export { GpuixCanvas } from "./components/gpuix-canvas.js"
export type { GpuixCanvasInstance } from "./components/gpuix-canvas.js"
// Canvas 2D context (pure-TS software rasterizer on the pixel bridge).
export { GpuixCanvasGradient } from "./canvas/gradient.js"
export { GpuixImageData } from "./canvas/context2d.js"
export type {
  GpuixCanvasRenderingContext2D,
  GpuixColorObject,
  GpuixCompositeOperation,
  GpuixDrawImageSource,
  GpuixFillRule,
  GpuixFillStyle,
  GpuixLineCap,
  GpuixLineJoin,
  GpuixTextMetrics,
} from "./canvas/context2d.js"
export type { GpuixMatrix2D } from "./canvas/matrix.js"
export {
  DismissableLayer,
  FloatingLayer,
  floatingRootStyle,
  mergeStyles,
  resolveFocusTarget,
  resolveStyle,
  useControllableState,
} from "./components/floating.js"
export type {
  FloatingAlign,
  FloatingContentProps,
  FloatingSide,
  FocusTarget,
  FocusableNode,
  StateStyle,
} from "./components/floating.js"
export { Button, buttonProps } from "./components/button.js"
export type { ButtonBehavior, ButtonProps, ButtonState } from "./components/button.js"
export {
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogDescription,
  DialogPopup,
  DialogPortal,
  DialogTitle,
  DialogTrigger,
} from "./components/dialog.js"
export type {
  DialogCloseProps,
  DialogPopupProps,
  DialogProps,
  DialogTriggerProps,
} from "./components/dialog.js"
export {
  Combobox,
  ComboboxContent,
  ComboboxEmpty,
  ComboboxGroup,
  ComboboxInput,
  ComboboxItem,
  ComboboxLabel,
  ComboboxList,
  ComboboxSeparator,
  ComboboxTrigger,
  ComboboxValue,
} from "./components/combobox.js"
export type {
  ComboboxItemProps,
  ComboboxItemState,
  ComboboxListProps,
  ComboboxProps,
  ComboboxTriggerProps,
  ComboboxValueProps,
} from "./components/combobox.js"
export {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "./components/tooltip.js"
export type {
  TooltipContentProps,
  TooltipProps,
  TooltipTriggerProps,
} from "./components/tooltip.js"
export {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectScrollDownButton,
  SelectScrollUpButton,
  SelectSeparator,
  SelectTrigger,
  SelectValue,
} from "./components/select.js"
export type {
  SelectContentProps,
  SelectItemData,
  SelectItemProps,
  SelectItemState,
  SelectProps,
  SelectTriggerProps,
  SelectTriggerState,
  SelectValueProps,
} from "./components/select.js"
export type {
  VirtualListInstance,
  VirtualListScrollTop,
  WindowedVirtualListProps,
} from "./components/virtual-list.js"
export type { VirtualListProps } from "./types.js"

export { createGpuivRendererHost } from "./reconciler/vue-renderer.js"
export { connectVueDevtools } from "./devtools.js"
export type { DevtoolsConnectOptions } from "./devtools.js"
export type { GpuivRendererHost } from "./reconciler/vue-renderer.js"
export { handleGpuixEvent } from "./reconciler/event-registry.js"

// Re-export types
export type {
  BoxShadow,
  CursorStyle,
  DebugFrameOverlayMode,
  DebugFrameOverlayStats,
  DimensionValue,
  EdgeInsets,
  ElementProps,
  ElementType,
  GpuixMetrics,
  GpuixTheme,
  HostNode,
  ImgHostNode,
  ImagePixelFormat,
  ImagePixelsOptions,
  LinearGradientBackground,
  LinearGradientStop,
  MotionEase,
  MotionProps,
  MotionStyle,
  MotionTransition,
  NativeRenderer,
  NativeWindowInsets,
  StateStyleDesc,
  StyleDesc,
  TextRun,
  TransformStyle,
  SyntaxTheme,
  WindowKeyEventHandlers,
} from "./types.js"

// Testing utilities
export {
  TestRenderer,
  applyMacCpuThrottleFromEnv,
  createTestApp,
  hasNativeTestRenderer,
  readMacCpuThrottle,
} from "./testing.js"
export type { MacCpuThrottle, TestApp, TestElement } from "./testing.js"

export { connectTest, connectStdio, launch } from "./automation/index.js"
export type { WindowOptions } from "@gpuiv/native"
export type { EventPayload, EventModifiers } from "@gpuiv/native"

export { GpuixRenderer } from "@gpuiv/native"
