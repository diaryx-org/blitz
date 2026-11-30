# winit-appkit 0.31.0-beta.4, patched

The crate dioxus-native pins, patched for leaf's Mac app and kept here, in
diaryx-org's Blitz fork, beside the Blitz it is built with. It came from
diaryx-org/leaf's `patches/winit-appkit` as of leaf's 69e913a6; its history,
vendored unmodified and then patched, is there (`git log -p --
patches/winit-appkit`, and before that `apps/leaf-dioxus/patches/` and
`spikes/dioxus-widget/native-alpha/patches/`). Here it was moved to
0.31.0-beta.4: vendored unmodified, then the patch reapplied. Every change
is marked `leaf patch` in the source.

Consumers take it with `[patch.crates-io]` in their root manifest, from this
repository's branch the rest of their Blitz comes from, `{ git =
"https://github.com/diaryx-org/blitz", branch = "leaf" }` — cargo finds the
crate by name in the repository.

## What was wrong

winit's macOS view implements `NSTextInputClient`, but answers none of its
questions about the document:

- `selectedRange` is always `{NSNotFound, 0}`, and
  `attributedSubstringForProposedRange:actualRange:` always `nil`;
- the `replacementRange` of `insertText:` and `setMarkedText:` is ignored
  (two `TODO`s: "requires changing the event to report surrounding text" —
  which winit-core 0.31 since did, with `ImeRequestData::surrounding_text`
  and `Ime::DeleteSurrounding`, but the AppKit backend never used them);
- `insertText:` reports text only when it ends a composition, on the
  assumption that anything else arrives as a `KeyboardInput`.

Two macOS text features fall through those gaps:

- **Press-and-hold accents.** The input system needs to read the character
  before the caret, marks it, and replaces it with the accent chosen. With
  no text to read it never opens the menu, and the held key just repeats.
- **The emoji and symbols picker** (and dictation, and services) inserts with
  `insertText:` and no keystroke at all, so its text was dropped.

## What the patch does

- Keeps the text around the caret that the application reports with
  `ImeRequestData::with_surrounding_text` (`window_delegate.rs`), and answers
  `selectedRange` and `attributedSubstringForProposedRange:` from it.
- Resolves a `replacementRange` against that text and reports it as
  `Ime::DeleteSurrounding` relative to the caret — before the replacement's
  `Ime::Commit` in `insertText:`, and before the preedit in `setMarkedText:`
  (press-and-hold marks the letter it is offering accents for).
- Reports `insertText:` from outside `keyDown:` as `Ime::Commit`.
- Drops a key *repeat* the input system swallowed — `interpretKeyEvents:`
  reached none of insert, mark or command — instead of forwarding it as
  `KeyboardInput`: that is press-and-hold holding the key under its menu.

An application that never asks for the surrounding-text capability gets
exactly the old behaviour, except that picker and dictation text now arrives
as `Ime::Commit`, and that a swallowed repeat is no longer forwarded.

Beta.4 changed two things the patch meets. `insertText:` no longer clears
the preedit before a `Commit` (the `Commit` clears it), and the patch's own
commits follow that; but a replacement clears the preedit before its
`DeleteSurrounding`, which leaves a preedit alone. And
`utf16_to_utf8_offset` moved to `winit_common::text`, which the patch now
uses in place of its own copy.

## Upstream

None of it is in 0.31.0-beta.4: `selectedRange` still answers
`{NSNotFound, 0}`, and both `replacementRange` `TODO`s remain.

Prepared, not sent: `upstream/PR.md` has the PR's text and what to do
before opening it, and `upstream/0001-*.patch` the change redone against
winit's `master` of 2026-10-15 without the leaf-only tracing. It predates
the two beta.4 changes above, so it wants redoing against current `master`
before it is sent. Adam approves sending it. When it lands in a winit
release that dioxus-native takes, this vendored copy and the `[patch]` that
uses it go. The plan for the Dioxus work's other winit patch
(iOS, UIScene) is the proposal "A shared, patched winit for the Dioxus work"
in leaf's `docs/proposals/`.
