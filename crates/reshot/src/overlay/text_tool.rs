//! The Text tool in the overlay: what a press on a text does, the keys of a text being typed,
//! and the frame, selection and caret drawn over it.
//!
//! A text can be dragged by any part of it at any time, typed or kept: a press that travels
//! moves it, one that does not is a click, which puts the caret there. Its corners resize it.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui_kit::{
    BorderStyle, Bounds, ClipboardItem, Context, CursorStyle, Edges, KeyDownEvent, MouseDownEvent, Pixels, Point,
    Rgba, Task, Window, point, px, quad, rgba, size,
};
use reshot_core::editor::{DrawTool, TextHit};
use reshot_core::selection::Handle;
use reshot_core::skia::{Point as SkPoint, Rect};
use reshot_core::tools::BrushSettings;
use reshot_core::typing::Motion;

use super::{ExportKind, Mode, Overlay};
use crate::theme;

/// The frame's distance from the letters, and how far to either side of its line it can be
/// grabbed, in DIPs.
const GAP: f32 = 6.0;
const REACH: f32 = 6.0;
const HANDLE: f32 = 7.0;
/// Half a period of the caret's blinking.
const BLINK: Duration = Duration::from_millis(530);

thread_local! {
    /// The style of the last text, for the next capture: a caption is seldom the only one.
    static LAST_STYLE: RefCell<Option<BrushSettings>> = const { RefCell::new(None) };
}

/// The blinking caret: where it was last seen, since when, and what makes it blink.
#[derive(Default)]
pub struct Caret {
    at: Option<Rect>,
    since: Option<Instant>,
    blink: Option<Task<()>>,
}

impl Overlay {
    pub(super) fn recall_text_style(&mut self) {
        if let Some(s) = LAST_STYLE.with(|l| l.borrow().clone()) {
            *self.editor.settings_mut(DrawTool::Text) = s;
        }
    }

    pub(super) fn remember_text_style(&self) {
        LAST_STYLE.with(|l| *l.borrow_mut() = Some(self.editor.settings(DrawTool::Text).clone()));
    }

    fn works_on_text(&self) -> bool {
        !self.ocr.active && self.polygon.is_none() && matches!(self.mode, Mode::Select | Mode::Draw(DrawTool::Text))
    }

    fn active_text_hit(&self, p: SkPoint) -> Option<TextHit> {
        self.editor.hit_active_text(p, self.tol(GAP), self.tol(REACH)).filter(|_| self.works_on_text())
    }

    /// A press on the text being typed or the selected one. Returns whether it was one.
    pub(super) fn active_text_down(&mut self, p: SkPoint, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(hit) = self.active_text_hit(p) else { return false };
        window.focus(&self.focus, cx);
        let typing = self.editor.is_typing();
        if hit == TextHit::Body && !typing && e.click_count >= 2 {
            self.edit_text(p, cx);
            return true;
        }
        let clip = self.clip();
        self.with_live(cx, |this| match hit {
            TextHit::Body if typing && e.click_count >= 3 => this.editor.select_all_text(),
            TextHit::Body if typing && e.click_count == 2 => this.editor.select_word(p),
            TextHit::Body if typing && e.modifiers.shift => this.editor.place_caret(p, true),
            _ => {
                this.editor.grab_text(hit, p, clip);
            }
        });
        true
    }

    /// A press on some other kept text: it becomes the selected one and can be dragged at once.
    pub(super) fn kept_text_down(&mut self, p: SkPoint, cx: &mut Context<Self>) -> bool {
        if !self.works_on_text() || self.editor.hit_text(p).is_none() {
            return false;
        }
        let clip = self.clip();
        self.with_live(cx, |this| {
            this.editor.select_text_at(p);
            this.editor.grab_text(TextHit::Body, p, clip);
        });
        self.show_text_style();
        true
    }

    /// The Text tool pressed on empty canvas. The press that leaves a text only finishes it; the
    /// next one starts another.
    pub(super) fn empty_text_down(&mut self, p: SkPoint, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let finishes = self.editor.text_editing().is_some_and(|t| !t.text.trim().is_empty());
        let clip = self.clip();
        self.with_live(cx, |this| {
            if finishes {
                this.editor.commit_text();
                this.editor.deselect_text();
            } else {
                this.editor.begin_text(p, clip);
            }
        });
    }

    /// The release of a press that did not travel: the caret goes there.
    pub(super) fn text_click(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.editor.take_text_click() else { return };
        if self.mode != Mode::Draw(DrawTool::Text) {
            return;
        }
        if self.editor.is_typing() {
            self.with_live(cx, |this| this.editor.place_caret(p, false));
        } else {
            self.edit_text(p, cx);
        }
    }

    fn edit_text(&mut self, p: SkPoint, cx: &mut Context<Self>) {
        if self.mode != Mode::Draw(DrawTool::Text) {
            self.set_draw(DrawTool::Text, cx);
        }
        self.with_live(cx, |this| this.editor.edit_text_at(p));
        self.show_text_style();
    }

    /// The panel shows the style of the text just picked up.
    fn show_text_style(&mut self) {
        if self.mode == Mode::Draw(DrawTool::Text) {
            self.panel.load(self.editor.settings(DrawTool::Text));
        }
    }

    // ---- Keys ---------------------------------------------------------------------------------

    /// A key while a text is typed. Only editing keys and shortcuts are taken here; letters go
    /// on to the native text input, which also knows dead keys, AltGr and IMEs.
    pub(super) fn typing_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = e.keystroke.modifiers;
        // AltGr arrives as Ctrl+Alt and types characters.
        let ctrl = m.control && !m.alt;
        let motion = match e.keystroke.key.as_str() {
            "left" => Some(if ctrl { Motion::WordLeft } else { Motion::Left }),
            "right" => Some(if ctrl { Motion::WordRight } else { Motion::Right }),
            "up" => Some(Motion::Up),
            "down" => Some(Motion::Down),
            "home" => Some(if ctrl { Motion::Start } else { Motion::LineStart }),
            "end" => Some(if ctrl { Motion::End } else { Motion::LineEnd }),
            _ => None,
        };
        if let Some(motion) = motion {
            self.with_live(cx, |this| this.editor.move_caret(motion, m.shift));
            return cx.stop_propagation();
        }
        match e.keystroke.key.as_str() {
            "escape" => self.with_live(cx, |this| this.editor.commit_text()),
            "enter" => self.with_live(cx, |this| this.editor.type_newline()),
            "backspace" => {
                let motion = if ctrl { Motion::WordLeft } else { Motion::Left };
                self.with_live(cx, |this| this.editor.delete_text(motion));
            }
            "delete" => {
                let motion = if ctrl { Motion::WordRight } else { Motion::Right };
                self.with_live(cx, |this| this.editor.delete_text(motion));
            }
            "a" if ctrl => self.with_live(cx, |this| this.editor.select_all_text()),
            "v" if ctrl => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.with_live(cx, |this| this.editor.type_str(&text));
                }
            }
            "c" | "x" if ctrl && self.editor.typed_selection().is_some() => {
                let text = self.editor.typed_selection().unwrap_or_default().to_owned();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                if e.keystroke.key == "x" {
                    self.with_live(cx, |this| this.editor.delete_text(Motion::Left));
                }
            }
            // With no letters selected these mean the picture, as they do outside a text.
            "c" if ctrl && self.has_selection() => self.export(ExportKind::Copy, window, cx),
            "s" if ctrl && self.has_selection() => self.export(ExportKind::Save, window, cx),
            "g" if ctrl && self.has_selection() => self.export(ExportKind::Lens, window, cx),
            _ if ctrl => {}
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The arrow keys move the selected text by a pixel, with Shift by ten.
    pub(super) fn nudge_key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) -> bool {
        let step = if shift { 10.0 } else { 1.0 };
        let (dx, dy) = match key {
            "left" => (-step, 0.0),
            "right" => (step, 0.0),
            "up" => (0.0, -step),
            "down" => (0.0, step),
            _ => return false,
        };
        self.works_on_text() && self.with_live(cx, |this| this.editor.nudge_text(dx, dy))
    }

    // ---- Looks ----------------------------------------------------------------------------------

    /// The pointer over the texts, or `None` where there is none.
    pub(super) fn text_cursor(&self, p: Option<SkPoint>) -> Option<CursorStyle> {
        if let Some(h) = self.editor.resizing_text() {
            return Some(corner_cursor(h));
        }
        if self.editor.is_moving_text() {
            return Some(CursorStyle::ClosedHand);
        }
        let p = p?;
        match self.active_text_hit(p) {
            Some(TextHit::Handle(h)) => Some(corner_cursor(h)),
            Some(TextHit::Body) if self.editor.is_typing() => Some(CursorStyle::IBeam),
            Some(_) => Some(CursorStyle::OpenHand),
            None => None,
        }
    }

    /// Everything drawn over the texts this frame, and the caret's blinking.
    pub(super) fn text_scene(&mut self, pointer: Option<SkPoint>, cx: &mut Context<Self>) -> TextScene {
        let caret = self.editor.caret_rect().filter(|_| !self.panel.has_field());
        if caret.is_some() && self.caret.blink.is_none() {
            self.caret.blink = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(BLINK).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        } else if caret.is_none() {
            self.caret.blink = None;
        }
        // A caret that has just moved is shown for a whole half period.
        if self.caret.at != caret {
            self.caret.at = caret;
            self.caret.since = Some(Instant::now());
        }
        let dark = self.caret.since.is_some_and(|s| s.elapsed().as_millis() / BLINK.as_millis() % 2 == 1);
        if !self.works_on_text() {
            return TextScene::default();
        }
        let typed = self.editor.text_editing();
        let active = self.editor.selected_text_bounds();
        let hovered = pointer
            .filter(|_| !self.editor.is_drawing() && self.drag == super::Drag::None)
            .and_then(|p| self.editor.hit_text(p))
            .and_then(|id| self.editor.document().texts().iter().find(|t| t.id == id))
            .map(|t| t.bounds())
            .filter(|b| Some(*b) != active);
        let ink = typed.map_or(rgba(0), |t| {
            rgba(u32::from(t.color.r()) << 24 | u32::from(t.color.g()) << 16 | u32::from(t.color.b()) << 8 | 0xFF)
        });
        TextScene {
            scale: self.scale,
            handles: active.is_some() && typed.is_none_or(|t| !t.text.is_empty()),
            frame: active,
            hovered,
            selection: self.editor.text_selection_rects(),
            marked: self.editor.marked_text_rects(),
            caret: caret.filter(|_| !dark).map(|r| (r, typed.map_or(1.5, |t| (t.font_size / 16.0).max(1.5)), ink)),
        }
    }
}

fn corner_cursor(h: Handle) -> CursorStyle {
    match h {
        Handle::TopLeft | Handle::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        _ => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// What lies over the texts, in frame pixels, copied out for a `'static` paint closure.
#[derive(Default)]
pub struct TextScene {
    scale: f32,
    frame: Option<Rect>,
    handles: bool,
    hovered: Option<Rect>,
    selection: Vec<Rect>,
    marked: Vec<Rect>,
    caret: Option<(Rect, f32, Rgba)>,
}

impl TextScene {
    pub fn paint(&self, origin: Point<Pixels>, window: &mut Window) {
        let accent = theme::accent();
        let bounds = |r: Rect| {
            Bounds::new(
                point(origin.x + px(r.left / self.scale), origin.y + px(r.top / self.scale)),
                size(px(r.width() / self.scale), px(r.height() / self.scale)),
            )
        };
        let fill = |r: Rect, color: Rgba, window: &mut Window| {
            window.paint_quad(quad(bounds(r), px(0.), color, Edges::all(px(0.)), rgba(0), BorderStyle::Solid));
        };
        let frame = |r: Rect, style: BorderStyle, window: &mut Window| {
            let gap = GAP * self.scale;
            window.paint_quad(quad(bounds(r.with_outset((gap, gap))), px(0.), rgba(0), Edges::all(px(1.)), accent, style));
        };
        for r in &self.selection {
            fill(*r, Rgba { a: 0.45, ..accent }, window);
        }
        for r in &self.marked {
            fill(Rect::from_ltrb(r.left, r.bottom - self.scale.max(1.0), r.right, r.bottom), accent, window);
        }
        if let Some((r, width, color)) = self.caret {
            fill(Rect::from_xywh(r.left, r.top, width, r.height()), color, window);
        }
        if let Some(r) = self.hovered {
            frame(r, BorderStyle::Dashed, window);
        }
        if let Some(r) = self.frame {
            frame(r, BorderStyle::Solid, window);
            if self.handles {
                let b = bounds(r.with_outset((GAP * self.scale, GAP * self.scale)));
                let half = px(HANDLE / 2.0);
                for corner in [b.origin, b.top_right(), b.bottom_left(), b.bottom_right()] {
                    let at = Bounds::new(point(corner.x - half, corner.y - half), size(px(HANDLE), px(HANDLE)));
                    window.paint_quad(quad(at, px(0.), theme::text(), Edges::all(px(1.)), accent, BorderStyle::Solid));
                }
            }
        }
    }
}
