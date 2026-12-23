//! Nemora fork (NEMORA.md, F13).

use crate::{
    AnyElement, App, Bounds, Element, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Window,
};

/// Lets `child` fade out towards its top and bottom edges, over these shares of its height: CSS
/// `mask-image: linear-gradient(transparent, black 14%, black 80%, transparent)` is
/// `edge_fade(0.14, 0.2, child)`.
pub fn edge_fade(top: f32, bottom: f32, child: impl IntoElement) -> EdgeFade {
    EdgeFade {
        top,
        bottom,
        child: child.into_any_element(),
    }
}

/// See [`edge_fade`].
pub struct EdgeFade {
    top: f32,
    bottom: f32,
    child: AnyElement,
}

impl Element for EdgeFade {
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
        window.with_edge_fade(bounds, self.top, self.bottom, |window| {
            self.child.paint(window, cx)
        });
    }
}
