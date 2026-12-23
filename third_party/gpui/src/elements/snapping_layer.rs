//! Nemora fork (NEMORA.md, F10).

use crate::{
    AnyElement, App, Bounds, Element, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Point, Window,
};

/// Lays out and paints `child` as Chromium rasterizes a composited layer at a fractional offset
/// (an element under a `translate`, such as a dialog centred with `-50%`): box edges inside snap
/// to whole device pixels counted from the child's own fractional origin, so the child and every
/// box in it sit between the window's pixels, their edges antialiased. Baselines count their pixels
/// from there too. Needs fractional layout (F1); without it the child is laid out as usual.
pub fn snapping_layer(child: impl IntoElement) -> SnappingLayer {
    SnappingLayer {
        child: child.into_any_element(),
    }
}

/// See [`snapping_layer`].
pub struct SnappingLayer {
    child: AnyElement,
}

impl Element for SnappingLayer {
    type RequestLayoutState = LayoutId;
    type PrepaintState = Point<Pixels>;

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
    ) -> (LayoutId, LayoutId) {
        let layout_id = self.child.request_layout(window, cx);
        (layout_id, layout_id)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        layout_id: &mut LayoutId,
        window: &mut Window,
        cx: &mut App,
    ) -> Point<Pixels> {
        let origin = window.unsnapped_layout_origin(*layout_id);
        window.with_snapping_layer(origin, |window| {
            self.child.prepaint(window, cx);
        });
        origin
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _layout_id: &mut LayoutId,
        origin: &mut Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_snapping_layer(*origin, |window| self.child.paint(window, cx));
    }
}
