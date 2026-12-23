//! Nemora (NEMORA.md, F24): the look of a hovered element comes in its time, as with a CSS
//! `transition` of its colours, its shadow and its opacity.

use std::time::Instant;

use crate::{
    App, Background, BoxShadow, Fill, Global, Hsla, Pixels, Point, Rgba, Style, StyleRefinement,
    Window,
};

/// How far a change of what the mouse is over has come since it began; none once it is over, or
/// when nothing is to move. The function asks for the next frame itself. With this global every
/// element that has an id takes its time under the mouse; without it the look changes at once.
#[derive(Clone, Copy)]
pub struct HoverMotion(pub fn(Instant, &Window, &App) -> Option<f32>);

impl Global for HoverMotion {}

/// What changes in its time.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Look {
    background: Option<Fill>,
    ink: Option<Hsla>,
    border: Option<Hsla>,
    opacity: Option<f32>,
    shadows: Vec<BoxShadow>,
}

impl Look {
    pub(crate) fn of(style: &Style) -> Self {
        Self {
            background: style.background.clone(),
            ink: style.text.color,
            border: style.border_color,
            opacity: style.opacity,
            shadows: style.box_shadow.clone(),
        }
    }

    pub(crate) fn refine(&mut self, style: &StyleRefinement) {
        self.background = style.background.clone().or(self.background.take());
        self.ink = style.text.color.or(self.ink);
        self.border = style.border_color.or(self.border);
        self.opacity = style.opacity.or(self.opacity);
        if let Some(shadows) = &style.box_shadow {
            self.shadows = shadows.clone();
        }
    }

    fn put_on(self, style: &mut Style) {
        style.background = self.background;
        style.text.color = self.ink;
        style.border_color = self.border;
        style.opacity = self.opacity;
        style.box_shadow = self.shadows;
    }

    /// This look on its way to another; `ink` is the colour of the text around it.
    fn toward(&self, to: &Self, share: f32, ink: Hsla) -> Self {
        let solid = |fill: &Option<Fill>| match fill {
            None => Some(None),
            Some(fill) => fill.color().and_then(|color| color.as_solid()).map(Some),
        };
        let background = match (solid(&self.background), solid(&to.background)) {
            (Some(from), Some(to)) => {
                mix_colors(from, to, share).map(|color| Fill::Color(Background::from(color)))
            }
            // A gradient has nothing between itself and another.
            _ => to.background.clone(),
        };
        let inks = (self.ink != to.ink)
            .then(|| mix_colors(Some(self.ink.unwrap_or(ink)), Some(to.ink.unwrap_or(ink)), share));
        let opacity = (self.opacity != to.opacity)
            .then(|| mix(self.opacity.unwrap_or(1.0), to.opacity.unwrap_or(1.0), share).clamp(0.0, 1.0));
        Self {
            background,
            ink: inks.unwrap_or(to.ink),
            border: mix_colors(self.border, to.border, share),
            opacity: opacity.or(to.opacity),
            shadows: mix_shadows(&self.shadows, &to.shadows, share),
        }
    }
}

fn mix(from: f32, to: f32, share: f32) -> f32 {
    from + (to - from) * share
}

/// CSS mixes colours with their alpha multiplied in, so one that fades in keeps its hue.
fn mix_colors(from: Option<Hsla>, to: Option<Hsla>, share: f32) -> Option<Hsla> {
    if from == to {
        return to;
    }
    let parts = |color: Option<Hsla>| color.map_or([0.0; 4], |color| {
        let Rgba { r, g, b, a } = color.into();
        [r * a, g * a, b * a, a]
    });
    let (from, to) = (parts(from), parts(to));
    let [r, g, b, a] = std::array::from_fn(|part| mix(from[part], to[part], share));
    let whole = |part: f32| if a > 0.0 { (part / a).clamp(0.0, 1.0) } else { 0.0 };
    Some(Rgba { r: whole(r), g: whole(g), b: whole(b), a: a.clamp(0.0, 1.0) }.into())
}

fn mix_shadows(from: &[BoxShadow], to: &[BoxShadow], share: f32) -> Vec<BoxShadow> {
    if from == to {
        return to.to_vec();
    }
    let nothing = BoxShadow {
        color: Hsla::default(),
        offset: Point::default(),
        blur_radius: Pixels::ZERO,
        spread_radius: Pixels::ZERO,
        inset: false,
    };
    (0..from.len().max(to.len()))
        .map(|at| {
            let end = to.get(at);
            let inset = end.or(from.get(at)).is_some_and(|shadow| shadow.inset);
            let (from, to) = (from.get(at).unwrap_or(&nothing), end.unwrap_or(&nothing));
            let pixels = |from: Pixels, to: Pixels| from + (to - from) * share;
            BoxShadow {
                color: mix_colors(Some(from.color), Some(to.color), share).unwrap_or_default(),
                offset: Point {
                    x: pixels(from.offset.x, to.offset.x),
                    y: pixels(from.offset.y, to.offset.y),
                },
                blur_radius: pixels(from.blur_radius, to.blur_radius),
                spread_radius: pixels(from.spread_radius, to.spread_radius),
                inset,
            }
        })
        .collect()
}

/// Whether the mouse is over the element's group and over the element itself.
pub(crate) type Over = (bool, bool);

/// What an element keeps of it from frame to frame.
#[derive(Clone, Debug)]
pub(crate) struct Hovering {
    over: Over,
    /// When that changed; none once the look is all there.
    since: Option<Instant>,
    from: Look,
    shown: Look,
}

impl Hovering {
    /// Gives the style the look it has now. Where the mouse is is known when the element is painted
    /// (`over`); while it is laid out, what was known then stands.
    pub(crate) fn dress(
        state: &mut Option<Self>,
        over: Option<Over>,
        look: impl Fn(Over) -> Look,
        style: &mut Style,
        window: &Window,
        cx: &App,
    ) {
        let Some(HoverMotion(share)) = cx.try_global::<HoverMotion>().copied() else { return };
        let Some(hovering) = state else {
            if let Some(over) = over {
                let shown = look(over);
                *state = Some(Self { over, since: None, from: shown.clone(), shown });
            }
            return;
        };
        if let Some(over) = over.filter(|over| *over != hovering.over) {
            hovering.over = over;
            hovering.since = Some(cx.background_executor().now());
            hovering.from = hovering.shown.clone();
            // The text has its colour from the layout, which comes before: at least one frame more.
            window.request_animation_frame();
        }
        let target = look(hovering.over);
        let share = hovering.since.and_then(|since| share(since, window, cx));
        hovering.since = hovering.since.filter(|_| share.is_some());
        hovering.shown = match share {
            Some(share) => hovering.from.toward(&target, share, window.text_style().color),
            None => target,
        };
        hovering.shown.clone().put_on(style);
    }
}
