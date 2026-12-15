//! A text box of several lines: the bot page's composer (#630) and a proposal's draft. It wraps
//! its text to its width, grows to [`ROWS_MAX`] rows, or the most it was made with, and then
//! scrolls to keep the caret in view, keeps the line breaks it is given, and moves the caret up
//! and down across wrapped rows.
//!
//! The single-line [`crate::text_field::TextField`] stays as it is for the dialogs: a name or a
//! URL wants its pasted line breaks joined, a message wants them kept.

use std::sync::Arc;

use gpui::{
    App, AvailableSpace, Bounds, ContentMask, ElementId, Font, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, Point, SharedString, Size,
    Style, Styled, TextAlign, TextRun, Window, WrappedLine, div, fill, point, px, relative, size,
};
use parking_lot::Mutex;

use crate::text_field::{CaretStyle, TypedText};

/// The most rows the box grows to before it scrolls.
pub const ROWS_MAX: usize = 6;

/// Where the text sits on screen, as the last paint laid it out.
#[derive(Clone)]
struct Painted {
    /// The text this was laid out for: after an edit, until the next paint, it is not the text.
    text: SharedString,
    /// Each line of the text, between line breaks, with the byte it starts at.
    lines: Vec<(usize, WrappedLine)>,
    line_height: Pixels,
    /// The top left of the text's first row, scrolled.
    origin: Point<Pixels>,
    /// The first row in view.
    top_row: usize,
}

/// The rows a text is laid out in: what moving the caret up and down needs to know.
trait Rows {
    /// The row byte `index` is on, and how far along it.
    fn locate(&self, index: usize) -> (usize, Pixels);
    /// The index on row `row` nearest `x`.
    fn index_at(&self, row: usize, x: Pixels) -> usize;
    /// How many rows there are.
    fn rows(&self) -> usize;
}

impl Rows for Painted {
    fn locate(&self, index: usize) -> (usize, Pixels) {
        let mut before = 0;
        for (start, line) in &self.lines {
            let rows = line.wrap_boundaries().len() + 1;
            if index <= start + line.len() {
                let local = index - start;
                // A row's first byte belongs to that row, not to the end of the one before:
                // where a click at a row's left edge puts the caret, it is drawn.
                let starts = row_starts(line);
                let row = starts.iter().rposition(|&first| first <= local).unwrap_or(0);
                if row > 0 && starts[row] == local {
                    return (before + row, px(0.0));
                }
                let at = line.position_for_index(local, self.line_height).unwrap_or_default();
                return (before + row.min(rows - 1), at.x);
            }
            before += rows;
        }
        (before.saturating_sub(1), px(0.0))
    }

    fn index_at(&self, row: usize, x: Pixels) -> usize {
        let mut before = 0;
        for (start, line) in &self.lines {
            let rows = line.wrap_boundaries().len() + 1;
            if row < before + rows {
                let y = self.line_height * (row - before) as f32 + self.line_height / 2.0;
                let found = line.closest_index_for_position(point(x, y), self.line_height);
                return start + found.unwrap_or_else(|nearest| nearest);
            }
            before += rows;
        }
        self.lines.last().map_or(0, |(start, line)| start + line.len())
    }

    fn rows(&self) -> usize {
        self.lines.iter().map(|(_, line)| line.wrap_boundaries().len() + 1).sum()
    }
}

/// The first byte of each row of `line`, the first row's 0.
fn row_starts(line: &WrappedLine) -> Vec<usize> {
    let runs = line.runs();
    let wraps = line.wrap_boundaries().iter().filter_map(|wrap| {
        runs.get(wrap.run_ix)?.glyphs.get(wrap.glyph_ix).map(|glyph| glyph.index)
    });
    std::iter::once(0).chain(wraps).collect()
}

/// The index a row up (`down` false) or down from `caret` lands on: as near the caret's x as
/// the row allows; past the first row, the start, and past the last, the end.
fn vertical(rows: &dyn Rows, caret: usize, down: bool, end: usize) -> usize {
    let (row, x) = rows.locate(caret);
    match (down, row) {
        (false, 0) => 0,
        (false, row) => rows.index_at(row - 1, x),
        (true, row) if row + 1 >= rows.rows() => end,
        (true, row) => rows.index_at(row + 1, x),
    }
}

/// An editable text of several lines with a caret, always on a character boundary.
#[derive(Clone, Default)]
pub struct TextArea {
    text: String,
    caret: usize,
    /// The most rows it grows to; [`ROWS_MAX`] when 0.
    rows_max: usize,
    painted: Arc<Mutex<Option<Painted>>>,
}

impl std::fmt::Debug for TextArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextArea").field("text", &self.text).field("caret", &self.caret).finish()
    }
}

impl TextArea {
    pub fn new() -> Self {
        Self::default()
    }

    /// A box that grows to `rows` rows before it scrolls, holding `text`, its caret at the end.
    pub fn with_rows(rows: usize, text: impl Into<String>) -> Self {
        let mut area = TextArea { rows_max: rows, ..Self::default() };
        area.set_text(text);
        area
    }

    fn rows_max(&self) -> usize {
        if self.rows_max == 0 { ROWS_MAX } else { self.rows_max }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Replaces the text; the caret goes to its end.
    pub fn set_text(&mut self, value: impl Into<String>) {
        self.text = value.into();
        self.caret = self.text.len();
    }

    pub fn insert_char(&mut self, ch: char) {
        self.text.insert(self.caret, ch);
        self.caret += ch.len_utf8();
    }

    /// A line break at the caret.
    pub fn newline(&mut self) -> bool {
        self.insert_char('\n');
        true
    }

    /// Inserts `s` at the caret with its line breaks, as `\n` whatever the platform wrote; a tab
    /// becomes four spaces, and other control characters are left out. Whether anything went in.
    pub fn insert_str(&mut self, s: &str) -> bool {
        let lines = s.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
        let kept: String = lines.chars().filter(|&ch| ch == '\n' || !ch.is_control()).collect();
        if kept.is_empty() {
            return false;
        }
        self.text.insert_str(self.caret, &kept);
        self.caret += kept.len();
        true
    }

    pub fn backspace(&mut self) -> bool {
        let Some(prev) = self.text[..self.caret].chars().next_back() else {
            return false;
        };
        self.caret -= prev.len_utf8();
        self.text.remove(self.caret);
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.caret >= self.text.len() {
            return false;
        }
        self.text.remove(self.caret);
        true
    }

    pub fn move_left(&mut self) -> bool {
        let Some(prev) = self.text[..self.caret].chars().next_back() else {
            return false;
        };
        self.caret -= prev.len_utf8();
        true
    }

    pub fn move_right(&mut self) -> bool {
        let Some(next) = self.text[self.caret..].chars().next() else {
            return false;
        };
        self.caret += next.len_utf8();
        true
    }

    /// To the start of the caret's line.
    pub fn move_home(&mut self) -> bool {
        let start = self.text[..self.caret].rfind('\n').map_or(0, |at| at + 1);
        std::mem::replace(&mut self.caret, start) != start
    }

    /// To the end of the caret's line.
    pub fn move_end(&mut self) -> bool {
        let end = self.text[self.caret..].find('\n').map_or(self.text.len(), |at| self.caret + at);
        std::mem::replace(&mut self.caret, end) != end
    }

    pub fn move_up(&mut self) -> bool {
        self.move_vertically(false)
    }

    pub fn move_down(&mut self) -> bool {
        self.move_vertically(true)
    }

    fn move_vertically(&mut self, down: bool) -> bool {
        let painted = self.painted.lock().clone();
        let to = match painted.as_ref().filter(|painted| painted.text == self.text.as_str()) {
            Some(painted) => vertical(painted, self.caret, down, self.text.len()),
            // Not painted as it is yet: by lines, as if none wrapped.
            None => vertical(&Unwrapped(&self.text), self.caret, down, self.text.len()),
        };
        self.set_caret(to);
        true
    }

    /// Sets the caret, snapped back to a character boundary.
    pub fn set_caret(&mut self, index: usize) {
        let mut index = index.min(self.text.len());
        while !self.text.is_char_boundary(index) {
            index -= 1;
        }
        self.caret = index;
    }

    /// The index a click at `position`, in window coordinates, lands on; `None` before the box
    /// is first painted.
    pub fn index_for_window_point(&self, position: Point<Pixels>) -> Option<usize> {
        let painted = self.painted.lock();
        let painted = painted.as_ref()?;
        let line_height = painted.line_height;
        let y = (position.y - painted.origin.y).max(px(0.0));
        let row = (f32::from(y) / f32::from(line_height)) as usize;
        let row = row.min(painted.rows().saturating_sub(1));
        Some(painted.index_at(row, position.x - painted.origin.x).min(self.text.len()))
    }
}

/// The text's lines as rows, one each, a character wide per character: the caret's moves before
/// the box is painted with its text.
struct Unwrapped<'a>(&'a str);

impl Rows for Unwrapped<'_> {
    fn locate(&self, index: usize) -> (usize, Pixels) {
        let before = &self.0[..index];
        let row = before.matches('\n').count();
        let column = before.rsplit('\n').next().unwrap_or_default().chars().count();
        (row, px(column as f32))
    }

    fn index_at(&self, row: usize, x: Pixels) -> usize {
        let mut start = 0;
        for (n, line) in self.0.split('\n').enumerate() {
            if n == row {
                let column = f32::from(x) as usize;
                return start + line.char_indices().nth(column).map_or(line.len(), |(at, _)| at);
            }
            start += line.len() + 1;
        }
        self.0.len()
    }

    fn rows(&self) -> usize {
        self.0.split('\n').count()
    }
}

/// The box's text and caret, wrapped to its width.
pub fn render_text_area(
    area: &TextArea,
    placeholder: SharedString,
    style: CaretStyle,
) -> impl IntoElement {
    div().w_full().child(TextAreaElement {
        text: area.text().to_string().into(),
        caret: area.caret(),
        rows_max: area.rows_max(),
        placeholder,
        style,
        painted: area.painted.clone(),
    })
}

/// Pixel height of the caret bar, as the single-line field's.
const CARET_HEIGHT: f32 = 16.0;

struct TextAreaElement {
    text: SharedString,
    caret: usize,
    rows_max: usize,
    placeholder: SharedString,
    style: CaretStyle,
    painted: Arc<Mutex<Option<Painted>>>,
}

impl IntoElement for TextAreaElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

/// `text` shaped into lines wrapped at `width`.
/// The font the box's text is set in, as its element's style gives it: layout measures outside
/// that style, so the element takes it along.
#[derive(Clone)]
struct Type {
    font: Font,
    size: Pixels,
    line_height: Pixels,
}

impl Type {
    fn of(window: &Window) -> Self {
        let style = window.text_style();
        let size = style.font_size.to_pixels(window.rem_size());
        Type { font: style.font(), size, line_height: window.line_height() }
    }
}

fn shape(
    text: &SharedString,
    width: Pixels,
    ink: Hsla,
    face: &Type,
    window: &Window,
) -> Vec<WrappedLine> {
    let font_size = face.size;
    let run = TextRun {
        len: text.len(),
        font: face.font.clone(),
        color: ink,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let runs = if text.is_empty() { Vec::new() } else { vec![run] };
    let shaped = window.text_system().shape_text(text.clone(), font_size, &runs, Some(width), None);
    shaped.map(|lines| lines.into_vec()).unwrap_or_default()
}

impl gpui::Element for TextAreaElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Painted>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (text, ink, face) = (self.text.clone(), self.style.ink, Type::of(window));
        let rows_max = self.rows_max;
        let measure = move |known: Size<Option<Pixels>>,
                            space: Size<AvailableSpace>,
                            window: &mut Window,
                            _: &mut App| {
            let width = known.width.unwrap_or(match space.width {
                AvailableSpace::Definite(width) => width,
                _ => px(10_000.0),
            });
            let rows: usize = shape(&text, width, ink, &face, window)
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum();
            size(width, face.line_height * rows.clamp(1, rows_max) as f32)
        };
        (window.request_measured_layout(style, measure), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let face = Type::of(window);
        let line_height = face.line_height;
        let mut start = 0;
        let mut lines = Vec::new();
        for line in shape(&self.text, bounds.size.width, self.style.ink, &face, window) {
            let length = line.len();
            lines.push((start, line));
            start += length + 1;
        }
        let text = self.text.clone();
        let mut painted = Painted { text, lines, line_height, origin: bounds.origin, top_row: 0 };
        // Scroll as little as keeps the caret's row in view.
        let visible = (f32::from(bounds.size.height) / f32::from(line_height)).max(1.0) as usize;
        let (caret_row, _) = painted.locate(self.caret.min(self.text.len()));
        let before = self.painted.lock().as_ref().map_or(0, |p| p.top_row);
        let top = before.min(caret_row).max((caret_row + 1).saturating_sub(visible));
        let top = top.min(painted.rows().saturating_sub(visible));
        painted.top_row = top;
        painted.origin = point(bounds.left(), bounds.top() - line_height * top as f32);
        Some(painted)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(painted) = prepaint.take() else {
            return;
        };
        let line_height = painted.line_height;
        let (caret_row, caret_x) = painted.locate(self.caret.min(self.text.len()));
        let caret_top = painted.origin.y + line_height * caret_row as f32;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if self.text.is_empty() && !self.placeholder.is_empty() {
                // The placeholder's first line only: the box keeps one row for it.
                let (ghost, face) = (self.style.ink_ghost, Type::of(window));
                let lines = shape(&self.placeholder, bounds.size.width, ghost, &face, window);
                if let Some(line) = lines.first() {
                    let origin = bounds.origin;
                    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                }
            }
            let mut row = 0;
            for (_, line) in &painted.lines {
                let origin = point(painted.origin.x, painted.origin.y + line_height * row as f32);
                let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                row += line.wrap_boundaries().len() + 1;
            }
            if self.style.show_caret {
                let pad = ((f32::from(line_height) - CARET_HEIGHT) / 2.0).max(0.0);
                window.paint_quad(fill(
                    Bounds::new(
                        point(painted.origin.x + caret_x, caret_top + px(pad)),
                        size(px(self.style.caret_width), px(CARET_HEIGHT)),
                    ),
                    self.style.caret,
                ));
            }
        });
        if let Some(focus) = self.style.typing.as_ref() {
            let input = TypedText::new(
                self.text.to_string(),
                self.caret,
                Bounds::new(
                    point(painted.origin.x + caret_x, caret_top),
                    size(px(self.style.caret_width), line_height),
                ),
            );
            window.handle_input(focus, input, cx);
        }
        *self.painted.lock() = Some(painted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows of `width` characters each, a character a pixel wide, as if wrapped anywhere.
    struct Wrapped<'a> {
        text: &'a str,
        width: usize,
    }

    impl Wrapped<'_> {
        /// Each row's first byte and its end.
        fn spans(&self) -> Vec<(usize, usize)> {
            let mut spans = Vec::new();
            let mut start = 0;
            for line in self.text.split('\n') {
                let mut from = start;
                let end = start + line.len();
                while end - from > self.width {
                    spans.push((from, from + self.width));
                    from += self.width;
                }
                spans.push((from, end));
                start = end + 1;
            }
            spans
        }
    }

    impl Rows for Wrapped<'_> {
        fn locate(&self, index: usize) -> (usize, Pixels) {
            let spans = self.spans();
            let row = spans
                .iter()
                .rposition(|&(from, end)| from <= index && index <= end)
                .unwrap_or(0);
            (row, px((index - spans[row].0) as f32))
        }

        fn index_at(&self, row: usize, x: Pixels) -> usize {
            let (from, end) = self.spans()[row];
            (from + f32::from(x) as usize).min(end)
        }

        fn rows(&self) -> usize {
            self.spans().len()
        }
    }

    #[test]
    fn up_and_down_keep_to_the_caret_column_across_wrapped_rows_and_line_breaks() {
        // "abcdefgh" wraps at 4 into "abcd" and "efgh"; then "xy" after a line break.
        let text = "abcdefgh\nxy";
        let rows = Wrapped { text, width: 4 };
        assert_eq!(rows.rows(), 3);
        let end = text.len();
        assert_eq!(vertical(&rows, 1, true, end), 5, "b, down a wrapped row: f");
        assert_eq!(vertical(&rows, 6, true, end), 11, "g, down to the shorter xy: its end");
        assert_eq!(vertical(&rows, 10, false, end), 5, "y, up: f");
        assert_eq!(vertical(&rows, 2, false, end), 0, "up from the first row: the start");
        assert_eq!(vertical(&rows, 10, true, end), end, "down from the last row: the end");
    }

    #[test]
    fn before_a_paint_the_caret_moves_by_lines() {
        let mut area = TextArea::new();
        area.insert_str("first line\nsecond");
        assert!(area.move_up());
        assert_eq!(area.caret(), 6, "under the end of second, in first line");
        assert!(area.move_down());
        assert_eq!(area.caret(), area.text().len());
    }

    #[test]
    fn a_layout_painted_for_another_text_is_not_used_to_move() {
        let mut area = TextArea::new();
        area.insert_str("a\nb");
        // As the last paint left it: two lines, for the text as it was then.
        *area.painted.lock() = Some(Painted {
            text: "a\nb".into(),
            lines: vec![(0, WrappedLine::default()), (2, WrappedLine::default())],
            line_height: px(20.0),
            origin: Point::default(),
            top_row: 0,
        });
        area.set_caret(0);
        area.insert_str("12345");
        area.set_caret(area.text().len());
        assert!(area.move_up());
        assert_eq!(area.caret(), 1, "by the text as it is: under b, after the 1");
    }

    #[test]
    fn a_paste_keeps_its_line_breaks_as_newlines_and_drops_other_controls() {
        let mut area = TextArea::new();
        assert!(area.insert_str("one\r\ntwo\rthree\n\tfour\u{7}"));
        assert_eq!(area.text(), "one\ntwo\nthree\n    four");
        assert_eq!(area.caret(), area.text().len());
        assert!(!area.insert_str("\u{7}\u{1b}"));
    }

    #[test]
    fn home_and_end_keep_to_the_caret_line_and_edits_to_characters() {
        let mut area = TextArea::new();
        area.insert_str("ab\nc\u{1F600}d");
        assert!(area.move_home());
        assert_eq!(area.caret(), 3);
        assert!(!area.move_home());
        assert!(area.move_end());
        assert_eq!(area.caret(), area.text().len());
        assert!(area.move_left() && area.move_left());
        assert!(area.backspace());
        assert_eq!(area.text(), "ab\n\u{1F600}d");
        assert!(area.newline());
        assert_eq!(area.text(), "ab\n\n\u{1F600}d");
        assert!(area.delete_forward());
        assert_eq!(area.text(), "ab\n\nd");
        area.set_caret(99);
        assert_eq!(area.caret(), area.text().len());
    }
}
