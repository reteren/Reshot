//! Native Windows text input into the text being typed: every letter comes this way, and so do
//! dead keys, AltGr, IME compositions and packets sent by other programs.

use std::ops::Range;
use gpui_kit::{Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window, point, px, size};
use super::Overlay;

impl EntityInputHandler for Overlay {
    fn text_for_range(&mut self, range: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let (text, range) = self.editor.text_for_range_utf16(range)?;
        *actual = Some(range);
        Some(text)
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let (range, reversed) = self.editor.selection_utf16()?;
        Some(UTF16Selection { range, reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.editor.marked_text_range()
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) { self.editor.unmark_text(); }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_shift_tap();
        if self.editor.is_typing() && !self.panel.has_field() {
            self.with_live(cx, |this| this.editor.replace_native_text(range, text, false));
        }
    }

    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_shift_tap();
        if self.editor.is_typing() && !self.panel.has_field() {
            self.with_live(cx, |this| this.editor.replace_native_text(range, text, true));
        }
    }

    fn bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let bounds = self.editor.rect_for_utf16(range.start)?;
        Some(Bounds::new(point(px(bounds.left / self.scale), px(bounds.top / self.scale)),
            size(px(bounds.width() / self.scale), px(bounds.height() / self.scale))))
    }

    fn character_index_for_point(&mut self, p: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.editor.utf16_at(self.to_frame(p))
    }
}
