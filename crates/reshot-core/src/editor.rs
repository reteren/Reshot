//! The editing session behind the overlay, free of any UI: the document, its undo history, the
//! per-tool settings, and every drawing gesture (brush, shapes, text, effects, erasers). The
//! overlay feeds it points in frame pixels and draws what it reports.

use std::collections::HashMap;

use skia_safe::{
    Bitmap, BlendMode, Color, FilterMode, IRect, Image, MipmapMode, Paint, Path, Point, Rect, RoundOut, SamplingOptions,
    TileMode, image_filters,
};

use crate::document::{self, CaptureDocument, Layer};
use crate::history::{LayerRegionCommand, UndoHistory};
use crate::text::TextAnnotation;
use crate::soft::SoftStroke;
use crate::tools::{BrushSettings, VectorKind, VectorObject};
use crate::typing::Typing;

mod text;
pub use text::TextHit;
use text::{Coalesce, TextDrag};

/// Every drawing sub-tool (SPEC §5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DrawTool {
    Brush,
    Line,
    Arrow,
    Square,
    Circle,
    Triangle,
    Text,
    Blur,
    Pixelize,
    Eraser,
    AbsoluteEraser,
    FilterEraser,
}

impl DrawTool {
    /// Region tools paint an area (brushed or Ctrl-rect) rather than ink.
    pub fn is_region(self) -> bool {
        matches!(
            self,
            Self::Blur | Self::Pixelize | Self::Eraser | Self::AbsoluteEraser | Self::FilterEraser
        )
    }

    pub fn is_eraser(self) -> bool {
        matches!(
            self,
            Self::Eraser | Self::AbsoluteEraser | Self::FilterEraser
        )
    }

    pub fn is_effect(self) -> bool {
        matches!(self, Self::Blur | Self::Pixelize)
    }

    pub fn is_shape(self) -> bool {
        matches!(
            self,
            Self::Line | Self::Arrow | Self::Square | Self::Circle | Self::Triangle
        )
    }

    /// Ink tools have a colour; erasers and effects do not.
    pub fn has_color(self) -> bool {
        !self.is_region()
    }

    /// Every tool with an edge has a hardness; text has none.
    pub fn has_hardness(self) -> bool {
        self != Self::Text
    }

    /// Which settings slot the tool draws from. Shapes share one, lines share one, the three
    /// erasers share one; blur and pixelize each get their own (different defaults).
    pub fn settings_key(self) -> ToolKey {
        match self {
            Self::Square | Self::Circle | Self::Triangle => ToolKey::Shapes,
            Self::Line | Self::Arrow => ToolKey::Lines,
            Self::Text => ToolKey::Text,
            Self::Eraser | Self::AbsoluteEraser | Self::FilterEraser => ToolKey::Eraser,
            Self::Blur => ToolKey::Blur,
            Self::Pixelize => ToolKey::Pixelize,
            Self::Brush => ToolKey::Brush,
        }
    }

    fn vector_kind(self) -> VectorKind {
        match self {
            Self::Line => VectorKind::Line,
            Self::Arrow => VectorKind::Arrow,
            Self::Circle => VectorKind::Circle,
            Self::Triangle => VectorKind::Triangle,
            _ => VectorKind::Square,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolKey {
    Brush,
    Shapes,
    Lines,
    Text,
    Eraser,
    Blur,
    Pixelize,
}

/// Per-tool defaults, as the C# build shipped them. Effects keep their strength (0..1) in
/// `opacity`.
pub fn default_tool_settings() -> HashMap<ToolKey, BrushSettings> {
    let red = Color::from_rgb(0xFF, 0x3B, 0x30);
    let ink = |t: f32| BrushSettings {
        thickness: t,
        opacity: 1.0,
        color: red,
        ..Default::default()
    };
    HashMap::from([
        (ToolKey::Brush, ink(5.0)),
        (ToolKey::Shapes, ink(5.0)),
        (ToolKey::Lines, ink(5.0)),
        // A text's thickness is the size of its letters.
        (ToolKey::Text, ink(24.0)),
        (
            ToolKey::Eraser,
            BrushSettings {
                thickness: 25.0,
                opacity: 1.0,
                ..Default::default()
            },
        ),
        (
            ToolKey::Pixelize,
            BrushSettings {
                thickness: 30.0,
                opacity: 0.15,
                ..Default::default()
            },
        ),
        (
            ToolKey::Blur,
            BrushSettings {
                thickness: 30.0,
                opacity: 0.50,
                ..Default::default()
            },
        ),
    ])
}

/// What an effect source was built for: pixelation's block size, or the blur's sigma in 64ths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectKey {
    Blocks(i32),
    Blur(i32),
}

/// See [`Editor::effect_job`].
pub struct EffectJob {
    key: EffectKey,
    base: Image,
}

impl EffectJob {
    pub fn run(self) -> (EffectKey, Image) {
        let (w, h) = (self.base.width(), self.base.height());
        let mut out = document::new_bitmap(w, h);
        match self.key {
            EffectKey::Blocks(size) => {
                let scaled = |from: &Image, to: &mut Bitmap, filter, mipmap| {
                    let area = Rect::from_wh(to.width() as f32, to.height() as f32);
                    let sampling = SamplingOptions::new(filter, mipmap);
                    document::with_canvas(to, |c| {
                        c.draw_image_rect_with_sampling_options(from, None, area, sampling, &Paint::default());
                    });
                };
                let mut small = document::new_bitmap(w / size, h / size);
                scaled(&self.base, &mut small, FilterMode::Linear, MipmapMode::Linear);
                scaled(&document::into_image(small), &mut out, FilterMode::Nearest, MipmapMode::None);
            }
            EffectKey::Blur(sigma) => {
                let sigma = sigma as f32 / 64.0;
                document::with_canvas(&mut out, |c| {
                    let mut p = Paint::default();
                    p.set_image_filter(image_filters::blur((sigma, sigma), None, None, None));
                    c.draw_image(&self.base, (0, 0), Some(&p));
                });
            }
        }
        (self.key, document::into_image(out))
    }
}

/// Coverage placed in the frame: where it sits, and its pixels as an image.
type PlacedCoverage = ((i32, i32), Image);

/// A soft stroke in progress (brush, effect or eraser), or a Ctrl-dragged rect.
struct RegionGesture {
    tool: DrawTool,
    start: Point,
    rect_mode: bool,
    rect: Rect,
    clip: Option<Path>,
    /// The soft stroke (not for a Ctrl-rect), built a piece at a time with the brush's
    /// hardness (see [`soft`]). A move adds only its own pieces instead of redoing the whole
    /// stroke, and the commit uses exactly what the preview showed.
    stroke: Option<SoftStroke>,
    /// What the latest point changed on screen.
    damage: Vec<IRect>,
}

struct TextEdit {
    index: usize,
    before: Vec<TextAnnotation>,
}

pub struct Editor {
    doc: CaptureDocument,
    /// Never changes, so images of it share its pixels.
    base: Bitmap,
    history: UndoHistory<CaptureDocument>,
    pub tool_settings: HashMap<ToolKey, BrushSettings>,
    /// The whole frame blurred and pixelated, each at the strength it was last needed at.
    blur_cache: Option<(EffectKey, Image)>,
    pixel_cache: Option<(EffectKey, Image)>,
    shape: Option<(VectorObject, Point)>,
    shape_clip: Option<Path>,
    typing: Option<Typing>,
    /// The kept text that is open for typing, if it is not a new one.
    text_edit: Option<TextEdit>,
    text_drag: Option<TextDrag>,
    text_click: Option<Point>,
    coalesce: Option<Coalesce>,
    selected_text: Option<u64>,
    next_text_id: u64,
    region: Option<RegionGesture>,
    /// Union of everything ever drawn, so the overlay can bound its repaint.
    pub content_bounds: Option<IRect>,
    /// Union of absolute-erased areas: drawn with a checkerboard in the overlay.
    pub absolute_bounds: Option<Rect>,
    /// Bumped on every change to the document, so the view knows to re-upload.
    pub revision: u64,
    /// The area changed by the last change, for a partial re-upload.
    pub dirty: Option<IRect>,
}

impl Editor {
    pub fn new(mut base: Bitmap) -> Self {
        base.set_immutable();
        let doc = CaptureDocument::new(base.width(), base.height());
        Self {
            doc,
            base,
            history: UndoHistory::new(),
            tool_settings: default_tool_settings(),
            blur_cache: None,
            pixel_cache: None,
            shape: None,
            shape_clip: None,
            typing: None,
            text_edit: None,
            text_drag: None,
            text_click: None,
            coalesce: None,
            selected_text: None,
            next_text_id: 0,
            region: None,
            content_bounds: None,
            absolute_bounds: None,
            revision: 0,
            dirty: None,
        }
    }

    pub fn document(&self) -> &CaptureDocument {
        &self.doc
    }

    pub fn base(&self) -> &Bitmap {
        &self.base
    }

    pub fn width(&self) -> i32 {
        self.base.width()
    }

    pub fn height(&self) -> i32 {
        self.base.height()
    }

    pub fn settings(&self, tool: DrawTool) -> &BrushSettings {
        &self.tool_settings[&tool.settings_key()]
    }

    pub fn settings_mut(&mut self, tool: DrawTool) -> &mut BrushSettings {
        self.tool_settings
            .get_mut(&tool.settings_key())
            .expect("every key has defaults")
    }

    fn touched(&mut self, region: IRect) {
        self.revision += 1;
        self.dirty = Some(match self.dirty {
            Some(d) => IRect::join(&d, &region),
            None => region,
        });
        self.content_bounds = Some(match self.content_bounds {
            Some(c) => IRect::join(&c, &region),
            None => region,
        });
    }

    /// Takes the accumulated dirty area (whole frame after undo or redo).
    pub fn take_dirty(&mut self) -> Option<IRect> {
        self.dirty.take()
    }

    /// Rect clamped to the frame, rounded outwards.
    pub fn to_region(&self, b: Rect) -> Option<IRect> {
        let r = IRect::from_ltrb(
            (b.left.floor() as i32).clamp(0, self.width()),
            (b.top.floor() as i32).clamp(0, self.height()),
            (b.right.ceil() as i32).clamp(0, self.width()),
            (b.bottom.ceil() as i32).clamp(0, self.height()),
        );
        (r.width() > 0 && r.height() > 0).then_some(r)
    }

    fn apply_region_op(
        &mut self,
        layer: Layer,
        region: IRect,
        op: impl FnOnce(&mut CaptureDocument),
    ) {
        let cmd = LayerRegionCommand::record(&mut self.doc, layer, region, op);
        self.coalesce = None;
        self.history.push(cmd);
        self.touched(region);
    }

    // ---- Undo ----------------------------------------------------------------------

    pub fn undo(&mut self) -> bool {
        self.finish_gesture();
        if self.typing.as_mut().is_some_and(Typing::undo) {
            return true;
        }
        self.commit_text();
        self.coalesce = None;
        let area = self.history.undo_area();
        let ok = self.history.undo(&mut self.doc);
        self.restored(ok, area);
        ok
    }

    pub fn redo(&mut self) -> bool {
        self.finish_gesture();
        if self.typing.as_mut().is_some_and(Typing::redo) {
            return true;
        }
        self.commit_text();
        self.coalesce = None;
        let area = self.history.redo_area();
        let ok = self.history.redo(&mut self.doc);
        self.restored(ok, area);
        ok
    }

    /// A step was taken back or made again: only its own area is painted anew.
    fn restored(&mut self, ok: bool, area: Option<Rect>) {
        let whole = Rect::from_wh(self.width() as f32, self.height() as f32);
        if ok && let Some(region) = self.to_region(area.unwrap_or(whole)) {
            self.touched(region);
        }
    }

    // ---- Brush -----------------------------------------------------------------------

    pub fn begin_brush(&mut self, p: Point, clip: Option<Path>) {
        self.begin_region(DrawTool::Brush, p, false, clip);
    }

    pub fn extend(&mut self, p: Point) {
        if self.text_drag.is_some() {
            return self.drag_text(p);
        }
        if let Some((v, start)) = &mut self.shape {
            update_shape(v, *start, p);
        }
        if let Some(r) = self.region.as_mut() {
            if r.rect_mode {
                let before = r.rect;
                r.rect = Rect::from_ltrb(
                    r.start.x.min(p.x),
                    r.start.y.min(p.y),
                    r.start.x.max(p.x),
                    r.start.y.max(p.y),
                );
                r.damage = rims(before, r.rect);
            } else {
                r.damage = r.stroke.as_mut().and_then(|s| s.add(p)).into_iter().collect();
            }
        }
    }

    /// Every pointer point since the last frame. A soft stroke takes them in one batch; the
    /// other gestures only need where the pointer is now.
    pub fn extend_all(&mut self, points: &[Point]) {
        let Some(&last) = points.last() else { return };
        if let Some(r) = self.region.as_mut()
            && !r.rect_mode
            && let Some(stroke) = r.stroke.as_mut()
        {
            r.damage = stroke.add_all(points).into_iter().collect();
            return;
        }
        self.extend(last);
    }

    // ---- Shapes and text ---------------------------------------------------------------

    pub fn begin_shape(&mut self, tool: DrawTool, p: Point, clip: Option<Path>) {
        let s = self.settings(tool);
        let v = VectorObject {
            kind: tool.vector_kind(),
            color: s.color,
            opacity: s.opacity,
            hardness: s.hardness,
            thickness: s.thickness,
            p1: p,
            p2: p,
            bounds: Rect::from_xywh(p.x, p.y, 0.0, 0.0),
            ..Default::default()
        };
        self.shape = Some((v, p));
        self.shape_clip = clip;
    }

    pub fn shape_preview(&self) -> Option<&VectorObject> {
        self.shape.as_ref().map(|(v, _)| v)
    }

    fn end_shape(&mut self) {
        let Some((v, _)) = self.shape.take() else {
            return;
        };
        let clip = self.shape_clip.take();
        let b = v.compute_bounds();
        if b.width() >= 3.0 || b.height() >= 3.0 {
            self.commit_vector(&v, clip.as_ref());
        }
    }

    /// Bakes a shape into the paint layer, clipped to the selection, with a
    /// region-snapshot undo. Once baked it is ordinary ink.
    fn commit_vector(&mut self, v: &VectorObject, clip: Option<&Path>) {
        let pad = v.padding();
        let b = v.compute_bounds();
        let Some(region) = self.to_region(Rect::from_ltrb(
            b.left - pad,
            b.top - pad,
            b.right + pad,
            b.bottom + pad,
        )) else {
            return;
        };
        self.apply_region_op(Layer::Paint, region, |d| d.commit_vector(v, clip));
    }

    // ---- Effects and erasers --------------------------------------------------------------

    pub fn begin_region(&mut self, tool: DrawTool, p: Point, rect_mode: bool, clip: Option<Path>) {
        let stroke = (!rect_mode).then(|| {
            // A press alone leaves a dot.
            let (radius, hardness, strength) = self.stroke_profile(tool);
            SoftStroke::new((self.width(), self.height()), p, radius, hardness, strength)
        });
        let damage = stroke.as_ref().and_then(|s| s.drawn()).into_iter().collect();
        self.region = Some(RegionGesture {
            tool,
            start: p,
            rect_mode,
            rect: Rect::from_xywh(p.x, p.y, 0.0, 0.0),
            clip,
            stroke,
            damage,
        });
    }

    /// A stroke's radius, hardness and coverage strength. The brush is as wide as its size;
    /// effects and erasers keep the 10 px minimum they always had. Erasers scale their
    /// coverage by their opacity (that is how much they remove); the brush applies its opacity
    /// to the finished stroke instead, and an effect's opacity is its strength, not its
    /// coverage.
    fn stroke_profile(&self, tool: DrawTool) -> (f32, f32, f32) {
        let s = self.settings(tool);
        let radius = if tool == DrawTool::Brush { (s.thickness / 2.0).max(0.5) } else { s.thickness.max(10.0) / 2.0 };
        let strength = if tool.is_eraser() { s.opacity.clamp(0.0, 1.0) } else { 1.0 };
        (radius, s.hardness.clamp(0.0, 1.0), strength)
    }

    /// The gesture's coverage within `area`. An effect dragged as a rectangle needs none. The
    /// eraser's opacity is in it; the brush's is not, it goes on with the colour.
    fn coverage(&self, r: &RegionGesture, area: IRect) -> Option<PlacedCoverage> {
        if !r.rect_mode {
            let (at, coverage) = r.stroke.as_ref()?.coverage()?;
            let (image, at) = document::patch(coverage, IRect::intersect(&at, &area)?)?;
            return Some((at, image));
        }
        let area = IRect::intersect(&self.to_region(r.rect)?, &area).filter(|_| r.tool.is_eraser())?;
        let mut mask = document::new_mask(area.width(), area.height());
        document::with_canvas(&mut mask, |c| {
            c.translate((-area.left as f32, -area.top as f32));
            c.draw_rect(r.rect, &document::tint_paint(Color::BLACK, self.settings(r.tool).opacity));
        });
        Some(((area.left, area.top), document::into_image(mask)))
    }

    /// The whole frame blurred or pixelated at the tool's strength, made once per strength.
    pub fn effect_source(&mut self, tool: DrawTool) -> Image {
        if let Some(job) = self.effect_job(tool) {
            self.keep_effect(job.run());
        }
        let cache = if tool == DrawTool::Pixelize { &self.pixel_cache } else { &self.blur_cache };
        cache.as_ref().expect("just built").1.clone()
    }

    /// The work of building [`Self::effect_source`], if that is still to be done. It takes tens
    /// of milliseconds on a large desktop, so it can run on another thread; give its result to
    /// [`Self::keep_effect`].
    pub fn effect_job(&self, tool: DrawTool) -> Option<EffectJob> {
        let strength = self.settings(tool).opacity.clamp(0.0, 1.0);
        let (key, cache) = if tool == DrawTool::Pixelize {
            // Higher strength → bigger blocks.
            (EffectKey::Blocks(((3.0 + strength * 11.25).round() as i32).max(2)), &self.pixel_cache)
        } else {
            // Higher strength → bigger sigma, in steps too small to see.
            (EffectKey::Blur(((strength * 10.9375).max(1.0) * 64.0).round() as i32), &self.blur_cache)
        };
        let ready = cache.as_ref().is_some_and(|(k, _)| *k == key);
        (!ready).then(|| EffectJob { key, base: self.base.as_image() })
    }

    pub fn keep_effect(&mut self, (key, image): (EffectKey, Image)) {
        match key {
            EffectKey::Blocks(_) => self.pixel_cache = Some((key, image)),
            EffectKey::Blur(_) => self.blur_cache = Some((key, image)),
        }
    }

    fn end_region(&mut self) {
        let Some(r) = self.region.take() else { return };
        let region = if r.rect_mode { self.to_region(r.rect) } else { r.stroke.as_ref().and_then(|s| s.drawn()) };
        let Some(region) = region else {
            return;
        };
        // The preview was repainted a segment at a time; whatever the commit does (an eraser
        // over nothing does nothing), the whole stroke's preview has to go.
        self.dirty = Some(match self.dirty {
            Some(d) => IRect::join(&d, &region),
            None => region,
        });
        let clip = r.clip.as_ref();
        if r.rect_mode && r.tool.is_effect() {
            let (src, area) = (self.effect_source(r.tool), Path::rect(r.rect, None));
            return self.apply_region_op(Layer::Effects, region, |d| d.apply_effect(&src, &area, clip));
        }
        let Some((at, cov)) = self.coverage(&r, region) else { return };
        match r.tool {
            DrawTool::Brush => {
                let s = self.settings(DrawTool::Brush);
                let (color, opacity) = (s.color, s.opacity);
                self.apply_region_op(Layer::Paint, region, |d| d.paint_coverage(&cov, at, color, opacity, clip));
            }
            DrawTool::Blur | DrawTool::Pixelize => {
                let src = self.effect_source(r.tool);
                self.apply_region_op(Layer::Effects, region, |d| d.apply_effect_coverage(&src, &cov, at, clip));
            }
            // A no-op erase must not materialise an untouched layer.
            DrawTool::FilterEraser if self.doc.has_effects => {
                self.apply_region_op(Layer::Effects, region, |d| d.erase_effects_coverage(&cov, at, clip));
            }
            DrawTool::Eraser if self.doc.has_paint || !self.doc.texts.is_empty() => {
                // Raster ink and text erasure masks share one undo step. Effects are the
                // Filter Eraser's job and are left alone.
                self.apply_region_op(Layer::Paint, region, |d| d.erase_paint_coverage(&cov, at, clip));
            }
            DrawTool::AbsoluteEraser => {
                self.apply_region_op(Layer::Absolute, region, |d| d.absolute_erase_coverage(&cov, at, clip));
                let b = if r.rect_mode { r.rect } else { Rect::from_irect(region) };
                self.absolute_bounds = Some(self.absolute_bounds.map_or(b, |a| Rect::join2(a, b)));
            }
            _ => {}
        }
    }

    // ---- Painting the overlay ---------------------------------------------------------------

    /// What the latest point of a stroke or a dragged rectangle changed on screen: the rest of
    /// it stays as it is painted.
    pub fn live_damage(&self) -> Vec<IRect> {
        let damage = self.region.iter().flat_map(|r| &r.damage);
        damage.filter_map(|d| self.to_region(Rect::from_irect(*d).with_outset((1.0, 1.0)))).collect()
    }

    /// Frame area the shape being drawn or the text being typed or moved takes, padded for
    /// stroke width and anti-aliasing. The view repaints it as it was before a change and after.
    pub fn live_bounds(&self) -> Option<IRect> {
        let mut out: Option<Rect> = None;
        let mut add = |r: Rect, pad: f32| {
            let r = Rect::from_ltrb(r.left - pad, r.top - pad, r.right + pad, r.bottom + pad);
            out = Some(match out {
                Some(o) => Rect::join2(o, r),
                None => r,
            });
        };
        if let Some((v, _)) = &self.shape {
            add(v.compute_bounds(), v.padding());
        }
        if let Some(b) = self.live_text_bounds() {
            add(b, 0.0);
        }
        out.and_then(|r| self.to_region(r))
    }

    /// Paints everything the overlay shows above the dimmed frame: committed effects and
    /// paint, the live gesture's preview, the text being typed, and the
    /// checkerboard over absolute-erased areas. `canvas` is in frame coordinates; the caller
    /// clips it to the part it is repainting.
    pub fn paint(&mut self, canvas: &skia_safe::Canvas) {
        // The overlay calls this once per repainted tile, of 256 by 256 pixels: whatever is as
        // large as the frame is read through `document::patch`, only as far as the tile shows it.
        let shown = document::drawable(canvas);
        let tool = self.region.as_ref().map(|r| r.tool);
        let area = self.region.as_ref().filter(|r| r.rect_mode).map(|r| Path::rect(r.rect, None));
        let live_cov = self.region.as_ref().and_then(|r| self.coverage(r, shown));
        let clip = self.region.as_ref().and_then(|r| r.clip.clone());
        let live_fx = match tool {
            Some(t) if t.is_effect() => Some(self.effect_source(t)),
            _ => None,
        };

        // A live soft eraser removes its layer's pixels inside an isolated layer, so only that
        // layer fades and the preview matches what the commit will produce.
        let draw_layer = |layer: &Bitmap, erasing: bool| match (&live_cov, erasing) {
            (Some((at, cov)), true) => {
                canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default());
                document::draw_bitmap(canvas, layer, (0, 0), None);
                canvas.save();
                if let Some(c) = &clip {
                    canvas.clip_path(c, None, true);
                }
                let mut p = Paint::default();
                p.set_blend_mode(BlendMode::DstOut);
                canvas.draw_image(cov, *at, Some(&p));
                canvas.restore();
                canvas.restore();
            }
            _ => document::draw_bitmap(canvas, layer, (0, 0), None),
        };

        if self.doc.has_effects
            && let Some(fx) = self.doc.layer(Layer::Effects)
        {
            draw_layer(fx, tool == Some(DrawTool::FilterEraser));
        }

        // Blur and pixelize preview the source under the brushed area, below the paint: a
        // Ctrl-rect hard-edged, a stroke through its soft coverage.
        if let Some(src) = &live_fx {
            canvas.save();
            if let Some(c) = &clip {
                canvas.clip_path(c, None, true);
            }
            if let Some(area) = &area {
                canvas.clip_path(area, None, true);
                canvas.draw_image(src, (0, 0), None);
            } else if let Some((at, cov)) = &live_cov {
                document::draw_through_coverage(canvas, src, cov, *at);
            }
            canvas.restore();
        }

        if self.doc.has_paint
            && let Some(paint) = self.doc.layer(Layer::Paint)
        {
            draw_layer(paint, tool == Some(DrawTool::Eraser));
        }

        // The live brush stroke: its coverage, in the brush colour, at the brush opacity.
        if tool == Some(DrawTool::Brush)
            && let Some((at, cov)) = &live_cov
        {
            let s = self.settings(DrawTool::Brush);
            canvas.save();
            if let Some(c) = &clip {
                canvas.clip_path(c, None, true);
            }
            canvas.draw_image(cov, *at, Some(&document::tint_paint(s.color, s.opacity)));
            canvas.restore();
        }
        if let Some(v) = self.shape_preview() {
            v.draw(canvas);
        }
        if !self.doc.texts.is_empty() {
            canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default());
            self.doc.draw_texts(canvas);
            if tool == Some(DrawTool::Eraser) && let Some((at, coverage)) = &live_cov {
                canvas.save();
                if let Some(clip) = &clip { canvas.clip_path(clip, None, true); }
                let mut paint = Paint::default();
                paint.set_blend_mode(BlendMode::DstOut);
                canvas.draw_image(coverage, *at, Some(&paint));
                canvas.restore();
            }
            canvas.restore();
        }
        // The caret and the selection are the overlay's to draw: they blink and move without
        // the letters being painted anew. Cut to the selection, as it will be once it is kept.
        if let Some(t) = &self.typing {
            canvas.save();
            if let Some(clip) = &t.clip {
                canvas.clip_path(clip, None, true);
            }
            t.object.draw(canvas);
            canvas.restore();
        }

        // Absolute-erased areas show a transparency checkerboard: those pixels become
        // transparent on export, and this is the on-screen cue for it.
        if self.doc.has_absolute
            && let (Some(bounds), Some(mask)) = (self.absolute_bounds, self.doc.layer(Layer::Absolute))
        {
            canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default().bounds(&bounds));
            let mut checker = Paint::default();
            checker.set_shader(checker_shader());
            canvas.draw_rect(bounds, &checker);
            let mut keep = Paint::default();
            keep.set_blend_mode(BlendMode::DstIn);
            document::draw_bitmap(canvas, mask, (0, 0), Some(&keep));
            canvas.restore();
        }

        // The Absolute Eraser previews as a red tint whose strength follows the coverage.
        if tool == Some(DrawTool::AbsoluteEraser)
            && let Some((at, cov)) = &live_cov
        {
            canvas.save();
            if let Some(c) = &clip {
                canvas.clip_path(c, None, true);
            }
            canvas.draw_image(cov, *at, Some(&document::tint_paint(Color::from_rgb(0xFF, 0x2D, 0x55), 0.69)));
            canvas.restore();
        }
    }

    // ---- Gesture plumbing -------------------------------------------------------------------

    pub fn is_drawing(&self) -> bool {
        self.shape.is_some() || self.region.is_some() || self.text_drag.is_some()
    }

    /// Mouse up: commits whatever gesture is live.
    pub fn end_gesture(&mut self) {
        self.end_text_drag();
        self.end_shape();
        self.end_region();
    }

    /// Ends any live gesture before the tool or the selection changes underneath it.
    pub fn finish_gesture(&mut self) {
        self.end_gesture();
    }

    /// Sample colour under a frame point: the composite of base, effects and paint.
    pub fn sample_color(&self, p: Point) -> Color {
        let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
        if x < 0 || y < 0 || x >= self.width() || y >= self.height() {
            return Color::BLACK;
        }
        let mut px = document::new_bitmap(1, 1);
        document::with_canvas(&mut px, |c| {
            c.translate((-x as f32, -y as f32));
            document::draw_bitmap(c, &self.base, (0, 0), None);
            self.doc.draw_overlay(c);
        });
        let b = document::pixels(&px);
        Color::from_rgb(b[2], b[1], b[0])
    }
}

/// A repeating grey checkerboard: the "transparent" indicator.
fn checker_shader() -> Option<skia_safe::Shader> {
    const CELL: i32 = 8;
    let mut tile = document::new_bitmap(CELL * 2, CELL * 2);
    tile.erase_color(Color::from_rgb(0xC8, 0xC8, 0xC8));
    document::with_canvas(&mut tile, |c| {
        let mut dark = Paint::default();
        dark.set_color(Color::from_rgb(0x80, 0x80, 0x80));
        c.draw_rect(Rect::from_xywh(0.0, 0.0, CELL as f32, CELL as f32), &dark);
        c.draw_rect(
            Rect::from_xywh(CELL as f32, CELL as f32, CELL as f32, CELL as f32),
            &dark,
        );
    });
    tile.as_image().to_shader(
        (TileMode::Repeat, TileMode::Repeat),
        SamplingOptions::default(),
        None,
    )
}

/// Where two rectangles dragged from the same corner differ: the strips one covers and the other
/// does not, a little wider for their antialiased edges.
fn rims(a: Rect, b: Rect) -> Vec<IRect> {
    let (left, right) = (a.left.min(b.left), a.right.max(b.right));
    let (top, bottom) = (a.top.min(b.top), a.bottom.max(b.bottom));
    let strips = [
        (a.left != b.left, Rect::from_ltrb(left, top, a.left.max(b.left), bottom)),
        (a.right != b.right, Rect::from_ltrb(a.right.min(b.right), top, right, bottom)),
        (a.top != b.top, Rect::from_ltrb(left, top, right, a.top.max(b.top))),
        (a.bottom != b.bottom, Rect::from_ltrb(left, a.bottom.min(b.bottom), right, bottom)),
    ];
    strips.into_iter().filter(|(moved, _)| *moved).map(|(_, s)| s.with_outset((1.0, 1.0)).round_out()).collect()
}

fn update_shape(v: &mut VectorObject, start: Point, cur: Point) {
    if matches!(v.kind, VectorKind::Line | VectorKind::Arrow) {
        v.p2 = cur;
    } else {
        v.bounds = Rect::from_ltrb(
            start.x.min(cur.x),
            start.y.min(cur.y),
            start.x.max(cur.x),
            start.y.max(cur.y),
        );
        // The triangle points the way you drag.
        if v.kind == VectorKind::Triangle {
            v.points_up = cur.y <= start.y;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        let base = document::new_bitmap(100, 100);
        base.erase_color(Color::from_rgb(0, 128, 0));
        Editor::new(base)
    }

    fn paint_alpha(e: &Editor, x: i32, y: i32) -> u8 {
        let b = e.document().layer(Layer::Paint).unwrap();
        document::pixels(b)[y as usize * b.row_bytes() + x as usize * 4 + 3]
    }

    #[test]
    fn brush_stroke_commits_and_undoes() {
        let mut e = editor();
        e.begin_brush(Point::new(10.0, 50.0), None);
        e.extend(Point::new(90.0, 50.0));
        e.end_gesture();
        assert_eq!(paint_alpha(&e, 50, 50), 255);
        assert!(e.take_dirty().is_some());
        assert!(e.undo());
        assert_eq!(paint_alpha(&e, 50, 50), 0);
        assert!(e.redo());
        assert_eq!(paint_alpha(&e, 50, 50), 255);
    }

    #[test]
    fn stroke_is_clipped_to_the_selection() {
        let mut e = editor();
        e.begin_brush(
            Point::new(10.0, 50.0),
            Some(Path::rect(Rect::from_ltrb(0.0, 0.0, 40.0, 100.0), None)),
        );
        e.extend(Point::new(90.0, 50.0));
        e.end_gesture();
        assert_eq!(paint_alpha(&e, 20, 50), 255);
        assert_eq!(paint_alpha(&e, 60, 50), 0);
    }

    #[test]
    fn tiny_shapes_are_dropped() {
        let mut e = editor();
        e.begin_shape(DrawTool::Square, Point::new(10.0, 10.0), None);
        e.extend(Point::new(11.0, 11.0));
        e.end_gesture();
        assert!(e.document().layer(Layer::Paint).is_none());
    }

    #[test]
    fn text_is_centred_on_the_click() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        e.type_str("Hi");
        let b = e.text_editing().unwrap().compute_bounds();
        assert_eq!(b.left, 50.0);
        assert!((b.center_y() - 60.0).abs() < 0.5, "line middle at {}", b.center_y());
    }

    #[test]
    fn typed_text_is_retained_on_commit() {
        let mut e = editor();
        e.begin_text(Point::new(5.0, 40.0), None);
        e.type_str("Hi\u{8}");
        e.type_newline();
        e.type_str("x");
        e.backspace();
        assert_eq!(e.text_editing().unwrap().text, "Hi\n");
        e.commit_text();
        assert!(e.document().has_paint);
        assert!(!e.is_typing());
        assert_eq!(e.document().texts().len(), 1);
    }

    #[test]
    fn text_drag_keeps_grab_offset_and_is_one_undo_step() {
        let mut e = editor();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.type_str("Hi");
        e.commit_text();
        let initial = e.document().texts()[0].object.p1;
        let grab = Point::new(initial.x + 3.0, initial.y + 4.0);
        assert!(e.begin_text_drag(grab));
        e.extend(Point::new(grab.x + 10.0, grab.y + 7.0));
        e.extend(Point::new(grab.x + 25.0, grab.y + 12.0));
        e.end_gesture();
        let moved = Point::new(initial.x + 25.0, initial.y + 12.0);
        assert_eq!(e.document().texts()[0].object.p1, moved);
        assert!(e.undo());
        assert_eq!(e.document().texts()[0].object.p1, initial);
        assert!(e.undo());
        assert!(e.document().texts().is_empty());
        assert!(e.redo());
        assert!(e.redo());
        assert_eq!(e.document().texts()[0].object.p1, moved);
    }

    #[test]
    fn moving_text_preserves_underlying_ink_and_export_matches_preview() {
        let mut e = editor();
        e.begin_brush(Point::new(0.0, 50.0), None);
        e.extend(Point::new(100.0, 50.0));
        e.end_gesture();
        let ink = document::pixels(e.document().layer(Layer::Paint).unwrap()).to_vec();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.type_str("Hi");
        e.commit_text();
        let start = e.document().texts()[0].object.p1;
        assert!(e.begin_text_drag(Point::new(start.x + 2.0, start.y + 2.0)));
        e.extend(Point::new(start.x + 32.0, start.y + 22.0));
        e.end_gesture();
        assert_eq!(document::pixels(e.document().layer(Layer::Paint).unwrap()), ink);
        // A bitmap clone shares pixels: allocate a separate composition target instead.
        let mut preview = document::new_bitmap(e.width(), e.height());
        let base = e.base().as_image();
        document::with_canvas(&mut preview, |canvas| {
            canvas.draw_image(&base, (0, 0), None);
            e.paint(canvas);
        });
        let exported = e.document().render_composite(e.base());
        assert_eq!(document::pixels(&preview), document::pixels(&exported));
    }

    #[test]
    fn erased_text_stays_erased_after_a_move_and_undo_restores_it() {
        let mut e = editor();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.type_str("Hi");
        e.commit_text();
        e.settings_mut(DrawTool::Eraser).opacity = 1.0;
        e.begin_region(DrawTool::Eraser, Point::new(0.0, 0.0), true, None);
        e.extend(Point::new(100.0, 100.0));
        e.end_gesture();
        let all_transparent = |e: &Editor| document::pixels(&e.document().render_overlay()).as_chunks::<4>().0.iter().all(|p| p[3] == 0);
        assert!(all_transparent(&e));
        let start = e.document().texts()[0].object.p1;
        assert!(e.begin_text_drag(Point::new(start.x + 2.0, start.y + 2.0)));
        e.extend(Point::new(start.x + 22.0, start.y + 12.0));
        e.end_gesture();
        assert!(all_transparent(&e));
        assert!(e.undo());
        assert!(all_transparent(&e));
        assert!(e.undo());
        assert!(!all_transparent(&e));
    }

    #[test]
    fn editing_reuses_the_object_and_undo_restores_the_old_text() {
        let mut e = editor();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.type_str("Hi");
        e.commit_text();
        let start = e.document().texts()[0].object.p1;
        let id = e.document().texts()[0].id;
        assert!(e.edit_text_at(Point::new(e.document().texts()[0].bounds().right - 0.5, start.y + 2.0)));
        e.type_str("!");
        e.commit_text();
        assert_eq!(e.document().texts().len(), 1);
        assert_eq!(e.document().texts()[0].id, id);
        assert_eq!(e.document().texts()[0].object.text, "Hi!");
        assert!(e.undo());
        assert_eq!(e.document().texts()[0].object.text, "Hi");
    }

    #[test]
    fn partial_text_erasure_moves_with_the_glyphs() {
        let mut e = editor();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.type_str("Hi");
        e.commit_text();
        let original = e.document().render_overlay();
        e.begin_region(DrawTool::Eraser, Point::new(0.0, 0.0), true, None);
        e.extend(Point::new(20.0, 100.0));
        e.end_gesture();
        let erased = e.document().render_overlay();
        assert_ne!(document::pixels(&original), document::pixels(&erased));
        assert!(document::pixels(&erased).as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        let start = e.document().texts()[0].object.p1;
        assert!(e.begin_text_drag(Point::new(start.x + 2.0, start.y + 2.0)));
        e.extend(Point::new(start.x + 32.0, start.y + 2.0));
        e.end_gesture();
        let moved = e.document().render_overlay();
        for y in 0..100usize {
            for x in 0..70usize {
                let before = y * erased.row_bytes() + x * 4;
                let after = y * moved.row_bytes() + (x + 30) * 4;
                assert_eq!(&document::pixels(&erased)[before..before + 4], &document::pixels(&moved)[after..after + 4]);
            }
        }
    }

    #[test]
    fn clicking_text_without_moving_does_not_add_an_undo_step() {
        let mut e = editor();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.type_str("Hi");
        e.commit_text();
        let p = e.document().texts()[0].object.p1;
        assert!(e.begin_text_drag(Point::new(p.x + 2.0, p.y + 2.0)));
        e.end_gesture();
        assert!(e.undo());
        assert!(e.document().texts().is_empty());
    }

    #[test]
    fn native_input_handles_surrogate_pairs_and_replaces_ime_composition() {
        let mut e = editor();
        e.begin_text(Point::new(10.0, 35.0), None);
        e.replace_native_text(None, "A😀B", false);
        let (emoji, actual) = e.text_for_range_utf16(2..3).unwrap();
        assert_eq!(emoji, "😀");
        assert_eq!(actual, 1..3);
        e.replace_native_text(Some(1..3), "Ж", false);
        assert_eq!(e.text_editing().unwrap().text, "AЖB");
        e.move_caret(crate::typing::Motion::End, false);
        e.replace_native_text(None, "漢", true);
        e.replace_native_text(None, "漢字", true);
        e.replace_native_text(None, "漢字", false);
        assert_eq!(e.text_editing().unwrap().text, "AЖB漢字");
        assert!(e.marked_text_range().is_none());
        e.replace_native_text(None, "\r\nnext", false);
        assert_eq!(e.text_editing().unwrap().text, "AЖB漢字\nnext");
    }

    #[test]
    fn blur_writes_effects_and_filter_eraser_removes_them() {
        let mut e = editor();
        e.begin_region(DrawTool::Blur, Point::new(0.0, 0.0), true, None);
        e.extend(Point::new(100.0, 100.0));
        e.end_gesture();
        assert!(e.document().has_effects);
        e.begin_region(DrawTool::FilterEraser, Point::new(0.0, 0.0), true, None);
        e.extend(Point::new(100.0, 100.0));
        e.end_gesture();
        let fx = e.document().layer(Layer::Effects).unwrap();
        assert_eq!(document::pixels(fx)[50 * fx.row_bytes() + 50 * 4 + 3], 0);
    }

    #[test]
    fn pixelize_strength_changes_the_block_size() {
        let mut e = editor();
        e.settings_mut(DrawTool::Pixelize).opacity = 0.0;
        e.effect_source(DrawTool::Pixelize);
        assert_eq!(e.pixel_cache.as_ref().unwrap().0, EffectKey::Blocks(3));
        assert!(e.effect_job(DrawTool::Pixelize).is_none(), "made once per strength");
        e.settings_mut(DrawTool::Pixelize).opacity = 1.0;
        e.effect_source(DrawTool::Pixelize);
        assert_eq!(e.pixel_cache.as_ref().unwrap().0, EffectKey::Blocks(14));
    }

    #[test]
    fn an_effect_stroke_shows_the_frame_where_it_is_drawn() {
        let mut base = document::new_bitmap(300, 200);
        let rb = base.row_bytes();
        for (i, px) in document::pixels_mut(&mut base).as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i % (rb / 4) / 2) as u8, (i / (rb / 4)) as u8, 90, 255];
        }
        for tool in [DrawTool::Pixelize, DrawTool::Blur] {
            let mut e = Editor::new(base.clone());
            e.begin_region(tool, Point::new(120.0, 90.0), false, None);
            e.extend(Point::new(260.0, 150.0));
            let mut live = document::new_bitmap(300, 200);
            document::with_canvas(&mut live, |c| e.paint(c));
            let source = e.effect_source(tool);
            e.end_gesture();
            let mut whole = document::new_bitmap(300, 200);
            document::with_canvas(&mut whole, |c| {
                c.draw_image(&source, (0, 0), None);
            });
            let at = |b: &Bitmap| document::pixels(b)[120 * b.row_bytes() + 190 * 4..][..4].to_vec();
            assert_eq!(at(&live), at(&whole), "{tool:?} while drawn");
            assert_eq!(at(e.document().layer(Layer::Effects).unwrap()), at(&whole), "{tool:?} once drawn");
        }
    }

    /// What the overlay keeps on screen: only the areas reported as changed are painted anew,
    /// tile by tile as it does it (the edge of a clip comes out a little different in another
    /// tile), in tiles small enough to show an area reported too small.
    struct Screen(Bitmap);

    impl Screen {
        fn act(&mut self, e: &mut Editor, what: &str, f: impl FnOnce(&mut Editor)) {
            let before = e.live_bounds();
            f(e);
            let areas = [before, e.live_bounds(), e.take_dirty()].into_iter().flatten().chain(e.live_damage());
            for area in areas.collect::<Vec<_>>() {
                Self::paint(&mut self.0, e, area);
            }
            let mut whole = document::new_bitmap(e.width(), e.height());
            Self::paint(&mut whole, e, IRect::from_wh(e.width(), e.height()));
            let (shown, right) = (document::pixels(&self.0), document::pixels(&whole));
            for (i, (a, b)) in shown.iter().zip(right).enumerate() {
                let (x, y) = (i % whole.row_bytes() / 4, i / whole.row_bytes());
                assert!(a.abs_diff(*b) <= 2, "{what}: at {x},{y} {a} is shown instead of {b}");
            }
        }

        fn paint(to: &mut Bitmap, e: &mut Editor, area: IRect) {
            const TILE: i32 = 5;
            for y in (area.top / TILE * TILE..area.bottom).step_by(TILE as usize) {
                for x in (area.left / TILE * TILE..area.right).step_by(TILE as usize) {
                    document::with_canvas(to, |c| {
                        c.clip_rect(Rect::from_xywh(x as f32, y as f32, TILE as f32, TILE as f32), None, false);
                        c.clear(Color::TRANSPARENT);
                        e.paint(c);
                    });
                }
            }
        }
    }

    #[test]
    fn only_the_reported_areas_change_on_screen() {
        let mut e = editor();
        let mut screen = Screen(document::new_bitmap(e.width(), e.height()));
        let clip = Some(Path::oval(Rect::from_ltrb(5.0, 5.0, 95.0, 90.0), None));
        screen.act(&mut e, "text", |e| {
            e.begin_text(Point::new(12.0, 30.0), None);
            e.type_str("Abc");
        });
        screen.act(&mut e, "text kept", Editor::commit_text);
        let tools = [
            (DrawTool::Brush, false),
            (DrawTool::Blur, true),
            (DrawTool::Pixelize, false),
            (DrawTool::Eraser, true),
            (DrawTool::FilterEraser, false),
            (DrawTool::Eraser, false),
            (DrawTool::AbsoluteEraser, true),
        ];
        for (tool, rect) in tools {
            let named = |step: &str| format!("{tool:?} {step}, rect {rect}");
            screen.act(&mut e, &named("press"), |e| e.begin_region(tool, Point::new(40.0, 40.0), rect, clip.clone()));
            // Out, back through the start to the other side, and half the way back.
            for (x, y) in [(70.0, 55.5), (90.3, 80.0), (60.0, 20.0), (10.0, 12.0), (30.7, 30.0)] {
                screen.act(&mut e, &named("move"), |e| e.extend(Point::new(x, y)));
            }
            screen.act(&mut e, &named("release"), Editor::end_gesture);
        }
        screen.act(&mut e, "arrow", |e| e.begin_shape(DrawTool::Arrow, Point::new(80.0, 10.0), clip.clone()));
        screen.act(&mut e, "arrow drawn", |e| e.extend(Point::new(20.0, 70.0)));
        screen.act(&mut e, "arrow kept", Editor::end_gesture);
        for step in 0..12 {
            screen.act(&mut e, &format!("undo {step}"), |e| {
                e.undo();
            });
        }
        for step in 0..12 {
            screen.act(&mut e, &format!("redo {step}"), |e| {
                e.redo();
            });
        }
    }

    #[test]
    fn eraser_on_untouched_paint_does_nothing() {
        let mut e = editor();
        e.begin_region(DrawTool::Eraser, Point::new(10.0, 10.0), false, None);
        e.extend(Point::new(50.0, 50.0));
        e.end_gesture();
        assert!(e.document().layer(Layer::Paint).is_none());
        assert!(!e.undo());
    }

    #[test]
    fn absolute_eraser_tracks_its_bounds() {
        let mut e = editor();
        e.begin_region(DrawTool::AbsoluteEraser, Point::new(10.0, 10.0), true, None);
        e.extend(Point::new(30.0, 40.0));
        e.end_gesture();
        assert_eq!(
            e.absolute_bounds,
            Some(Rect::from_ltrb(10.0, 10.0, 30.0, 40.0))
        );
        assert!(e.document().has_absolute);
    }

    #[test]
    fn sampling_reads_the_composite() {
        let e = editor();
        assert_eq!(
            e.sample_color(Point::new(3.0, 3.0)),
            Color::from_rgb(0, 128, 0)
        );
    }

    #[test]
    fn painting_shows_committed_and_live_ink() {
        let mut e = editor();
        e.begin_brush(Point::new(10.0, 50.0), None);
        e.extend(Point::new(90.0, 50.0));
        let live = e.live_damage()[0];
        assert!(live.left <= 10 && live.top <= 48 && live.right >= 90 && live.bottom >= 52);
        let mut out = document::new_bitmap(100, 100);
        document::with_canvas(&mut out, |c| e.paint(c));
        assert_eq!(
            document::pixels(&out)[50 * out.row_bytes() + 50 * 4 + 3],
            255
        );
        e.end_gesture();
        assert!(e.live_damage().is_empty());
    }

    #[test]
    fn long_eraser_stroke_erases_along_its_whole_length() {
        let base = document::new_bitmap(1200, 100);
        base.erase_color(Color::from_rgb(0, 128, 0));
        let mut e = Editor::new(base);
        e.begin_brush(Point::new(0.0, 50.0), None);
        e.extend(Point::new(1200.0, 50.0));
        e.end_gesture();
        assert!(paint_alpha(&e, 600, 50) > 0);
        e.settings_mut(DrawTool::Eraser).hardness = 1.0;
        e.begin_region(DrawTool::Eraser, Point::new(20.0, 50.0), false, None);
        // Far past the first allocation and its margin: the coverage has to grow, and what
        // was stamped before each growth must survive it.
        for x in (40..=1000).step_by(20) {
            e.extend(Point::new(x as f32, 50.0));
        }
        e.end_gesture();
        for x in [30, 300, 600, 990] {
            assert_eq!(paint_alpha(&e, x, 50), 0, "erased at x = {x}");
        }
        assert!(paint_alpha(&e, 1150, 50) > 0, "past the stroke's end the paint survives");
    }

    #[test]
    fn live_eraser_preview_hides_paint_before_commit() {
        let mut e = editor();
        e.begin_brush(Point::new(0.0, 50.0), None);
        e.extend(Point::new(100.0, 50.0));
        e.end_gesture();
        e.begin_region(DrawTool::Eraser, Point::new(0.0, 0.0), true, None);
        e.extend(Point::new(100.0, 100.0));
        let mut out = document::new_bitmap(100, 100);
        document::with_canvas(&mut out, |c| e.paint(c));
        assert_eq!(document::pixels(&out)[50 * out.row_bytes() + 50 * 4 + 3], 0);
    }

    #[test]
    fn brush_hardness_softens_only_the_rim() {
        let paint_at = |hardness: f32| {
            let mut e = editor();
            e.settings_mut(DrawTool::Brush).thickness = 20.0;
            e.settings_mut(DrawTool::Brush).hardness = hardness;
            e.begin_brush(Point::new(10.0, 50.0), None);
            e.extend(Point::new(90.0, 50.0));
            e.end_gesture();
            (paint_alpha(&e, 50, 50), paint_alpha(&e, 50, 57))
        };
        assert_eq!(paint_at(1.0), (255, 255), "hard: solid out to the rim");
        let (centre, rim) = paint_at(0.0);
        // Hardness 0 has no solid core at all, as in hive: the centre pixel, 0.5 px off the
        // line, is already a hair below full.
        assert!(centre >= 250, "the centre line stays (almost) full ({centre})");
        assert!(rim < 100, "soft: the rim fades ({rim})");
    }

    #[test]
    fn brush_opacity_applies_once_to_the_whole_stroke() {
        let mut e = editor();
        e.settings_mut(DrawTool::Brush).thickness = 20.0;
        e.settings_mut(DrawTool::Brush).opacity = 0.5;
        e.begin_brush(Point::new(10.0, 50.0), None);
        e.extend(Point::new(90.0, 50.0));
        e.extend(Point::new(10.0, 50.0));
        e.end_gesture();
        assert_eq!(paint_alpha(&e, 50, 50), 128, "crossing itself does not build up");
    }

    #[test]
    fn eraser_opacity_removes_that_fraction() {
        let mut e = editor();
        e.settings_mut(DrawTool::Brush).thickness = 40.0;
        e.begin_brush(Point::new(0.0, 50.0), None);
        e.extend(Point::new(100.0, 50.0));
        e.end_gesture();
        e.settings_mut(DrawTool::Eraser).opacity = 0.5;
        e.settings_mut(DrawTool::Eraser).hardness = 1.0;
        e.begin_region(DrawTool::Eraser, Point::new(20.0, 50.0), false, None);
        e.extend(Point::new(80.0, 50.0));
        e.end_gesture();
        let a = paint_alpha(&e, 50, 50);
        assert!((126..=129).contains(&a), "half erased ({a})");
    }

    #[test]
    fn soft_blur_fades_into_the_frame() {
        let mut e = editor();
        e.settings_mut(DrawTool::Blur).thickness = 40.0;
        e.settings_mut(DrawTool::Blur).hardness = 0.0;
        e.begin_region(DrawTool::Blur, Point::new(20.0, 50.0), false, None);
        e.extend(Point::new(80.0, 50.0));
        e.end_gesture();
        let fx = e.document().layer(Layer::Effects).unwrap();
        let alpha = |x: usize, y: usize| document::pixels(fx)[y * fx.row_bytes() + x * 4 + 3];
        assert_eq!(alpha(50, 50), 255);
        let rim = alpha(50, 66);
        assert!(rim > 0 && rim < 128, "the rim is partial ({rim})");
    }

    #[test]
    fn tool_settings_are_per_slot() {
        let mut e = editor();
        e.settings_mut(DrawTool::Square).thickness = 20.0;
        assert_eq!(e.settings(DrawTool::Circle).thickness, 20.0);
        assert_eq!(e.settings(DrawTool::Brush).thickness, 5.0);
    }
}
