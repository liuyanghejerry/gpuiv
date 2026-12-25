---
'@gpuiv/native': minor
'@gpuiv/vue': minor
---

Add `renderer.setDockBadge(label)` to set the label on the macOS Dock icon badge and `renderer.setDockBadge(null)` to clear it. The call is a no-op on other platforms. `TestRenderer` records the last label, readable with `getDockBadge()`.
