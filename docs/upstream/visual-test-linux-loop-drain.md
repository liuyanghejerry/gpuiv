# Linux `VisualTestAppContext` foreground drain on teardown

## Problem

GPUI's `TestGpuixRenderer` creates a `gpui::VisualTestAppContext` over
`gpui_platform::current_platform(false)` and replaces a single thread-local
context slot (`TEST_STATE`) on each new `TestGpuixRenderer`. That works on
macOS (Metal) and Windows (DirectX), whose platform windows tear down their
GPU resources synchronously on drop without an event loop.

On Linux X11 (`X11Window` + wgpu), once `test_renderer` is enabled via wgpu
`render_to_image` (see the `wgpu render_to_image` row in the ledger), two
process-lifetime assumptions break when contexts are created repeatedly:

1. **`X11Window::drop` defers window close/cleanup to an unpumped queue.** It
   enqueues `async move { this_ptr.close(); client_ptr.drop_window(...) }` on
   `X11WindowState.executor` — `LinuxCommon.foreground_executor`, which is
   `LinuxDispatcher` over a calloop channel (`main_sender`). Runnables arrive as
   calloop `insert_idle` callbacks executed only by that event loop.
   `VisualTestAppContext` never calls `platform.run()`, so the cleanup future
   sits in the queue forever holding `this_ptr` (`Rc<X11WindowState>`), while
   `X11WindowState.executor` holds the queue's sender — an `Rc`/channel cycle
   keeping each window's `WgpuRenderer` and Vulkan/dmabuf buffers alive.
2. **`LinuxPlatform` itself is process-lifetime.** Its `LinuxDispatcher`
   spawns `available_parallelism()` `Worker-{i}` threads plus a `Timer` thread
   that only exit when `background_sender` / `timer_sender` drop. Calloop's
   `main_receiver` source closure inside `X11Client::new` captures a
   `LoopHandle` (`Rc<LoopInner>`), cycling `LoopInner` → source closure →
   `LoopHandle` → `LoopInner`, which retains sources holding `BackgroundExecutor`
   → `Arc<LinuxDispatcher>`. So dropping a `LinuxPlatform` never joins those
   threads or closes their channels — fine for a desktop app running one loop
   until process exit, a leak when allocating one platform per test.

Measured locally (standalone probe on X11/lavapipe): each fresh
`LinuxPlatform` + context leaked **+21 fds and +36 threads per instance**
(16 `Worker` + 1 `Timer` + Vulkan/wgpu threads).

## Fix

Two parts, one small GPUI hook and one GPUIV `test_renderer.rs` harness change:

- **GPUI (`test-support`-only platform hook):** `Platform::drain_foreground_for_visual_test()`
  (cfg `#[cfg(any(test, feature = "test-support"))]` on `gpui::Platform`, default
  no-op; forwarded by `VisualTestPlatform`; `LinuxPlatform`/`LinuxClient` under
  `#[cfg(feature = "test-support")]`, implemented on `X11Client`). It takes
  `event_loop` out of state briefly, runs 8 non-blocking
  `dispatch(Duration::ZERO)` passes (which run both ready events and calloop
  idle callbacks, executing all queued `LinuxDispatcher` runnables), and puts
  `event_loop` back so a reused platform keeps working. Production
  non-`test-support` builds get no new `Platform` trait method.
- **GPUIV `test_renderer.rs` (Linux-only):** one `LinuxPlatform` cached per
  thread (`TEST_LINUX_PLATFORM` thread-local, matching `TEST_STATE`'s existing
  one-context-per-thread model), and `VisualTestState::drop` runs
  `app.shutdown()` → `platform.drain_foreground_for_visual_test()` →
  `cx.run_until_parked()` after the existing teardown. macOS and Windows
  platform creation and drop code are unchanged.

With both: 10 consecutive create/shutdown rounds over one platform after a
warm-up round stayed at **exactly 31 fds and 41 threads every round** (0 growth).
Without the drain, even with a shared platform each window's `WgpuRenderer`
surface resources accumulated.

## Status: diverged (fork-local), proposed upstream

- Patch on `liuyanghejerry/zed:gpuix-gpuiv`:
  `86b94adbfa1a71f26d54e6062f58d1a914a2ede7`, stacked on `9ade75f8f`
  ([cosmic-text-font-cache.md](./cosmic-text-font-cache.md)) and `0392ca93` /
  `ebbe35fe1` / `94d048eb` (retained text layouts, Taffy context release).
- Upstream PR: [remorses/zed#20](https://github.com/remorses/zed/pull/20)
  targeting `gpuix` from `liuyanghejerry/zed:fix/visual-test-linux-drain`
  (independent of #19, based directly on `remorses/zed` `0fba832f3`).

Revisit when:

- `remorses/zed` merges PR #20 (or equivalent) into `gpuix` and GPUIV bumps its
  submodule past it — drop this commit from `gpuix-gpuiv`. Keeping one platform
  per thread in GPUIV's `test_renderer.rs` is still sound on Linux even then
  (avoids re-spawning 17 driver/executor threads per test) and can stay;
- or `gpui::VisualTestAppContext` itself implements window/platform teardown
  for Linux that drains `LinuxDispatcher` on drop — then drop our hook in
  favor of GPUI's built-in path.
