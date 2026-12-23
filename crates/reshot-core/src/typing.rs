//! The text being typed: the string, its caret and selection, and its own undo steps. Works in
//! byte offsets that always sit between grapheme clusters; the native text input speaks UTF-16
//! and is translated at the edge.

use std::ops::Range;

use skia_safe::{Path, Point, Rect};
use unicode_segmentation::UnicodeSegmentation;

use crate::tools::VectorObject;

/// Where a key takes the caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    LineStart,
    LineEnd,
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Insert,
    Delete,
}

struct Step {
    text: String,
    caret: usize,
    anchor: usize,
}

const MAX_STEPS: usize = 200;

pub struct Typing {
    pub object: VectorObject,
    pub clip: Option<Path>,
    /// Where the user put the text. It is drawn there, or moved in from the edge of the
    /// selection as far as it needs to fit; deleting letters lets it go back.
    pub home: Point,
    caret: usize,
    /// The other end of the selection; equal to `caret` when nothing is selected.
    anchor: usize,
    /// The column Up and Down aim for, kept while they pass shorter lines.
    column: Option<f32>,
    /// An IME composition still being put together.
    marked: Option<Range<usize>>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    last: Option<Change>,
}

impl Typing {
    /// Opens `object` for typing, the caret at its end.
    pub fn new(object: VectorObject, clip: Option<Path>) -> Self {
        let end = object.text.len();
        Self {
            home: object.p1,
            object,
            clip,
            caret: end,
            anchor: end,
            column: None,
            marked: None,
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.object.text
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selected_text(&self) -> &str {
        &self.object.text[self.selection()]
    }

    pub fn caret_rect(&self) -> Rect {
        self.object.caret_rect(self.caret)
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn unmark(&mut self) {
        self.marked = None;
    }

    // ---- Changing the text ------------------------------------------------------------------

    /// Puts `value` in place of the selection, as a key press or a paste does.
    pub fn insert(&mut self, value: &str) {
        self.replace(self.selection(), value);
    }

    /// Puts `value` in place of `range`; the caret ends up after it.
    fn replace(&mut self, range: Range<usize>, value: &str) {
        let clean = printable(value);
        if clean.is_empty() && !value.is_empty() {
            return; // a control character alone is not a wish to delete the selection
        }
        // A step is a word: typing on after a space starts the next one.
        let after_space = self.object.text[..range.start].ends_with(char::is_whitespace);
        let begins_word = after_space && !clean.starts_with(char::is_whitespace);
        let fresh = begins_word || !range.is_empty() || clean.graphemes(true).count() > 1;
        self.record(Change::Insert, fresh);
        self.object.text.replace_range(range.clone(), &clean);
        self.set_caret(range.start + clean.len(), false);
    }

    /// Deletes the selection, or what lies between the caret and where `motion` takes it.
    pub fn delete(&mut self, motion: Motion) {
        let mut range = self.selection();
        let had_selection = !range.is_empty();
        if !had_selection {
            let to = self.target(motion);
            range = self.caret.min(to)..self.caret.max(to);
        }
        if range.is_empty() {
            return;
        }
        self.record(Change::Delete, had_selection);
        self.object.text.replace_range(range.clone(), "");
        self.set_caret(range.start, false);
    }

    fn record(&mut self, change: Change, fresh: bool) {
        self.redo.clear();
        if fresh || self.last != Some(change) {
            self.undo.push(self.step());
            if self.undo.len() > MAX_STEPS {
                self.undo.remove(0);
            }
        }
        self.last = Some(change);
    }

    fn step(&self) -> Step {
        Step { text: self.object.text.clone(), caret: self.caret, anchor: self.anchor }
    }

    fn restore(&mut self, step: Step) {
        self.object.text = step.text;
        self.caret = step.caret;
        self.anchor = step.anchor;
        self.column = None;
        self.marked = None;
        self.last = None;
    }

    /// Takes back the last step of typing. False when there is none left.
    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else { return false };
        let now = self.step();
        self.redo.push(now);
        self.restore(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else { return false };
        let now = self.step();
        self.undo.push(now);
        self.restore(step);
        true
    }

    // ---- Moving the caret -------------------------------------------------------------------

    fn set_caret(&mut self, to: usize, extend: bool) {
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
        self.column = None;
    }

    /// Moves the caret; with `extend` (Shift) the selection grows or shrinks with it.
    pub fn go(&mut self, motion: Motion, extend: bool) {
        self.last = None;
        let selection = self.selection();
        // Left and Right first let go of a selection, at the side they point to.
        if !extend && !selection.is_empty() {
            match motion {
                Motion::Left => return self.set_caret(selection.start, false),
                Motion::Right => return self.set_caret(selection.end, false),
                _ => {}
            }
        }
        let column = match motion {
            Motion::Up | Motion::Down => Some(self.column.unwrap_or_else(|| self.caret_rect().left)),
            _ => None,
        };
        let to = self.target(motion);
        self.set_caret(to, extend);
        self.column = column;
    }

    fn target(&self, motion: Motion) -> usize {
        let text = self.text();
        let at = self.caret;
        match motion {
            Motion::Left => text[..at].graphemes(true).next_back().map_or(at, |g| at - g.len()),
            Motion::Right => text[at..].graphemes(true).next().map_or(at, |g| at + g.len()),
            Motion::WordLeft => {
                let mut to = at;
                for (start, word) in text[..at].split_word_bound_indices().rev() {
                    to = start;
                    if !word.trim().is_empty() {
                        break;
                    }
                }
                to
            }
            Motion::WordRight => {
                let mut words = text[at..].split_word_bounds().peekable();
                let mut to = at + words.next().map_or(0, str::len);
                while let Some(space) = words.next_if(|w| w.trim().is_empty()) {
                    to += space.len();
                }
                to
            }
            Motion::LineStart => self.line().start,
            Motion::LineEnd => self.line().end,
            Motion::Start => 0,
            Motion::End => text.len(),
            Motion::Up | Motion::Down => {
                let lines = self.object.line_ranges();
                let row = lines.iter().rposition(|l| l.start <= at).unwrap_or(0);
                let row = if motion == Motion::Up { row.checked_sub(1) } else { Some(row + 1).filter(|r| *r < lines.len()) };
                match row {
                    Some(row) => {
                        let x = self.column.unwrap_or_else(|| self.caret_rect().left);
                        self.object.index_in_line(lines[row].clone(), x)
                    }
                    None if motion == Motion::Up => 0,
                    None => text.len(),
                }
            }
        }
    }

    fn line(&self) -> Range<usize> {
        let lines = self.object.line_ranges();
        let row = lines.iter().rposition(|l| l.start <= self.caret).unwrap_or(0);
        lines[row].clone()
    }

    /// Puts the caret at a point of the frame.
    pub fn place(&mut self, p: Point, extend: bool) {
        self.last = None;
        self.set_caret(self.object.index_at(p), extend);
    }

    /// The word (or the gap between two) under a point.
    pub fn word_at(&self, p: Point) -> Range<usize> {
        let at = self.object.index_at(p);
        let text = self.text();
        let mut last = at..at;
        for (start, word) in text.split_word_bound_indices() {
            let range = start..start + word.len();
            if word.contains('\n') && start >= at {
                break;
            }
            // At the end of a line or of the text the word before the point is meant.
            if start > at || (start == at && !last.is_empty() && word.trim().is_empty()) {
                break;
            }
            last = range;
            if last.end > at {
                break;
            }
        }
        last
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.last = None;
        self.anchor = range.start;
        self.caret = range.end;
        self.column = None;
    }

    pub fn select_all(&mut self) {
        self.select(0..self.text().len());
    }

    // ---- Native text input ------------------------------------------------------------------

    /// Native Windows text input (including VK_PACKET and IME) uses UTF-16 offsets and
    /// replaces composition text rather than appending each intermediate candidate.
    pub fn replace_utf16(&mut self, range: Option<Range<usize>>, value: &str, marked: bool) {
        let range = range.map(|r| from_utf16(self.text(), r));
        let range = range.or(self.marked.take()).unwrap_or_else(|| self.selection());
        let start = range.start;
        self.replace(range, value);
        self.marked = (marked && self.caret > start).then_some(start..self.caret);
    }

    pub fn utf16(&self, range: Range<usize>) -> Range<usize> {
        let units = |to: usize| self.text()[..to].encode_utf16().count();
        units(range.start)..units(range.end)
    }

    pub fn text_for_utf16(&self, range: Range<usize>) -> (String, Range<usize>) {
        let bytes = from_utf16(self.text(), range);
        (self.text()[bytes.clone()].to_owned(), self.utf16(bytes))
    }

    pub fn bytes_of_utf16(&self, range: Range<usize>) -> Range<usize> {
        from_utf16(self.text(), range)
    }

    /// Moves the text in from the edges of `area` as far as it needs to be seen whole. A text
    /// larger than the area begins at its top left.
    pub fn settle(&mut self, area: Rect) {
        self.object.p1 = self.home;
        self.object.p1 = keep_inside(self.object.compute_bounds(), area);
    }
}

/// Where the top left of `bounds` goes so that it lies inside `area`.
pub fn keep_inside(bounds: Rect, area: Rect) -> Point {
    Point::new(
        bounds.left.clamp(area.left, (area.right - bounds.width()).max(area.left)),
        bounds.top.clamp(area.top, (area.bottom - bounds.height()).max(area.top)),
    )
}

/// What can be drawn of typed or pasted text: line breaks as `\n`, tabs as spaces, no other
/// control characters.
fn printable(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

/// UTF-16 offsets as bytes; one inside a surrogate pair takes the whole character.
fn from_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    let mut units = 0;
    let mut start = text.len();
    let mut end = text.len();
    for (byte, character) in text.char_indices() {
        let next = units + character.len_utf16();
        if range.start < next && start == text.len() {
            start = byte;
        }
        if range.end <= units {
            end = byte;
            break;
        }
        units = next;
    }
    start.min(end)..end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::VectorKind;

    fn typing(text: &str) -> Typing {
        let mut t = Typing::new(VectorObject { kind: VectorKind::Text, p1: Point::new(10.0, 10.0), ..Default::default() }, None);
        t.insert(text);
        t
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut t = typing("one two");
        t.go(Motion::WordLeft, true);
        assert_eq!(t.selected_text(), "two");
        t.insert("three");
        assert_eq!(t.text(), "one three");
        t.select_all();
        t.delete(Motion::Left);
        assert_eq!(t.text(), "");
    }

    #[test]
    fn the_caret_steps_over_whole_clusters() {
        // A letter with a combining accent and an emoji with a skin tone are one step each.
        let mut t = typing("e\u{301}👍🏽");
        t.go(Motion::Left, false);
        assert_eq!(t.caret(), "e\u{301}".len());
        t.go(Motion::Left, false);
        assert_eq!(t.caret(), 0);
        t.delete(Motion::Right);
        assert_eq!(t.text(), "👍🏽");
    }

    #[test]
    fn words_are_crossed_with_their_trailing_space() {
        let mut t = typing("раз два  три");
        t.go(Motion::Start, false);
        t.go(Motion::WordRight, false);
        assert_eq!(&t.text()[t.caret()..], "два  три");
        t.go(Motion::WordRight, false);
        assert_eq!(&t.text()[t.caret()..], "три");
        t.go(Motion::End, false);
        t.delete(Motion::WordLeft);
        assert_eq!(t.text(), "раз два  ");
    }

    #[test]
    fn up_and_down_keep_their_column_across_a_short_line() {
        let mut t = typing("long line\nx\nlong line");
        t.go(Motion::Up, false);
        assert_eq!(t.caret(), "long line\nx".len());
        t.go(Motion::Up, false);
        assert_eq!(t.caret(), "long line".len());
        t.go(Motion::Up, false);
        assert_eq!(t.caret(), 0);
    }

    #[test]
    fn home_and_end_stay_on_the_line() {
        let mut t = typing("one\ntwo");
        t.go(Motion::LineStart, false);
        assert_eq!(t.caret(), 4);
        t.go(Motion::Left, false);
        t.go(Motion::LineStart, false);
        assert_eq!(t.caret(), 0);
        t.go(Motion::LineEnd, false);
        assert_eq!(t.caret(), 3);
    }

    #[test]
    fn undo_takes_back_a_word_at_a_time() {
        let mut t = typing("");
        for c in "ab cd".chars() {
            t.insert(&c.to_string());
        }
        assert!(t.undo());
        assert_eq!(t.text(), "ab ");
        assert!(t.undo());
        assert_eq!(t.text(), "");
        assert!(t.redo());
        assert!(t.redo());
        assert_eq!(t.text(), "ab cd");
        assert!(!t.redo());
    }

    #[test]
    fn a_control_character_does_not_eat_the_selection() {
        let mut t = typing("keep");
        t.select_all();
        t.insert("\u{1}");
        assert_eq!(t.text(), "keep");
    }

    #[test]
    fn a_click_finds_the_letter_and_a_double_click_the_word() {
        let mut t = typing("one two\nthree");
        let y = t.object.p1.y + 2.0;
        let two = t.object.caret_rect(5).left;
        t.place(Point::new(two + 1.0, y), false);
        assert_eq!(t.caret(), 5);
        let word = t.word_at(Point::new(two + 1.0, y));
        assert_eq!(&t.text()[word], "two");
        // Past the end of a line the caret stops at that line's end, and its last word is meant.
        t.place(Point::new(2000.0, y), false);
        assert_eq!(t.caret(), 7);
        let word = t.word_at(Point::new(2000.0, y));
        assert_eq!(&t.text()[word], "two");
    }

    #[test]
    fn text_by_the_edge_moves_in_and_back() {
        let mut t = typing("");
        let area = Rect::from_ltrb(0.0, 0.0, 120.0, 200.0);
        t.home = Point::new(100.0, 10.0);
        t.insert("wide enough");
        t.settle(area);
        assert!(t.object.p1.x < 100.0);
        t.select_all();
        t.delete(Motion::Left);
        t.settle(area);
        assert_eq!(t.object.p1, t.home);
    }
}
