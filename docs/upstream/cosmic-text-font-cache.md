# `CosmicTextSystem` family cache invalidation on `add_fonts`

## Problem

`CosmicTextSystemState` (`gpui_wgpu/src/cosmic_text_system.rs`) keeps its own
`font_ids_by_family_cache: HashMap<FontKey, SmallVec<[FontId; 4]>>` mapping a
font family key to indices into the append-only `loaded_fonts` vector. When a
family is not installed yet, `load_family` returns `Ok` with an **empty**
`SmallVec`, and that `Ok` result is cached in `font_ids_by_family_cache`.

Adding a font at runtime via `TextSystem::add_fonts` (`loadFont` /
`loadFontBytes` in GPUIV) called `FontSystem::db_mut()`, which clears
cosmic-text's internal `font_matches_cache`, and `7bc43009e`
([remorses/zed#10](https://github.com/remorses/zed/pull/10)) evicted `Err`
entries in outer `gpui::TextSystem::font_ids_by_font`. Neither touches
`font_ids_by_family_cache`. So a family first requested **before**
`loadFontBytes` keeps its stale cached `Ok` candidate list and still falls
back to another font after its font file is registered.

Surfaced immediately when Linux `TestGpuixRenderer` was enabled with wgpu
`render_to_image` (zed `01eca9828`): three of four `fonts.test.tsx`
`loadFontBytes` tests failed on Linux (measured width fell back instead of
reaching the square-font 60px width), while the fourth (rejecting invalid
bytes before any load) passed.

## Search (2026-12-25)

- `gpui_wgpu` and `crates/gpui_wgpu/src/cosmic_text_system.rs` exist only on
  `remorses/zed` (`gpuix`), not on `zed-industries/zed` `main` (raw file 404;
  code search for `font_ids_by_family_cache` on `zed-industries/zed` returned
  no results). So the fix targets `remorses/zed` `gpuix` (tier 2), not Zed
  main.
- `zed-industries/zed` search found only closed PR #42289 ("Simplify text
  system font caching logic", closed unmerged, unrelated).
- `remorses/zed` PR list had no open PR for `add_fonts` cache invalidation:
  #10 fixed outer `gpui::TextSystem` `Err` eviction; #12 added wgpu image
  readback; #14–#18 are key `code`, dialog/dock badge, tray, ElementTransform,
  profiler, and tray test backend.

## Fix

One line in `CosmicTextSystemState::add_fonts` before loading into `fontdb`:

```rust
self.font_ids_by_family_cache.clear();
```

`loaded_fonts` is append-only, so every `FontId` index already handed out
remains valid; only the family-name → candidate-index mapping is rebuilt on
next lookup. Carries a hermetic unit test
`add_fonts_invalidates_cached_missing_family` using bundled
`lilex/Lilex-Regular.ttf` and `CosmicTextSystem::new_without_system_fonts`
(empty `fontdb` on every machine):

- Passes with the fix (`cargo test -p gpui_wgpu --lib add_fonts_invalidates_cached_missing_family`).
- Negative control (line removed): fails at the post-`add_fonts`
  `font_id("Lilex").is_ok()` assertion.

## Status: diverged (fork-local), proposed upstream

- Patch on `liuyanghejerry/zed:gpuix-gpuiv`:
  `9ade75f8f1d81c0d8b27e76bd7be650750299d59` (cherry-pick of `9ef665cdf`),
  stacked on `0392ca93` (retained text layouts) and `94d048eb` (Taffy context
  release) on top of `remorses/zed` `ebcbb24`. This patch is `9ade75f8f` on
  `gpuix-gpuiv`; GPUIV's pin in PR #216 is `86b94adbf`, which adds the Linux
  visual-test loop-drain hook on top ([visual-test-linux-loop-drain.md](./visual-test-linux-loop-drain.md)).
  Local build checkout stays on its local `gpuix` branch; `.gitmodules` still
  `liuyanghejerry/zed:gpuix-gpuiv`.
- Upstream PR: [remorses/zed#19](https://github.com/remorses/zed/pull/19)
  targeting `gpuix` from `liuyanghejerry/zed:fix/cosmic-add-fonts-cache`.

Revisit when:

- `remorses/zed` merges PR #19 (or an equivalent upstream fix) into `gpuix`.
  Drop this patch from `gpuix-gpuiv` (rebase the remaining Taffy and retained
  text patches) and point `.gitmodules` / the pin back to `remorses/zed:gpuix`
  once those other patches are also upstream; or
- GPUI removes `font_ids_by_family_cache` or unifies family resolution in
  `gpui::TextSystem` so inner platform caches cannot go stale — then drop
  this patch on next submodule bump.
