//! Parts of the window drawn apart and put back as one picture: the compositing groups of CSS
//! (NEMORA.md, F23).

use std::{cell::RefCell, mem, ops::Range, rc::Rc, sync::Arc};

use crate::{
    BackdropBlur, Bounds, ContentMask, PaintGroup, PaintIndex, Pixels, Point, Radians, RenderImageParams,
    ScaledPixels, Scene, Size, TransformationMatrix, Window, px, scene::Primitive,
};

/// How a group is put where it was drawn: the `opacity`, `translate`, `rotate`, `scale`,
/// `transform-origin` and `filter: blur()` of CSS, in the order CSS applies them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupEffect {
    /// How much of the whole group shows.
    pub opacity: f32,
    /// How far it is moved.
    pub shift: Point<Pixels>,
    /// How much larger it is drawn along each axis.
    pub scale: Point<f32>,
    /// How far it is turned, clockwise.
    pub turn: Radians,
    /// The point that scaling and turning leave in place, as shares of the box.
    pub origin: Point<f32>,
    /// The standard deviation of its blur.
    pub blur: Pixels,
    /// Whether its light is added to what is under it instead of covering it, as CSS's
    /// `mix-blend-mode: plus-lighter` adds the old and the new picture of a view transition.
    pub lighter: bool,
    /// Whether it is drawn apart even when nothing else asks for it, so what is added in it is
    /// added to it alone (CSS's `isolation: isolate`).
    pub isolated: bool,
}

impl Default for GroupEffect {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            shift: Point::default(),
            scale: Point { x: 1.0, y: 1.0 },
            turn: Radians(0.0),
            origin: Point { x: 0.5, y: 0.5 },
            blur: Pixels::ZERO,
            lighter: false,
            isolated: false,
        }
    }
}

impl GroupEffect {
    /// Whether the group looks as it would without one.
    pub fn is_none(&self) -> bool {
        Self { origin: Self::default().origin, ..*self } == Self::default()
    }

    /// In device pixels, around `bounds`.
    fn transformation(&self, bounds: Bounds<Pixels>, scale_factor: f32) -> TransformationMatrix {
        let shift = self.shift.scale(scale_factor);
        let origin = Point {
            x: bounds.origin.x + bounds.size.width * self.origin.x,
            y: bounds.origin.y + bounds.size.height * self.origin.y,
        }
        .scale(scale_factor);
        TransformationMatrix::unit()
            .translate(shift + origin)
            .rotate(self.turn)
            .scale(Size { width: self.scale.x, height: self.scale.y })
            .translate(Point { x: -origin.x, y: -origin.y })
    }
}

/// Where an element was painted in the last frame, so a picture can be taken of it once the frame
/// is there. One handle belongs to one element.
#[derive(Clone, Default)]
pub struct Painted(Rc<RefCell<Option<Kept>>>);

struct Kept {
    frame: u64,
    bounds: Bounds<Pixels>,
    images: Range<usize>,
    content: Content,
}

enum Content {
    /// A part of the frame's own scene.
    Part(Range<usize>),
    /// What was drawn apart, and the blur behind it.
    Apart(Rc<Scene>, Option<BackdropBlur>),
}

impl Painted {
    /// The box of the element in the last frame it was painted in.
    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.0.borrow().as_ref().map(|kept| kept.bounds)
    }

    /// The element's view reused the paint of the frame before in `frame`, `scene` operations and
    /// `images` further on: what it kept of that frame is where the reuse put it (NEMORA.md, F33).
    fn replayed(&self, frame: u64, scene: isize, images: isize) {
        let mut kept = self.0.borrow_mut();
        let Some(was) = kept.as_mut().filter(|kept| kept.frame + 1 == frame) else { return };
        let moved = |range: &Range<usize>, by: isize| {
            Some(range.start.checked_add_signed(by)?..range.end.checked_add_signed(by)?)
        };
        let content = match &was.content {
            Content::Part(range) => moved(range, scene).map(Content::Part),
            Content::Apart(scene, backdrop) => Some(Content::Apart(scene.clone(), backdrop.clone())),
        };
        match (content, moved(&was.images, images)) {
            (Some(content), Some(images)) => {
                *was = Kept { frame, bounds: was.bounds, images, content };
            }
            _ => *kept = None,
        }
    }
}

/// What an element looked like in one frame, kept while the window goes on without it: the old
/// state of a CSS view transition.
#[derive(Clone)]
pub struct Picture {
    scene: Rc<Scene>,
    /// The blur behind the element's own box.
    backdrop: Option<BackdropBlur>,
    bounds: Bounds<Pixels>,
    images: Arc<[RenderImageParams]>,
}

impl Picture {
    /// The box of the element the picture is of.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}

/// The states of the window a group paints with instead of those around it.
pub(super) struct Group {
    /// The blur behind the group's own box, painted before anything else in it. It is of what is
    /// behind the group, so it goes there.
    backdrop: Option<BackdropBlur>,
}

impl Window {
    /// Whether what is painted now goes into a group's scene instead of the window's.
    pub(crate) fn is_painting_group(&self) -> bool {
        !self.groups.is_empty()
    }

    /// Paints what `f` paints apart from the rest of the window, and puts it there as one picture
    /// with `effect` around `bounds`. Nothing is done apart when the effect changes nothing.
    /// `painted` keeps what is needed for [`Self::picture_of`].
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_group(
        &mut self,
        bounds: Bounds<Pixels>,
        effect: GroupEffect,
        painted: Option<&Painted>,
        f: impl FnOnce(&mut Self),
    ) {
        self.invalidator.debug_assert_paint();
        let images = self.next_frame.painted_images.len();
        // The parts of a scene can be found again only in the window's own.
        let is_apart = !effect.is_none() || (painted.is_some() && !self.groups.is_empty());
        let content = if is_apart {
            let (scene, backdrop) = self.paint_apart(bounds, effect, f);
            Content::Apart(scene, backdrop)
        } else {
            let start = self.next_frame.scene.len();
            f(self);
            Content::Part(start..self.next_frame.scene.len())
        };
        if let Some(painted) = painted {
            *painted.0.borrow_mut() = Some(Kept {
                frame: self.frame_count,
                bounds,
                images: images..self.next_frame.painted_images.len(),
                content,
            });
            self.next_frame.kept.push(painted.clone());
        }
    }

    /// How many elements have kept what they painted in this frame so far (F33).
    pub(crate) fn kept_count(&self) -> usize {
        self.next_frame.kept.len()
    }

    /// The elements that have kept what they painted since `start` (F33).
    pub(crate) fn kept_since(&self, start: usize) -> Vec<Painted> {
        self.next_frame.kept.get(start..).map(<[Painted]>::to_vec).unwrap_or_default()
    }

    /// A cached view reused the paint between `from` of the frame before, now at `to`: what the
    /// elements painted in it kept moves along, and counts as kept in this frame (F33).
    pub(crate) fn replay_kept(&mut self, kept: &[Painted], from: &PaintIndex, to: &PaintIndex) {
        let shift = |from: usize, to: usize| to as isize - from as isize;
        let scene = shift(from.scene_index, to.scene_index);
        let images = shift(from.painted_images_index, to.painted_images_index);
        for painted in kept {
            painted.replayed(self.frame_count, scene, images);
        }
        self.next_frame.kept.extend_from_slice(kept);
    }

    fn paint_apart(
        &mut self,
        bounds: Bounds<Pixels>,
        effect: GroupEffect,
        f: impl FnOnce(&mut Self),
    ) -> (Rc<Scene>, Option<BackdropBlur>) {
        let scale_factor = self.scale_factor();
        let transformation = effect.transformation(bounds, scale_factor);
        let margin = blur_margin(effect.blur.0 * scale_factor);
        // What is cut off around the group is cut off once the picture is put there.
        let seen = transformation
            .inverse()
            .map(|back| back.transform_bounds(self.snapped_content_mask().bounds))
            .unwrap_or_default()
            .dilate(margin);
        let content_mask = ContentMask { bounds: seen.map(|length| px(length.0 / scale_factor)) };

        let scene = mem::take(&mut self.next_frame.scene);
        let content_masks = mem::replace(&mut self.content_mask_stack, vec![content_mask]);
        let rounded_masks = mem::take(&mut self.rounded_mask_stack);
        let edge_fade = self.edge_fade.take();
        let opacity = mem::replace(&mut self.element_opacity, 1.0);
        self.groups.push(Group { backdrop: None });
        f(self);
        let backdrop = self.groups.pop().and_then(|group| group.backdrop);
        self.element_opacity = opacity;
        self.edge_fade = edge_fade;
        self.rounded_mask_stack = rounded_masks;
        self.content_mask_stack = content_masks;
        let mut scene = mem::replace(&mut self.next_frame.scene, scene);
        scene.finish();

        let scene = Rc::new(scene);
        let opacity = opacity * effect.opacity;
        self.put(scene.clone(), backdrop.clone(), transformation, opacity, &effect);
        (scene, backdrop)
    }

    /// Puts a group where it is seen, with the blur behind it.
    fn put(
        &mut self,
        scene: Rc<Scene>,
        backdrop: Option<BackdropBlur>,
        transformation: TransformationMatrix,
        opacity: f32,
        effect: &GroupEffect,
    ) {
        if let Some(backdrop) = backdrop.filter(|_| opacity > 0.0) {
            let scale = transformation.rotation_scale[0][0].abs();
            self.insert_backdrop_blur(BackdropBlur {
                bounds: transformation.transform_bounds(backdrop.bounds),
                corner_radii: backdrop.corner_radii.map(|radius| *radius * scale),
                opacity,
                ..backdrop
            });
        }
        self.insert_group(scene, transformation, opacity, effect);
    }

    fn insert_group(
        &mut self,
        scene: Rc<Scene>,
        transformation: TransformationMatrix,
        opacity: f32,
        effect: &GroupEffect,
    ) {
        let blur = effect.blur.0 * self.scale_factor();
        let covered = scene.covered();
        if opacity <= 0.0 || covered.is_empty() || transformation.inverse().is_none() {
            return;
        }
        // A clear pixel around it lets a turned or shifted edge be smooth.
        let covered = covered.dilate(blur_margin(blur) + ScaledPixels(1.0));
        let source =
            Bounds::from_corners(covered.origin.map(|at| at.floor()), covered.bottom_right().map(|at| at.ceil()));
        let group = PaintGroup {
            order: 0,
            bounds: transformation.transform_bounds(source),
            content_mask: self.snapped_content_mask(),
            rounded_mask: self.rounded_mask(),
            scene,
            source,
            transformation,
            opacity: opacity.min(1.0),
            blur,
            lighter: effect.lighter,
        };
        self.next_frame.scene.insert_primitive(Primitive::from(group));
    }

    /// The blur behind a box: the first thing painted in a group is behind the group.
    pub(super) fn insert_backdrop_blur(&mut self, blur: BackdropBlur) {
        let is_first = self.next_frame.scene.len() == 0;
        if let Some(group) = self.groups.last_mut()
            && group.backdrop.is_none()
            && is_first
        {
            group.backdrop = Some(blur);
        } else {
            let blur =
                BackdropBlur { content_mask: self.snapped_content_mask(), rounded_mask: self.rounded_mask(), ..blur };
            self.next_frame.scene.insert_primitive(blur);
        }
    }

    /// What the element of `painted` looks like in the frame that is shown now; nothing if it is
    /// not in it.
    pub fn picture_of(&self, painted: &Painted) -> Option<Picture> {
        let kept = painted.0.borrow();
        let kept = kept.as_ref().filter(|kept| kept.frame + 1 == self.frame_count)?;
        let (scene, backdrop) = match &kept.content {
            Content::Apart(scene, backdrop) => (scene.clone(), backdrop.clone()),
            Content::Part(range) => {
                let shown = &self.rendered_frame.scene;
                let backdrop = shown.backdrop_blur_at(range.start).filter(|_| !range.is_empty());
                let start = range.start + usize::from(backdrop.is_some());
                let mut scene = Scene::default();
                scene.replay(start..range.end, shown);
                scene.finish();
                (Rc::new(scene), backdrop.cloned())
            }
        };
        let images = self.rendered_frame.painted_images.get(kept.images.clone())?;
        Some(Picture { scene, backdrop, bounds: kept.bounds, images: images.into() })
    }

    /// What the element of `painted` looks like in the frame being painted, once it is painted in
    /// it: to put it elsewhere above the rest, as a view transition does. Only an element painted with
    /// an effect can be had this way; nothing otherwise.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn picture_painted(&self, painted: &Painted) -> Option<Picture> {
        let kept = painted.0.borrow();
        let kept = kept.as_ref().filter(|kept| kept.frame == self.frame_count)?;
        let Content::Apart(scene, backdrop) = &kept.content else { return None };
        let images = self.next_frame.painted_images.get(kept.images.clone())?;
        Some(Picture { scene: scene.clone(), backdrop: backdrop.clone(), bounds: kept.bounds, images: images.into() })
    }

    /// Paints `picture` where its element was, with `effect` around its box.
    ///
    /// This method should only be called as part of the paint phase of element drawing.
    pub fn paint_picture(&mut self, picture: &Picture, effect: GroupEffect) {
        self.invalidator.debug_assert_paint();
        // The images stay in the atlas while the picture shows.
        self.next_frame.painted_images.extend_from_slice(&picture.images);
        let transformation = effect.transformation(picture.bounds, self.scale_factor());
        let opacity = self.element_opacity * effect.opacity;
        self.put(picture.scene.clone(), picture.backdrop.clone(), transformation, opacity, &effect);
    }
}

/// How far a blur reaches.
fn blur_margin(sigma: f32) -> ScaledPixels {
    ScaledPixels((3.0 * sigma).ceil())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, div, group, point, red, size,
    };

    struct Boxes {
        effect: GroupEffect,
        painted: Painted,
        /// What was painted before, shown over everything.
        before: Option<Picture>,
        is_there: bool,
    }

    impl Boxes {
        fn new(effect: GroupEffect) -> Self {
            Self { effect, painted: Painted::default(), before: None, is_there: true }
        }
    }

    impl Render for Boxes {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let square = |left: f32| div().absolute().left(px(left)).top(px(50.)).size(px(100.)).bg(red());
            let before = self.before.clone();
            div()
                .size_full()
                .relative()
                .child(square(300.))
                .children(self.is_there.then(|| {
                    group(square(100.).backdrop_blur(px(4.)).child(div().size_full().bg(red())))
                        .effect(self.effect)
                        .keep(&self.painted)
                }))
                .child(
                    crate::canvas(
                        |_, _, _| (),
                        move |_, (), window, _| {
                            if let Some(before) = &before {
                                window.paint_picture(before, GroupEffect { opacity: 0.5, ..Default::default() });
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
        }
    }

    fn device(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: point(ScaledPixels(x), ScaledPixels(y)),
            size: size(ScaledPixels(width), ScaledPixels(height)),
        }
    }

    #[gpui::test]
    fn an_effect_puts_the_boxes_in_one_group(cx: &mut TestAppContext) {
        let effect = GroupEffect {
            opacity: 0.5,
            scale: Point { x: 0.5, y: 0.5 },
            shift: point(px(10.), px(0.)),
            ..Default::default()
        };
        let window = cx.add_window(|_, _| Boxes::new(effect));
        cx.run_until_parked();
        window
            .update(cx, |_, window, _| {
                let scene = &window.rendered_frame.scene;
                // The square beside it stays in the window.
                assert_eq!(scene.quads.len(), 1);
                let [group] = scene.groups.as_slice() else { panic!("one group") };
                assert_eq!(group.scene.quads.len(), 2);
                assert_eq!(group.opacity, 0.5);
                // At the window's scale of 2, with a clear pixel around it.
                assert_eq!(group.source, device(199., 99., 202., 202.));
                assert_eq!(group.bounds, device(269.5, 149.5, 101., 101.));
                // The blur behind the box is of the window, where the box is seen.
                let [blur] = scene.backdrop_blurs.as_slice() else { panic!("one blur") };
                assert!(group.scene.backdrop_blurs.is_empty());
                assert_eq!((blur.bounds, blur.opacity), (device(270., 150., 100., 100.), 0.5));
            })
            .expect("the window is open");
    }

    #[gpui::test]
    fn no_effect_means_no_group(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Boxes::new(GroupEffect::default()));
        cx.run_until_parked();
        window
            .update(cx, |_, window, _| {
                assert!(window.rendered_frame.scene.groups.is_empty());
                assert_eq!(window.rendered_frame.scene.quads.len(), 3);
            })
            .expect("the window is open");
    }

    #[gpui::test]
    fn a_picture_shows_what_is_gone(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Boxes::new(GroupEffect::default()));
        cx.run_until_parked();
        window
            .update(cx, |boxes, window, cx| {
                let picture = window.picture_of(&boxes.painted).expect("it was painted");
                assert_eq!(picture.bounds().origin, point(px(100.), px(50.)));
                boxes.before = Some(picture);
                boxes.is_there = false;
                cx.notify();
            })
            .expect("the window is open");
        cx.run_until_parked();
        window
            .update(cx, |boxes, window, _| {
                let scene = &window.rendered_frame.scene;
                assert_eq!(scene.quads.len(), 1);
                let [group] = scene.groups.as_slice() else { panic!("one group") };
                assert_eq!((group.scene.quads.len(), group.opacity), (2, 0.5));
                // The blur stays behind the picture.
                assert!(group.scene.backdrop_blurs.is_empty());
                assert_eq!(scene.backdrop_blurs.len(), 1);
                // It is not in the frame any more, so there is nothing to take a picture of.
                assert!(window.picture_of(&boxes.painted).is_none());
            })
            .expect("the window is open");
    }

    /// A hidden element, put above the rest in the frame it is painted in.
    struct Above {
        painted: Painted,
    }

    impl Render for Above {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let painted = self.painted.clone();
            let hidden = GroupEffect { opacity: 0.0, ..Default::default() };
            div()
                .size_full()
                .relative()
                .child(
                    group(div().absolute().left(px(100.)).top(px(50.)).size(px(100.)).bg(red()))
                        .effect(hidden)
                        .keep(&self.painted),
                )
                .child(div().absolute().size_full().bg(crate::blue()))
                .child(
                    crate::canvas(
                        |_, _, _| (),
                        move |_, (), window, _| {
                            let picture = window.picture_painted(&painted).expect("it is painted in this frame");
                            let shift = point(px(10.), px(0.));
                            window.paint_picture(&picture, GroupEffect { shift, ..Default::default() });
                        },
                    )
                    .absolute()
                    .size_full(),
                )
        }
    }

    #[gpui::test]
    fn a_hidden_element_is_put_above_in_its_frame(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Above { painted: Painted::default() });
        cx.run_until_parked();
        window
            .update(cx, |_, window, _| {
                let scene = &window.rendered_frame.scene;
                // Only the blue box is in the window itself, under the one picture of the red one.
                assert_eq!(scene.quads.len(), 1);
                let [group] = scene.groups.as_slice() else { panic!("one group") };
                assert_eq!((group.scene.quads.len(), group.opacity), (1, 1.0));
                assert_eq!(group.bounds, device(219., 99., 202., 202.));
            })
            .expect("the window is open");
    }

    /// Two pictures whose light is added, apart from what is under them.
    struct Pair;

    impl Render for Pair {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let lighter = |opacity| GroupEffect { opacity, lighter: true, ..Default::default() };
            let pair = group(
                div()
                    .size_full()
                    .child(group(div().size(px(50.)).bg(red())).effect(lighter(0.25)))
                    .child(group(div().size(px(50.)).bg(crate::blue())).effect(lighter(0.75))),
            );
            div()
                .size_full()
                .bg(crate::green())
                .child(pair.effect(GroupEffect { isolated: true, ..Default::default() }))
        }
    }

    #[gpui::test]
    fn a_pair_adds_its_light_apart(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Pair);
        cx.run_until_parked();
        window
            .update(cx, |_, window, _| {
                let scene = &window.rendered_frame.scene;
                // The green ground stays in the window; the pair is one picture put over it.
                assert_eq!(scene.quads.len(), 1);
                let [pair] = scene.groups.as_slice() else { panic!("one group") };
                assert_eq!((pair.opacity, pair.lighter), (1.0, false));
                let [old, new] = pair.scene.groups.as_slice() else { panic!("two pictures in the pair") };
                assert_eq!((old.opacity, old.lighter), (0.25, true));
                assert_eq!((new.opacity, new.lighter), (0.75, true));
            })
            .expect("the window is open");
    }

    #[test]
    fn the_inverse_undoes_the_transformation() {
        let effect = GroupEffect {
            shift: point(px(7.), px(-3.)),
            scale: Point { x: 1.5, y: 0.5 },
            turn: Radians(0.4),
            ..Default::default()
        };
        let bounds = Bounds { origin: point(px(20.), px(30.)), size: size(px(80.), px(40.)) };
        let there = effect.transformation(bounds, 1.0);
        let back = there.inverse().expect("it can be undone");
        let at = back.apply(there.apply(point(px(33.), px(44.))));
        assert!((at.x.0 - 33.).abs() < 0.001 && (at.y.0 - 44.).abs() < 0.001, "{at:?}");
        let flat = GroupEffect { scale: Point { x: 0.0, y: 1.0 }, ..Default::default() };
        assert!(flat.transformation(bounds, 1.0).inverse().is_none());
    }
}
