//! The Text tool's half of the editor. A text is typed into a [`Typing`] and kept as a
//! [`TextAnnotation`]; either can be moved and resized at any time, also in the middle of typing.

use std::ops::Range;
use std::time::{Duration, Instant};

use skia_safe::{Contains, Path, Point, Rect};

use super::{DrawTool, Editor};
use crate::history::TextCommand;
use crate::selection::{Handle, hit_test_handle};
use crate::text::TextAnnotation;
use crate::tools::{BrushSettings, MAX_FONT, MIN_FONT, VectorKind, VectorObject};
use crate::typing::{Motion, Typing, keep_inside};

/// How far the pointer travels, in frame pixels at 100 %, before a press is a drag.
const SLOP: f32 = 3.0;
/// Changes to one text closer together than this are one undo step: a slider being dragged, an
/// arrow key held down.
const COALESCE: Duration = Duration::from_millis(900);
/// Room around the glyphs for anti-aliasing and overhanging italics, for repaints.
const SPILL: f32 = 4.0;

/// The part of the active text's frame under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextHit {
    /// A corner: resizes.
    Handle(Handle),
    /// The band around the glyphs: moves.
    Frame,
    /// The glyphs themselves.
    Body,
}

enum Grab {
    Move,
    Resize(Handle),
    /// A double click held and dragged selects word by word, from this word on.
    Words(Range<usize>),
}

pub(super) struct TextDrag {
    /// The kept text being dragged, or `None` for the one being typed.
    id: Option<u64>,
    grab: Grab,
    pointer: Point,
    /// The text as it was when it was grabbed.
    start: VectorObject,
    before: Vec<TextAnnotation>,
    /// The clip the text takes on once it moves.
    clip: Option<Path>,
    moved: bool,
}

/// The last undo step, while a further change to the same text may still join it.
pub(super) struct Coalesce {
    id: u64,
    before: Vec<TextAnnotation>,
    at: Instant,
}

impl Editor {
    pub fn begin_text(&mut self, p: Point, clip: Option<Path>) {
        self.commit_text();
        self.selected_text = None;
        let s = self.settings(DrawTool::Text);
        let mut t = VectorObject {
            kind: VectorKind::Text,
            p1: p,
            color: s.color,
            opacity: s.opacity,
            font_size: font_size(s),
            font_family: s.font_family.clone(),
            ..Default::default()
        };
        // p1 is the line's top-left; the click is where the first line's middle goes, so the
        // text sits on the cursor rather than below it.
        t.p1.y -= t.line_height() / 2.0;
        self.typing = Some(Typing::new(t, clip));
        self.settle();
    }

    // ---- What is where ---------------------------------------------------------------------

    pub fn text_editing(&self) -> Option<&VectorObject> {
        self.typing.as_ref().map(|t| &t.object)
    }

    pub fn is_typing(&self) -> bool {
        self.typing.is_some()
    }

    /// The kept text under a point, the topmost first.
    pub fn hit_text(&self, point: Point) -> Option<u64> {
        self.doc.texts.iter().rev().find(|text| text.contains(point)).map(|text| text.id)
    }

    fn selected(&self) -> Option<&TextAnnotation> {
        self.doc.texts.iter().find(|text| Some(text.id) == self.selected_text)
    }

    /// The box of the active text: the one being typed, or else the selected one.
    pub fn selected_text_bounds(&self) -> Option<Rect> {
        match &self.typing {
            Some(t) => Some(t.object.compute_bounds()),
            None => self.selected().map(TextAnnotation::bounds),
        }
    }

    /// What of the active text's frame lies under `p`: the frame is drawn `gap` outside the
    /// glyphs and can be grabbed `reach` to either side of its line.
    pub fn hit_active_text(&self, p: Point, gap: f32, reach: f32) -> Option<TextHit> {
        let bounds = self.selected_text_bounds()?;
        let frame = bounds.with_outset((gap, gap));
        let has_text = self.text_editing().is_none_or(|t| !t.text.is_empty());
        if has_text && let Some(h) = hit_test_handle(p, frame, reach).filter(|h| h.is_corner()) {
            return Some(TextHit::Handle(h));
        }
        if bounds.contains(p) {
            return Some(TextHit::Body);
        }
        frame.with_outset((reach, reach)).contains(p).then_some(TextHit::Frame)
    }

    pub fn deselect_text(&mut self) -> bool {
        self.typing.is_none() && self.selected_text.take().is_some()
    }

    // ---- Moving and resizing ------------------------------------------------------------------

    /// Selects the kept text under `point`, or none, finishing what was being typed.
    pub fn select_text_at(&mut self, point: Point) -> bool {
        self.commit_text();
        self.selected_text = self.hit_text(point);
        let Some(text) = self.selected() else { return false };
        let object = text.object.clone();
        self.adopt_style(&object);
        true
    }

    /// Selects the kept text under `point` and grabs it.
    pub fn begin_text_drag(&mut self, point: Point) -> bool {
        self.select_text_at(point) && self.grab_text(TextHit::Body, point, None)
    }

    /// Grabs the active text, by a corner to resize it or by anything else to move it. It goes
    /// on being typed. `clip` is the selection as it is now, for a text that was cut to an
    /// earlier one.
    pub fn grab_text(&mut self, hit: TextHit, pointer: Point, clip: Option<Path>) -> bool {
        self.end_text_drag();
        self.text_click = None;
        let (id, start) = match (&self.typing, self.selected()) {
            (Some(t), _) => (None, t.object.clone()),
            (None, Some(text)) => (Some(text.id), text.object.clone()),
            _ => return false,
        };
        let grab = match hit {
            TextHit::Handle(h) => Grab::Resize(h),
            TextHit::Frame | TextHit::Body => Grab::Move,
        };
        let clip = clip.filter(|c| c.bounds().intersects(start.compute_bounds()));
        self.text_drag = Some(TextDrag { id, grab, pointer, start, before: self.doc.texts.clone(), clip, moved: false });
        true
    }

    pub fn is_dragging_text(&self) -> bool {
        self.text_drag.is_some()
    }

    /// Whether the text under the pointer has really begun to move or grow.
    pub fn is_moving_text(&self) -> bool {
        self.text_drag.as_ref().is_some_and(|d| d.moved && !matches!(d.grab, Grab::Words(_)))
    }

    pub fn resizing_text(&self) -> Option<Handle> {
        match self.text_drag.as_ref()?.grab {
            Grab::Resize(h) => Some(h),
            _ => None,
        }
    }

    /// Where a press on a text ended without dragging it: a click.
    pub fn take_text_click(&mut self) -> Option<Point> {
        self.text_click.take()
    }

    pub(super) fn drag_text(&mut self, p: Point) {
        let Some(mut drag) = self.text_drag.take() else { return };
        let by = p - drag.pointer;
        drag.moved |= by.length() > SLOP;
        if drag.moved {
            self.apply_drag(&drag, p, by);
        }
        self.text_drag = Some(drag);
    }

    fn apply_drag(&mut self, drag: &TextDrag, p: Point, by: Point) {
        let object = match &drag.grab {
            Grab::Words(first) => {
                if let Some(t) = &mut self.typing {
                    let word = t.word_at(p);
                    let range = if word.start < first.start { first.end..word.start } else { first.start..word.end.max(first.end) };
                    t.select(range);
                }
                return;
            }
            Grab::Move => VectorObject { p1: drag.start.p1 + by, ..drag.start.clone() },
            Grab::Resize(h) => {
                let object = resized(&drag.start, *h, by);
                self.settings_mut(DrawTool::Text).thickness = object.font_size;
                object
            }
        };
        let resizing = matches!(drag.grab, Grab::Resize(_));
        match drag.id {
            None => {
                if let Some(t) = &mut self.typing {
                    if drag.clip.is_some() {
                        t.clip = drag.clip.clone();
                    }
                    t.home = object.p1;
                    t.object.p1 = object.p1;
                    t.object.font_size = object.font_size;
                }
                if !resizing {
                    self.settle();
                    // Letting go by the edge leaves it there.
                    if let Some(t) = &mut self.typing {
                        t.home = t.object.p1;
                    }
                }
            }
            Some(id) => {
                let frame = self.frame();
                let Some(text) = self.doc.texts.iter_mut().find(|text| text.id == id) else { return };
                let old = text.bounds();
                if drag.clip.is_some() {
                    text.clip = drag.clip.clone();
                }
                text.set_object(object);
                if !resizing {
                    text.object.p1 = keep_inside(text.bounds(), area(text.clip.as_ref(), frame));
                }
                let dirty = Rect::join2(old, text.bounds());
                self.touch_text(dirty);
            }
        }
    }

    pub(super) fn end_text_drag(&mut self) {
        let Some(drag) = self.text_drag.take() else { return };
        if !drag.moved {
            if matches!(drag.grab, Grab::Move) {
                self.text_click = Some(drag.pointer);
            }
            return;
        }
        let Some(id) = drag.id else { return };
        if self.doc.texts.iter().any(|text| text.id == id && text.object != drag.start) {
            self.record_texts(drag.before);
        }
    }

    /// Moves the selected text by whole pixels, as the arrow keys do.
    pub fn nudge_text(&mut self, dx: f32, dy: f32) -> bool {
        let frame = self.frame();
        self.change_selected(|text| {
            text.object.p1 += Point::new(dx, dy);
            text.object.p1 = keep_inside(text.bounds(), area(text.clip.as_ref(), frame));
        })
    }

    // ---- Typing ------------------------------------------------------------------------------

    /// Reopens the kept text under a point, its caret where the point is.
    pub fn edit_text_at(&mut self, point: Point) -> bool {
        self.commit_text();
        let Some(id) = self.hit_text(point) else { return false };
        let Some(index) = self.doc.texts.iter().position(|text| text.id == id) else { return false };
        let before = self.doc.texts.clone();
        let text = self.doc.texts.remove(index);
        self.touch_text(text.bounds());
        self.selected_text = Some(id);
        self.adopt_style(&text.object);
        let mut typing = Typing::new(text.object, text.clip);
        typing.place(point, false);
        self.typing = Some(typing);
        self.text_edit = Some(super::TextEdit { index, before });
        true
    }

    pub fn place_caret(&mut self, p: Point, extend: bool) {
        if let Some(t) = &mut self.typing {
            t.place(p, extend);
        }
    }

    /// Selects the word under a point; dragging on selects word by word.
    pub fn select_word(&mut self, p: Point) {
        self.end_text_drag();
        let Some(t) = &mut self.typing else { return };
        let word = t.word_at(p);
        t.select(word.clone());
        let start = t.object.clone();
        self.text_drag = Some(TextDrag {
            id: None,
            grab: Grab::Words(word),
            pointer: p,
            start,
            before: Vec::new(),
            clip: None,
            moved: false,
        });
    }

    pub fn select_all_text(&mut self) {
        if let Some(t) = &mut self.typing {
            t.select_all();
        }
    }

    pub fn move_caret(&mut self, motion: Motion, extend: bool) {
        if let Some(t) = &mut self.typing {
            t.go(motion, extend);
        }
    }

    pub fn delete_text(&mut self, motion: Motion) {
        if let Some(t) = &mut self.typing {
            t.delete(motion);
        }
        self.settle();
    }

    pub fn type_str(&mut self, s: &str) {
        if let Some(t) = &mut self.typing {
            t.insert(s);
        }
        self.settle();
    }

    pub fn type_newline(&mut self) {
        self.type_str("\n");
    }

    pub fn backspace(&mut self) {
        self.delete_text(Motion::Left);
    }

    /// The part of the typed text that is selected, for the clipboard.
    pub fn typed_selection(&self) -> Option<&str> {
        self.typing.as_ref().map(Typing::selected_text).filter(|s| !s.is_empty())
    }

    /// The caret's place, or `None` while nothing is typed.
    pub fn caret_rect(&self) -> Option<Rect> {
        self.typing.as_ref().map(Typing::caret_rect)
    }

    /// The highlighted boxes of the typed text's selection, one a line.
    pub fn text_selection_rects(&self) -> Vec<Rect> {
        self.typing.as_ref().map(|t| t.object.range_rects(t.selection())).unwrap_or_default()
    }

    /// The boxes of an IME composition, one a line.
    pub fn marked_text_rects(&self) -> Vec<Rect> {
        self.typing.as_ref().and_then(|t| Some(t.object.range_rects(t.marked()?))).unwrap_or_default()
    }

    // ---- Native text input (UTF-16) --------------------------------------------------------------

    pub fn marked_text_range(&self) -> Option<Range<usize>> {
        let t = self.typing.as_ref()?;
        Some(t.utf16(t.marked()?))
    }

    pub fn unmark_text(&mut self) {
        if let Some(t) = &mut self.typing {
            t.unmark();
        }
    }

    pub fn text_for_range_utf16(&self, range: Range<usize>) -> Option<(String, Range<usize>)> {
        Some(self.typing.as_ref()?.text_for_utf16(range))
    }

    /// The selection, and whether the caret is at its start.
    pub fn selection_utf16(&self) -> Option<(Range<usize>, bool)> {
        let t = self.typing.as_ref()?;
        let selection = t.selection();
        Some((t.utf16(selection.clone()), !selection.is_empty() && t.caret() == selection.start))
    }

    /// The caret's box at a UTF-16 offset: where an IME puts its candidates.
    pub fn rect_for_utf16(&self, at: usize) -> Option<Rect> {
        let t = self.typing.as_ref()?;
        Some(t.object.caret_rect(t.bytes_of_utf16(at..at).start))
    }

    pub fn utf16_at(&self, p: Point) -> Option<usize> {
        let t = self.typing.as_ref()?;
        let at = t.object.index_at(p);
        Some(t.utf16(at..at).start)
    }

    pub fn replace_native_text(&mut self, range: Option<Range<usize>>, value: &str, marked: bool) {
        if let Some(t) = &mut self.typing {
            t.replace_utf16(range, value, marked);
        }
        self.settle();
    }

    // ---- Style and end ------------------------------------------------------------------------

    /// Re-typesets the text being typed, or else the selected one, after its tool's settings
    /// changed: seeing the sentence change family or colour is why the picker sits in the panel.
    pub fn restyle_text(&mut self, s: &BrushSettings) {
        let restyle = |t: &mut VectorObject| {
            t.color = s.color;
            t.opacity = s.opacity;
            t.font_size = font_size(s);
            t.font_family = s.font_family.clone();
        };
        if let Some(t) = &mut self.typing {
            restyle(&mut t.object);
            self.settle();
        } else {
            self.change_selected(|text| {
                let mut object = text.object.clone();
                restyle(&mut object);
                text.set_object(object);
            });
        }
    }

    /// The tool takes on a text's style with the text, so its panel shows that text's values and
    /// changing one of them leaves the others alone.
    fn adopt_style(&mut self, t: &VectorObject) {
        let s = self.settings_mut(DrawTool::Text);
        s.color = t.color;
        s.opacity = t.opacity;
        s.thickness = t.font_size;
        s.font_family = t.font_family.clone();
    }

    /// Changes the selected text. Changes in quick succession make one undo step.
    fn change_selected(&mut self, change: impl FnOnce(&mut TextAnnotation)) -> bool {
        let Some(id) = self.selected_text.filter(|_| self.typing.is_none()) else { return false };
        let Some(index) = self.doc.texts.iter().position(|text| text.id == id) else { return false };
        let before = self.doc.texts.clone();
        let text = &mut self.doc.texts[index];
        change(text);
        if text.object == before[index].object {
            return true;
        }
        let dirty = Rect::join2(before[index].bounds(), text.bounds());
        self.touch_text(dirty);
        let joined = self.coalesce.take().filter(|c| c.id == id && c.at.elapsed() < COALESCE);
        let before = match joined {
            Some(c) => {
                self.history.drop_last();
                c.before
            }
            None => before,
        };
        self.record_texts(before.clone());
        self.coalesce = Some(Coalesce { id, before, at: Instant::now() });
        true
    }

    pub fn delete_selected_text(&mut self) -> bool {
        self.commit_text();
        let Some(id) = self.selected_text.take() else { return false };
        let Some(index) = self.doc.texts.iter().position(|text| text.id == id) else { return false };
        let before = self.doc.texts.clone();
        let bounds = self.doc.texts.remove(index).bounds();
        self.record_texts(before);
        self.touch_text(bounds);
        true
    }

    /// Esc, click-away or tool switch keeps text as a movable annotation.
    pub fn commit_text(&mut self) {
        let Some(typing) = self.typing.take() else { return };
        self.text_drag = None;
        let Typing { object, clip, .. } = typing;
        let bounds = object.compute_bounds();
        let blank = object.text.trim().is_empty();
        let before = match self.text_edit.take() {
            Some(edit) => {
                self.doc.texts = edit.before.clone();
                self.touch_text(Rect::join2(bounds, self.doc.texts[edit.index].bounds()));
                let kept = &mut self.doc.texts[edit.index];
                if object == kept.object {
                    return;
                }
                if blank {
                    self.doc.texts.remove(edit.index);
                    self.selected_text = None;
                } else if object.text == kept.object.text {
                    kept.clip = clip;
                    kept.set_object(object);
                } else {
                    // Other letters: what was rubbed out of the old ones means nothing here.
                    *kept = TextAnnotation::new(kept.id, object, clip);
                }
                edit.before
            }
            None => {
                if blank {
                    self.touch_text(bounds);
                    return;
                }
                let before = self.doc.texts.clone();
                let id = self.next_text_id;
                self.next_text_id += 1;
                self.selected_text = Some(id);
                self.doc.texts.push(TextAnnotation::new(id, object, clip));
                before
            }
        };
        self.doc.has_paint = true;
        self.record_texts(before);
        self.touch_text(bounds);
    }

    fn record_texts(&mut self, before: Vec<TextAnnotation>) {
        self.coalesce = None;
        self.history.push(TextCommand { before, after: self.doc.texts.clone() });
    }

    // ---- Small helpers ------------------------------------------------------------------------

    fn frame(&self) -> Rect {
        Rect::from_wh(self.width() as f32, self.height() as f32)
    }

    /// Keeps the text being typed inside the selection it was started in.
    fn settle(&mut self) {
        let frame = self.frame();
        if let Some(t) = &mut self.typing {
            let area = area(t.clip.as_ref(), frame);
            t.settle(area);
        }
    }

    fn touch_text(&mut self, bounds: Rect) {
        if let Some(region) = self.to_region(bounds.with_outset((SPILL, SPILL))) {
            self.touched(region);
        }
    }

    /// The typed text's part of [`Editor::live_bounds`].
    pub(super) fn live_text_bounds(&self) -> Option<Rect> {
        let bounds = if self.typing.is_some() || self.text_drag.is_some() { self.selected_text_bounds() } else { None };
        bounds.map(|b| b.with_outset((SPILL, SPILL)))
    }
}

fn font_size(s: &BrushSettings) -> f32 {
    s.thickness.clamp(MIN_FONT, MAX_FONT)
}

/// Where a text may lie: its clip's box, within the frame.
fn area(clip: Option<&Path>, frame: Rect) -> Rect {
    let mut area = frame;
    if let Some(clip) = clip {
        area.intersect(clip.bounds());
    }
    area
}

/// `start` with one corner of its box dragged by `by`: the letters grow or shrink with the
/// distance to the opposite corner, which stays where it is.
fn resized(start: &VectorObject, corner: Handle, by: Point) -> VectorObject {
    let b = start.compute_bounds();
    let from = corner.center(b);
    let anchor = Point::new(b.left + b.right - from.x, b.top + b.bottom - from.y);
    let diagonal = from - anchor;
    let reached = diagonal + by;
    let scale = (reached.x * diagonal.x + reached.y * diagonal.y) / (diagonal.x * diagonal.x + diagonal.y * diagonal.y).max(1.0);
    let mut object = start.clone();
    object.font_size = (start.font_size * scale).round().clamp(MIN_FONT, MAX_FONT);
    let size = object.compute_bounds();
    if from.x < anchor.x {
        object.p1.x = anchor.x - size.width();
    }
    if from.y < anchor.y {
        object.p1.y = anchor.y - size.height();
    }
    object
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document;
    use skia_safe::Color;

    fn editor() -> Editor {
        let base = document::new_bitmap(400, 300);
        base.erase_color(Color::from_rgb(0, 128, 0));
        Editor::new(base)
    }

    fn at(e: &Editor, dx: f32, dy: f32) -> Point {
        let b = e.selected_text_bounds().unwrap();
        Point::new(b.left + dx, b.top + dy)
    }

    #[test]
    fn text_moves_while_it_is_being_typed() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        e.type_str("Hi");
        let before = e.selected_text_bounds().unwrap();
        let grab = Point::new(before.left - 6.0, before.center_y());
        assert_eq!(e.hit_active_text(grab, 5.0, 5.0), Some(TextHit::Frame));
        assert!(e.grab_text(TextHit::Frame, grab, None));
        e.extend(Point::new(grab.x + 40.0, grab.y + 30.0));
        e.end_gesture();
        assert!(e.is_typing(), "dragging does not end the typing");
        assert!(e.take_text_click().is_none());
        e.type_str("!");
        let after = e.selected_text_bounds().unwrap();
        assert_eq!((after.left, after.top), (before.left + 40.0, before.top + 30.0));
        e.commit_text();
        assert_eq!(e.document().texts()[0].object.text, "Hi!");
    }

    #[test]
    fn a_press_that_does_not_travel_is_a_click() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        e.type_str("Hi");
        let p = at(&e, 2.0, 4.0);
        e.grab_text(TextHit::Body, p, None);
        e.extend(Point::new(p.x + 2.0, p.y));
        e.end_gesture();
        assert_eq!(e.take_text_click(), Some(p));
        assert!(e.take_text_click().is_none());
        assert_eq!(e.text_editing().unwrap().p1.x, 50.0);
    }

    #[test]
    fn a_corner_scales_the_letters_about_the_opposite_one() {
        let mut e = editor();
        e.begin_text(Point::new(100.0, 100.0), None);
        e.type_str("Reshot");
        e.commit_text();
        let old = e.selected_text_bounds().unwrap();
        let size = e.document().texts()[0].object.font_size;
        let corner = Point::new(old.left, old.top);
        assert_eq!(e.hit_active_text(corner, 0.0, 4.0), Some(TextHit::Handle(Handle::TopLeft)));
        e.grab_text(TextHit::Handle(Handle::TopLeft), corner, None);
        e.extend(Point::new(old.left - old.width(), old.top - old.height()));
        e.end_gesture();
        let new = e.selected_text_bounds().unwrap();
        assert_eq!(e.document().texts()[0].object.font_size, size * 2.0);
        assert!((new.right - old.right).abs() < 0.01 && (new.bottom - old.bottom).abs() < 0.01);
        assert_eq!(e.settings(DrawTool::Text).thickness, size * 2.0);
        assert!(e.undo());
        assert_eq!(e.document().texts()[0].object.font_size, size);
    }

    #[test]
    fn a_text_follows_a_selection_that_grew_since() {
        let small = Path::rect(Rect::from_ltrb(20.0, 20.0, 120.0, 120.0), None);
        let large = Path::rect(Rect::from_ltrb(20.0, 20.0, 380.0, 280.0), None);
        let mut e = editor();
        e.begin_text(Point::new(30.0, 60.0), Some(small));
        e.type_str("Hi");
        e.commit_text();
        let p = at(&e, 3.0, 3.0);
        e.grab_text(TextHit::Body, p, Some(large));
        e.extend(Point::new(p.x + 200.0, p.y + 100.0));
        e.end_gesture();
        assert_eq!(e.selected_text_bounds().unwrap().left, 230.0);
    }

    #[test]
    fn the_selected_text_takes_a_new_style_in_one_undo_step() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        e.type_str("Hi");
        e.commit_text();
        let old = e.document().texts()[0].object.clone();
        for size in [30.0, 40.0, 50.0] {
            e.settings_mut(DrawTool::Text).thickness = size;
            let s = e.settings(DrawTool::Text).clone();
            e.restyle_text(&s);
        }
        assert_eq!(e.document().texts()[0].object.font_size, 50.0);
        assert!(e.undo());
        assert_eq!(e.document().texts()[0].object, old);
        assert!(e.undo());
        assert!(e.document().texts().is_empty());
    }

    #[test]
    fn arrow_keys_nudge_the_selected_text() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        e.type_str("Hi");
        assert!(!e.nudge_text(1.0, 0.0), "while typing the arrows move the caret");
        e.commit_text();
        let x = e.selected_text_bounds().unwrap().left;
        assert!(e.nudge_text(1.0, 0.0));
        assert!(e.nudge_text(10.0, 0.0));
        assert_eq!(e.selected_text_bounds().unwrap().left, x + 11.0);
        assert!(e.undo());
        assert_eq!(e.selected_text_bounds().unwrap().left, x);
    }

    #[test]
    fn undo_while_typing_takes_back_words_before_it_reaches_the_drawing() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        for c in ["a", " ", "b"] {
            e.type_str(c);
        }
        assert!(e.undo());
        assert_eq!(e.text_editing().unwrap().text, "a ");
        assert!(e.redo());
        assert_eq!(e.text_editing().unwrap().text, "a b");
        assert!(e.undo() && e.undo());
        assert!(e.is_typing());
        assert!(!e.undo(), "nothing was drawn before");
        assert!(!e.is_typing());
    }

    #[test]
    fn a_blank_text_leaves_nothing_behind() {
        let mut e = editor();
        e.begin_text(Point::new(50.0, 60.0), None);
        e.type_str("  \n");
        e.commit_text();
        assert!(e.document().texts().is_empty());
        assert!(!e.undo());
    }

    #[test]
    fn erased_letters_stay_erased_when_the_text_grows() {
        let mut e = editor();
        e.begin_text(Point::new(100.0, 100.0), None);
        e.type_str("Hi");
        e.commit_text();
        e.settings_mut(DrawTool::Eraser).opacity = 1.0;
        e.begin_region(DrawTool::Eraser, Point::new(0.0, 0.0), true, None);
        e.extend(Point::new(400.0, 300.0));
        e.end_gesture();
        let s = BrushSettings { thickness: 60.0, ..e.settings(DrawTool::Text).clone() };
        e.restyle_text(&s);
        let overlay = e.document().render_overlay();
        assert!(document::pixels(&overlay).as_chunks::<4>().0.iter().all(|p| p[3] == 0));
    }
}
