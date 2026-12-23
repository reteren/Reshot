//! Nemora fork (NEMORA.md, F23).

use crate::{
    AnyElement, App, Bounds, Element, GlobalElementId, GroupEffect, InspectorElementId, IntoElement, LayoutId, Painted,
    Pixels, Point, Radians, Window,
};

/// Draws `child` apart from what is around it and puts it there as one picture: a compositing
/// group of CSS. It can be moved, scaled, turned, blurred and let through as a whole, which an
/// element's own `opacity` does piece by piece. Where the child is laid out and where the mouse
/// finds it do not change.
#[track_caller]
pub fn group(child: impl IntoElement) -> Group {
    Group { effect: GroupEffect::default(), painted: None, child: child.into_any_element() }
}

/// See [`group`].
pub struct Group {
    effect: GroupEffect,
    painted: Option<Painted>,
    child: AnyElement,
}

impl Group {
    /// CSS `opacity`.
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.effect.opacity = opacity;
        self
    }

    /// CSS `translate`.
    pub fn shift(mut self, by: Point<Pixels>) -> Self {
        self.effect.shift = by;
        self
    }

    /// CSS `scale`.
    pub fn scale(self, scale: f32) -> Self {
        self.scale_xy(scale, scale)
    }

    /// CSS `scale` with a value for each axis.
    pub fn scale_xy(mut self, x: f32, y: f32) -> Self {
        self.effect.scale = Point { x, y };
        self
    }

    /// CSS `rotate`, clockwise.
    pub fn turn(mut self, angle: impl Into<Radians>) -> Self {
        self.effect.turn = angle.into();
        self
    }

    /// CSS `transform-origin`, as shares of the element's box; its middle to begin with.
    pub fn origin(mut self, x: f32, y: f32) -> Self {
        self.effect.origin = Point { x, y };
        self
    }

    /// CSS `filter: blur()`: the standard deviation.
    pub fn blur(mut self, sigma: Pixels) -> Self {
        self.effect.blur = sigma;
        self
    }

    /// The whole effect at once.
    pub fn effect(mut self, effect: GroupEffect) -> Self {
        self.effect = effect;
        self
    }

    /// Keeps where the child was painted, so a picture of it can be taken after the frame.
    pub fn keep(mut self, painted: &Painted) -> Self {
        self.painted = Some(painted.clone());
        self
    }
}

impl Element for Group {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<crate::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let child = &mut self.child;
        window.paint_group(bounds, self.effect, self.painted.as_ref(), |window| child.paint(window, cx));
    }
}
