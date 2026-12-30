# wgpu-hal 30.0.1, with Redox's Orbital in its EGL backend, and a Mac window's frames while it is covered

Two changes, each to one platform's backend: Redox's (below) and macOS's
(Metal, "A covered Mac window" further down). Elsewhere the code built is the
published code.

The wgpu-hal vello 0.11 and anyrender_vello draw with, patched so wgpu runs
on Redox's GPU: its GLES backend over Mesa's EGL, whose Orbital platform the
Redox fork of Mesa carries. It is vendored unmodified in the commit before the
patch. One of four crates patched together, for the same reason: this one,
`wgpu`, `wgpu-core` and `wgpu-core-deps-windows-linux-android` (each with a
PATCH.md naming its change). Each is patched only where `target_os = "redox"`:
on every other platform the code built is the published code.

Measured on the M3 Pro (asahi, "Apple M3 Pro (G15S B1)", desktop GL 4.6
core): vello's GPU renderer animated in an Orbital window at about 100 frames
a second, and wgpu's own triangle at 103 to 108 (the redox-m3 tree's
`WGPU-REDOX.md`).

## The change (`src/gles/egl.rs`)

- `WindowKind::Orbital`.
- The display: a `RawDisplayHandle::Orbital`, or no display handle at all
  (as `wgpu_context` makes its instance), is Orbital's. Mesa's Orbital
  platform has no `EGL_EXT_platform_*` enum, so it is reached through
  `eglGetDisplay(EGL_DEFAULT_DISPLAY)`, with `EGL_PLATFORM=orbital` set if
  it is unset.
- The surface: a `RawWindowHandle::Orbital` is taken, and its `window` (the
  Orbital window's fd, which winit-orbital gives) is the
  `EGLNativeWindowType`, made into a surface with EGL 1.4's
  `eglCreateWindowSurface`.

## What a program needs besides

- To be linked dynamically: `-C target-feature=-crt-static`. Redox's Rust
  target links statically, and relibc's static programs have no `dlopen`
  ("dlfcn not supported"), which wgpu-hal loads `libEGL.so.1` with.
- Mesa's libraries where the loader finds them (`LD_LIBRARY_PATH`), built
  with the AGX3 fix for subgroup scans (Mesa fork, `ef756fe`): without it
  Mesa drops vello's dispatches and vello draws only its base colour.

Keep the four until wgpu builds its GLES backend on Redox itself.

## A covered Mac window (`src/metal/`)

From flower's `patches/wgpu-hal`, where it was made on 2026-10-19 under the
exception Adam granted then, moved here on 2026-12-09 so that every app takes
one wgpu-hal: Diaryx and kdbx draw on macOS through it too. Every change is
marked `leaf patch` in the source.

### What was wrong

`Surface::acquire_texture` on macOS returns `SurfaceError::Occluded` whenever
the window's `occlusionState` lacks `Visible`: the workaround for
gfx-rs/wgpu#8309 (wgpu PR #9141), where `-[CAMetalLayer nextDrawable]`
blocked for its one-second timeout after a covered window came back, because
the drawables presented while it was covered had not been released. Vello
skips a frame it gets no texture for, and says nothing.

So no frame reaches a window while it is covered, minimized or on another
Space. A document window shown already covered, which is how one opens or
is restored while another app is in front, starts with `occlusionState`
8192 (no `Visible` bit) and keeps it, and drew nothing at all: blank in
Mission Control, the window switcher, Stage Manager and any capture, until
it was uncovered. A window covered after it painted kept that frame,
whatever changed in it meanwhile.

### What the patch does

An occluded window still gets a drawable when one is free. The surface counts
the drawables it has handed out and not yet seen presented: each acquisition
adds one, and a presented handler on the drawable (macOS 10.15.4) takes it
off. `acquire_texture` refuses an occluded window's frame only when that count
has reached the layer's `maximumDrawableCount`, where `nextDrawable` would
wait. Before 10.15.4 it refuses every occluded frame, as upstream does. A
drawable whose handler never runs stays counted, which can only make an
occluded window refuse frames sooner.

The app asks for few such frames: it paints a window it believes covered only
when the page or its size changed, never for an animation such as the
caret's blink (`redraw` in flower's `apps/flower/src/app.rs`).

Measured on macOS 27.0.1, a window opened under another app's: it painted its
page on opening, and every keystroke after it, 30 typed at 5 ms apart, at 3
to 17 ms a frame. Minimized, menu commands painted at 8 to 190 ms a frame. No
acquisition waited on `nextDrawable`.

### Upstream

Not sent. The change is wgpu's to take: counting drawables in flight instead
of refusing every occluded frame. Other projects have patched the same
refusal. When wgpu stops refusing frames that would not wait, and the wgpu
anyrender_vello takes has that change, this change goes.

## Whether a frame would wait, on iOS (`src/metal/drawables.rs`)

`metal::drawable_free` says whether a frame drawn now would get its drawable
at once: fewer than two of the layer's three acquired and not yet on the
screen, told by a presented handler on each. Asked to presume that one due on
the screen is there, it allows one more. One that never says it was shown
is given up on after half a second. winit-uikit asks it before each frame
(`../winit-uikit/PATCH.md`), so that the main thread does not wait in
`nextDrawable`; `metal::on_drawable_shown` tells it when to ask again. `metal::frame_times` has how long the last frames were on the GPU,
in reaching the screen and in being told of, and what `nextDrawable` took. The count is the process's, as an iOS app has one surface.
