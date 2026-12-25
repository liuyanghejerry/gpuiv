---
'@gpuiv/native': minor
'@gpuiv/vue': minor
---

Add `style.transform` (`{ translateX, translateY, scaleX, scaleY, originX, originY }`) for post-layout pan and zoom of `<div>` and `<text>` subtrees. Layout and `onLayout` sizes are unchanged while paint, clipping, hit-testing, reported element bounds, and automation clicks move and scale together. Rotation is not supported. Omit `originX`/`originY` (default `0`) to transform from the top-left corner, or pass `0.5` for the center.
