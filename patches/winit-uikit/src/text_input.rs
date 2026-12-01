//! leaf patch: the soft keyboard's text, through `UITextInput`.
//!
//! winit's view takes the keyboard's keys through `UIKeyInput`, which is
//! enough for Latin typing and nothing else: with no text to read, iOS has
//! no marked text (Japanese, Chinese, Korean), no autocorrection, no
//! predictions that know the words before the caret, no dictation into the
//! caret, and no trackpad (holding the space bar to move the caret).
//!
//! The view now conforms to `UITextInput`, over a *mirror*: the text around
//! the caret that the application hands it with [`update`], its selection,
//! and the range the input method is composing, which the view keeps itself.
//! UIKit reads and edits the mirror; at the end of each run of the main
//! queue the view reports what that run's edits did, as an
//! [`Event::Changed`] holding the mirror as the run found it and as it left
//! it, and the application applies the difference to its own text, as it
//! sees fit. A held space bar's trackpad arrives as [`Event::FloatingCursor`]
//! points, for the application to place its caret by. Events wait in a queue
//! ([`take`]); the listener given to [`set_listener`] is called as each is
//! queued.
//!
//! Positions are bytes of the mirror's text, as everywhere in Rust; UIKit
//! counts in UTF-16 units, and the view converts.
//!
//! An application that never calls [`update`] with a [`Kind`] gets the old
//! behaviour: each character the keyboard inserts arrives as a
//! `KeyboardInput`, and Backspace as one, through an empty document. A
//! composition the keyboard makes there arrives as `Ime::Preedit` and
//! `Ime::Commit`, which before it did not at all. [`send`] hands winit an
//! `Ime` event to deliver to the window, for a text field that reads only
//! the window's events.
//!
//! What the mirror cannot say, the view says roughly: every position's rect
//! is the caret's, the cursor area the application last gave
//! `request_ime_update`, and a point is nearest the caret. UIKit uses those
//! to place its candidate bar and the trackpad's first point, which want
//! the caret; and it draws nothing of its own, as the view adds no
//! `UITextInteraction`.

// `CGFloat` is `f64` here, but not on every target winit builds for.
#![allow(clippy::unnecessary_cast)]

use std::cell::RefCell;
use std::collections::VecDeque;

use dispatch2::DispatchQueue;
use dpi::LogicalPosition;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSComparisonResult, NSInteger, NSObject, NSRange, NSString};
use objc2_ui_kit::{UITextInputStringTokenizer, UITextPosition, UITextRange};
pub use winit_core::event::Ime;
use winit_core::event::WindowEvent;
use winit_core::window::ImeRequestData;

use crate::app_state::{self, EventWrapper};
use crate::view::WinitView;

/// What is being typed into, for the keyboard's layout and its corrections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// Writing: sentences capitalized and corrected, dashes left as typed
    /// (`--` and `---` mean something in Markdown).
    Prose,
    /// A plain field, the system's defaults.
    Text,
    Email,
    Password,
    Url,
    Number,
}

/// The text the keyboard sees, with its selection and the range it is
/// composing, in bytes of `text`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mirror {
    pub text: String,
    /// Where the selection began; the caret when nothing is selected.
    pub anchor: usize,
    pub caret: usize,
    /// The marked text, as `[start, end)`; never empty.
    pub composing: Option<(usize, usize)>,
}

/// What the keyboard did, for the application.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A run of edits to the mirror: `base` as the run found it, `new` as it
    /// left it, and `version`, the [`update`] it was made on.
    Changed {
        version: i64,
        base: Mirror,
        new: Mirror,
    },
    /// The space bar held as a trackpad.
    FloatingCursor(Floating),
}

/// A step of the trackpad, in the view's points from its top left.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Floating {
    Began(LogicalPosition<f64>),
    Moved(LogicalPosition<f64>),
    Ended,
}

/// Call `listener` whenever an [`Event`] is queued, on the main thread,
/// from inside UIKit's call: it should only wake whatever calls [`take`].
pub fn set_listener(listener: impl Fn() + 'static) {
    LISTENER.with(|l| *l.borrow_mut() = Some(Box::new(listener)));
}

/// The events queued since the last call, oldest first.
pub fn take() -> Vec<Event> {
    flush();
    EVENTS.with(|e| e.borrow_mut().drain(..).collect())
}

/// What the keyboard edits from now on: `text`, with the selection from
/// `anchor` to `caret` (bytes), as of `version`, which the edits made on it
/// carry. `kind: None` gives the keyboard no text: it types keys. On the
/// main thread; anywhere else it does nothing.
pub fn update(version: i64, kind: Option<Kind>, text: &str, anchor: usize, caret: usize) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // A run not yet reported goes out first, against the version it was
    // made on.
    flush();
    let anchor = u16_of(text, anchor);
    let caret = u16_of(text, caret);
    let (sel, backward) = if anchor <= caret {
        ((anchor, caret), false)
    } else {
        ((caret, anchor), true)
    };
    let (same, reload) = with(|st| {
        st.version = version;
        let same = st.kind == kind
            && st.text == text
            && st.sel == sel
            && st.backward == backward
            && st.marked.is_none();
        (same, st.kind != kind)
    });
    if same {
        return;
    }
    let view = current_view();
    let delegate = with(|st| st.delegate.as_ref().and_then(Weak::load));
    if let (Some(d), Some(v)) = (&delegate, &view) {
        unsafe {
            let _: () = msg_send![&**d, selectionWillChange: &**v];
            let _: () = msg_send![&**d, textWillChange: &**v];
        }
    }
    with(|st| {
        st.kind = kind;
        st.text = text.to_owned();
        st.sel = sel;
        st.backward = backward;
        st.marked = None;
        st.keys_marked = None;
    });
    if let (Some(d), Some(v)) = (&delegate, &view) {
        unsafe {
            let _: () = msg_send![&**d, textDidChange: &**v];
            let _: () = msg_send![&**d, selectionDidChange: &**v];
        }
    }
    // A new kind of field wants a new keyboard.
    if reload {
        if let Some(v) = view.filter(|v| v.isFirstResponder()) {
            v.reloadInputViews();
        }
    }
}

/// Deliver `ime` to the window as `WindowEvent::Ime`, as if the keyboard had
/// sent it. On the main thread; anywhere else it does nothing.
pub fn send(ime: Ime) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(window) = current_view().and_then(|v| v.winit_window()) else {
        return;
    };
    app_state::handle_nonuser_event(
        mtm,
        EventWrapper::Window {
            window_id: window.id(),
            event: WindowEvent::Ime(ime),
        },
    );
}

struct State {
    kind: Option<Kind>,
    version: i64,
    text: String,
    /// The selection in UTF-16 units, `start <= end`.
    sel: (usize, usize),
    /// Whether the caret is at the selection's start.
    backward: bool,
    /// The marked text in UTF-16 units; never empty.
    marked: Option<(usize, usize)>,
    /// Without a mirror, what the keyboard has marked, as `Ime::Preedit` has
    /// told the window.
    keys_marked: Option<String>,
    /// The mirror as the current run of edits found it.
    run: Option<Mirror>,
    /// The caret's rect, in the view's points.
    caret_rect: CGRect,
    delegate: Option<Weak<AnyObject>>,
}

impl State {
    fn new() -> Self {
        Self {
            kind: None,
            version: 0,
            text: String::new(),
            sel: (0, 0),
            backward: false,
            marked: None,
            keys_marked: None,
            run: None,
            caret_rect: CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(2.0, 20.0)),
            delegate: None,
        }
    }

    fn len(&self) -> usize {
        self.text.encode_utf16().count()
    }

    fn caret(&self) -> usize {
        if self.backward {
            self.sel.0
        } else {
            self.sel.1
        }
    }

    fn mirror(&self) -> Mirror {
        let (s, e) = (
            byte_of(&self.text, self.sel.0),
            byte_of(&self.text, self.sel.1),
        );
        let (anchor, caret) = if self.backward { (e, s) } else { (s, e) };
        Mirror {
            text: self.text.clone(),
            anchor,
            caret,
            composing: self
                .marked
                .map(|(s, e)| (byte_of(&self.text, s), byte_of(&self.text, e)))
                .filter(|(s, e)| s < e),
        }
    }

    /// Replace `range` (UTF-16) with `with`, the caret after it; the marked
    /// range is the caller's to set again.
    fn replace(&mut self, (s, e): (usize, usize), with: &str) {
        let len = self.len();
        let (s, e) = (s.min(len), e.min(len));
        let (s, e) = (s.min(e), s.max(e));
        let (bs, be) = (byte_of(&self.text, s), byte_of(&self.text, e));
        self.text.replace_range(bs..be, with);
        let at = s + with.encode_utf16().count();
        self.sel = (at, at);
        self.backward = false;
        self.marked = None;
    }

    fn select(&mut self, (s, e): (usize, usize)) {
        let len = self.len();
        let (s, e) = (s.min(len), e.min(len));
        // Extending a selection that grew backwards keeps its anchor.
        self.backward = self.backward && s != e && e == self.sel.1;
        self.sel = (s.min(e), s.max(e));
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::new());
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static LISTENER: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    static VIEW: RefCell<Option<Weak<WinitView>>> = const { RefCell::new(None) };
    static TOKENIZER: RefCell<Option<Retained<UITextInputStringTokenizer>>> =
        const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn current_view() -> Option<Retained<WinitView>> {
    VIEW.with(|v| v.borrow().as_ref().and_then(Weak::load))
}

fn mirrored() -> bool {
    with(|st| st.kind.is_some())
}

fn push(event: Event) {
    EVENTS.with(|e| e.borrow_mut().push_back(event));
    // Not under any borrow of ours: the listener may call `take`.
    let listener = LISTENER.with(|l| l.borrow_mut().take());
    if let Some(f) = listener {
        f();
        LISTENER.with(|l| {
            let mut l = l.borrow_mut();
            if l.is_none() {
                *l = Some(f);
            }
        });
    }
}

/// Note the mirror as a run of edits finds it, the first time in the run,
/// and report the run when the main queue next turns.
fn begin() {
    let first = with(|st| {
        if st.run.is_some() {
            return false;
        }
        st.run = Some(st.mirror());
        true
    });
    if first {
        DispatchQueue::main().exec_async(flush);
    }
}

/// Report the run of edits under way, if it changed anything.
fn flush() {
    let change = with(|st| {
        let base = st.run.take()?;
        let new = st.mirror();
        (base != new).then_some(Event::Changed {
            version: st.version,
            base,
            new,
        })
    });
    if let Some(change) = change {
        push(change);
    }
}

/// The view that has the keyboard: the one made last.
pub(crate) fn adopt(view: &WinitView) {
    VIEW.with(|v| *v.borrow_mut() = Some(Weak::new(view)));
}

/// The cursor area the application gave `request_ime_update`, in points.
pub(crate) fn set_area(view: &WinitView, data: &ImeRequestData) {
    let Some((position, size)) = data.cursor_area else {
        return;
    };
    let scale = view.contentScaleFactor() as f64;
    let p: LogicalPosition<f64> = position.to_logical(scale);
    let s: dpi::LogicalSize<f64> = size.to_logical(scale);
    with(|st| {
        st.caret_rect = CGRect::new(
            CGPoint::new(p.x as CGFloat, p.y as CGFloat),
            CGSize::new(s.width.max(1.0) as CGFloat, s.height as CGFloat),
        )
    });
}

/// The keyboard went: whatever it was composing is settled as it stands.
pub(crate) fn resigned() {
    flush();
    with(|st| {
        st.marked = None;
        st.keys_marked = None;
    });
}

// `UIKeyInput`.

pub(crate) fn has_text() -> bool {
    with(|st| st.kind.is_none() || !st.text.is_empty())
}

pub(crate) fn insert_text(view: &WinitView, text: &NSString) {
    if !mirrored() {
        if with(|st| st.keys_marked.take()).is_some() {
            send(Ime::Commit(text.to_string()));
        } else {
            view.handle_insert_text(text);
        }
        return;
    }
    let text = text.to_string();
    // Return is a key, as a hardware keyboard's is: a field submits on it,
    // and an editor splits its line, which is beyond the mirror.
    if text == "\n" && with(|st| st.marked.is_none()) {
        flush();
        view.handle_insert_text(&NSString::from_str(&text));
        return;
    }
    begin();
    with(|st| {
        let range = st.marked.unwrap_or(st.sel);
        st.replace(range, &text);
    });
}

pub(crate) fn delete_backward(view: &WinitView) {
    if !mirrored() {
        if with(|st| st.keys_marked.take()).is_some() {
            send(Ime::Preedit(String::new(), None));
        }
        view.handle_delete_backward();
        return;
    }
    let range = with(|st| {
        if st.sel.0 != st.sel.1 {
            return Some(st.sel);
        }
        let at = st.sel.0;
        if at == 0 {
            return None;
        }
        // The whole character before the caret: an emoji, a letter and its
        // accents.
        let r = NSString::from_str(&st.text).rangeOfComposedCharacterSequenceAtIndex(at - 1);
        Some((r.location.min(at - 1), at))
    });
    match range {
        Some(range) => {
            begin();
            with(|st| st.replace(range, ""));
        }
        // Nothing before the caret in the mirror: the line before it is the
        // application's, which a Backspace reaches.
        None => {
            flush();
            view.handle_delete_backward();
        }
    }
}

// `UITextInput`: the text.

pub(crate) fn text_in_range(range: &UITextRange) -> Option<Retained<NSString>> {
    let (s, e) = span(range)?;
    with(|st| {
        let (s, e) = (byte_of(&st.text, s), byte_of(&st.text, e));
        Some(NSString::from_str(&st.text[s..e]))
    })
}

pub(crate) fn replace_range(view: &WinitView, range: &UITextRange, text: &NSString) {
    let Some(range) = span(range) else { return };
    if !mirrored() {
        // Without text, only an insertion at the caret means anything.
        if range.0 == range.1 {
            insert_text(view, text);
        }
        return;
    }
    begin();
    let text = text.to_string();
    with(|st| st.replace(range, &text));
}

pub(crate) fn selected_text_range(mtm: MainThreadMarker) -> Option<Retained<UITextRange>> {
    let sel = with(|st| st.sel);
    Some(Range::make(mtm, sel))
}

pub(crate) fn set_selected_text_range(range: Option<&UITextRange>) {
    let Some(range) = range.and_then(span) else {
        return;
    };
    if !mirrored() {
        return;
    }
    begin();
    with(|st| st.select(range));
}

pub(crate) fn marked_text_range(mtm: MainThreadMarker) -> Option<Retained<UITextRange>> {
    let marked = with(|st| st.marked)?;
    Some(Range::make(mtm, marked))
}

pub(crate) fn set_marked_text(text: Option<&NSString>, selected: NSRange) {
    let text = text.map(|t| t.to_string()).unwrap_or_default();
    if !mirrored() {
        if text.is_empty() {
            with(|st| st.keys_marked = None);
            send(Ime::Preedit(String::new(), None));
        } else {
            let s = byte_of(&text, selected.location);
            let e = byte_of(&text, selected.location + selected.length);
            with(|st| st.keys_marked = Some(text.clone()));
            send(Ime::Preedit(text, Some((s, e))));
        }
        return;
    }
    begin();
    with(|st| {
        let range = st.marked.unwrap_or(st.sel);
        let start = range.0.min(range.1);
        st.replace(range, &text);
        let len = text.encode_utf16().count();
        if len == 0 {
            return;
        }
        st.marked = Some((start, start + len));
        let s = start + selected.location.min(len);
        let e = start + (selected.location + selected.length).min(len);
        st.sel = (s, e);
    });
}

pub(crate) fn unmark_text() {
    if !mirrored() {
        if let Some(text) = with(|st| st.keys_marked.take()) {
            send(Ime::Commit(text));
        }
        return;
    }
    if with(|st| st.marked.is_none()) {
        return;
    }
    begin();
    with(|st| st.marked = None);
}

// `UITextInput`: positions and ranges.

pub(crate) fn beginning(mtm: MainThreadMarker) -> Retained<UITextPosition> {
    Position::make(mtm, 0)
}

pub(crate) fn end(mtm: MainThreadMarker) -> Retained<UITextPosition> {
    let len = with(|st| st.len());
    Position::make(mtm, len)
}

pub(crate) fn range_between(
    mtm: MainThreadMarker,
    from: &UITextPosition,
    to: &UITextPosition,
) -> Option<Retained<UITextRange>> {
    let (a, b) = (at(from)?, at(to)?);
    Some(Range::make(mtm, (a.min(b), a.max(b))))
}

pub(crate) fn position_by(
    mtm: MainThreadMarker,
    from: &UITextPosition,
    offset: NSInteger,
) -> Option<Retained<UITextPosition>> {
    let to = at(from)?.checked_add_signed(offset)?;
    (to <= with(|st| st.len())).then(|| Position::make(mtm, to))
}

/// `UITextLayoutDirection`'s values.
const RIGHT: NSInteger = 2;
const LEFT: NSInteger = 3;
const UP: NSInteger = 4;

pub(crate) fn position_toward(
    mtm: MainThreadMarker,
    from: &UITextPosition,
    direction: NSInteger,
    offset: NSInteger,
) -> Option<Retained<UITextPosition>> {
    let from = at(from)?;
    let to = with(|st| {
        let len = st.len();
        match direction {
            // By characters, never into the middle of one.
            RIGHT | LEFT => {
                let forward = (direction == RIGHT) == (offset >= 0);
                let mut b = byte_of(&st.text, from);
                for _ in 0..offset.unsigned_abs() {
                    let next = if forward {
                        st.text[b..].chars().next().map(|c| b + c.len_utf8())
                    } else {
                        st.text[..b].chars().next_back().map(|c| b - c.len_utf8())
                    };
                    b = next?;
                }
                Some(u16_of(&st.text, b))
            }
            // The mirror is one line: up is its start, down its end.
            UP => (from > 0).then_some(0),
            _ => (from < len).then_some(len),
        }
    })?;
    Some(Position::make(mtm, to))
}

pub(crate) fn compare(a: &UITextPosition, b: &UITextPosition) -> NSComparisonResult {
    match (at(a), at(b)) {
        (Some(a), Some(b)) if a < b => NSComparisonResult::Ascending,
        (Some(a), Some(b)) if a > b => NSComparisonResult::Descending,
        _ => NSComparisonResult::Same,
    }
}

pub(crate) fn offset_between(from: &UITextPosition, to: &UITextPosition) -> NSInteger {
    match (at(from), at(to)) {
        (Some(a), Some(b)) => b as NSInteger - a as NSInteger,
        _ => 0,
    }
}

pub(crate) fn farthest(
    mtm: MainThreadMarker,
    range: &UITextRange,
    direction: NSInteger,
) -> Option<Retained<UITextPosition>> {
    let (s, e) = span(range)?;
    Some(Position::make(
        mtm,
        if matches!(direction, LEFT | UP) { s } else { e },
    ))
}

pub(crate) fn extending(
    mtm: MainThreadMarker,
    from: &UITextPosition,
    direction: NSInteger,
) -> Option<Retained<UITextRange>> {
    let from = at(from)?;
    let range = if matches!(direction, LEFT | UP) {
        (0, from)
    } else {
        (from, with(|st| st.len()))
    };
    Some(Range::make(mtm, range))
}

pub(crate) fn input_delegate() -> Option<Retained<AnyObject>> {
    with(|st| st.delegate.as_ref().and_then(Weak::load))
}

pub(crate) fn set_input_delegate(delegate: Option<&AnyObject>) {
    with(|st| st.delegate = delegate.map(Weak::new));
}

pub(crate) fn tokenizer(view: &WinitView) -> Retained<UITextInputStringTokenizer> {
    let mtm = MainThreadMarker::from(view);
    TOKENIZER.with(|t| {
        t.borrow_mut()
            .get_or_insert_with(|| unsafe {
                msg_send![UITextInputStringTokenizer::alloc(mtm), initWithTextInput: view]
            })
            .clone()
    })
}

// `UITextInput`: geometry, which only the caret has.

pub(crate) fn caret_rect() -> CGRect {
    let r = with(|st| st.caret_rect);
    CGRect::new(r.origin, CGSize::new(2.0, r.size.height))
}

pub(crate) fn first_rect() -> CGRect {
    with(|st| st.caret_rect)
}

pub(crate) fn selection_rects() -> Retained<NSArray<AnyObject>> {
    NSArray::new()
}

pub(crate) fn closest_position(mtm: MainThreadMarker) -> Retained<UITextPosition> {
    let caret = with(|st| st.caret());
    Position::make(mtm, caret)
}

pub(crate) fn closest_position_within(
    mtm: MainThreadMarker,
    range: &UITextRange,
) -> Option<Retained<UITextPosition>> {
    let (s, e) = span(range)?;
    let caret = with(|st| st.caret());
    Some(Position::make(mtm, caret.clamp(s, e)))
}

pub(crate) fn character_range_at(mtm: MainThreadMarker) -> Retained<UITextRange> {
    let caret = with(|st| st.caret());
    Range::make(mtm, (caret, caret))
}

// The trackpad.

pub(crate) fn floating(step: Floating) {
    flush();
    push(Event::FloatingCursor(step));
}

pub(crate) fn point(p: CGPoint) -> LogicalPosition<f64> {
    LogicalPosition::new(p.x as f64, p.y as f64)
}

// `UITextInputTraits`, by the kind of text.

/// `(keyboardType, autocapitalizationType, autocorrectionType,
/// spellCheckingType, smartDashesType, secureTextEntry)`, as UIKit numbers
/// them.
pub(crate) fn traits() -> (NSInteger, NSInteger, NSInteger, NSInteger, NSInteger, bool) {
    // Defaults: the default keyboard, sentences, and the system's choice.
    const SENTENCES: NSInteger = 2;
    const NO: NSInteger = 1;
    match with(|st| st.kind) {
        None | Some(Kind::Text) => (0, SENTENCES, 0, 0, 0, false),
        Some(Kind::Prose) => (0, SENTENCES, 0, 0, NO, false),
        Some(Kind::Email) => (7, 0, NO, NO, NO, false),
        Some(Kind::Password) => (0, 0, NO, NO, NO, true),
        Some(Kind::Url) => (3, 0, NO, NO, NO, false),
        Some(Kind::Number) => (2, 0, NO, NO, NO, false),
    }
}

// Positions and ranges, as UIKit holds them.

define_class!(
    #[unsafe(super(UITextPosition, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WinitTextPosition"]
    #[ivars = usize]
    struct Position;

    unsafe impl NSObjectProtocol for Position {}
);

impl Position {
    fn make(mtm: MainThreadMarker, at: usize) -> Retained<UITextPosition> {
        let this = Self::alloc(mtm).set_ivars(at);
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

define_class!(
    #[unsafe(super(UITextRange, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WinitTextRange"]
    #[ivars = (usize, usize)]
    struct Range;

    impl Range {
        #[unsafe(method(isEmpty))]
        fn is_empty(&self) -> bool {
            let (s, e) = *self.ivars();
            s == e
        }

        #[unsafe(method_id(start))]
        fn start(&self) -> Retained<UITextPosition> {
            Position::make(MainThreadMarker::from(self), self.ivars().0)
        }

        #[unsafe(method_id(end))]
        fn end(&self) -> Retained<UITextPosition> {
            Position::make(MainThreadMarker::from(self), self.ivars().1)
        }
    }

    unsafe impl NSObjectProtocol for Range {}
);

impl Range {
    fn make(mtm: MainThreadMarker, (s, e): (usize, usize)) -> Retained<UITextRange> {
        let this = Self::alloc(mtm).set_ivars((s.min(e), s.max(e)));
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        this.into_super()
    }
}

/// Where a position of ours is, in UTF-16 units; `None` for one UIKit made.
fn at(p: &UITextPosition) -> Option<usize> {
    let p = p.downcast_ref::<Position>()?;
    Some(*p.ivars())
}

fn span(r: &UITextRange) -> Option<(usize, usize)> {
    let r = r.downcast_ref::<Range>()?;
    Some(*r.ivars())
}

/// The byte of `s` where UTF-16 unit `at` falls, clamped to `s`; inside a
/// surrogate pair, the character's start.
fn byte_of(s: &str, at: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        let next = n + c.len_utf16();
        if next > at {
            return i;
        }
        n = next;
    }
    s.len()
}

/// The UTF-16 unit of byte `at` of `s`; inside a character, its start.
fn u16_of(s: &str, at: usize) -> usize {
    let mut at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    s[..at].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_and_bytes_meet_on_characters() {
        let s = "a😀é";
        assert_eq!(byte_of(s, 0), 0);
        assert_eq!(byte_of(s, 1), 1);
        // Inside the surrogate pair: the emoji's start.
        assert_eq!(byte_of(s, 2), 1);
        assert_eq!(byte_of(s, 3), 5);
        assert_eq!(byte_of(s, 4), 7);
        assert_eq!(byte_of(s, 9), 7);
        assert_eq!(u16_of(s, 5), 3);
        assert_eq!(u16_of(s, 3), 1);
        assert_eq!(u16_of(s, 7), 4);
    }

    #[test]
    fn a_composition_replaces_the_selection_and_marks_itself() {
        let mut st = State::new();
        st.kind = Some(Kind::Prose);
        st.text = "kana ".into();
        st.sel = (5, 5);
        st.replace((5, 5), "か");
        st.marked = Some((5, 6));
        let m = st.mirror();
        assert_eq!(m.text, "kana か");
        assert_eq!(m.composing, Some((5, 8)));
        assert_eq!(m.caret, 8);
    }

    #[test]
    fn a_backward_selection_keeps_its_anchor() {
        let mut st = State::new();
        st.text = "hello".into();
        st.sel = (1, 4);
        st.backward = true;
        let m = st.mirror();
        assert_eq!((m.anchor, m.caret), (4, 1));
        st.select((0, 4));
        let m = st.mirror();
        assert_eq!((m.anchor, m.caret), (4, 0));
    }
}
