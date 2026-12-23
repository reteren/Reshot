//! Nemora (NEMORA.md, F32): the middle button scrolls the way Chromium's autoscroll does on
//! Windows (`AutoscrollController`, middle click).
//!
//! The middle button pressed anywhere in the window starts it at the place pressed: the scrolled
//! element under the mouse that can move takes it, and when there is none, the largest one that can.
//! The mouse away from that place scrolls towards it, the faster the farther: nothing within 15 px,
//! then `0.008 * distance^2.2` pixels a second on each side (Chromium's `-0.000008 * distance^2.2`
//! handed to a fling; the unit is taken as a millisecond, which is an estimate). On a side the
//! element cannot move, the scrolled element around it moves. The cursor is Chromium's: a circle
//! while it stands, an arrow the way it goes. Let go at once, the button leaves it going until any
//! button or key is pressed, and the press that stops it does nothing else; held while the mouse
//! moved, letting it go stops it. The wheel, a key, or the window losing its focus stop it too.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use super::wheel_motion::{Gliding, Track};
use crate::{
    App, Bounds, CursorStyle, DispatchPhase, Global, Hitbox, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, Window, point, px,
};

/// With this global ([`MiddleClickAutoscroll::init`]) the middle button autoscrolls. Without it
/// nothing differs from upstream.
#[derive(Default)]
pub struct MiddleClickAutoscroll {
    session: Option<Session>,
    /// The button whose press stopped it: its letting go does nothing either.
    swallows_up: Option<MouseButton>,
    /// The scrolled elements in the window while a middle press is handed on: the largest that can
    /// move takes it when none under the mouse did.
    found: Vec<Found>,
}

impl Global for MiddleClickAutoscroll {}

impl MiddleClickAutoscroll {
    /// Turns autoscroll on: the global, and a key that stops it.
    pub fn init(cx: &mut App) {
        cx.set_global(Self::default());
        cx.observe_keystrokes(|_, window, cx| {
            if stop(cx) {
                window.refresh();
            }
        })
        .detach();
    }
}

/// No movement this near the place pressed (Chromium's `kNoMiddleClickAutoscrollRadius`).
const STILL_WITHIN: f32 = 15.0;
/// Pixels a second at a distance `d` beyond that: `SPEED * d^POWER`.
const SPEED: f32 = 0.008;
const POWER: f32 = 2.2;
/// The longest step a frame takes, so that a frame late after a pause does not jump.
const LONGEST_STEP: Duration = Duration::from_millis(50);

/// What letting go of the middle button does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// The button is down and the mouse still: letting it go leaves it going.
    Pressed,
    /// The button is held and the mouse has moved: letting it go stops it.
    Held,
    /// The button was let go at once: the mouse steers until a button or a key.
    Going,
}

/// One autoscroll, from the press that starts it.
struct Session {
    /// Where the middle button was pressed, in the window.
    origin: Point<Pixels>,
    mouse: Point<Pixels>,
    mode: Mode,
    /// The elements it scrolls, innermost first: each on the sides those within it cannot move.
    tracks: Vec<Weak<RefCell<Track>>>,
    /// While the press that starts it is handed on: the elements around the first one join.
    joining: bool,
}

impl Session {
    fn live(&self) -> impl Iterator<Item = (Rc<RefCell<Track>>, Panning)> + '_ {
        self.tracks.iter().filter_map(|track| {
            let track = track.upgrade()?;
            let panning = track.borrow().panning?;
            Some((track, panning))
        })
    }

    fn is_live(&self) -> bool {
        self.live().next().is_some()
    }

    /// The sides it scrolls on, by all its elements.
    fn sides(&self) -> Point<bool> {
        self.live().fold(point(false, false), |all, (_, panning)| {
            point(all.x || panning.sides.x, all.y || panning.sides.y)
        })
    }

    /// Pixels a second on each of `sides`, towards the end the mouse is on.
    fn velocity(&self, sides: Point<bool>) -> Point<f32> {
        let speed = |away: Pixels, side: bool| {
            let away = f32::from(away);
            if !side || away.abs() <= STILL_WITHIN { 0.0 } else { away.signum() * SPEED * away.abs().powf(POWER) }
        };
        let away = self.mouse - self.origin;
        point(speed(away.x, sides.x), speed(away.y, sides.y))
    }

    /// Chromium's cursor for it (`EventHandler::SelectAutoscrollCursor`): an arrow the way it goes,
    /// or where it stands, the sides it can go.
    fn cursor(&self) -> CursorStyle {
        let sides = self.sides();
        let velocity = self.velocity(sides);
        let (north, south) = (velocity.y < 0.0, velocity.y > 0.0);
        let (west, east) = (velocity.x < 0.0, velocity.x > 0.0);
        match (north, south, west, east) {
            (true, _, _, true) => CursorStyle::PanNorthEast,
            (true, _, true, _) => CursorStyle::PanNorthWest,
            (true, ..) => CursorStyle::PanNorth,
            (_, true, _, true) => CursorStyle::PanSouthEast,
            (_, true, true, _) => CursorStyle::PanSouthWest,
            (_, true, ..) => CursorStyle::PanSouth,
            (.., true) => CursorStyle::PanEast,
            (_, _, true, _) => CursorStyle::PanWest,
            _ if !sides.x => CursorStyle::MiddlePanningVertical,
            _ if !sides.y => CursorStyle::MiddlePanningHorizontal,
            _ => CursorStyle::MiddlePanning,
        }
    }
}

/// An element in an autoscroll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Panning {
    /// The sides it scrolls on.
    sides: Point<bool>,
    /// When it last moved the element.
    moved_at: Option<Instant>,
}

/// A scrolled element a middle press found in the window.
struct Found {
    track: Weak<RefCell<Track>>,
    scrolls: Point<bool>,
    /// How much of it is in view.
    area: f32,
}

/// Listens for the middle button over an element whose sides `scrolls` (its overflow), and while
/// something autoscrolls, for what stops it. Once a frame, while it is painted.
pub(crate) fn listen(gliding: &Gliding, hitbox: &Hitbox, scrolls: Point<bool>, window: &mut Window, cx: &App) {
    let Some(autoscroll) = cx.try_global::<MiddleClickAutoscroll>() else { return };
    let is_going = autoscroll.session.is_some() || autoscroll.swallows_up.is_some();
    let view = window.current_view();
    let seen = hitbox.bounds.intersect(&hitbox.content_mask.bounds).size;
    let area = f32::from(seen.width) * f32::from(seen.height);
    let found = Rc::downgrade(gliding);
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture && event.button == MouseButton::Middle {
            let track = found.clone();
            pressed_somewhere(Found { track, scrolls, area }, event.position, window, cx);
        }
    });
    let (gliding, hitbox) = (gliding.clone(), hitbox.clone());
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase == DispatchPhase::Bubble
            && event.button == MouseButton::Middle
            && hitbox.should_handle_scroll(window)
            && press(&gliding, event.position, scrolls, window, cx)
        {
            cx.notify(view);
        }
    });
    if !is_going {
        return;
    }
    // The same for every element in it: the first one to hear an event acts on it.
    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture && stop(cx) {
            cx.global_mut::<MiddleClickAutoscroll>().swallows_up = Some(event.button);
            cx.stop_propagation();
            cx.notify(view);
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture && released(event.button, cx) {
            cx.stop_propagation();
            cx.notify(view);
        }
    });
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture && moved(event.position, cx) {
            cx.notify(view);
        }
    });
    window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture && stop(cx) {
            cx.notify(view);
        }
    });
}

/// The sides of an element that `scrolls` it can move on now.
fn can_move(track: &Track, scrolls: Point<bool>) -> Point<bool> {
    let most = track.most();
    point(scrolls.x && most.x > px(0.0), scrolls.y && most.y > px(0.0))
}

/// A middle press at `at`, as one scrolled element in the window hears it before any other element:
/// the first of them asks for the largest to take it once the press has been handed on.
fn pressed_somewhere(found: Found, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let autoscroll = cx.global_mut::<MiddleClickAutoscroll>();
    if autoscroll.session.as_ref().is_some_and(Session::is_live) {
        return;
    }
    if autoscroll.found.is_empty() {
        window.defer(cx, move |window, cx| take_the_largest(at, window, cx));
    }
    cx.global_mut::<MiddleClickAutoscroll>().found.push(found);
}

/// After a middle press none under the mouse took: the largest scrolled element in view that can
/// move takes it, as a browser's page does wherever it is pressed.
fn take_the_largest(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let found = std::mem::take(&mut cx.global_mut::<MiddleClickAutoscroll>().found);
    let is_taken = cx.global::<MiddleClickAutoscroll>().session.as_ref().is_some_and(Session::is_live);
    // Windows tells of presses on the title bar and the frame outside the window's content.
    if is_taken || !Bounds::new(Point::default(), window.viewport_size()).contains(&at) {
        return;
    }
    let largest = found
        .iter()
        .filter_map(|found| {
            let track = found.track.upgrade()?;
            let sides = can_move(&track.borrow(), found.scrolls);
            (sides.x || sides.y).then_some((track, sides, found.area))
        })
        .max_by(|one, other| one.2.total_cmp(&other.2));
    if let Some((track, sides, _)) = largest {
        begin(&track, at, sides, false, cx);
        window.refresh();
    }
}

/// The middle button pressed at `at` over an element: whether it joins an autoscroll, as it does
/// when it can move on a side no element within it took.
fn press(gliding: &Gliding, at: Point<Pixels>, scrolls: Point<bool>, window: &mut Window, cx: &mut App) -> bool {
    let can = can_move(&gliding.borrow(), scrolls);
    let joining = cx.global::<MiddleClickAutoscroll>().session.as_ref().filter(|session| session.joining);
    let sides = match joining {
        Some(session) => {
            let taken = session.sides();
            point(can.x && !taken.x, can.y && !taken.y)
        }
        None => can,
    };
    let joins = joining.is_some();
    if !sides.x && !sides.y {
        return false;
    }
    if !joins {
        begin(gliding, at, sides, true, cx);
        window.defer(cx, |_, cx| {
            if let Some(session) = cx.global_mut::<MiddleClickAutoscroll>().session.as_mut() {
                session.joining = false;
            }
        });
        return true;
    }
    join(gliding, sides, cx);
    true
}

/// Starts an autoscroll at `at` with this element; `joining` lets the elements around it join.
fn begin(gliding: &Gliding, at: Point<Pixels>, sides: Point<bool>, joining: bool, cx: &mut App) {
    // One left by elements no longer drawn.
    stop(cx);
    cx.global_mut::<MiddleClickAutoscroll>().session =
        Some(Session { origin: at, mouse: at, mode: Mode::Pressed, tracks: Vec::new(), joining });
    join(gliding, sides, cx);
}

fn join(gliding: &Gliding, sides: Point<bool>, cx: &mut App) {
    let mut track = gliding.borrow_mut();
    track.stop_gliding();
    track.panning = Some(Panning { sides, moved_at: None });
    drop(track);
    if let Some(session) = cx.global_mut::<MiddleClickAutoscroll>().session.as_mut() {
        session.tracks.push(Rc::downgrade(gliding));
    }
}

/// The mouse moved to `to`: whether something autoscrolls.
fn moved(to: Point<Pixels>, cx: &mut App) -> bool {
    let Some(session) = cx.global_mut::<MiddleClickAutoscroll>().session.as_mut() else { return false };
    session.mouse = to;
    if session.mode == Mode::Pressed && session.velocity(session.sides()) != point(0.0, 0.0) {
        session.mode = Mode::Held;
    }
    true
}

/// A button let go: whether it belonged to autoscroll, which a held autoscroll stops at.
fn released(button: MouseButton, cx: &mut App) -> bool {
    let autoscroll = cx.global_mut::<MiddleClickAutoscroll>();
    if autoscroll.swallows_up == Some(button) {
        autoscroll.swallows_up = None;
        return true;
    }
    let Some(session) = autoscroll.session.as_mut().filter(|_| button == MouseButton::Middle) else { return false };
    match session.mode {
        Mode::Pressed => session.mode = Mode::Going,
        Mode::Held => {
            stop(cx);
        }
        Mode::Going => {}
    }
    true
}

/// Stops whatever autoscrolls: whether something did.
fn stop(cx: &mut App) -> bool {
    if !cx.has_global::<MiddleClickAutoscroll>() {
        return false;
    }
    let Some(session) = cx.global_mut::<MiddleClickAutoscroll>().session.take() else { return false };
    let mut was = false;
    for (track, _) in session.live() {
        track.borrow_mut().panning = None;
        was = true;
    }
    was
}

/// Moves an autoscrolling element on before it is laid out; `most` is how far it can go.
pub(crate) fn advance(gliding: &Gliding, offset: &mut Point<Pixels>, most: Point<Pixels>, window: &Window, cx: &mut App) {
    let Some(panning) = gliding.borrow().panning else { return };
    let velocity = match cx.try_global::<MiddleClickAutoscroll>().and_then(|autoscroll| autoscroll.session.as_ref()) {
        Some(session) if window.is_window_active() => session.velocity(panning.sides),
        Some(_) => {
            stop(cx);
            return;
        }
        None => {
            gliding.borrow_mut().panning = None;
            return;
        }
    };
    let now = cx.background_executor().now();
    let step = panning.moved_at.map_or(Duration::ZERO, |at| now.saturating_duration_since(at).min(LONGEST_STEP));
    if let Some(panning) = gliding.borrow_mut().panning.as_mut() {
        panning.moved_at = Some(now);
    }
    if velocity == point(0.0, 0.0) {
        return;
    }
    let step = step.as_secs_f32();
    let to = *offset - point(px(velocity.x * step), px(velocity.y * step));
    *offset = point(to.x.clamp(-most.x, px(0.0)), to.y.clamp(-most.y, px(0.0)));
    window.request_animation_frame();
}

/// Shows the autoscroll's cursor over the whole window, from its innermost element.
pub(crate) fn paint(gliding: &Gliding, window: &mut Window, cx: &App) {
    let Some(session) = cx.try_global::<MiddleClickAutoscroll>().and_then(|autoscroll| autoscroll.session.as_ref())
    else {
        return;
    };
    if session.live().next().is_some_and(|(track, _)| Rc::ptr_eq(&track, gliding)) {
        window.set_window_cursor_style(session.cursor());
    }
}
