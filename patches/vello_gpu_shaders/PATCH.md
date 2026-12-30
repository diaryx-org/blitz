# vello_gpu_shaders 0.4.0, patched

The shaders vello_gpu 0.4 draws with, kept here beside `patches/vello_gpu`,
which this patch serves. It was vendored unmodified from crates.io on
2026-11-29 (linebender/vello at b7e8f523, `vello_gpu_shaders/`), and before
that 0.3.0 on 2026-10-21; `git log -p -- patches/vello_gpu_shaders` here is
the patch.

Consumers take it with `[patch.crates-io]` beside `patches/vello_gpu`, from
this repository's branch the rest of their Blitz comes from, `{ git =
"https://github.com/diaryx-org/blitz", branch = "leaf" }`. vello_gpu's
patched color matrix pass needs it: without it the pass is unknown to the
shader, and a color matrix draws transparent.

## What the patch does

`shaders/filter.wesl` gains a filter pass, `PASS_COLOR_MATRIX` (13, after
0.4's own `PASS_UPSCALE_Y`), which applies the 4x5 matrix stored after a
filter's own record (from texel 4: a record is 64 bytes in 0.4) to each
pixel, as
SVG's `feColorMatrix` does: to the unpremultiplied color, clamped to [0, 1].
`vello_gpu/src/filter.rs` writes the matrix and plans the pass; its
`PATCH.md` says why. The WESL is linked to WGSL for wgpu and, with `glsl`,
compiled to GLSL for WebGL, so both draw it: the crate's 15 tests pass with
`--features glsl` on 0.4. The header comment names bit 20, where vello_gpu
flags a matrix. Marked `PATCH(diaryx)`.

`shaders/filter.wesl` also gains `PASS_LENS` (14): the source seen through
the lens stored after the filter's record and its matrix (`apply_lens`; the
header's bit 21 flags it, and bit 20 says whether a matrix comes first).
`patches/vello_gpu/PATCH.md` says what a lens is. `lens_field` is the
distance to its panes' union, smoothed where they meld, and the way out of
it; `apply_lens` bends the source by it and, for a lens that melds, draws
the body's tint, edge and shadow. It samples between pixels, through the
pass's own bilinear sampler, clamped to the source. The 15 tests pass with
`--features glsl`, so WebGL has the pass too.

And `PASS_GLASS` (15): a material (`apply_glass`), after IPR's `Glass.wgsl`,
`SDFElement.wgsl` and `SDFEffect.wgsl` (MIT, `LICENSE-IPR`). Its panes have
continuous corners and meld as a lens's do. What IPR blurs to several strengths
is here one blur mixed with the sharp backdrop and eight taps of it. The blur
is read at the size it was made at, a fraction of the glass's by the
header's decimation counts. `PASS_QUARTER` (16) downscales by 4x for it.

## When it goes

With `patches/vello_gpu`'s color matrices.
