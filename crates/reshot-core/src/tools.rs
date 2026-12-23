//! Brush strokes and vector objects (SPEC §6). Pure Skia, no UI. Shapes and text are kept as
//! vectors only while being drawn; on commit they are baked into the paint layer.

use skia_safe::{
    BlurStyle, Canvas, Color, Font, MaskFilter, Paint, PaintCap, PaintJoin, PaintStyle, Path, PathBuilder, Point,
    Rect,
};

use std::borrow::Cow;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::{fonts, soft};

/// Default hardness: a crisp edge until the user softens it.
pub const DEFAULT_HARDNESS: f32 = 1.0;

/// The size of the Text tool's letters, in frame pixels.
pub const MIN_FONT: f32 = 8.0;
pub const MAX_FONT: f32 = 400.0;

/// Brush appearance (SPEC §6.1).
#[derive(Clone, Debug, PartialEq)]
pub struct BrushSettings {
    /// Opaque RGB; opacity is applied separately.
    pub color: Color,
    /// Stroke width in physical pixels; for the Text tool the size of the letters.
    pub thickness: f32,
    /// 0..1, applied to the whole stroke so overlaps don't darken.
    pub opacity: f32,
    /// 0..1, how much of the brush's radius is solid before its edge fades (see [`soft`]):
    /// 1 is a crisp edge, 0 fades from the very centre. Every tool but text.
    pub hardness: f32,
    /// Text tool font family. Empty or unknown resolves to the default.
    pub font_family: String,
}

impl Default for BrushSettings {
    fn default() -> Self {
        Self {
            color: Color::from_rgb(0xFF, 0x3B, 0x30),
            thickness: 6.0,
            opacity: 1.0,
            hardness: DEFAULT_HARDNESS,
            font_family: fonts::DEFAULT_FAMILY.into(),
        }
    }
}

pub fn stroke_paint(color: Color, width: f32) -> Paint {
    let mut p = Paint::default();
    p.set_color(color);
    p.set_anti_alias(true);
    p.set_style(PaintStyle::Stroke);
    p.set_stroke_width(width);
    p.set_stroke_cap(PaintCap::Round);
    p.set_stroke_join(PaintJoin::Round);
    p
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorKind {
    Circle,
    Square,
    Line,
    Triangle,
    Arrow,
    Text,
}

/// A shape or text block while it is being drawn. Shapes are defined by a bounding rect
/// (circle, square, triangle) or two endpoints (line, arrow); text by its top-left and string.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorObject {
    pub kind: VectorKind,
    pub bounds: Rect,
    /// Line/arrow start, or the text's top-left.
    pub p1: Point,
    pub p2: Point,
    pub color: Color,
    /// 0..1, applied to the object as a whole so its own overlaps (an arrow's barbs over its
    /// shaft) do not darken.
    pub opacity: f32,
    /// 0..1; below 1 the outline is blurred (see [`soft::shape_blur_sigma`]). Not for text.
    pub hardness: f32,
    pub thickness: f32,
    pub text: String,
    pub font_size: f32,
    pub font_family: String,
    /// Triangle apex up when dragged upward, down when dragged downward.
    pub points_up: bool,
}

impl Default for VectorObject {
    fn default() -> Self {
        Self {
            kind: VectorKind::Square,
            bounds: Rect::default(),
            p1: Point::default(),
            p2: Point::default(),
            color: Color::BLACK,
            opacity: 1.0,
            hardness: 1.0,
            thickness: 4.0,
            text: String::new(),
            font_size: 32.0,
            font_family: fonts::DEFAULT_FAMILY.into(),
            points_up: true,
        }
    }
}

impl VectorObject {
    pub fn draw(&self, canvas: &Canvas) {
        let opacity = self.opacity.clamp(0.0, 1.0);
        let layered = opacity < 1.0;
        if layered {
            canvas.save_layer_alpha_f(None, opacity);
        }
        self.draw_opaque(canvas);
        if layered {
            canvas.restore();
        }
    }

    fn draw_opaque(&self, canvas: &Canvas) {
        let mut stroke = stroke_paint(self.color, self.thickness);
        let sigma = self.blur_sigma();
        if sigma > 0.05 {
            stroke.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, sigma, false));
        }
        match self.kind {
            VectorKind::Circle => {
                canvas.draw_oval(self.bounds, &stroke);
            }
            VectorKind::Square => {
                canvas.draw_rect(self.bounds, &stroke);
            }
            VectorKind::Triangle => {
                canvas.draw_path(&self.triangle_path(), &stroke);
            }
            VectorKind::Line => {
                canvas.draw_line(self.p1, self.p2, &stroke);
            }
            VectorKind::Arrow => self.draw_arrow(canvas, &stroke),
            VectorKind::Text => self.draw_text(canvas),
        }
    }

    fn triangle_path(&self) -> Path {
        let b = self.bounds;
        let (apex, base) = if self.points_up {
            (b.top, b.bottom)
        } else {
            (b.bottom, b.top)
        };
        let mut path = PathBuilder::new();
        path.move_to((b.center_x(), apex))
            .line_to((b.right, base))
            .line_to((b.left, base))
            .close();
        path.detach()
    }

    fn draw_arrow(&self, canvas: &Canvas, stroke: &Paint) {
        canvas.draw_line(self.p1, self.p2, stroke);
        // Two barbs scaled to the line length, within sane bounds.
        let (dx, dy) = (self.p2.x - self.p1.x, self.p2.y - self.p1.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1.0 {
            return;
        }
        let head = (len * 0.25).clamp(self.thickness * 3.0, 40.0f32.max(self.thickness * 3.0));
        let angle = dy.atan2(dx);
        const SPREAD: f32 = 0.5;
        let barb = |a: f32| Point::new(self.p2.x - head * a.cos(), self.p2.y - head * a.sin());
        canvas.draw_line(self.p2, barb(angle - SPREAD), stroke);
        canvas.draw_line(self.p2, barb(angle + SPREAD), stroke);
    }

    fn font(&self) -> Font {
        Font::from_typeface(fonts::resolve(&self.font_family), self.font_size)
    }

    /// Height of one line of text: ascent to descent.
    pub fn line_height(&self) -> f32 {
        let (_, m) = self.font().metrics();
        m.descent - m.ascent
    }

    fn draw_text(&self, canvas: &Canvas) {
        if self.text.is_empty() {
            return;
        }
        let font = self.font();
        let mut paint = Paint::default();
        paint.set_color(self.color);
        paint.set_anti_alias(true);
        let (spacing, metrics) = font.metrics();
        // p1 is the top-left; the first baseline sits one ascent below it.
        let mut y = self.p1.y - metrics.ascent;
        for line in self.text.split('\n') {
            let mut x = self.p1.x;
            for (font, run) in self.runs(line) {
                canvas.draw_str(&run, (x, y), &font, &paint);
                x += font.measure_str(&run, None).0;
            }
            y += spacing;
        }
    }

    /// A line cut into stretches of one typeface: the chosen one, and another for the characters
    /// it lacks. Skia draws a character at a time and joins none, so what only tells others how
    /// to join (variation selectors, joiners, skin tones) is left out rather than drawn as boxes.
    fn runs<'a>(&self, line: &'a str) -> Vec<(Font, Cow<'a, str>)> {
        let font = self.font();
        let typeface = font.typeface();
        let has = |c: char| typeface.unichar_to_glyph(c as i32) != 0;
        if line.chars().all(|c| has(c) && !is_joining(c)) {
            return vec![(font, Cow::Borrowed(line))];
        }
        let mut runs: Vec<(Font, Cow<str>)> = Vec::new();
        for cluster in line.graphemes(true) {
            let first = cluster.chars().next();
            let shown: String = cluster.chars().filter(|c| Some(*c) == first || !is_joining(*c)).collect();
            let emoji = cluster.contains(EMOJI_STYLE);
            let other = first.filter(|_| emoji || !shown.chars().all(has)).and_then(|c| fonts::fallback(c, emoji || c as u32 >= 0x1F000));
            let face = other.unwrap_or_else(|| typeface.clone());
            match runs.last_mut() {
                Some((f, run)) if f.typeface().unique_id() == face.unique_id() => run.to_mut().push_str(&shown),
                _ => runs.push((Font::from_typeface(face, self.font_size), Cow::Owned(shown))),
            }
        }
        runs
    }

    fn advance(&self, line: &str) -> f32 {
        self.runs(line).iter().map(|(font, run)| font.measure_str(run, None).0).sum()
    }

    // ---- Where the letters are ----------------------------------------------------------------

    /// The lines as byte ranges of the text, without their line breaks.
    pub fn line_ranges(&self) -> Vec<Range<usize>> {
        let mut start = 0;
        self.text
            .split('\n')
            .map(|line| {
                let range = start..start + line.len();
                start = range.end + 1;
                range
            })
            .collect()
    }

    /// The caret before byte `at`: a box without width, a line high.
    pub fn caret_rect(&self, at: usize) -> Rect {
        let lines = self.line_ranges();
        let row = lines.iter().rposition(|l| l.start <= at).unwrap_or(0);
        let line = &lines[row];
        let x = self.p1.x + self.advance(&self.text[line.start..at.min(line.end)]);
        Rect::from_xywh(x, self.p1.y + row as f32 * self.font().metrics().0, 0.0, self.line_height())
    }

    /// The boxes a stretch of the text covers, one a line. A line break inside it shows as a
    /// sliver, so a selected empty line can be seen.
    pub fn range_rects(&self, range: Range<usize>) -> Vec<Rect> {
        self.line_ranges()
            .into_iter()
            .filter(|line| !range.is_empty() && line.start < range.end && line.end >= range.start)
            .map(|line| {
                let mut r = self.caret_rect(range.start.max(line.start));
                r.right = self.caret_rect(range.end.min(line.end)).left;
                if range.end > line.end {
                    r.right += self.font_size * 0.2;
                }
                r
            })
            .filter(|r| r.width() > 0.0)
            .collect()
    }

    /// The gap between two letters nearest to a point.
    pub fn index_at(&self, p: Point) -> usize {
        let lines = self.line_ranges();
        let row = ((p.y - self.p1.y) / self.font().metrics().0).floor().max(0.0) as usize;
        self.index_in_line(lines[row.min(lines.len() - 1)].clone(), p.x)
    }

    /// The gap nearest to `x` in one of the lines.
    pub fn index_in_line(&self, line: Range<usize>, x: f32) -> usize {
        let text = &self.text[line.clone()];
        let x = x - self.p1.x;
        let mut before = 0.0;
        for (at, cluster) in text.grapheme_indices(true) {
            let after = self.advance(&text[..at + cluster.len()]);
            if x < (before + after) / 2.0 {
                return line.start + at;
            }
            before = after;
        }
        line.end
    }

    fn blur_sigma(&self) -> f32 {
        match self.kind {
            VectorKind::Text => 0.0,
            _ => soft::shape_blur_sigma(self.thickness, self.hardness),
        }
    }

    /// How far past [`Self::compute_bounds`] the object's pixels can reach: half the outline,
    /// the largest arrowhead barb (clamped to 40), anti-aliasing and three sigmas of softness.
    pub fn padding(&self) -> f32 {
        self.thickness / 2.0 + 44.0 + self.blur_sigma() * 3.0
    }

    /// Axis-aligned bounds of the object: the rasterisation region and, for text, what the
    /// overlay draws its box from and hit-tests against.
    pub fn compute_bounds(&self) -> Rect {
        match self.kind {
            VectorKind::Line | VectorKind::Arrow => Rect::from_ltrb(
                self.p1.x.min(self.p2.x),
                self.p1.y.min(self.p2.y),
                self.p1.x.max(self.p2.x),
                self.p1.y.max(self.p2.y),
            ),
            VectorKind::Text => self.text_bounds(),
            _ => self.bounds,
        }
    }

    /// Measured with this object's own typeface and size, rather than estimated, because a
    /// condensed or monospaced family makes a per-glyph guess visibly disagree with the glyphs.
    fn text_bounds(&self) -> Rect {
        let font = self.font();
        let lines: Vec<&str> = self.text.split('\n').collect();
        let width = lines.iter().map(|l| self.advance(l)).fold(0.0f32, f32::max);
        let (spacing, m) = font.metrics();
        let height = (lines.len() - 1) as f32 * spacing + (m.descent - m.ascent);
        // The floor keeps an empty or whitespace-only object grabbable.
        let floor = self.font_size * 0.25;
        Rect::from_xywh(self.p1.x, self.p1.y, width.max(floor), height.max(floor))
    }

    /// The baked stroke width of the shape, for padding the undo region.
    pub fn ink_padding(&self) -> f32 {
        match self.kind {
            VectorKind::Text => 2.0,
            VectorKind::Arrow => self.thickness * 2.0 + 2.0,
            _ => self.thickness / 2.0 + 2.0,
        }
    }
}

/// The variation selector that asks for the colour form of a character.
const EMOJI_STYLE: char = '\u{FE0F}';

/// Characters without a look of their own, which only change or join their neighbours.
fn is_joining(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FE00}'..='\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: Point = Point::new(120.0, 64.0);

    fn text(t: &str, size: f32, family: Option<&str>) -> VectorObject {
        VectorObject {
            kind: VectorKind::Text,
            text: t.into(),
            font_size: size,
            font_family: family.unwrap_or(fonts::DEFAULT_FAMILY).into(),
            p1: ORIGIN,
            color: Color::WHITE,
            ..Default::default()
        }
    }

    fn t(s: &str) -> Rect {
        text(s, 32.0, None).compute_bounds()
    }

    #[test]
    fn single_line_box_starts_exactly_at_p1() {
        let b = t("Reshot");
        assert!((b.left - ORIGIN.x).abs() < 1e-3);
        assert!((b.top - ORIGIN.y).abs() < 1e-3);
        assert!(b.width() > 0.0 && b.height() > 0.0);
    }

    #[test]
    fn height_grows_with_the_line_count() {
        let one = t("Reshot").height();
        let two = t("Reshot\nReshot").height();
        let three = t("Reshot\nReshot\nReshot").height();
        assert!(two > one && three > two);
        let r = three / one;
        assert!((2.2..=3.8).contains(&r), "{r}");
    }

    #[test]
    fn width_follows_the_widest_line_not_the_last_one() {
        let wide = t("MMMMMMMMMMMM").width();
        let narrow = t("i").width();
        assert!(wide > narrow);
        for s in ["MMMMMMMMMMMM\ni", "i\nMMMMMMMMMMMM"] {
            let w = t(s).width();
            assert!(w >= wide * 0.99 && w <= wide * 1.01);
        }
    }

    #[test]
    fn doubling_the_font_size_roughly_doubles_the_box() {
        let small = text("Reshot", 24.0, None).compute_bounds();
        let large = text("Reshot", 48.0, None).compute_bounds();
        let (rw, rh) = (
            large.width() / small.width(),
            large.height() / small.height(),
        );
        assert!((1.8..=2.2).contains(&rw), "{rw}");
        assert!((1.8..=2.2).contains(&rh), "{rh}");
    }

    #[test]
    fn a_longer_string_is_wider() {
        assert!(t("Reshot capture overlay").width() > t("Re").width());
    }

    #[test]
    fn empty_and_whitespace_text_still_produce_a_grabbable_box() {
        for s in ["", " ", "   ", "\n"] {
            let b = t(s);
            assert!(b.width() > 0.0, "{s:?}");
            assert!(b.height() >= 16.0, "{s:?}: {}", b.height());
            assert!((b.left - ORIGIN.x).abs() < 1e-3 && (b.top - ORIGIN.y).abs() < 1e-3);
        }
    }

    #[test]
    fn different_families_measure_differently() {
        const SAMPLE: &str = "Reshot capture overlay";
        let baseline = t(SAMPLE).width();
        let installed: Vec<&str> = [
            "Courier New",
            "Times New Roman",
            "Impact",
            "Consolas",
            "Georgia",
        ]
        .into_iter()
        .filter(|c| {
            fonts::families()
                .iter()
                .any(|f| f.family.eq_ignore_ascii_case(c))
        })
        .collect();
        if installed.is_empty() {
            return;
        }
        assert!(installed.iter().any(|c| {
            (text(SAMPLE, 32.0, Some(c)).compute_bounds().width() - baseline).abs() > 0.5
        }));
    }

    #[test]
    fn an_unknown_or_blank_family_measures_as_the_default() {
        let known = text("Reshot", 32.0, Some(fonts::DEFAULT_FAMILY)).compute_bounds();
        let unknown = text("Reshot", 32.0, Some("NoSuchFontFamily_ZZZ")).compute_bounds();
        let blank = text("Reshot", 32.0, Some("")).compute_bounds();
        assert!((known.width() - unknown.width()).abs() < 1e-3);
        assert!((known.width() - blank.width()).abs() < 1e-3);
    }

    #[test]
    fn characters_the_family_lacks_are_drawn_with_another() {
        let latin = text("Reshot", 32.0, None);
        assert_eq!(latin.runs(&latin.text).len(), 1);
        let mixed = text("Hi 日本 😀 ❤\u{FE0F}", 32.0, None);
        for (font, run) in mixed.runs(&mixed.text) {
            assert!(run.chars().all(|c| font.unichar_to_glyph(c as i32) != 0), "{run:?} in {}", font.typeface().family_name());
        }
    }

    #[test]
    fn a_selection_covers_its_lines_and_shows_empty_ones() {
        let o = text("one\n\nthree", 32.0, None);
        let all = o.range_rects(0..o.text.len());
        assert_eq!(all.len(), 3);
        assert!(all[1].width() > 0.0);
        assert!(all[0].top < all[1].top && all[1].top < all[2].top);
        assert_eq!(o.range_rects(4..4).len(), 0);
        assert_eq!(o.range_rects(1..2).len(), 1);
    }

    #[test]
    fn new_text_objects_default_to_the_catalogue_default_family() {
        assert_eq!(VectorObject::default().font_family, fonts::DEFAULT_FAMILY);
    }
}
