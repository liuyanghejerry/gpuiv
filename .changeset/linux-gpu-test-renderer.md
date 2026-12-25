---
'@gpuiv/native': minor
'@gpuiv/vue': minor
---

Enable `TestGpuixRenderer` and `hasNativeTestRenderer` on Linux test-support builds (the default `bun run build` and published Linux packages). `createTestApp` and `TestGpuixRenderer` now render through Vulkan/wgpu offscreen readback and capture PNG screenshots on Linux, requiring a Vulkan driver (for example Mesa lavapipe on headless machines). Builds with `--no-default-features` still export a throwing stub and updated error message.
