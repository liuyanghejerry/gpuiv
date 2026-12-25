# Measured-layout context release

The memory gate finds `TextEditorState` entity handles surviving subtree
removal even when all GPUIV ownership maps are empty. Taffy 0.13.0's
`TaffyTree::clear()` clears nodes/parents/children but strands `node_context_data`.
GPUI's measurement closures capture entities, so shrinking a frame leaves
captured views alive until the corresponding slot is reused by another context.

[Taffy PR #1181](https://github.com/DioxusLabs/taffy/pull/1181) already fixes
`clear()` and `remove()`, but is part of 0.14. Current GPUI and upstream Zed
still pin exactly 0.13.0. Searches for `taffy clear memory` and
`node_context_data` found no matching Zed issue/PR on 2026-10-04.

The fix belongs in GPUI, so [remorses/zed PR #9](https://github.com/remorses/zed/pull/9)
tracks measured node IDs and calls Taffy's `set_node_context(id, None)` while
those IDs are still live, before `clear()`. A shrinking-frame regression test
checks every captured value is dropped. GPUIV does not change input state or
reach around GPUI's invariants in its native translation.

To run a strict gate now, `.gitmodules` temporarily tracks
`liuyanghejerry/zed:gpuix-gpuiv`, containing this patch as one commit on top of the `remorses/zed` `gpuix` head. The
current commit is `94d048eb`, on top of `ebcbb24` (2026-11-25). Since 2026-11-26 the branch also carries the retained text layout patch (`ebbe35fe1` + `0392ca93`, [retained-text-layout.md](./retained-text-layout.md)) on top of it, and since 2026-12-25 the `CosmicTextSystem` `add_fonts` family-cache patch ([cosmic-text-font-cache.md](./cosmic-text-font-cache.md)) plus the visual-test Linux foreground-drain hook ([visual-test-linux-loop-drain.md](./visual-test-linux-loop-drain.md)); rebase the stack together. Earlier pins stay
reachable on archive branches, such as `gpuix-gpuiv-f77e5cf`.
The build checkout still uses its local `gpuix` branch. The patch is committed
and reachable on the remote; development takes place in a separate worktree.

Revisit when remorses/zed merges PR #9, or GPUI upgrades Taffy to a revision
containing #1181. Return `.gitmodules` to `remorses/zed:gpuix` as soon as the
equivalent fix is upstream. If upgrading to fixed Taffy, remove the GPUI
measurement-ID tracking as well. Until then, rebase this small patch onto
future upstream pins and retain the same-window entity regression.
