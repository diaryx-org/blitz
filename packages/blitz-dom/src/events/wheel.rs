use blitz_traits::{
    events::{BlitzWheelEvent, BlitzWheelPhase, BlitzWheelSource},
    node_id::NodeId,
};

use crate::BaseDocument;
use crate::overscroll::{Overscroll, Pull, now_ms};
use crate::util::Point;

/// The axes a wheel event's default scroll moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WheelAxes {
    #[default]
    Both,
    Horizontal,
    Vertical,
}

/// Locks a trackpad scroll gesture to its main axis, as browsers do. Swipes are rarely
/// straight, so without a lock a vertical swipe also nudges horizontal scrollers sideways.
///
/// Each event is locked by the gesture's recent movement, as in Chromium: to an axis while
/// the movement mostly follows it, and to neither while it is diagonal. So a gesture that
/// turns unlocks and can lock again. Momentum scrolling carries on from the gesture it
/// follows. Events from devices that report no gestures scroll as they come.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum WheelGesture {
    /// No gesture is under way: events scroll both axes.
    #[default]
    Idle,
    /// A gesture is under way. `recent` is how far it has moved along each axis, counting
    /// each event's movement for less as newer events arrive.
    Active { recent: (f64, f64) },
    /// The fingers have lifted from a gesture. Momentum scrolling that follows directly
    /// carries on from its recent movement.
    Lifted { recent: (f64, f64) },
}

impl WheelGesture {
    /// An event locks to an axis when the recent movement along that axis is at least this
    /// many times the movement along the other.
    const LOCK_RATIO: f64 = 2.0;
    /// How much of the recent movement is kept each time an event arrives.
    const DECAY: f64 = 0.8;

    /// Place a wheel event in the gesture, returning the axes its default scroll moves.
    ///
    /// Every wheel event must pass through here exactly once, including those whose default
    /// scroll is prevented, or the gesture loses track of where it starts and ends.
    pub(crate) fn track(&mut self, event: &BlitzWheelEvent) -> WheelAxes {
        if event.source == BlitzWheelSource::Wheel {
            *self = Self::Idle;
            return WheelAxes::Both;
        }

        let started = event.phase == BlitzWheelPhase::Started;
        let recent = match *self {
            Self::Lifted { recent } if started && event.source == BlitzWheelSource::Momentum => {
                recent
            }
            _ if started => (0.0, 0.0),
            Self::Active { recent } => recent,
            Self::Idle | Self::Lifted { .. } => {
                *self = Self::Idle;
                return WheelAxes::Both;
            }
        };

        let (x, y) = event.delta.to_pixels(WHEEL_LINE_PX);
        let x = recent.0 * Self::DECAY + x.abs();
        let y = recent.1 * Self::DECAY + y.abs();
        let axes = if y >= x * Self::LOCK_RATIO {
            WheelAxes::Vertical
        } else if x >= y * Self::LOCK_RATIO {
            WheelAxes::Horizontal
        } else {
            WheelAxes::Both
        };

        *self = match event.phase {
            BlitzWheelPhase::Ended if event.source == BlitzWheelSource::Finger => {
                Self::Lifted { recent: (x, y) }
            }
            BlitzWheelPhase::Ended | BlitzWheelPhase::Cancelled => Self::Idle,
            BlitzWheelPhase::Started | BlitzWheelPhase::Moved => Self::Active { recent: (x, y) },
        };
        axes
    }
}

/// How far (in CSS pixels) a wheel event scrolls for each line of its delta.
const WHEEL_LINE_PX: f64 = 20.0;

pub(crate) fn handle_wheel(doc: &mut BaseDocument, _: NodeId, event: BlitzWheelEvent) {
    let (scroll_x, scroll_y) = event.delta.to_pixels(WHEEL_LINE_PX);
    let (scroll_x, scroll_y) = match doc.wheel_gesture.track(&event) {
        WheelAxes::Both => (scroll_x, scroll_y),
        WheelAxes::Horizontal => (scroll_x, 0.0),
        WheelAxes::Vertical => (0.0, scroll_y),
    };

    let overscroll = overscroll(doc, &event, scroll_x, scroll_y);
    let hovered = doc.get_hover_node_id();
    let has_changed = doc.scroll_chain_with(hovered, scroll_x, scroll_y, overscroll);
    if has_changed {
        doc.shell_provider.request_redraw();
    }
    // One throw bounces once: what is left of its momentum stops at the end.
    if event.source == BlitzWheelSource::Momentum && doc.is_springing() {
        doc.wheel_momentum.spent = true;
    }
    release_wheel(doc, &event);
}

/// When the last wheel event came, and whether the momentum under way has bounced off an end.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WheelMomentum {
    last_seen_time: f64,
    spent: bool,
}

/// How a wheel event stretches what it scrolls to the end of. Fingers on a trackpad hold it, and
/// their momentum throws it. A mouse wheel, and a device that says nothing of when the fingers
/// lift, stop there: nothing would let the scroller go.
fn overscroll(
    doc: &mut BaseDocument,
    event: &BlitzWheelEvent,
    scroll_x: f64,
    scroll_y: f64,
) -> Option<Overscroll> {
    let now = now_ms();
    let since = (now - doc.wheel_momentum.last_seen_time).clamp(4.0, 50.0);
    doc.wheel_momentum.last_seen_time = now;
    let pull = match event.source {
        BlitzWheelSource::Momentum if doc.wheel_momentum.spent => return None,
        BlitzWheelSource::Momentum => Pull::Thrown(Point {
            x: -scroll_x / since,
            y: -scroll_y / since,
        }),
        source => {
            doc.wheel_momentum.spent = false;
            if source != BlitzWheelSource::Finger {
                return None;
            }
            Pull::Held
        }
    };
    Some(Overscroll::new(pull, scroll_x, scroll_y))
}

/// Let go of what a trackpad scroll stretched, as the fingers lift. The spring takes it back,
/// and the momentum that follows does not stretch it again.
pub(crate) fn release_wheel(doc: &mut BaseDocument, event: &BlitzWheelEvent) {
    if event.source == BlitzWheelSource::Finger
        && matches!(
            event.phase,
            BlitzWheelPhase::Ended | BlitzWheelPhase::Cancelled
        )
        && doc.release_stretch(Point::ZERO)
    {
        doc.wheel_momentum.spent = true;
    }
}
