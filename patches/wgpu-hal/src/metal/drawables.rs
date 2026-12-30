//! leaf patch: whether a frame can start without waiting for the screen, on iOS.
//!
//! `-[CAMetalLayer nextDrawable]` waits when every drawable is in use, on the thread that draws,
//! which on iOS is the one that hears touches. An app that asks [`drawable_free`] first can leave
//! the frame for the display's next refresh instead.
//!
//! The count is the process's, not a surface's, as an iOS app has one surface.

use alloc::vec::Vec;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_metal::MTLDrawable;
use objc2_quartz_core::CAMetalDrawable;

/// How many may be waiting for the screen before the next would be waited for: a layer has three
/// (`maximumDrawableCount`, at wgpu's usual latency of two), and shows one of them.
const WAITING: usize = 2;

/// How long a drawable is believed to be waiting. One dropped without being presented never says
/// so, and must not hold up every frame after it.
const LOST: Duration = Duration::from_millis(500);

/// When each drawable that has not reached the screen was acquired, with its number.
static ACQUIRED: Mutex<(u64, Vec<(u64, Instant, f64)>)> = Mutex::new((0, Vec::new()));

/// The last frames' times, in milliseconds.
static TIMES: Mutex<Times> = Mutex::new(Times {
    gpu: Vec::new(),
    screen: Vec::new(),
    told: Vec::new(),
    waited: Vec::new(),
});

/// How many frames' times are kept.
const KEPT: usize = 240;

/// How long the last frames took, in milliseconds, the oldest first.
#[derive(Clone, Debug, Default)]
pub struct Times {
    /// From the GPU's start on a frame to its end.
    pub gpu: Vec<f32>,
    /// From a drawable's being acquired to its reaching the screen.
    pub screen: Vec<f32>,
    /// From its reaching the screen to this process's being told.
    pub told: Vec<f32>,
    /// What `nextDrawable` took.
    pub waited: Vec<f32>,
}

pub fn frame_times() -> Times {
    TIMES.lock().unwrap().clone()
}

fn keep(times: &mut Vec<f32>, ms: f32) {
    if times.len() == KEPT {
        times.remove(0);
    }
    times.push(ms);
}

/// The GPU was at a frame for so many seconds.
pub(super) fn drawn(seconds: f64) {
    keep(&mut TIMES.lock().unwrap().gpu, (seconds * 1000.0) as f32);
}

/// `nextDrawable` was called at `since`, and has returned.
pub(super) fn waited(since: Instant) {
    keep(
        &mut TIMES.lock().unwrap().waited,
        since.elapsed().as_secs_f32() * 1000.0,
    );
}

/// The system's uptime in seconds, which is what `presentedTime` is told in.
fn uptime() -> f64 {
    use objc2::{class, msg_send, rc::Retained, runtime::NSObject};
    // SAFETY: `NSProcessInfo` is had on every system, and `systemUptime` is a double.
    unsafe {
        let info: Retained<NSObject> = msg_send![class!(NSProcessInfo), processInfo];
        msg_send![&*info, systemUptime]
    }
}

/// Told of every drawable that reaches the screen.
static SHOWN: OnceLock<fn()> = OnceLock::new();

/// Have `shown` called, on a thread of Metal's, each time a drawable reaches the screen, when
/// [`drawable_free`] may have changed its answer. The first given is kept.
pub fn on_drawable_shown(shown: fn()) {
    let _ = SHOWN.set(shown);
}

/// Whether a frame drawn now would get its drawable without waiting for one. `presuming`, that one
/// that is due on the screen is there, though it was not told of yet.
pub fn drawable_free(presuming: bool) -> bool {
    let mut acquired = ACQUIRED.lock().unwrap();
    acquired.1.retain(|(_, at, _)| at.elapsed() < LOST);
    acquired.1.len() < WAITING + usize::from(presuming)
}

pub(super) fn acquired(drawable: &ProtocolObject<dyn CAMetalDrawable>) {
    // The simulator's drawables may not have it.
    if !drawable.respondsToSelector(objc2::sel!(addPresentedHandler:)) {
        return;
    }
    let number = {
        let mut acquired = ACQUIRED.lock().unwrap();
        acquired.0 += 1;
        let number = acquired.0;
        acquired.1.push((number, Instant::now(), uptime()));
        number
    };
    let presented = block2::RcBlock::new(
        move |shown: core::ptr::NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let at = {
                let mut acquired = ACQUIRED.lock().unwrap();
                let at = acquired.1.iter().position(|(n, ..)| *n == number);
                at.map(|i| acquired.1.remove(i).2)
            };
            if let Some(at) = at {
                // SAFETY: the drawable the handler is given lives while it runs, and
                // `presentedTime` is a `CFTimeInterval`, a double.
                let presented: f64 = unsafe { objc2::msg_send![shown.as_ref(), presentedTime] };
                // Zero is one that was never shown.
                if presented > 0.0 {
                    let mut times = TIMES.lock().unwrap();
                    keep(&mut times.screen, ((presented - at) * 1000.0) as f32);
                    keep(&mut times.told, ((uptime() - presented) * 1000.0) as f32);
                }
            }
            if let Some(shown) = SHOWN.get() {
                shown();
            }
        },
    );
    // SAFETY: the block takes what a presented handler is given, and may run on any thread.
    unsafe { drawable.addPresentedHandler(block2::RcBlock::as_ptr(&presented)) };
}
