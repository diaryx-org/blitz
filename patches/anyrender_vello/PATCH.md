# anyrender_vello 0.16.0, patched

The crate dioxus-native 0.8.0-alpha.4 takes for its `vello` renderer, kept
here beside the Blitz it draws. It came from diaryx-org/diaryx's
`apps/diaryx/patches/anyrender_vello`, where it was vendored on 2026-10-18;
`git log -p -- patches/anyrender_vello` here is the patch. It moved to
0.16.0 (anyrender 0.15, vello 0.12) with Blitz 0.3.0-beta.6 on 2026-11-29;
upstream 0.16.0 has none of the three changes below.

Consumers take it with `[patch.crates-io]` in their root manifest, from this
repository's branch the rest of their Blitz comes from, `{ git =
"https://github.com/diaryx-org/blitz", branch = "leaf" }`. Its manifest is
the published one, which takes anyrender and the other anyrender crates from
crates.io, so this crate alone is patched: none of its siblings need to be.

## What was wrong

`VelloRendererOptions` defaults `desired_maximum_frame_latency` to 1, and
dioxus-native's `RendererOptions` has no way to set it (it sets only the
features and limits on the options it builds). On Metal, wgpu gives the
layer one drawable more than the latency, so two: one on screen and one to
draw into. Every frame then waited to acquire a drawable until the one on
screen was let go. A Metal System Trace of Diaryx's app on an iPhone
(2026-10-18) showed the main thread waiting a median 22 ms a frame for its
drawable, 10.9 s of a 20 s recording, while the GPU's own work was about
5 ms: scrolling ran at about 27 frames a second on a 60 Hz display.

## What the patch does

The default is 2: three drawables, so a frame is drawn while one waits and
one is shown. The cost is up to a frame more between input and the screen,
and one more drawable's memory. `src/window_renderer.rs`, marked
`PATCH(diaryx)`.

anyrender_vello_gpu had the same default of 1, and has this one now
(`patches/anyrender_vello_gpu/PATCH.md`).

## No GPU

`VelloWindowRenderer::resume` called `.expect` on the surface, the
`DeviceHandle` (adapter and device), the `SurfaceRenderer` and Vello's
renderer. With no GPU to draw with, which an agent testing Diaryx in a Linux
virtual machine found, the app panicked as its window opened.

Each of these now falls back to the CPU: the renderer holds a
`VelloCpuWindowRenderer` (anyrender_vello_cpu, through softbuffer) for the
window from then on, through `suspend` and `resume`, and says why on stderr
once. Its `ScenePainter` is now `VelloWindowScenePainter`, an enum of Vello's
painter and vello_cpu's (`src/software.rs`); callers that name it as
`<VelloWindowRenderer as WindowRenderer>::ScenePainter`, as dioxus-native and
leaf-dioxus do, see no difference. `is_software()` says which one draws.
Custom wgpu textures cannot be registered in the fallback.

The fallback is in this crate, not in Blitz, because dioxus-native chooses the
renderer type at compile time from its features: blitz-shell is handed a
`VelloWindowRenderer` and cannot swap it. On the web the error is now the
panic's message, and there is no fallback.

This part goes when anyrender_vello falls back or reports the error itself,
so that dioxus-native or the app can choose; it is the change to propose
upstream (DioxusLabs/anyrender).

## No wait for the GPU after a frame

`render` presented its frame and then called
`device.poll(PollType::wait_indefinitely())`, which blocks until the GPU
has finished everything submitted. The next frame's work on the CPU could
not start until then, so a frame took its CPU time and its GPU time end to
end, whatever the frame latency. In Diaryx's app on a 3024x1964 Wayland
output at 120 Hz (2026-11-11), scrolling a page took about 4 ms to build
and submit and then waited a steady 5.1 ms for the GPU: about 9.7 ms a frame,
past the 8.3 ms a 120 Hz frame has, so it ran at 71 to 100 frames a second.

It polls without waiting now (`PollType::Poll`), which still lets wgpu free
what finished frames held; acquiring the next surface texture, with the
frame latency above, is what keeps the CPU from running ahead. The same
scrolling ran at 117 to 123 frames a second. Over five minutes of
continuous scrolling the process's resident memory peaked at 368 MB in the
first minute and settled at about 190 MB; with the wait, a minute of the
same held at about 350 MB. Nothing piles up.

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

## When it goes

When dioxus-native lets the frame latency be set (a field on its
`RendererOptions`), or anyrender_vello defaults it higher, and dioxus-native
moves to that release; an app then sets it there. DioxusLabs/anyrender#93
made it configurable, defaulting to 1; 0.16.0 still defaults to 1.
