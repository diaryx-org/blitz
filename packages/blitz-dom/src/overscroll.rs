//! PATCH(diaryx): overscroll. A scroller pulled past an end stretches, giving less the further
//! it is pulled, and springs back once it is let go, as a phone's scroll view does: that is how
//! it says there is no more. A scroll thrown at an end carries on past it and comes back.
//!
//! What stretches is what a hand moves: a finger's pan and its fling, and a trackpad's scroll
//! and its momentum. A mouse wheel, a scrollbar's thumb, the keys and a script stop at the end.
//! Scroll that nothing in the chain could take stretches the outermost scroller the chain
//! reached, unless its `overscroll-behavior` is `none`; `contain` ends the chain, so it is the
//! scroller so marked that stretches. One with nothing to scroll does not stretch.
//!
//! A stretched scroller's offset is really past its range, so painting, hit testing and `scroll`
//! events see it where it is drawn, as in Safari. Layout, which keeps an offset within its
//! range, lets a stretch by ([`BaseDocument::widen_by_stretch`]).
//!
//! The numbers are UIKit's, and those of the scrollers that unit draws itself (`unit::scroll`),
//! so that the two feel alike.

use blitz_traits::node_id::NodeId;
use style::values::computed::OverscrollBehavior;
use web_time::{SystemTime, UNIX_EPOCH};

use crate::BaseDocument;
use crate::scrolling::ScrollTarget;
use crate::util::Point;

/// How stiff the band is: a pull of `x` past the end of a scroller `d` long shows as
/// `(1 - 1 / (x * RUBBER / d + 1)) * d`.
const RUBBER: f64 = 0.55;
/// How quickly the critically damped spring settles, per millisecond.
const SPRING: f64 = 0.012;
/// A stretch is over once it is within half a pixel of the end and this slow, in CSS pixels a
/// millisecond.
const STOPPED: f64 = 0.01;

/// How scroll that is past an end stretches the scroller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Pull {
    /// Fingers hold the scroller: it stays stretched until they let go.
    Held,
    /// It is moving by itself, at this velocity in CSS pixels a millisecond (of the offset): it
    /// carries on past the end and comes back.
    Thrown(Point<f64>),
}

/// The overscroll of a [`ScrollRequest`](crate::scrolling::ScrollRequest) as it passes along
/// the scroll chain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Overscroll {
    pub(crate) pull: Pull,
    /// The axes a stretch may begin on: the one a gesture mostly moves along, so that a crooked
    /// vertical scroll does not pull a row sideways.
    pub(crate) axes: Point<bool>,
    /// The outermost scroller with something to scroll the chain has passed, on each axis.
    pub(crate) scroller: Point<Option<ScrollTarget>>,
}

impl Overscroll {
    /// The overscroll of a gesture that has lately moved by `x` and `y`.
    pub(crate) fn new(pull: Pull, x: f64, y: f64) -> Self {
        Self {
            pull,
            axes: Point {
                x: x.abs() > y.abs(),
                y: y.abs() >= x.abs(),
            },
            scroller: Point { x: None, y: None },
        }
    }
}

/// A scroller that is past an end.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stretch {
    target: ScrollTarget,
    /// How far past the end it is drawn: below zero past the start, above it past the end.
    by: Point<f64>,
    /// The spring back, or `None` while fingers hold it.
    spring: Option<Spring>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Spring {
    last_seen_time: f64,
    velocity: Point<f64>,
}

/// How far a pull of `x` shows, in a scroller `d` long.
fn give(x: f64, d: f64) -> f64 {
    x.signum() * (1.0 - 1.0 / (x.abs() * RUBBER / d + 1.0)) * d
}

/// The pull that shows as `by`: [`give`]'s inverse.
fn pull(by: f64, d: f64) -> f64 {
    let share = (by.abs() / d).min(0.99);
    by.signum() * (1.0 / (1.0 - share) - 1.0) * d / RUBBER
}

/// Where a spring is after `dt` milliseconds, and how fast, from `x` away from rest at `v`.
fn spring(x: f64, v: f64, dt: f64) -> (f64, f64) {
    let e = (-SPRING * dt).exp();
    let k = v + SPRING * x;
    let next = (x + k * dt) * e;
    // A throw back towards the page that would carry past the end stops at it.
    if x != 0.0 && next * x <= 0.0 {
        return (0.0, 0.0);
    }
    (next, (v - SPRING * dt * k) * e)
}

/// The fastest a scroller `d` long is thrown past its end: a throw goes `v / (SPRING * e)`
/// past it, and so at most half the scroller.
fn fastest(d: f64) -> f64 {
    d * 0.5 * SPRING * std::f64::consts::E
}

pub(crate) fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0
}

fn along(offset: Point<f64>, min: Point<f64>, max: Point<f64>, by: Point<f64>) -> Point<f64> {
    let axis = |offset: f64, min: f64, max: f64, by: f64| {
        if by < 0.0 {
            min + by
        } else if by > 0.0 {
            max + by
        } else {
            offset.clamp(min, max)
        }
    };
    Point {
        x: axis(offset.x, min.x, max.x, by.x),
        y: axis(offset.y, min.y, max.y, by.y),
    }
}

impl BaseDocument {
    /// The range a scroller's offset is kept in, with the stretch it is under.
    pub(crate) fn widen_by_stretch(
        &self,
        target: ScrollTarget,
        min: Point<f64>,
        max: Point<f64>,
    ) -> (Point<f64>, Point<f64>) {
        let Some(stretch) = self.stretch.as_ref().filter(|s| s.target == target) else {
            return (min, max);
        };
        (
            Point {
                x: min.x + stretch.by.x.min(0.0),
                y: min.y + stretch.by.y.min(0.0),
            },
            Point {
                x: max.x + stretch.by.x.max(0.0),
                y: max.y + stretch.by.y.max(0.0),
            },
        )
    }

    /// Whether a scroller holding `node_id` is springing back.
    pub(crate) fn is_springing_under(&self, node_id: NodeId) -> bool {
        let Some(stretch) = self.stretch.as_ref().filter(|s| s.spring.is_some()) else {
            return false;
        };
        match stretch.target {
            ScrollTarget::Viewport => true,
            ScrollTarget::Node(id) => self.node_chain(node_id).contains(&id),
        }
    }

    pub(crate) fn is_springing(&self) -> bool {
        self.stretch.as_ref().is_some_and(|s| s.spring.is_some())
    }

    /// A finger has landed on a scroller that is springing back: it stays as it is, held.
    pub(crate) fn hold_stretch(&mut self) {
        if let Some(stretch) = &mut self.stretch {
            stretch.spring = None;
        }
    }

    /// The fingers have let go, moving at `velocity` (of the offset, in CSS pixels a
    /// millisecond). Returns whether there was a stretch to let go of.
    pub(crate) fn release_stretch(&mut self, velocity: Point<f64>) -> bool {
        let Some(target) = self.stretch.as_ref().map(|s| s.target) else {
            return false;
        };
        let size = self.stretch_state(target).3;
        let stretch = self.stretch.as_mut().unwrap();
        if stretch.spring.is_none() {
            // The scroller was moving by the band's share of the fingers' speed. Speed back
            // towards the page is the fling's to spend: it takes up the stretch, then scrolls.
            let speed = |by: f64, v: f64, d: f64| {
                if by * v > 0.0 {
                    let share = 1.0 + pull(by, d).abs() * RUBBER / d;
                    (v * RUBBER / (share * share)).clamp(-fastest(d), fastest(d))
                } else {
                    0.0
                }
            };
            stretch.spring = Some(Spring {
                last_seen_time: now_ms(),
                velocity: Point {
                    x: speed(stretch.by.x, velocity.x, size.x),
                    y: speed(stretch.by.y, velocity.y, size.y),
                },
            });
            self.shell_provider.request_redraw();
        }
        true
    }

    /// Forget a stretch of `target`, whose offset is being set or which has gone.
    pub(crate) fn forget_stretch(&mut self, target: ScrollTarget) {
        if self.stretch.as_ref().is_some_and(|s| s.target == target) {
            self.stretch = None;
        }
    }

    /// Give a user's scroll to the stretch there is before anything scrolls: a pull further
    /// stretches it further, one back lets it in. Returns what is left to scroll by, and
    /// whether the scroller moved.
    pub(crate) fn scroll_stretch(
        &mut self,
        delta: Point<f64>,
        overscroll: Option<Overscroll>,
    ) -> (Point<f64>, bool) {
        let Some(stretch) = self.stretch.clone() else {
            return (delta, false);
        };
        let size = self.stretch_state(stretch.target).3;
        let held = matches!(
            overscroll,
            Some(Overscroll {
                pull: Pull::Held,
                ..
            })
        );
        let axis = |by: f64, delta: f64, d: f64| {
            if by == 0.0 || delta == 0.0 {
                return (by, delta);
            }
            if by * delta > 0.0 && !held {
                // It is on its way back: nothing but a hand pulls it out again.
                return (by, 0.0);
            }
            let pulled = pull(by, d) + delta;
            if pulled * by > 0.0 {
                (give(pulled, d), 0.0)
            } else {
                (0.0, pulled)
            }
        };
        let (x, left_x) = axis(stretch.by.x, delta.x, size.x);
        let (y, left_y) = axis(stretch.by.y, delta.y, size.y);
        let by = Point { x, y };
        let left = Point {
            x: left_x,
            y: left_y,
        };
        if left == delta {
            return (left, false);
        }
        if held {
            self.hold_stretch();
        }
        (left, self.set_stretch(by))
    }

    /// Stretch a scroller by the scroll its chain could not take.
    pub(crate) fn begin_stretch(&mut self, left: Point<f64>, overscroll: Overscroll) -> bool {
        let scroller = |left: f64, may: bool, scroller: Option<ScrollTarget>| {
            scroller.filter(|_| may && left != 0.0)
        };
        let Overscroll {
            pull,
            axes,
            scroller: reached,
        } = overscroll;
        let x = scroller(left.x, axes.x, reached.x);
        let y = scroller(left.y, axes.y, reached.y);
        // Only one axis may begin a stretch at a time.
        let Some(target) = x.or(y) else {
            return false;
        };
        let refuses = self.refuses_overscroll(target);
        if (x.is_some() && refuses.x) || (y.is_some() && refuses.y) {
            return false;
        }

        // Another scroller still springing back is put where it was going.
        if self.stretch.as_ref().is_some_and(|s| s.target != target) {
            self.set_stretch(Point::ZERO);
            self.stretch = None;
        }
        let size = self.stretch_state(target).3;
        let was = self.stretch.as_ref().map_or(Point::ZERO, |s| s.by);
        match pull {
            Pull::Held => {
                self.stretch = Some(Stretch {
                    target,
                    by: was,
                    spring: None,
                });
                self.set_stretch(Point {
                    x: x.map_or(was.x, |_| give(left.x, size.x)),
                    y: y.map_or(was.y, |_| give(left.y, size.y)),
                })
            }
            // Under way already: the rest of the throw adds nothing to it.
            Pull::Thrown(_) if self.stretch.is_some() => false,
            Pull::Thrown(velocity) => {
                let speed = |on: bool, v: f64, d: f64| match on {
                    true => v.clamp(-fastest(d), fastest(d)),
                    false => 0.0,
                };
                self.stretch = Some(Stretch {
                    target,
                    by: Point::ZERO,
                    spring: Some(Spring {
                        last_seen_time: now_ms(),
                        velocity: Point {
                            x: speed(x.is_some(), velocity.x, size.x),
                            y: speed(y.is_some(), velocity.y, size.y),
                        },
                    }),
                });
                self.shell_provider.request_redraw();
                true
            }
        }
    }

    /// Move a stretch that has been let go of on to this frame.
    pub(crate) fn resolve_stretch(&mut self) {
        let Some(mut stretch) = self.stretch.clone() else {
            return;
        };
        let Some(mut state) = stretch.spring else {
            return;
        };
        let now = now_ms();
        let dt = (now - state.last_seen_time).clamp(0.0, 100.0);
        // Content that has grown at the end it was pulled past is under it now, and the
        // scroller is no longer past anything.
        let (offset, min, max, _) = self.stretch_state(stretch.target);
        let past = |by: f64, offset: f64, min: f64, max: f64| {
            if by < 0.0 {
                (offset - min).clamp(by, 0.0)
            } else {
                (offset - max).clamp(0.0, by)
            }
        };
        let axis = |by: f64, v: f64| {
            let (by, v) = spring(by, v, dt);
            if by.abs() < 0.5 && v.abs() < STOPPED {
                (0.0, 0.0)
            } else {
                (by, v)
            }
        };
        let (x, vx) = axis(past(stretch.by.x, offset.x, min.x, max.x), state.velocity.x);
        let (y, vy) = axis(past(stretch.by.y, offset.y, min.y, max.y), state.velocity.y);
        let by = Point { x, y };
        state.velocity = Point { x: vx, y: vy };
        state.last_seen_time = now;
        let over = by == Point::ZERO && state.velocity == Point::ZERO;
        stretch.spring = Some(state);
        self.stretch = Some(stretch);
        self.set_stretch(by);
        if over {
            self.stretch = None;
        }
    }

    /// Draw the stretched scroller `by` past its end. Returns whether it moved.
    fn set_stretch(&mut self, by: Point<f64>) -> bool {
        let Some(stretch) = &mut self.stretch else {
            return false;
        };
        stretch.by = by;
        // Held and back within its range, it is a scroller like any other.
        let target = stretch.target;
        if by == Point::ZERO && stretch.spring.is_none() {
            self.stretch = None;
        }
        let (offset, min, max, _) = self.stretch_state(target);
        let to = along(offset, min, max, by);
        if let ScrollTarget::Node(node_id) = target
            && let Some(input) = self
                .get_node_mut(node_id)
                .and_then(|node| node.element_data_mut())
                .and_then(|el| el.text_input_data_mut())
        {
            input.scroll_offset = to.y as f32;
            self.shell_provider.request_redraw();
            return to != offset;
        }
        self.write_scroll_offset(target, to)
    }

    /// A scroller's offset, its range and its size: [`BaseDocument::scroll_state`], and the
    /// same of a multi-line text input, which scrolls its own text.
    fn stretch_state(
        &self,
        target: ScrollTarget,
    ) -> (Point<f64>, Point<f64>, Point<f64>, Point<f64>) {
        let node = match target {
            ScrollTarget::Node(node_id) => self.get_node(node_id),
            ScrollTarget::Viewport => None,
        };
        if let Some(node) = node
            && let Some(input) = node.element_data().and_then(|el| el.text_input_data())
        {
            let layout = node.final_layout();
            let (width, height) = (layout.content_box_width(), layout.content_box_height());
            let on_y = |y: f32| Point {
                x: 0.0,
                y: y as f64,
            };
            return (
                on_y(input.scroll_offset),
                Point::ZERO,
                on_y(input.max_scroll_offset(width, height)),
                Point {
                    x: width.max(1.0) as f64,
                    y: height.max(1.0) as f64,
                },
            );
        }
        let (offset, min, max) = self.scroll_state(target, false);
        let size = match (target, node) {
            (ScrollTarget::Node(_), Some(node)) => Point {
                x: node.client_width() as f64,
                y: node.client_height() as f64,
            },
            _ => {
                let scale = self.viewport.scale() as f64;
                Point {
                    x: self.viewport.window_size.0 as f64 / scale,
                    y: self.viewport.window_size.1 as f64 / scale,
                }
            }
        };
        let size = Point {
            x: size.x.max(1.0),
            y: size.y.max(1.0),
        };
        (offset, min, max, size)
    }

    /// Whether `overscroll-behavior: none` keeps a scroller from stretching, on each axis. The
    /// viewport's is the root element's.
    fn refuses_overscroll(&self, target: ScrollTarget) -> Point<bool> {
        let node = match target {
            ScrollTarget::Node(node_id) => self.get_node(node_id),
            ScrollTarget::Viewport => self.try_root_element(),
        };
        node.and_then(|node| node.primary_styles())
            .map_or(Point { x: false, y: false }, |styles| {
                let style = styles.get_box();
                Point {
                    x: style.overscroll_behavior_x == OverscrollBehavior::None,
                    y: style.overscroll_behavior_y == OverscrollBehavior::None,
                }
            })
    }
}
