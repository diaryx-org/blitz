# dioxus-native-dom 0.8.0-alpha.4, patched

The published dioxus-native-dom, which turns Blitz's events into Dioxus's,
kept here beside the Blitz it runs on. `git log -p --
patches/dioxus-native-dom` is the patch; the first commit is the crates.io
source as it was published.

Consumers take it with `[patch.crates-io]` in their root manifest, from this
repository's branch the rest of their Blitz comes from:

```toml
dioxus-native-dom = { git = "https://github.com/diaryx-org/blitz", branch = "leaf", version = "0.8.0-alpha.4" }
```

Its `version` picks it out from this repository's older
`packages/dioxus-native-dom` (0.7), of the same name. Every app on this
fork's `leaf` needs it, not only one that uses a file
input: `leaf`'s blitz-traits has events the published crate does not match
(it matches Blitz's `DomEventData` exhaustively), so the published crate no
longer compiles against it.

## What was wrong

A page could not use `<input type=file>`. Blitz's own input chose files
(through blitz-shell's picker) and told the page nothing, and
`HasFileData::files` here was `vec![]` in any case: `onchange` never fired,
and an `oninput` that did had no files. `oncancel` was `unimplemented!()`.

And a mounted element's handle (`NodeHandle`, the `onmounted` event's data) held its
whole document strongly, and the document holds its window (through the shell
provider). An app that kept a handle past its window, as Diaryx did in a
thread-local its windows share, kept the closed window on screen, drawn no
more, until the handle went.

## What the patch does

- `src/dioxus_document.rs`: Blitz's `input` and `change` become Dioxus's
  form events, with the input's files (`BlitzInputEvent::files`), and its
  `cancel` Dioxus's.
- `src/events.rs`: `NativeFormData::files`, each a `NativeFile` over Blitz's
  `ChosenFile`: its name, size, type, time, path (or its path within the
  folder chosen, for a file the system handed over whole), and its contents,
  read when the page asks (`read_bytes`, `read_string`, `byte_stream`).
  `NativeCancelData` for `oncancel`. A file dropped on the page is
  upstream's own (`NativeDragData`, from 0.8.0-alpha.4), read from its path;
  a file input's can be bytes the picker handed over, so it keeps its own.
  The `Bytes` Dioxus reads a file into is blitz-traits' (`net::Bytes`), as
  upstream takes it since 0.8.0-alpha.4, so the manifest is the published
  one.
- `src/events.rs`: `NodeHandle` holds its document weakly. `doc`,
  `doc_mut`, `node` and `node_mut` hand out guards (`DocRef`, `DocRefMut`,
  `NodeRef`, `NodeRefMut`) that keep the document for as long as they are
  held and dereference as the `Ref`s did; `try_doc`, and the new
  `try_doc_mut`, are `None` once the document has gone, and the others
  panic then; `is_connected` says which. The element methods
  (`RenderedElementBacking`: `get_client_rect`, `scroll_to`, `set_focus`, …)
  fail as for a node that does not exist (`tests/events/node_handle_lifetime.rs`).
