# anyrender_vello_gpu 0.12.1, patched

The crate dioxus-native 0.8.0-alpha.4 takes for its default `vello-gpu`
renderer, kept here beside the Blitz it draws. Until 0.11 it was
`anyrender_vello_hybrid`, and the feature `vello-hybrid`; anyrender renamed
both. It was vendored unmodified from crates.io on 2026-11-29 (0.12.0,
DioxusLabs/anyrender at 92d2a9ea, `crates/anyrender_vello_gpu`), and
`anyrender_vello_hybrid` 0.11.0 before it on 2026-10-20; `git log -p --
patches/anyrender_vello_gpu patches/anyrender_vello_hybrid` here is the
patch. It moved to 0.12.1 (at 5d59eaea: anti-aliasing off for a pattern's
clip, anyrender 0.15.1) on 2026-12-12.

**Its version must be the newest crates.io has that the apps' requirement
(`0.12`) allows.** Cargo takes a `[patch]` only when the lock file's version
is the patch's: while this was 0.12.0 and crates.io had 0.12.1, flower,
Diaryx and kdbx each locked the published 0.12.1 and built none of what is
below, with one warning that the patch was unused. When anyrender publishes
again, move this again, and the same for the other crates here.

Consumers take it with `[patch.crates-io]` in their root manifest, from this
repository's branch the rest of their Blitz comes from, `{ git =
"https://github.com/diaryx-org/blitz", branch = "leaf" }`, together with
`patches/glifo`, `patches/vello_gpu` and `patches/vello_gpu_shaders`: this
crate alone draws an ordinary emoji, glifo's patch covers the rest,
vello_gpu's draws a backdrop filter and a color matrix, and its shaders' the
matrix pass (each `PATCH.md`). Its manifest is the published one, which
takes anyrender, vello_gpu and glifo from crates.io, so none of its siblings
need patching to build it.

## What was wrong

A bitmap glyph panicked. Apple Color Emoji is all bitmap glyphs (PNG
strikes, `sbix`), so every emoji did, and the org's apps built with classic
`vello` instead to draw them, giving up the renderer Blitz defaults to, the
one the iOS Simulator can run, and CSS `filter`.

glifo draws a bitmap glyph as a pixmap paint unless the run goes through its
glyph atlas, and vello_gpu cannot draw a pixmap paint: it panics, "pixmap
image sources are not supported by Vello GPU". It can draw one from the
atlas.

0.12 takes glifo with `png`, which 0.11 did not (with it off, every bitmap
glyph was skipped), so that half of the old patch is upstream's now. It also
added glyph caching through the atlas, but as an option that is off by
default (`VelloGpuRendererOptions::glyph_caching`), which dioxus-native
does not turn on, and only for an upright run with anti-aliasing: an emoji
still panicked.

## What the patch does

`draw_glyphs` sends a run through the atlas whenever its font has bitmap
glyphs (an `sbix`, `CBDT` or `EBDT` table; `has_bitmap_glyphs`,
`src/common/scene.rs`), whatever the option, the transform and the
anti-aliasing; other runs keep upstream's choice. In `src/wgpu/scene.rs`
and `src/webgl/scene.rs`, marked `PATCH(diaryx)`. The manifest takes
`skrifa`, at glifo's version, to read the font's tables.

On 0.11 the patch turned the atlas on for every run, so an outline glyph
was cached too. Upstream since found that glifo looks a cached glyph up
without checking the run's transform, so a skewed run (synthesised italic)
can draw an upright cached glyph; it caches only an upright run. A bitmap is
drawn from the atlas through the glyph's transform (`patches/glifo`), so a
bitmap font's run is safe under a skew; outline text now keeps upstream's
default, and is not cached.

Checked on 0.12 with a GPU test, not committed, in a copy of the crate: with
glyph caching off, glyphs 1 to 5 of the vello repository's
`NotoColorEmoji-CBTF-Subset.ttf` (`CBDT`) draw upright at 40 px, under a
skew, and at 60 px, with anti-aliasing on and off; without the patch the
first panics as above.

## Backdrop filters

`push_layer` passes a layer's backdrop filter to vello_gpu's
`push_layer_with_backdrop`, with the layer's clip shape as its clip path,
the area the backdrop shows in (`src/wgpu/scene.rs`, `src/webgl/scene.rs`,
`PATCH(diaryx)`). It needs `patches/vello_gpu`; see its `PATCH.md`. 0.12
still drops it.

## Filters of more than one step

`convert_filter` (`src/common/filters.rs`) converted the first step of a
filter and dropped the rest, and dropped a color matrix outright; 0.12
still does. It now converts every step, color matrices included, into one
vello_common filter graph, skipping a step vello_gpu cannot draw;
`patches/vello_gpu` draws a first step and the color matrices after it. So
`filter: blur(4px) brightness(0.8)` draws both. The filter region 0.12 clips
a filter layer to is still the first step's, which for a CSS filter is every
step's.

## Glass

anyrender has no effect for glass, and its filter types are published, so a
backdrop filter asks for a lens (`patches/vello_gpu/PATCH.md`) with a step
that cannot be mistaken for itself and that nothing drew before: a
`ConvolveMatrix` of no columns and no rows, whose values are the glass, its
panes and what melds them (`blitz-paint/src/glass.rs` writes them).
`backdrop_lens` (`src/common/filters.rs`) reads them back, and both scene
painters pass the lens to `push_layer_with_backdrop`. A `ConvolveMatrix` of
no columns and one row is a material: 72 numbers, what melds its panes, then
the panes. The layer's clip is
the one pane's outline, or a box round a body that melds.

## Into an image

`VelloGpuImageRenderer` (`src/wgpu/image_renderer.rs`) is anyrender's
`ImageRenderer` over vello_gpu and wgpu_context's `BufferRenderer`: a scene
drawn on the GPU with no window and read back as RGBA, so that what only
this renderer draws (backdrops, glass) can be looked at and tested without
one. Not on wasm, which cannot block for a device.

## A window's frames

Four defaults, so that an app built on dioxus-native, which sets none of
them, gets them (`src/common/options.rs`, `src/wgpu/window_renderer.rs`,
`PATCH(diaryx)`):

- **Glyph caching is on.** Off, every glyph in view is flattened and
  rasterized on the CPU again each frame. `examples/paint_bench` on a
  viewport of prose at 2732 x 1536 (Asahi, M3 Pro, 2026-12-11): 2.85 ms to
  build the scene and 1.9 ms to draw it with caching off, 0.45 ms and
  1.05 ms with it on, where classic vello took 0.11 ms and 2.4 ms. The two
  images differ by at most 1 in 255. Upstream still calls the atlas
  experimental; a run it cannot serve (skewed, stroked, not a solid color,
  or above the atlas's largest font size) is drawn as before.
- **Glyph atlas pages of 1024 x 1024**, 4 MB, where Vello's are 4096 x 4096,
  64 MB. A page is allocated whole for the first glyph drawn, so with the
  cache on every window held 64 MB for its first word: a counter's GPU memory
  at 800 x 600 was 92 MB and is 33 MB (Asahi, M3 Pro, 2026-12-21). 128 pages
  rather than 8, the same capacity. vello_gpu binds one page at a time, so
  text spread over several takes more draws: at 3024 x 1964, no measurable
  change for prose; 0.8 to 1.2 ms a frame more (17 %) for a page of 5200
  random CJK ideographs, which 2048 x 2048 pages (16 MB) would avoid. The
  images differ by at most 1 in 255.
- **A frame latency of 2**, as `patches/anyrender_vello` has and for its
  reason: a frame is drawn while the one before waits to be shown.
- **No wait for the GPU after presenting**, the same change as
  `patches/anyrender_vello`'s: `PollType::Poll`, where `render` blocked
  until the GPU had finished the frame. In flower's editor that wait was
  2.5 ms of every frame.

None of this makes up for paths that are not glyphs: flower's pages are
SVG pictures whose glyphs are outlines, some 1900 `fill_path` a frame,
which vello_gpu rasterizes on the CPU each frame (about 13 ms of a 15 ms
frame there, 2026-12-12, where classic vello's whole frame is 6.4 ms).
`blitz-paint` keeps such a picture's pixels instead (`svg-raster-cache`,
FORK.md).

## A window not shown, on Wayland

A Wayland window's frames are presented with Mailbox where the surface
offers it (`present_mode` in the window renderer, `PATCH(diaryx)`); the
published code asks for `AutoVsync`, which is FIFO, everywhere.

With FIFO, and a compositor without `wp_fifo_v1` (river 0.5.2 on wlroots
0.20.2 has none), Mesa's `vkQueuePresentKHR` waits for the frame callback of
the frame before. A compositor sends no callback to a window it is not
showing, one on another workspace or wholly covered, so the second frame
drawn to such a window blocked the event loop's thread until the window was
shown again: every window of the app with it. Found in flower on
2026-12-20, where a change of settings redraws every window and one was
covered; and in kdbx on 2026-12-16, which neither saved nor locked while on
another workspace.

Mailbox never waits, and on Wayland does not tear: the compositor shows the
newest buffer at each refresh. It paces nothing either, so blitz-shell holds
a window's next redraw until the compositor's frame callback
(`pre_present_notify` in `View::redraw`): a window shown draws at the
display's rate at most, and one not shown draws one frame and waits. Not
`AutoNoVsync`, which takes Immediate first and tears where the compositor
allows it. X11 keeps FIFO, whose wait there ends, as winit has no such hold
for it; so does every other platform.

It goes when the compositors in use have `wp_fifo_v1` and commit timing,
with which Mesa's FIFO no longer waits on a window not shown.

## A window on iOS is opaque

Asked for `Auto`, wgpu picks an alpha mode by what the surface offers, and on
iOS that made a layer that may be seen through. The system then blends the
whole screen anew for every frame. An iPhone 15 Pro took 28 ms to show one,
and could not keep to 120 a second; opaque, as `Auto` now means on iOS
(`PATCH(diaryx)` in the window renderer), it takes 16 and does. Nothing is
behind an iOS window to be seen.

## What it does not do

The atlas grows to 128 pages of 1024 × 1024; a bitmap glyph that finds none
of them with room still falls back to a pixmap paint, and panics. An emoji
strike is at most 160 px square.

## When it goes

When anyrender_vello_gpu draws a bitmap glyph with glyph caching off,
passes a backdrop filter on and converts every step of a filter, and
dioxus-native moves to that release. None is reported upstream yet.
