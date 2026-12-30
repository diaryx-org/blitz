//! leaf patch: a window is drawn on the display's ticks, from the run loop.
//!
//! A redraw used to be `setNeedsDisplay`, and the drawing `drawRect:`, which UIKit calls as it
//! commits a screen update. There a frame waited for a drawable with the commit held open, and no
//! touch was heard until it was done. Here a redraw is a flag, and a `CADisplayLink` delivers
//! `RedrawRequested` for it: once a refresh of the display at most, between the run loop's other
//! work. A renderer that can say whether the screen has room for a frame ([`set_ready`]) has the
//! ticks it has none on passed over.

use std::cell::{Cell, OnceCell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::{Retained, Weak};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, available, class, define_class, msg_send, sel,
};
use objc2_foundation::{NSObject, NSRunLoop, NSRunLoopCommonModes};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange};
use winit_core::event::WindowEvent;

use super::app_state::{self, EventWrapper};
use super::view::WinitView;

/// How many ticks go by with nothing to draw before the link is paused. A link that is running
/// hears a redraw on the very next tick; one that is paused takes a tick or two to start.
const IDLE_TICKS: u32 = 30;

/// How many ticks with something to draw are looked back on to say whether the screen's highest rate
/// is kept up with, and how many of them passed over say it is not.
const LOOK_BACK: u32 = 24;
const TOO_MANY: u32 = 5;

/// How many ticks of a motion go by before any are looked back on: the GPU, slowed down while there
/// was nothing to draw, takes about that long to be fast again. And how many ticks without a thing
/// to draw make what follows a new motion.
const WARMING: u32 = 24;
const RESTED: u32 = 8;

/// The rates a window is drawn at, each while the one before it is not kept up with: those between
/// 60 and 120 that a 120 Hz screen can show evenly.
const RATES: [f32; 3] = [120.0, 80.0, 60.0];

/// How long a lower rate is kept before the one above it is tried again: at first, and at most,
/// after it failed again and again. [`LASTED`] looks back without a failure make it the first anew.
const HELD: Duration = Duration::from_secs(1);
const HELD_AT_MOST: Duration = Duration::from_secs(60);
const LASTED: u32 = 20;

static READY: OnceLock<fn(bool) -> bool> = OnceLock::new();
static GAVE_UP: OnceLock<fn(GaveUp)> = OnceLock::new();
static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// Whether a frame has been passed over and is waiting to hear of room.
static WAITS: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The view whose frame waits, on the main thread.
    static WAITING: RefCell<Weak<WinitView>> = RefCell::default();
}

/// Have every tick that has something to draw ask `ready` first, and pass it over when a frame
/// drawn now would have to wait for the screen. The frame is drawn when [`room`] is called, or on
/// the first tick after that has room. The first given is kept.
///
/// `ready` is told whether to presume that a frame due on the screen is there, though the system
/// has not said so: it says so late for the frames to come 120 or 80 times a second.
pub fn set_ready(ready: fn(bool) -> bool) {
    let _ = READY.set(ready);
}

/// A rate that was given up, for a log.
#[derive(Clone, Copy, Debug)]
pub struct GaveUp {
    pub rate: f32,
    /// How many of the ticks looked back on had nothing drawn before the next.
    pub missed: u32,
    pub ticks: u32,
    /// How long the frames in them took to draw, in milliseconds: the mean, and the longest.
    pub drawing: (f64, f64),
}

/// Have `told` called on the main thread each time a rate is given up. The first given is kept.
pub fn on_gave_up(told: fn(GaveUp)) {
    let _ = GAVE_UP.set(told);
}

/// The screen has room for a frame again: one that was passed over is drawn now, and not at the
/// next tick, which would lose the rest of this one. Called from any thread.
pub fn room() {
    if !WAITS.swap(false, Ordering::AcqRel) {
        return;
    }
    DispatchQueue::main().exec_async(|| {
        if let Some(view) = WAITING.with_borrow(Weak::load) {
            draw(&view);
        }
    });
}

/// How many ticks have gone by, since the program started, with nothing drawn from one to the next
/// for want of room on the screen.
pub fn passed_over() -> u64 {
    PASSED_OVER.load(Ordering::Relaxed)
}

/// How frames have followed one another since the program started.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pace {
    /// How many came under 10 ms after the one before, under 15, under 20, under 30, and later than
    /// that but within a tenth of a second.
    pub gaps: [u32; 5],
    /// How many frames a second are asked for now.
    pub rate: f32,
    /// Whether that is for the battery's sake or the heat's.
    pub spared: bool,
    /// How long the display's last tick was, in milliseconds: what it was given to show.
    pub tick: f64,
    /// How many times each rate but the lowest was given up.
    pub given_up: [u32; RATES.len() - 1],
}

/// What came before the frame being drawn, since the one before it; times are in milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct Before {
    /// The display's ticks, and the longest there was none for while the frame was wanted.
    pub ticks: u32,
    pub no_tick: f64,
    /// How long ago the frame was asked for.
    pub asked: f64,
    /// How long the frame before this took to draw, its waits included.
    pub drawing: f64,
    /// How old a touch was when UIKit told of it, at most.
    pub late_touch: f64,
}

thread_local! {
    static BEFORE: Cell<Before> = Cell::default();
    static LATE_TOUCH: Cell<f64> = const { Cell::new(0.0) };
}

/// What came before the frame being drawn, asked on the main thread.
pub fn before() -> Before {
    BEFORE.get()
}

/// A touch was heard of, which happened at `timestamp`, in seconds of the system's uptime.
pub(crate) fn touched(timestamp: f64) {
    // SAFETY: `NSProcessInfo` is had on every system, and `systemUptime` is a double.
    let now: f64 = unsafe {
        let info: Retained<NSObject> = msg_send![class!(NSProcessInfo), processInfo];
        msg_send![&*info, systemUptime]
    };
    LATE_TOUCH.set(LATE_TOUCH.get().max((now - timestamp) * 1000.0));
}

/// Whether the phone is saving its battery (iOS then shows 60 a second itself) or is hot.
fn to_be_spared() -> bool {
    const SERIOUS: isize = 2;
    // SAFETY: `NSProcessInfo` is had on every system, and these return what they are said to.
    unsafe {
        let info: Retained<NSObject> = msg_send![class!(NSProcessInfo), processInfo];
        let low_power: bool = msg_send![&*info, isLowPowerModeEnabled];
        let heat: isize = msg_send![&*info, thermalState];
        low_power || heat >= SERIOUS
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

thread_local! {
    static PACE: Cell<Pace> = Cell::default();
}

/// How frames have followed one another, asked on the main thread.
pub fn pace() -> Pace {
    PACE.get()
}

/// When a view is drawn.
#[derive(Default)]
pub(crate) struct Frames {
    /// Whether a redraw was asked for and has not been delivered.
    asked: Cell<bool>,
    /// The ticks since the last redraw.
    idle: Cell<u32>,
    /// Whether the last tick was passed over, and nothing has been drawn since.
    owed: Cell<bool>,
    /// The ticks looked back on, and how many of them had nothing drawn before the next.
    looked_back: Cell<(u32, u32)>,
    /// The ticks of this motion, up to [`WARMING`].
    warm: Cell<u32>,
    /// Which of [`RATES`] is kept to, since when, and for how long at least.
    rate: Cell<usize>,
    since: Cell<Option<Instant>>,
    held: Cell<Duration>,
    /// How many times it was looked back since, and nothing had failed.
    lasted: Cell<u32>,
    /// What [`before`] is made of.
    asked_at: Cell<Option<Instant>>,
    ticked_at: Cell<Option<Instant>>,
    ticks: Cell<u32>,
    no_tick: Cell<f64>,
    drawing: Cell<f64>,
    /// The frames drawn since it was last looked back, how long they took and the longest.
    drew: Cell<(u32, f64, f64)>,
    drawn: Cell<Option<Instant>>,
    link: OnceCell<Retained<CADisplayLink>>,
}

impl Frames {
    /// Have `view`, whose frames these are, drawn on the next tick.
    pub(crate) fn ask(&self, view: &WinitView) {
        if !self.asked.replace(true) {
            self.asked_at.set(Some(Instant::now()));
            self.ticked_at.set(None);
        }
        if self.idle.replace(0) >= RESTED {
            self.warm.set(0);
            self.looked_back.set((0, 0));
        }
        let link = self.link.get_or_init(|| start(view));
        if link.isPaused() {
            self.climb(link);
            link.setPaused(false);
        }
    }

    /// A tick had something to draw, and the one before it `missed`: it was passed over, and its
    /// frame was not drawn since. (With two frames under way the screen most often says it has
    /// room just after a tick, and the frame is drawn then: nothing is lost by that.) Frames that
    /// cannot keep up with 120 a second come bunched, now 8 ms apart and now 25; 60 a second come
    /// evenly.
    fn ticked(&self, link: &CADisplayLink, missed: bool) {
        if missed {
            PASSED_OVER.fetch_add(1, Ordering::Relaxed);
        }
        if self.warm.get() < WARMING {
            self.warm.set(self.warm.get() + 1);
            return;
        }
        let (ticks, over) = self.looked_back.get();
        let (ticks, over) = (ticks + 1, over + u32::from(missed));
        self.looked_back.set((ticks, over));
        if ticks < LOOK_BACK {
            return;
        }
        self.looked_back.set((0, 0));
        let (frames, took, longest) = self.drew.take();
        // Low Power Mode may come or go in the middle of a motion. While it is on nothing is learnt
        // of what the phone keeps up with.
        let was_spared = PACE.get().spared;
        self.set_rate(link, self.rate.get());
        if was_spared || PACE.get().spared {
            return;
        }
        if over < TOO_MANY {
            self.lasted.set(self.lasted.get() + 1);
            if over == 0 {
                self.climb(link);
            }
            return;
        }
        if self.rate.get() + 1 < RATES.len() {
            // One that fails soon after it was tried is not tried again so soon.
            let held = if self.lasted.replace(0) < LASTED {
                (self.held.get() * 2).clamp(HELD, HELD_AT_MOST)
            } else {
                HELD
            };
            self.held.set(held);
            self.since.set(Some(Instant::now()));
            let mut pace = PACE.get();
            if let Some(told) = GAVE_UP.get() {
                told(GaveUp {
                    rate: pace.rate,
                    missed: over,
                    ticks,
                    drawing: (took / f64::from(frames.max(1)), longest),
                });
            }
            pace.given_up[self.rate.get()] += 1;
            PACE.set(pace);
            self.set_rate(link, self.rate.get() + 1);
        }
    }

    /// Whether a frame due on the screen is presumed there. At 60 a second there is time to hear of
    /// it, and nothing is waited for.
    fn presuming(&self) -> bool {
        !PACE.get().spared && self.rate.get() + 1 < RATES.len()
    }

    /// Try the next higher rate, if this one has been kept to long enough.
    fn climb(&self, link: &CADisplayLink) {
        let due = self.since.get().is_some_and(|since| since.elapsed() >= self.held.get());
        let rate = self.rate.get();
        if due && rate > 0 {
            self.since.set(Some(Instant::now()));
            self.lasted.set(0);
            self.set_rate(link, rate - 1);
        } else {
            self.set_rate(link, rate);
        }
    }

    fn set_rate(&self, link: &CADisplayLink, rate: usize) {
        let spared = to_be_spared();
        let pace = PACE.get();
        // What failed before or during is not held against the phone after.
        let rate = if pace.spared && !spared {
            self.since.set(None);
            self.held.set(Duration::ZERO);
            self.lasted.set(0);
            0
        } else {
            rate
        };
        self.rate.set(rate);
        let rate = if spared { 60.0 } else { RATES[rate] };
        if pace.rate != rate || pace.spared != spared {
            set_rate(link, rate);
            self.looked_back.set((0, 0));
            PACE.set(Pace { rate, spared, ..pace });
        }
    }

    fn count_gap(&self) {
        let now = Instant::now();
        let Some(before) = self.drawn.replace(Some(now)) else { return };
        let bucket = match (now - before).as_millis() {
            0..10 => 0,
            10..15 => 1,
            15..20 => 2,
            20..30 => 3,
            30..100 => 4,
            _ => return,
        };
        let mut pace = PACE.get();
        pace.gaps[bucket] += 1;
        PACE.set(pace);
    }
}

/// Draw `view`, if a redraw was asked for and the screen has room. Says whether it was drawn.
fn draw(view: &WinitView) -> bool {
    let frames = view.frames();
    // A view not in a window yet is drawn once it is: what was asked waits.
    let Some(window) = view.winit_window() else { return false };
    if !frames.asked.get() {
        return false;
    }
    if let Some(ready) = READY.get() {
        // Said before asking, so that room made in between is heard of.
        WAITING.set(Weak::from(view));
        WAITS.store(true, Ordering::Release);
        if !ready(frames.presuming()) {
            return false;
        }
        WAITS.store(false, Ordering::Release);
    }
    frames.asked.set(false);
    frames.owed.set(false);
    frames.count_gap();
    BEFORE.set(Before {
        ticks: frames.ticks.replace(0),
        no_tick: frames.no_tick.replace(0.0),
        asked: frames.asked_at.take().map_or(0.0, ms),
        drawing: frames.drawing.get(),
        late_touch: LATE_TOUCH.replace(0.0),
    });
    let began = Instant::now();
    app_state::handle_nonuser_event(
        MainThreadMarker::from(view),
        EventWrapper::Window { window_id: window.id(), event: WindowEvent::RedrawRequested },
    );
    let took = ms(began);
    frames.drawing.set(took);
    let (drew, all, longest) = frames.drew.get();
    frames.drew.set((drew + 1, all + took, longest.max(took)));
    true
}

/// Have the link tick up to `rate` times a second, and no fewer than 60.
fn set_rate(link: &CADisplayLink, rate: f32) {
    if available!(ios = 15.0, tvos = 15.0, visionos = 1.0) {
        // An iPhone gives more than 60 only to an app whose Info.plist has
        // `CADisableMinimumFrameDurationOnPhone`.
        link.setPreferredFrameRateRange(CAFrameRateRange {
            minimum: 60.0,
            maximum: rate,
            preferred: rate,
        });
    }
}

fn start(view: &WinitView) -> Retained<CADisplayLink> {
    let ticker = Ticker::new(MainThreadMarker::from(view), view);
    // SAFETY: `tick:` takes the link, as a display link's selector does.
    let link = unsafe { CADisplayLink::displayLinkWithTarget_selector(&ticker, sel!(tick:)) };
    view.frames().set_rate(&link, 0);
    // The common modes, so that a frame is drawn while UIKit tracks a touch of its own.
    // SAFETY: the main run loop, on the main thread.
    unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    link
}

define_class!(
    /// The link's target. A link keeps its target alive, so this holds the view weakly.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WinitFrameTicker"]
    #[ivars = Weak<WinitView>]
    struct Ticker;

    impl Ticker {
        #[unsafe(method(tick:))]
        fn tick(&self, link: &CADisplayLink) {
            let Some(view) = self.ivars().load() else {
                link.invalidate();
                return;
            };
            let frames = view.frames();
            frames.ticks.set(frames.ticks.get() + 1);
            let tick = (link.targetTimestamp() - link.timestamp()) * 1000.0;
            PACE.set(Pace { tick, ..PACE.get() });
            if frames.asked.get() {
                // Since it was asked for, or since the last tick after that.
                let since = frames.ticked_at.replace(Some(Instant::now()));
                let none = since.or(frames.asked_at.get()).map_or(0.0, ms);
                frames.no_tick.set(frames.no_tick.get().max(none));
                frames.idle.set(0);
                let missed = frames.owed.get();
                let drew = draw(&view);
                frames.owed.set(!drew);
                frames.ticked(link, missed);
                return;
            }
            frames.idle.set(frames.idle.get() + 1);
            if frames.idle.get() >= IDLE_TICKS {
                link.setPaused(true);
            }
        }
    }
);

impl Ticker {
    fn new(mtm: MainThreadMarker, view: &WinitView) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Weak::from(view));
        // SAFETY: `NSObject`'s `init` has the right signature.
        unsafe { msg_send![super(this), init] }
    }
}
