//! Nemora (NEMORA.md, F26): a turn of the wheel scrolls the way Chromium scrolls it, so far a line
//! and on its way in time.
//!
//! The curve is `cc::ScrollOffsetAnimationCurve` for a mouse wheel: ease in and out over 12 frames
//! of a 60th of a second up to 120 px and over 6 from 480 px, in a straight line between. A turn
//! during the glide goes on from where the scroll is, with the speed it has, to a target that
//! many lines further (`UpdateTarget`). The target is kept within the scroll's ends, as Blink's
//! `ScrollAnimator` keeps it, so the glide is shaped for the way it really goes.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use crate::{App, Global, Pixels, Point, Window, point, px};

/// How the wheel scrolls. With this global a turn of the wheel (a delta in lines, not a
/// touchpad's pixels) moves `line` pixels a line and glides there. `elapsed` is the time since
/// then by the app's clock, none when nothing is to move: the scroll then comes at once. The
/// glide asks for its frames itself. Without the global the wheel scrolls as upstream, a line
/// being the line height, at once.
#[derive(Clone, Copy)]
pub struct WheelMotion {
    /// What one line of the wheel moves (Chromium: 100 / 3 px).
    pub line: Pixels,
    /// The time since a moment, by the app's clock; none when nothing moves.
    pub elapsed: fn(Instant, &App) -> Option<Duration>,
}

impl Global for WheelMotion {}

/// The glide of one scrolled element, kept with its offset.
pub(crate) type Gliding = Rc<RefCell<Track>>;

/// A scrolled element's glide, how far it could go when it was laid out last, and its autoscroll
/// (F32), which the middle button starts.
#[derive(Debug, Default)]
pub(crate) struct Track {
    glide: Option<Glide>,
    most: Point<Pixels>,
    pub(crate) panning: Option<super::autoscroll::Panning>,
}

impl Track {
    pub(crate) fn most(&self) -> Point<Pixels> {
        self.most
    }

    pub(crate) fn stop_gliding(&mut self) {
        self.glide = None;
    }
}

/// A scroll on its way to where the wheel sent it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Glide {
    from: Point<Pixels>,
    to: Point<Pixels>,
    since: Instant,
    lasts: Duration,
    curve: Bezier,
    /// What it put down last: anything else there means the scroll was moved another way.
    shown: Point<Pixels>,
}

/// `cubic-bezier(0.42, 0, 0.58, 1)`, `ease-in-out`.
const EASE_IN_OUT: Bezier = Bezier { x1: 0.42, y1: 0.0, x2: 0.58, y2: 1.0 };

impl Glide {
    fn new(from: Point<Pixels>, to: Point<Pixels>, since: Instant) -> Self {
        let lasts = Duration::from_secs_f32(lasts(to - from));
        Self { from, to, since, lasts, curve: EASE_IN_OUT, shown: from }
    }

    /// Where it is this long after it set off, and whether it has come.
    fn at(&self, elapsed: Duration) -> (Point<Pixels>, bool) {
        let t = elapsed.as_secs_f32() / self.lasts.as_secs_f32();
        if t >= 1.0 {
            return (self.to, true);
        }
        let share = self.curve.y_at(t);
        (self.from + (self.to - self.from) * share, false)
    }

    /// Pixels a second along the longer side, this long after it set off.
    fn speed(&self, elapsed: Duration) -> f32 {
        let t = (elapsed.as_secs_f32() / self.lasts.as_secs_f32()).min(1.0);
        self.curve.slope_at(t) * longer(self.to - self.from) / self.lasts.as_secs_f32()
    }

    /// Another turn of the wheel this long after it set off: on to `to` from where it is, keeping
    /// its speed. None when it is there already, or so near that it does not move.
    fn retarget(&self, to: Point<Pixels>, elapsed: Duration, now: Instant) -> Option<Self> {
        let (here, _) = self.at(elapsed);
        let way = longer(to - here);
        if way.abs() < 0.01 {
            return None;
        }
        let speed = self.speed(elapsed);
        let mut lasts = lasts(to - here);
        if speed.abs() >= 0.01 {
            // How long the rest takes at this speed, with room for slowing down.
            let bound = way / speed * 2.5;
            if bound >= 0.0 {
                lasts = lasts.min(bound);
            }
        }
        if lasts < 0.01 {
            return None;
        }
        let slope = (speed * lasts / way).clamp(-1000.0, 1000.0);
        let curve = Bezier { y1: EASE_IN_OUT.x1 * slope, ..EASE_IN_OUT };
        Some(Self { from: here, to, since: now, lasts: Duration::from_secs_f32(lasts), curve, shown: self.shown })
    }
}

/// The wheel moves an element scrolled to `offset` by `by` at `now`: the glide it starts or turns,
/// or none when the scroll is to come at once to the place given.
pub(crate) fn turn(
    gliding: &Gliding,
    offset: Point<Pixels>,
    by: Point<Pixels>,
    now: Instant,
    motion: &WheelMotion,
    cx: &App,
) -> Option<Point<Pixels>> {
    let mut track = gliding.borrow_mut();
    let most = track.most;
    let going = track.glide.filter(|glide| glide.shown == offset);
    let (glide, to) = match going {
        // Past the end it is on its way to already: it goes on as it goes.
        Some(glide) if inside(glide.to + by, most) == glide.to => return None,
        Some(glide) => {
            let to = inside(glide.to + by, most);
            ((motion.elapsed)(glide.since, cx).and_then(|elapsed| glide.retarget(to, elapsed, now)), to)
        }
        None => {
            let to = inside(offset + by, most);
            ((motion.elapsed)(now, cx).filter(|_| to != offset).map(|_| Glide::new(offset, to, now)), to)
        }
    };
    let is_gliding = glide.is_some();
    track.glide = glide;
    (!is_gliding).then_some(to)
}

/// `at` within the ends of a scroll that can go `most` far.
fn inside(at: Point<Pixels>, most: Point<Pixels>) -> Point<Pixels> {
    point(at.x.clamp(-most.x, px(0.0)), at.y.clamp(-most.y, px(0.0)))
}

/// Moves a gliding scroll on before its element is laid out; `most` is how far it can go. A
/// scroll moved another way since the last frame stops gliding.
pub(crate) fn advance(gliding: &Gliding, offset: &mut Point<Pixels>, most: Point<Pixels>, window: &Window, cx: &App) {
    let mut track = gliding.borrow_mut();
    track.most = most;
    let slot = &mut track.glide;
    let Some(glide) = slot.as_mut() else { return };
    let motion = cx.try_global::<WheelMotion>().copied();
    let (Some(motion), true) = (motion, *offset == glide.shown) else {
        *slot = None;
        return;
    };
    // The end came nearer since the wheel turned (the content got shorter).
    glide.to = inside(glide.to, most);
    let (here, is_there) = match (motion.elapsed)(glide.since, cx) {
        Some(elapsed) if longer(glide.to - glide.from).abs() >= 0.01 => glide.at(elapsed),
        _ => (glide.to, true),
    };
    *offset = inside(here, most);
    if is_there {
        *slot = None;
    } else {
        glide.shown = *offset;
        window.request_animation_frame();
    }
}

/// The side the way is longer on, with its sign (cc's `MaximumDimension`).
fn longer(way: Point<Pixels>) -> f32 {
    let (x, y) = (f32::from(way.x), f32::from(way.y));
    if x.abs() > y.abs() { x } else { y }
}

/// Seconds a glide this long lasts (cc's `kInverseDelta`).
fn lasts(way: Point<Pixels>) -> f32 {
    const RAMP: (f32, f32) = (120.0, 480.0);
    const FRAMES: (f32, f32) = (12.0, 6.0);
    let slope = (FRAMES.1 - FRAMES.0) / (RAMP.1 - RAMP.0);
    let frames = FRAMES.0 + (longer(way).abs() - RAMP.0) * slope;
    frames.clamp(FRAMES.1, FRAMES.0) / 60.0
}

/// A CSS `cubic-bezier` timing function.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bezier {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

impl Bezier {
    fn sample(a: f32, b: f32, s: f32) -> f32 {
        ((((1.0 - 3.0 * b + 3.0 * a) * s) + (3.0 * b - 6.0 * a)) * s + 3.0 * a) * s
    }

    fn derivative(a: f32, b: f32, s: f32) -> f32 {
        (3.0 * (1.0 - 3.0 * b + 3.0 * a) * s + 2.0 * (3.0 * b - 6.0 * a)) * s + 3.0 * a
    }

    /// The parameter where the curve is `x` along.
    fn solve(&self, x: f32) -> f32 {
        let mut s = x;
        for _ in 0..8 {
            let error = Self::sample(self.x1, self.x2, s) - x;
            if error.abs() < 1e-6 {
                return s;
            }
            let derivative = Self::derivative(self.x1, self.x2, s);
            if derivative.abs() < 1e-6 {
                break;
            }
            s -= error / derivative;
        }
        let (mut low, mut high) = (0.0_f32, 1.0_f32);
        s = x;
        for _ in 0..30 {
            let found = Self::sample(self.x1, self.x2, s);
            if (found - x).abs() < 1e-6 {
                break;
            }
            if found < x { low = s } else { high = s }
            s = (low + high) / 2.0;
        }
        s
    }

    fn y_at(&self, x: f32) -> f32 {
        Self::sample(self.y1, self.y2, self.solve(x))
    }

    /// dy/dx where the curve is `x` along.
    fn slope_at(&self, x: f32) -> f32 {
        let s = self.solve(x);
        let dx = Self::derivative(self.x1, self.x2, s);
        if dx.abs() < 1e-6 { 0.0 } else { Self::derivative(self.y1, self.y2, s) / dx }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{EASE_IN_OUT, Glide, lasts};
    use crate::{point, px};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_glide_lasts_less_the_longer_its_way() {
        let down = |by: f32| (lasts(point(px(0.0), px(-by))) * 1000.0).round();
        assert_eq!(down(33.0), 200.0);
        assert_eq!(down(100.0), 200.0);
        assert_eq!(down(300.0), 150.0);
        assert_eq!(down(480.0), 100.0);
        assert_eq!(down(2000.0), 100.0);
    }

    #[test]
    fn ease_in_and_out_is_halfway_at_half_its_time() {
        assert!((EASE_IN_OUT.y_at(0.5) - 0.5).abs() < 1e-4);
        assert!(EASE_IN_OUT.y_at(0.1) < 0.05);
        assert!(EASE_IN_OUT.slope_at(0.0).abs() < 1e-4);
        assert!((EASE_IN_OUT.slope_at(0.5) - 1.724).abs() < 0.01);
    }

    #[test]
    fn a_glide_comes_where_it_was_sent() {
        let now = Instant::now();
        let glide = Glide::new(point(px(0.0), px(0.0)), point(px(0.0), px(-100.0)), now);
        assert_eq!(glide.at(ms(0)), (point(px(0.0), px(0.0)), false));
        let (half, _) = glide.at(ms(100));
        assert!((f32::from(half.y) + 50.0).abs() < 0.1, "{half:?}");
        assert_eq!(glide.at(ms(200)), (point(px(0.0), px(-100.0)), true));
    }

    #[test]
    fn another_turn_goes_on_from_where_it_is_at_its_speed() {
        let now = Instant::now();
        let glide = Glide::new(point(px(0.0), px(0.0)), point(px(0.0), px(-100.0)), now);
        let (here, _) = glide.at(ms(100));
        let turned = glide.retarget(point(px(0.0), px(-200.0)), ms(100), now + ms(100)).unwrap();
        assert_eq!(turned.at(ms(0)).0, here);
        assert_eq!(turned.at(turned.lasts).0, point(px(0.0), px(-200.0)));
        // It sets off at the speed it had, not from rest.
        let speed = glide.speed(ms(100));
        assert!((turned.speed(ms(0)) - speed).abs() < speed.abs() * 0.05, "{} {speed}", turned.speed(ms(0)));
        // Turned back, it slows down and goes the other way.
        let back = glide.retarget(point(px(0.0), px(0.0)), ms(100), now + ms(100)).unwrap();
        assert_eq!(back.at(back.lasts).0, point(px(0.0), px(0.0)));
        assert!(glide.retarget(here, ms(100), now).is_none(), "there already");
    }
}
