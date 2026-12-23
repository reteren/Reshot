//! Quads the window moves itself before every present, so the view that painted them is not
//! drawn again while they move (NEMORA.md, F34).

use crate::{Edges, PaintQuad, Quad, QuadMotion, Window, scene::MovingQuad};

impl Window {
    /// Paint a quad that moves from its bounds as `motion` says, on the app's shared animation
    /// clock (F34). The window puts it where it is before every present, without the view being
    /// drawn again, and snaps its edges there as [`Self::paint_quad`] would. It is ordered and
    /// clipped by all the room it moves in. Its background is meant to be a colour: a gradient
    /// stays where it was painted.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_moving_quad(&mut self, quad: PaintQuad, motion: QuadMotion) {
        self.invalidator.debug_assert_paint();

        let opacity = self.element_opacity();
        let scale_factor = self.scale_factor();
        let snap = self.edge_snap();
        let room = snap.bounds(quad.bounds.union(&motion.to), scale_factor);
        let painted = Quad {
            order: 0,
            bounds: room,
            content_mask: self.snapped_content_mask(),
            background: quad
                .background
                .opacity(opacity)
                .resolved(room, scale_factor),
            border_color: quad.border_color.opacity(opacity),
            corner_radii: quad.corner_radii.scale(scale_factor),
            border_widths: self.snap_border_widths(quad.border_widths),
            border_style: quad.border_style,
            rounded_mask: self.rounded_mask(),
        };
        let has_border =
            painted.border_widths != Edges::default() && !painted.border_color.is_transparent();
        if painted.background.is_transparent() && !has_border {
            return;
        }
        let moving = MovingQuad::new(motion, quad.bounds, scale_factor, snap);
        self.next_frame.scene.insert_moving_quad(painted, moving);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use crate::{
        AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement as _, Pixels, Quad,
        QuadMotion, Render, ScaledPixels, StyleRefinement, Styled as _, TestAppContext,
        UnderlineStyle, VisualTestContext, Window, blue, bounds, canvas, div, fill, green, point, px,
        red, size,
    };

    /// Where the moving quad is painted, and where it goes.
    fn from() -> Bounds<Pixels> {
        bounds(point(px(20.), px(0.)), size(px(10.), px(10.)))
    }

    fn to() -> Bounds<Pixels> {
        bounds(point(px(20.), px(0.)), size(px(10.), px(20.)))
    }

    fn motion() -> QuadMotion {
        QuadMotion::new(Duration::from_secs(1), to()).with_max_fps(30.)
    }

    /// Paints a line and two quads over it, then the moving one, in a layer if asked. The quads over
    /// the line come later in the drawing order than the moving one, which the sorting of the quads
    /// puts before them.
    struct Painter {
        renders: Rc<Cell<usize>>,
        layer: bool,
    }

    impl Render for Painter {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let layer = self.layer;
            div().size_full().child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let square = bounds(point(px(0.), px(0.)), size(px(10.), px(10.)));
                        let line = UnderlineStyle {
                            thickness: px(1.),
                            color: Some(red()),
                            wavy: false,
                        };
                        window.paint_underline(point(px(0.), px(5.)), px(10.), &line);
                        window.paint_quad(fill(square, red()));
                        window.paint_quad(fill(square, green()));
                        if layer {
                            window.paint_layer(|window| {
                                window.paint_moving_quad(fill(from(), blue()), motion());
                            });
                        } else {
                            window.paint_moving_quad(fill(from(), blue()), motion());
                        }
                    },
                )
                .size_full(),
            )
        }
    }

    /// The painter, reused by GPUI while its parent is drawn anew.
    struct Outer {
        painter: Entity<Painter>,
    }

    impl Render for Outer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(self.painter.clone().cached(StyleRefinement::default().size_full()))
        }
    }

    /// The quads of the last frame after `advance` more time, moved as before a present.
    fn quads_after(advance: Duration, cx: &mut VisualTestContext) -> Vec<Quad> {
        cx.executor().advance_clock(advance);
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.advance_scene_animations(cx);
            window.rendered_frame.scene.quads.clone()
        })
    }

    fn moving(quads: &[Quad]) -> Bounds<ScaledPixels> {
        quads
            .iter()
            .find(|quad| quad.bounds.origin.x == ScaledPixels(40.))
            .expect("the moving quad")
            .bounds
    }

    /// The bottom of the moving quad at the time on the animation clock, in device pixels of a
    /// window at scale 2: from 10 to 20 px over each second, snapped half toward zero.
    fn bottom_at(elapsed: Duration) -> f32 {
        let share = (elapsed.as_nanos() % 1_000_000_000) as f32 / 1e9;
        let bottom = (10. + 10. * share) * 2.;
        (bottom.abs() - 0.5).ceil()
    }

    fn painter(layer: bool, cx: &mut TestAppContext) -> (Rc<Cell<usize>>, &mut VisualTestContext) {
        let renders = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let renders = renders.clone();
            move |_, _| Painter { renders, layer }
        });
        cx.run_until_parked();
        (renders, cx)
    }

    fn moves_without_a_new_drawing(layer: bool, cx: &mut TestAppContext) {
        let (renders, cx) = painter(layer, cx);
        let before = renders.get();
        for step in [330, 170, 250] {
            let quads = quads_after(Duration::from_millis(step), cx);
            let elapsed = cx.update(|_, cx| cx.synced_animation_time());
            let quad = moving(&quads);
            assert_eq!(quad.origin.y, ScaledPixels(0.));
            assert_eq!(quad.bottom(), ScaledPixels(bottom_at(elapsed)));
            // The two quads painted before it stay where they were.
            let still: Vec<_> = quads.iter().filter(|quad| quad.bounds.origin.x == ScaledPixels(0.)).collect();
            assert_eq!(still.len(), 2);
            assert!(still.iter().all(|quad| quad.bounds.bottom() == ScaledPixels(20.)));
        }
        assert_eq!(renders.get(), before, "the view was not drawn again");
        let interval = cx.update(|window, _| window.rendered_frame.scene.animation_frame_interval());
        assert_eq!(interval, Some(Duration::from_secs_f64(1. / 30.)));
    }

    #[crate::test]
    fn a_moving_quad_moves_before_a_present_without_its_view_being_drawn(cx: &mut TestAppContext) {
        moves_without_a_new_drawing(false, cx);
    }

    #[crate::test]
    fn a_moving_quad_painted_in_a_layer_is_found_after_the_quads_are_sorted(
        cx: &mut TestAppContext,
    ) {
        moves_without_a_new_drawing(true, cx);
    }

    #[crate::test]
    fn a_moving_quad_in_a_reused_view_goes_on_moving(cx: &mut TestAppContext) {
        let renders = Rc::new(Cell::new(0));
        let painter = cx.new(|_| Painter {
            renders: renders.clone(),
            layer: false,
        });
        let (outer, cx) = cx.add_window_view(|_, _| Outer { painter });
        cx.run_until_parked();
        let before = renders.get();
        outer.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let quads = quads_after(Duration::from_millis(400), cx);
        let elapsed = cx.update(|_, cx| cx.synced_animation_time());
        assert_eq!(renders.get(), before, "reused");
        assert_eq!(moving(&quads).bottom(), ScaledPixels(bottom_at(elapsed)));
    }

    #[test]
    fn a_motion_begins_ahead_and_follows_its_easing() {
        let motion = QuadMotion::new(Duration::from_secs(1), to())
            .ahead(Duration::from_millis(250))
            .easing(|share| 1. - share);
        // A quarter into the period at once, where the easing has it three quarters of the way.
        assert_eq!(motion.at(from(), Duration::ZERO).size.height, px(17.5));
        assert_eq!(motion.at(from(), Duration::from_millis(1250)).size.height, px(15.));
        assert_eq!(motion.at(from(), Duration::from_millis(750)).size.height, px(20.));
    }
}
