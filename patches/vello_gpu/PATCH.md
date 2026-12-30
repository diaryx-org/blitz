# vello_gpu 0.4.0, patched

The renderer under anyrender_vello_gpu 0.12, Blitz's default `vello-gpu`
renderer, kept here beside the Blitz it draws. It was vendored unmodified
from crates.io on 2026-11-29 (linebender/vello at b7e8f523, `vello_gpu/`),
and before that 0.3.0 on 2026-10-20; `git log -p -- patches/vello_gpu` here
is the patch. vello_gpu 0.4 draws neither backdrop filters nor color
matrices of its own, so both halves were carried over.

Consumers take it with `[patch.crates-io]`, beside
`patches/anyrender_vello_gpu` and `patches/glifo`, from this repository's
branch the rest of their Blitz comes from, `{ git =
"https://github.com/diaryx-org/blitz", branch = "leaf" }`. Its manifest is the
published one, which takes vello_common and vello_gpu_shaders from crates.io;
vello_gpu_shaders is patched beside it, for the color matrix pass.

## What was missing

CSS `backdrop-filter`: an element whose border box shows what is beneath it,
filtered, a frosted panel. Blitz passes it down (`blitz-paint`'s effect
layer) and anyrender carries it to every backend, but no backend drew it, and
vello_gpu had no way to be asked. Vello's own tracking issue for Blitz
(linebender/vello#1491) lists it as not started.

## What the patch does

`Scene::push_layer_with_backdrop` pushes a layer as `push_layer` does, with a
backdrop filter recorded beside it by layer id (`Scene::backdrops`). When the
scheduler reaches the node that composes the layer, after the parent's draws
before it and before the layer itself (`Scheduler::schedule_backdrop`,
`src/schedule/mod.rs`):

1. The parent's pixels around the layer's clip, as far as the filter spreads,
   are drawn into a filter allocation of the opposite parity.
2. That allocation is filtered in place, by the same passes a filter layer
   takes (`schedule_filter`, the filter half of `schedule_layer` moved out
   unchanged).
3. It is drawn back into the parent through the layer's clip path, at the
   layer's opacity, and released.

The layer's own content is then composed over it as usual. Nothing new runs
on the GPU: the copy and the draw back are layer fills, the filter is a
filter op, so the WebGL backend draws it too. A backdrop needs a clip path,
the area it shows in; without one, none is drawn.

A backdrop at the root cannot read the user's surface, so it renders the
root into an intermediate layer, as a non-default blend at the root already
does (`root_is_blend_target`), and the intermediate textures are sized for a
filter allocation as large as the scene.

`build_draw` takes what a draw samples as a page and a ready point
(`SampledRegion`) rather than a scheduled layer, so a draw can sample a
parent. Marked `PATCH(diaryx)`. Three scheduler tests: a backdrop at the root
renders the root into a layer and filters once, a nested one reads its
parent, and one without a clip draws none. They read a font from the vello
repository's `assets/`, so they run beside linebender/vello's `assets/`
(at b7e8f523): the crate's 143 unit tests pass there on 0.4.

Checked on 0.3, on a Mac, in unit's gallery built on `vello-hybrid`: a rounded panel
with `backdrop-filter: blur(12px)` over a gradient and cards, light and dark,
shows them blurred through its rounded corners, its own text sharp on top.

## What it does not do

- **The frame's cost.** A frame with a backdrop at the root draws the whole
  scene into an intermediate texture and blits it back, and loses the depth
  buffer's early-out for opaque paths at the root.
- **Edges.** The blur reads transparent beyond the parent's bounds (the
  window's edge, for the root), so a backdrop there darkens toward it; CSS
  would extend the edge pixels. vello_gpu's blur ignores edge modes.
- **Opacity and blending.** The backdrop takes the layer's opacity on its own,
  not as one group with the content, and not the layer's blend mode.
- **The backdrop root** is the nearest enclosing layer, as CSS's is the
  nearest ancestor with a filter, opacity, a mask or a blend mode; anyrender
  pushes a layer for exactly those, so the two agree.

## Color matrices

vello_gpu drew no pixel-local filter: CSS's `brightness()`, `contrast()`,
`saturate()`, `grayscale()`, `sepia()`, `hue-rotate()`, `invert()` and
`opacity()`, all color matrices, drew nothing, and a filter of more than one
step panicked in vello_common ("Multi-primitive filter graphs are not yet
supported"). The second matters for more than color: a blur followed by a
matrix that sharpens alpha is how blurred shapes merge into one smooth
shape (the "gooey" effect), and how unit's liquid themes join their pieces.

`FilterContext::push` (`src/filter.rs`) now takes a filter as one primitive
it draws (an offset, a flood, a blur or a drop shadow), then any color
matrices, folded into one. The matrix is stored as five columns in the two
records after the filter's own (from texel 4: a record is 64 bytes in 0.4),
flagged in its header's bit 20, the first 0.4's per-axis blur parameters
leave free, and
`FilterPassPlan::init` runs a `COLOR_MATRIX` pass (13) after the filter's
other passes; the pass is in `patches/vello_gpu_shaders`. A filter of a matrix
alone has a type of its own with no other passes. Folding skips the clamp
`feColorMatrix` applies between two matrices. A primitive of any other kind,
or a second drawn one, is skipped rather than panicking. Five tests, among
the 143 above.

Checked on 0.3, in unit's gallery: `brightness(0.6)` darkens, and two blurred circles
under `contrast(20)` on white join into one shape with a neck as one moves
away, animated, and part.

## A lens

`Scene::push_layer_with_backdrop` takes a `Lens` after the backdrop filter,
or in place of one: glass the backdrop is seen through. Its panes are
rounded rectangles, flat in the middle, with a convex bevel `bezel` wide
inside the edge. Each pixel of the bevel shows the backdrop from further in,
by up to `refraction` at the edge, as Snell's law bends a ray through a
squircle profile of glass (index 1.5); red and blue part from green by
`dispersion`, and the rim's outermost pixels are lit by `highlight`. The
outermost pixels can also show a line of what is `rim` outside the pane, the
color round it can spread `bleed` into it, and `shade` darkens a hairline at
the edge, with the light just inside. This
is the refraction of Apple's Liquid Glass, and what CSS builds from
`feDisplacementMap` and `feSpecularLighting` over a map of the element's
bevel; here the map is worked out in the shader from the panes' shapes.

With a `Meld` the panes are one body: their union, smoothed, so that a neck
joins two that come within `smooth` of each other and the bevel and its
light run round the whole (the polynomial smooth minimum of their distance
fields, as the WebGL demos of merging glass do it). The pass then draws the
body itself, since no path is its outline: each pane's tint over the
refracted backdrop, one running into the next as their shapes do, its edge
by the distance field, and outside it only the shadow
the body casts, over nothing, so that the backdrop there is left as it was
when the result is drawn back over it. The layer's clip need only contain
the body and its shadow. Without a `Meld` there is one pane, the clip is
its outline, and the pass only bends what the clip shows.

The lens is stored in records after the filter's own and its color matrix
(`GpuLens`: two of parameters, then three for every four panes, relative to the
filtered region, so the shader needs no scene coordinates; at most 16
panes), flagged in the header's bit 21, and `FilterPassPlan::init` runs a
`LENS` pass (14) after the filter's other passes and before its color
matrix, so the matrix tints the glass. The bevel bends toward the middle,
so it reads nothing outside the glass; the rim and the bleed do, and the
backdrop is read as far past the clip's bounding box as the further of them
(`Lens::reach`). A lens with no filter is a record of the matrix-only
type with no matrix. The pass is in `patches/vello_gpu_shaders`. Six
tests, among 151.

A `Lens` with a `Material` is drawn by the `GLASS` pass (15) in place of
`LENS`: 72 numbers (`Material` says which is which) that the caller has worked
out, stored whole as 18 texels, then two for each pane, flagged in the
header's bit 22. The pass reads two pictures, the blurred backdrop the filter
before it made and the sharp one it was made from, so `needs_copy_pass` keeps
the latter in the scratch texture. Two tests.

## Fewer passes

A phone's screen of Diaryx, a page under three panes of glass, took about
seventy render passes a frame, and an iPhone 15 Pro 17 ms of its GPU. What
follows cuts that by more than half. On an M3 Pro the same frame went from 7.4 ms to
4.4, and no pixel by more than 2 in 255.

- The frost of a material is left at the size it is blurred at, and its
  pass samples it there (`emit_frost_sequence`; `glass_frost` in the
  shader). A `QUARTER` pass (16) halves twice at once. A wide frost was
  fourteen passes and is six.
- A draw into a target waited for all that was drawn there before it. It
  waits now for what overlaps it (`Scheduler::ready_in`, from
  `TargetScheduleState::landed`), and a backdrop likewise for what overlaps
  the area it reads, so panes apart from one another are copied, filtered
  and drawn back in the same passes. What a backdrop read is not drawn over
  before it has read it. A frosted material's backdrop does not wait for
  what is more than two of its blur's deviations off.
- A region was cleared at the end of the round it was let go in. Clears wait
  for the last round they can (`Rounds::gather_clears`), and most are then
  one pass for each page.

- The `GLASS` pass draws, and the copy of the sharp backdrop holds, only what
  is seen and what that reads (`Seen`), not all that is read for the blur.
- The wgpu backend begins each layer page of a frame cleared
  (`Backend::STARTS_CLEAR`), so what a frame leaves is not cleared after it.

The last two took the M3 Pro from 4.4 ms to 4.1.

Working a filter in textures of its own size, not on the layer pages, was
tried too and made no difference on the M3 Pro.

Checked on 0.4 on Linux (Asahi), drawn into an image by
`anyrender_vello_gpu`'s `VelloGpuImageRenderer`: pills and panels over
text, stripes and gradients bend them at the rim, with and without a blur,
at 2x; and groups of two to four panes, apart, 12 and 4 pixels apart and
overlapping, join as they near, with one shadow under each body.

A pane takes one radius for all four corners. The smooth union is taken
pane by pane, so where three meet its shape depends a little on their
order.

## When it goes

When vello_gpu draws backdrop filters and color matrices and
anyrender_vello_gpu passes them on, and dioxus-native moves to those releases. Not reported upstream yet.
The lens has no upstream counterpart: it stays, or moves to a displacement
map when vello_gpu draws one.
