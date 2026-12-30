# winit-uikit 0.31.0-beta.4, patched

Three patches: the UIScene lifecycle, below, text input, after it, and when a
window is drawn, last.

The crate dioxus-native pins, kept here, in diaryx-org's Blitz fork, beside
the Blitz it is built with. It came from diaryx-org/leaf's
`patches/winit-uikit`, where it was vendored unmodified ("chore(patches):
vendor winit-uikit 0.31.0-beta.3 unmodified") and patched ("fix(patches):
adopt the UIScene lifecycle in winit-uikit, for iOS 27"): `git log -p --
patches/winit-uikit` there is the patch. Here it was moved to 0.31.0-beta.4
(vendored unmodified, then the same patch applied; it applied cleanly).

Consumers take it with `[patch.crates-io]` in their root manifest, as they
take `../winit-appkit`, from this repository's branch the rest of their
Blitz comes from, `{ git = "https://github.com/diaryx-org/blitz", branch =
"leaf" }`.

## What was wrong

An app built with the iOS 27 SDK must adopt the UIScene lifecycle, declaring
a scene configuration in its `Info.plist`; iOS 27 refuses to launch one that
does not. winit-uikit 0.31.0-beta.4, like beta.3, knows nothing of scenes:
it makes its window from the application's lifecycle, which a scene app no
longer has.

## What the patch does

rust-windowing/winit#4723, "ios: support the UIScene lifecycle", applied
verbatim to `src/` (`app_state.rs`, `event_loop.rs`, `lib.rs`, `window.rs`),
and the two UIKit features it needs added to `Cargo.toml` (`UIScene`,
`UIWindowScene`) by hand, as the PR's manifest hunk does not apply to the
published crate. No `leaf patch` marks: the diff is the PR's.

The app declares the scene configuration (`lib.rs`'s "Scenes" says how); no
scene delegate is needed. `spikes/blitz-ios-a11y/ios/Info.plist` has one.

## When it goes

When #4723 is in a winit release that dioxus-native takes; it is still open,
and not in 0.31.0-beta.4. Until then the
proposal "A shared, patched winit for the Dioxus work" says to support the PR
upstream rather than open another.

# The keyboard's text: `UITextInput`

## What was wrong

winit's view takes the keyboard through `UIKeyInput` alone: `insertText:`
reported as a `KeyboardInput` per character, `deleteBackward` as a
Backspace. That is enough for Latin typing and nothing else. With no text
to read, iOS gives such a view:

- no marked text, so no Japanese, Chinese or Korean input;
- no autocorrection replacing a word, and predictions that know nothing of
  the words before the caret;
- no dictation into the caret;
- no trackpad: holding the space bar does nothing, as the keyboard offers
  it only to a `UITextInput`.

## What the patch does

Every change is marked `leaf patch` in the source; the new code is
`src/text_input.rs`, and `view.rs` only hands UIKit's calls to it.

- The view conforms to `UITextInput`, over a *mirror*: the text round the
  caret that the application hands it with `text_input::update`, with its
  selection, and the range the keyboard is composing, which the view keeps
  itself. Positions are UTF-16 offsets into it, in `UITextPosition` and
  `UITextRange` subclasses of the module's own.
- UIKit's edits — `insertText:`, `deleteBackward`, `replaceRange:withText:`,
  `setMarkedText:selectedRange:`, `unmarkText`, `setSelectedTextRange:` —
  change the mirror. At the end of the main queue's turn the view reports
  what the turn's edits did, as one `Event::Changed` with the mirror as the
  turn found it and as it left it, for the application to apply as it sees
  fit; winit has no event for a selection the system made, which the
  keyboard makes to correct or compose a word again.
- Return, and a Backspace with nothing before it in the mirror (the start
  of the line the application mirrors), are `KeyboardInput`s, as before: a
  field submits on Return, and an editor's line ends where the mirror
  does.
- The space bar held as a trackpad (`beginFloatingCursorAtPoint:` and the
  rest) arrives as `Event::FloatingCursor` points, for the application to
  place its own caret by, since it knows where its text is drawn.
- Events wait in a queue (`text_input::take`); `set_listener`'s callback is
  called as each is queued, to wake the application.
- `text_input::send` delivers an `Ime` event to the window as the keyboard
  would, for a text field that reads only the window's events.
- A `Kind` sets the keyboard's traits: a prose kind that leaves `--` and
  `---` as typed (smart dashes off), and email, password, URL and number
  keyboards without corrections.
- Geometry is the caret's only: every position's rect is the cursor area
  the application last gave `request_ime_update` (now kept, where it was
  dropped), and every point is nearest the caret. UIKit places its
  candidates and the trackpad's first point by the caret, which is right;
  it draws nothing of its own, as the view adds no `UITextInteraction`.

An application that never calls `update` with a kind keeps the old
behaviour, through an empty document: characters arrive as
`KeyboardInput`, and Backspace too. A composition the keyboard makes there
now arrives as `Ime::Preedit` and `Ime::Commit`, where before it was lost.

## Upstream

Not prepared. The mirror and its events are an application's protocol,
the Android patch's (`../winit-android`) on iOS; upstream would want the
view to answer from `ImeRequestData::surrounding_text` and report
`Ime` events instead, with a way to report a selection winit does not yet
have.

# When a window is drawn

## What was wrong

`request_redraw` was `setNeedsDisplay`, and the frame was drawn in
`drawRect:`, which UIKit calls as it commits a screen update. A renderer
waits there for a drawable (`-[CAMetalLayer nextDrawable]`) with the commit
held open, on the thread that hears touches. Hang reports off an iPhone 15
Pro (iOS 27.3.1) have the app deaf for 1.3 and 9.2 seconds, for as long as a
finger went on moving, with hundreds of touches waiting: every sample of the
main thread is under one commit's `drawRect:`, three in four of them in
`nextDrawable`. Leaving a redraw asked for in a draw to the main queue's next
turn did not cure it.

## What the patch does

A redraw is a flag, and a `CADisplayLink` delivers `RedrawRequested` for it
(`src/frames.rs`): at most once a refresh, from the run loop, outside any
commit. The link asks for 120 Hz, which an iPhone gives an app whose
Info.plist has `CADisableMinimumFrameDurationOnPhone`, and pauses after 30
ticks with nothing to draw. The view's `drawRect:` draws nothing; it stays
because UIKit gives a view without one a content scale of 1.

`frames::set_ready` takes a renderer's word on whether the screen has room
for a frame; a tick it says no on is passed over. The frame is drawn as soon
as `frames::room` says a buffer has reached the screen: left for the next
tick, an iPhone lost about one frame in five. dioxus-native ties both to
wgpu-hal's `drawable_free` and `on_drawable_shown` (`../wgpu-hal/PATCH.md`).
Above 60 frames a second the renderer is told to presume that a frame due on
the screen is there, as word of it comes too late to keep the rate; at worst
the draw then waits a part of a refresh for its buffer.

A window is drawn at 120 frames a second, or 80, or 60 (`RATES`), which a
120 Hz screen shows evenly: frames that miss a rate come bunched, 8 ms apart
and then 25, and a fling is seen to jerk. The next lower rate is taken when 5
of 24 ticks had nothing drawn before the next. The first 24 ticks of a motion
are not counted, as the GPU is slow until then. The higher rate is tried again
after a second, and after twice as long each time it soon fails, up to a
minute. In Low Power Mode, or with the phone hot, it is 60; 120 is tried anew
once that is over.

For a log: `frames::pace` says how frames have followed one another,
`passed_over` how many ticks went by undrawn, `before` what the frame being
drawn waited for, and `on_gave_up` has a rate given up told of.

A frame drawn for a new size is a tick behind the layout that asked for it,
where before it was in the same commit.

## Upstream

Not prepared. winit's own answer to rust-windowing/winit#3406 is open.
