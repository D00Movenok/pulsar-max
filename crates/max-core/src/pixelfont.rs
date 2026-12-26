//! The free X11 5x7 pixel font on the 25x16 screen: glyphs, a text laid out in one of two
//! sizes — the cells of the clock's digits, letters stretched to match — as one line, two
//! lines or a marquee, and the speed setting (design «Шрифт своего текста — как у часов»).

mod glyphs;

use crate::clockfont::Font;
use crate::screen::{FRAME_BYTES, Frame, WIDTH};
use glyphs::GLYPHS;

/// Seven rows of a glyph, top to bottom; bit 4 of a row is its leftmost pixel of the cell, the
/// seventh row is the descenders' row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph([u8; 7]);

impl Glyph {
    /// The glyph of `c`; `None` is a character outside the table: it takes no place in a text.
    pub fn of(c: char) -> Option<Glyph> {
        GLYPHS
            .iter()
            .find(|(gc, _)| *gc == c)
            .map(|&(_, rows)| Glyph(rows))
    }

    pub fn row(&self, y: usize) -> u8 {
        self.0[y]
    }

    /// The first lit column of the cell and how many columns are lit: the character's ink,
    /// `(0, 0)` for the blank glyph of a space.
    pub fn ink(&self) -> (usize, usize) {
        let (mut first, mut last) = (5usize, 0usize);
        for col in 0..5 {
            let bit = 1 << (4 - col);
            if self.0.iter().any(|&r| r & bit != 0) {
                first = first.min(col);
                last = last.max(col);
            }
        }
        if first == 5 {
            (0, 0)
        } else {
            (first, last - first + 1)
        }
    }
}

pub const SCROLL_MIN_MS: u16 = 100;
pub const SCROLL_MAX_MS: u16 = 2_000;

/// How long a temporary still text shows when the action gives no seconds (`seconds <= 0`).
pub const TEMPORARY_STILL_MS: i64 = 5_000;

/// A laid-out text: a still frame or a marquee. The interface is binding for the daemon, and a
/// still text is a whole frame by design, so the size difference stays.
#[allow(clippy::large_enum_variant)]
pub enum Text {
    Still(Frame),
    Scroll(Scroll),
}

/// The size of the owner's text: Middle — cells of 8 rows like the stock clock's Middle
/// digits (4×7 plus the descenders' row), Large — cells of 10 rows like its Large digits
/// (5×9 plus the descenders' row).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextSize {
    #[default]
    Middle,
    Large,
}

impl TextSize {
    pub fn label(self) -> &'static str {
        match self {
            TextSize::Middle => "Middle",
            TextSize::Large => "Large",
        }
    }

    pub fn all() -> impl Iterator<Item = TextSize> {
        [TextSize::Middle, TextSize::Large].into_iter()
    }

    pub fn parse(label: &str) -> Option<TextSize> {
        TextSize::all().find(|s| s.label() == label)
    }

    /// The rows of a cell: Middle — the seven glyph rows plus the descenders' row; Large — the
    /// seven glyph rows with three continuation rows added, plus the descenders' row.
    fn cell_rows(self) -> usize {
        match self {
            TextSize::Middle => 8,
            TextSize::Large => 10,
        }
    }

    /// The X11 rows the continuation rows are added after: Middle stretches its seven glyph
    /// rows with one added row, Large with three.
    fn stretch_lines(self) -> &'static [usize] {
        match self {
            TextSize::Middle => &[4],
            TextSize::Large => &[1, 3, 5],
        }
    }

    /// The frame row a one-line text's cell starts at.
    fn single_y0(self) -> usize {
        match self {
            TextSize::Middle => 4,
            TextSize::Large => 3,
        }
    }

    /// The rows the clock raster's digits are tall in this size.
    fn digit_rows(self) -> usize {
        match self {
            TextSize::Middle => 7,
            TextSize::Large => 9,
        }
    }
}

/// The marquee: the text as pixel columns, one pixel a step to the left. A column's bits are
/// the pixels of the cell's rows, drawn from the row `y0` over `rows` rows.
pub struct Scroll {
    // Per character its cell's ink columns and one empty one (a space: three empties and one),
    // the last empty one dropped; bit `r` of a column is the pixel of the cell's row `r`.
    cols: Vec<u16>,
    step_ms: u16,
    // The frame row and the number of rows the cells occupy.
    y0: usize,
    rows: usize,
}

/// A space's width, in pixels.
const SPACE_W: usize = 3;

/// Draws the line of characters from `x0` in the cell rows `y0..y0 + size.cell_rows()`: the
/// cells' ink only, so their blank columns stay blank. Every non-space cell's columns
/// `x..x + w` go into `cells`.
fn draw_line(
    f: &mut Frame,
    chars: &[char],
    x0: usize,
    y0: usize,
    size: TextSize,
    digits: Option<&Font>,
    cells: &mut Vec<(usize, usize)>,
) {
    let mut x = x0;
    for &c in chars {
        if c == ' ' {
            x += SPACE_W + 1;
            continue;
        }
        let s = shape(c, size, digits).expect("the cleaned text holds only known characters");
        cells.push((x, x + s.w));
        for r in 0..size.cell_rows() {
            for dx in 0..s.w {
                if s.rows[r] >> dx & 1 != 0 {
                    let at = ((y0 + r) * WIDTH + x + dx) * 3;
                    f[at..at + 3].fill(255);
                }
            }
        }
        x += s.w + 1;
    }
}

/// The X11 rows of a glyph stretched by «continuation»: first the row bits are reversed — in
/// the X11 table the leftmost pixel is bit 4, here it is bit 0 — then between the rows `p − 1`
/// and `p` (`p` of `lines`) a row is added whose pixel lights when the row above lights and
/// the row below continues the stroke — in the same column, or in a neighbouring one whose
/// pixel above is empty (a bar on the stems stays one row, a diagonal gains a step).
fn stretched(rows: [u8; 7], lines: &[usize]) -> Vec<u16> {
    let mut out: Vec<u16> = rows
        .iter()
        .map(|&r| (0..5).fold(0u16, |v, b| v | u16::from(r & (1 << (4 - b)) != 0) << b))
        .collect();
    // The insertions go in, from the last one, so the earlier positions stay valid.
    for &p in lines.iter().rev() {
        let (above, below) = (out[p - 1], out[p]);
        let mut add = 0u16;
        for c in 0..5 {
            let up = above >> c & 1 != 0;
            let continued = below >> c & 1 != 0
                || (c > 0 && below >> (c - 1) & 1 != 0 && above >> (c - 1) & 1 == 0)
                || (below >> (c + 1) & 1 != 0 && above >> (c + 1) & 1 == 0);
            if up && continued {
                add |= 1 << c;
            }
        }
        out.insert(p, add);
    }
    out
}

/// One column for a Large four-pixel letter, after its second ink column, by the continuation
/// rule turned sideways: the pixel lights when the column to its left lights and the column to
/// its right continues the stroke — in the same row, or in a neighbouring one whose pixel to
/// the left is empty.
fn widened(rows: &[u16]) -> Vec<u16> {
    // The trimmed cell is four pixels wide; the column goes after the second ink column.
    const POS: usize = 2;
    let col = |n: usize| rows.get(n).map_or(0, |&r| r >> POS & 1);
    let col_left = |n: usize| rows.get(n).map_or(0, |&r| r >> (POS - 1) & 1);
    rows.iter()
        .enumerate()
        .map(|(n, &row)| {
            let (left, right) = (col_left(n) != 0, col(n) != 0);
            // The stroke continues: in the same row to the right, or a row down/up where the
            // right column lights and the left one does not (the diagonal's step).
            let add = left
                && (right
                    || (n > 0 && col(n - 1) != 0 && col_left(n - 1) == 0)
                    || (col(n + 1) != 0 && col_left(n + 1) == 0));
            (row & ((1 << POS) - 1)) | (u16::from(add) << POS) | ((row >> POS) << (POS + 1))
        })
        .collect()
}

/// A cell of a character: the ink as rows of bits — bit 0 a row's leftmost column — over the
/// cell's rows, and the ink width; the rows past the cell's height are empty.
struct Shape {
    rows: [u16; 10],
    w: usize,
}

/// The cell of `c`: a digit or the colon from the clock raster `digits` — but only when its
/// digit height matches the size — standing on the cell's first row, the colon centred in the
/// digit rows like the clock's time; everything else an X11 5×7 glyph stretched by
/// «continuation» and, in Large, widened when its ink is four columns.
fn shape(c: char, size: TextSize, digits: Option<&Font>) -> Option<Shape> {
    let mut rows = [0u16; 10];
    let raster = digits.filter(|f| f.digit(0).h == size.digit_rows());
    match (c, raster) {
        ('0'..='9' | ':', Some(font)) => {
            let g = match c {
                ':' => font.colon(),
                _ => font.digit(c.to_digit(10).unwrap() as u8),
            };
            let (mut first, mut last) = (g.w, 0);
            for x in 0..g.w {
                if (0..g.h).any(|y| g.lit[y * g.w + x]) {
                    first = first.min(x);
                    last = last.max(x);
                }
            }
            let y0 = match c {
                ':' => (size.digit_rows() - g.h) / 2,
                _ => 0,
            };
            let mut w = 0;
            for y in 0..g.h {
                for x in first..=last {
                    if g.lit[y * g.w + x] {
                        rows[y0 + y] |= 1 << (x - first);
                        w = w.max(x - first + 1);
                    }
                }
            }
            Some(Shape { rows, w })
        }
        (_, _) => {
            let g = Glyph::of(c)?;
            let mut v = stretched(g.0, size.stretch_lines());
            // Trim to the ink horizontally: the cell keeps no blank leading columns.
            let (mut first, mut last) = (5usize, 0usize);
            for row in &v {
                for col in 0..5 {
                    if row >> col & 1 != 0 {
                        first = first.min(col);
                        last = last.max(col);
                    }
                }
            }
            let mut w = 0;
            if first <= last {
                for row in v.iter_mut() {
                    *row >>= first;
                }
                w = last - first + 1;
                // In Large a four-pixel letter gains a column after its second; narrower and
                // wider characters keep their width.
                if size == TextSize::Large && w == 4 {
                    v = widened(&v);
                    w = v
                        .iter()
                        .map(|&r| 16 - r.leading_zeros() as usize)
                        .max()
                        .unwrap_or(0);
                }
            }
            for (r, &row) in v.iter().enumerate() {
                rows[r] = row;
            }
            Some(Shape { rows, w })
        }
    }
}

/// Two centered lines: the first in the rows 0–7, the second in 8–15. Only Middle splits; the
/// halves' widths come from the layout's single measuring pass. Both lines' cells go into
/// `cells`, sorted by `x`.
fn two_lines(
    l: &[char],
    r: &[char],
    l_w: usize,
    r_w: usize,
    digits: Option<&Font>,
    cells: &mut Vec<(usize, usize)>,
) -> Text {
    let mut f = [0; FRAME_BYTES];
    draw_line(
        &mut f,
        l,
        (WIDTH - l_w) / 2,
        0,
        TextSize::Middle,
        digits,
        cells,
    );
    draw_line(
        &mut f,
        r,
        (WIDTH - r_w) / 2,
        8,
        TextSize::Middle,
        digits,
        cells,
    );
    cells.sort_by_key(|&(x, _)| x);
    Text::Still(f)
}

/// Lays the text out by the rules of [`Text::layout`] and with it the columns of every
/// character's cell, `x..x + w` (a space is not a character; a two-line layout gives the
/// cells of both lines sorted by `x`; a marquee gives the cells of the whole text laid out
/// as a line is — one blank column between neighbours, a space four columns wide): the
/// strips the roll travels character by character.
pub fn layout_runs(
    text: &str,
    step_ms: u16,
    size: TextSize,
    digits: Option<&Font>,
) -> Option<(Text, Vec<(usize, usize)>)> {
    let step_ms = step_ms.clamp(SCROLL_MIN_MS, SCROLL_MAX_MS);
    let all: Vec<char> = text
        .chars()
        .filter(|&c| c == ' ' || (!c.is_control() && Glyph::of(c).is_some()))
        .collect();
    let start = all.iter().position(|&c| c != ' ')?;
    let end = all.iter().rposition(|&c| c != ' ')?;
    let chars = &all[start..=end];
    let n = chars.len();
    // Every character's width, once per layout; the running totals answer the width of any
    // slice of the text without reshaping its characters — the rules below compare the
    // sides of a cut a few dozen times.
    let mut pre = Vec::with_capacity(n + 1);
    let mut acc = 0;
    pre.push(0);
    for &c in chars {
        acc += if c == ' ' {
            SPACE_W
        } else {
            shape(c, size, digits).map_or(SPACE_W, |s| s.w)
        };
        pre.push(acc);
    }
    // The width of chars[a..b], its edge spaces trimmed out.
    let span = |a: usize, b: usize| pre[b] - pre[a] + (b - a).saturating_sub(1);
    // The bounds of chars[..i] and chars[i..] with their edge spaces trimmed.
    let left_end = |i: usize| {
        chars[..i]
            .iter()
            .rposition(|&c| c != ' ')
            .map_or(0, |p| p + 1)
    };
    let right_start = |i: usize| {
        chars[i..]
            .iter()
            .position(|&c| c != ' ')
            .map_or(n, |p| i + p)
    };
    let middle = size == TextSize::Middle;
    // The space whose sides are non-empty and at most a line wide without their edge spaces
    // (every space of a run gives the same sides, so the nearest to the middle wins), the
    // nearest one to the middle of the text (ties: the smaller index). Two lines exist only
    // in Middle: a ten-row Large cell does not fit twice into sixteen rows.
    let space = if middle {
        (0..n)
            .filter(|&i| chars[i] == ' ')
            .filter(|&i| {
                let (le, rs) = (left_end(i), right_start(i + 1));
                le > 0 && rs < n && span(0, le) <= WIDTH && span(rs, n) <= WIDTH
            })
            .min_by_key(|&i| (2 * i).abs_diff(n))
    } else {
        None
    };
    if let Some(i) = space {
        let (le, rs) = (left_end(i), right_start(i + 1));
        let mut cells = Vec::new();
        let t = two_lines(
            &chars[..le],
            &chars[rs..],
            span(0, le),
            span(rs, n),
            digits,
            &mut cells,
        );
        return Some((t, cells));
    }
    let total = span(0, n);
    if total <= WIDTH {
        let mut f = [0; FRAME_BYTES];
        let mut cells = Vec::new();
        draw_line(
            &mut f,
            chars,
            (WIDTH - total) / 2,
            size.single_y0(),
            size,
            digits,
            &mut cells,
        );
        return Some((Text::Still(f), cells));
    }
    if middle {
        // The cut in half by width: the index whose sides differ least (ties: the smaller
        // index), when both are at most a line wide.
        let mut best = None;
        for i in 1..n {
            let (le, rs) = (left_end(i), right_start(i));
            let d = span(0, le).abs_diff(span(rs, n));
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        if let Some((i, _)) = best
            && span(0, left_end(i)) <= WIDTH
            && span(right_start(i), n) <= WIDTH
        {
            let (le, rs) = (left_end(i), right_start(i));
            let mut cells = Vec::new();
            let t = two_lines(
                &chars[..le],
                &chars[rs..],
                span(0, le),
                span(rs, n),
                digits,
                &mut cells,
            );
            return Some((t, cells));
        }
    }
    let mut cells = Vec::new();
    let s = Scroll::of(chars, step_ms, size, digits, &mut cells);
    Some((Text::Scroll(s), cells))
}

impl Text {
    /// Lays the text out in `size`. Edge spaces are trimmed, control characters and characters
    /// without a glyph are skipped; nothing left — `None`. A character is as wide as its cell's
    /// ink, one blank column between neighbours. Middle: a text with a space whose sides are
    /// non-empty and at most a line wide goes on two lines at the space nearest the middle
    /// (rows 0–7 and 8–15); else the whole text that fits is one centered line (the rows 4–11
    /// in Middle, 3–12 in Large); else it is cut in half by width when both halves fit; else
    /// it is a marquee of one pixel a step. Large has no two lines: the text that fits is one
    /// tall centered line, wider — a marquee whose columns are the ten rows of the same cells.
    pub fn layout(text: &str, step_ms: u16, size: TextSize, digits: Option<&Font>) -> Option<Text> {
        layout_runs(text, step_ms, size, digits).map(|(t, _)| t)
    }

    /// The frame in the moment `t_ms` from the beginning and how long until it changes (>= 1;
    /// for a still text — `u64::MAX`).
    pub fn at(&self, t_ms: u64) -> (Frame, u64) {
        match self {
            Text::Still(f) => (*f, u64::MAX),
            Text::Scroll(s) => s.at(t_ms),
        }
    }

    /// Whether the text moves: a marquee does, a still frame does not.
    pub fn moves(&self) -> bool {
        matches!(self, Text::Scroll(_))
    }
}

impl Scroll {
    fn of(
        chars: &[char],
        step_ms: u16,
        size: TextSize,
        digits: Option<&Font>,
        cells: &mut Vec<(usize, usize)>,
    ) -> Scroll {
        let mut cols = Vec::new();
        for &c in chars {
            if c == ' ' {
                cols.extend([0u16; SPACE_W]);
            } else {
                let s =
                    shape(c, size, digits).expect("the cleaned text holds only known characters");
                cells.push((cols.len(), cols.len() + s.w));
                for dx in 0..s.w {
                    let mut col = 0u16;
                    for r in 0..size.cell_rows() {
                        if s.rows[r] >> dx & 1 != 0 {
                            col |= 1 << r;
                        }
                    }
                    cols.push(col);
                }
            }
            cols.push(0);
        }
        cols.pop();
        Scroll {
            cols,
            step_ms,
            y0: size.single_y0(),
            rows: size.cell_rows(),
        }
    }

    fn period_steps(&self) -> usize {
        self.cols.len() + 50
    }

    /// The period of the marquee in milliseconds: in, across, out and the empty screen.
    pub fn pass_ms(&self) -> u64 {
        u64::from(self.step_ms) * self.period_steps() as u64
    }

    /// The frame at the step `t_ms / step_ms`; the steps wrap by the period. The columns keep
    /// the cells' rows: the pixel of cell row `r` is drawn in the frame row `y0 + r`.
    fn at(&self, t_ms: u64) -> (Frame, u64) {
        let step = u64::from(self.step_ms);
        let k = (t_ms / step) % self.period_steps() as u64;
        let mut f = [0; FRAME_BYTES];
        for (i, &col) in self.cols.iter().enumerate() {
            let x = WIDTH as i64 - k as i64 + i as i64;
            if !(0..WIDTH as i64).contains(&x) {
                continue;
            }
            for r in 0..self.rows {
                if col >> r & 1 != 0 {
                    let at = ((self.y0 + r) * WIDTH + x as usize) * 3;
                    f[at..at + 3].fill(255);
                }
            }
        }
        (f, step - t_ms % step)
    }
}

/// How long a temporary text shows: `seconds > 0` — like a temporary face; otherwise one pass
/// of the marquee, or five seconds for a still text.
pub fn temporary_text_ms(text: &Text, seconds: i32) -> i64 {
    if seconds > 0 {
        return crate::clock::temporary_ms(seconds);
    }
    match text {
        Text::Scroll(s) => s.pass_ms() as i64,
        Text::Still(_) => TEMPORARY_STILL_MS,
    }
}

/// Rounds the speed setting and limits it to the range; `None` for NaN and infinities.
pub fn scroll_ms(v: f32) -> Option<u16> {
    if !v.is_finite() {
        return None;
    }
    Some(
        v.round()
            .clamp(f32::from(SCROLL_MIN_MS), f32::from(SCROLL_MAX_MS)) as u16,
    )
}

#[cfg(test)]
mod tests {
    use super::glyphs::GLYPHS;
    use super::*;

    /// The cells of the tests' characters as the rules draw them, written out by hand —
    /// the oracle of the pixel tests. Middle: eight rows; Large: ten.
    const MIDDLE: [(char, &[&str]); 9] = [
        (
            'М',
            &[
                "#..#", "####", "####", "#..#", "#..#", "#..#", "#..#", "....",
            ],
        ),
        (
            'О',
            &[
                ".##.", "#..#", "#..#", "#..#", "#..#", "#..#", ".##.", "....",
            ],
        ),
        (
            'Й',
            &[
                ".###.", ".....", "#...#", "#..##", "#...#", "##..#", "#...#", ".....",
            ],
        ),
        (
            'К',
            &[
                "#..#", "#.#.", "##..", "##..", "##..", "#.#.", "#..#", "....",
            ],
        ),
        (
            'А',
            &[
                ".##.", "#..#", "#..#", "####", "#..#", "#..#", "#..#", "....",
            ],
        ),
        (
            'С',
            &[
                ".##.", "#..#", "#...", "#...", "#...", "#..#", ".##.", "....",
            ],
        ),
        (
            'Н',
            &[
                "#..#", "#..#", "####", "#..#", "#..#", "#..#", "#..#", "....",
            ],
        ),
        ('!', &["#", "#", "#", "#", ".", ".", "#", "."]),
        (
            'И',
            &[
                "#...#", "#...#", "#..##", "#.#.#", "#.#.#", "##..#", "#...#", ".....",
            ],
        ),
    ];
    const LARGE: [(char, &[&str]); 10] = [
        (
            'С',
            &[
                ".###.", ".###.", "#...#", "#....", "#....", "#....", "#...#", "#...#", ".###.",
                ".....",
            ],
        ),
        (
            'Н',
            &[
                "#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#", "#...#", "#...#",
                ".....",
            ],
        ),
        (
            'Г',
            &[
                "#####", "#....", "#....", "#....", "#....", "#....", "#....", "#....", "#....",
                ".....",
            ],
        ),
        ('!', &["#", "#", "#", "#", "#", "#", ".", ".", "#", "."]),
        (
            'О',
            &[
                ".###.", ".###.", "#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
                ".....",
            ],
        ),
        (
            'Й',
            &[
                ".###.", ".....", ".....", "#...#", "#...#", "#..##", "##..#", "#...#", "#...#",
                ".....",
            ],
        ),
        (
            'К',
            &[
                "#...#", "#...#", "#..#.", "###..", "##...", "###..", "#..#.", "#..#.", "#...#",
                ".....",
            ],
        ),
        (
            'М',
            &[
                "#...#", "#...#", "#####", "#####", "#...#", "#...#", "#...#", "#...#", "#...#",
                ".....",
            ],
        ),
        (
            'И',
            &[
                "#...#", "#...#", "#...#", "#..##", "#..##", "#.#.#", "##..#", "#...#", "#...#",
                ".....",
            ],
        ),
        (
            'р',
            &[
                ".....", ".....", ".....", "####.", "#..#.", "#...#", "#...#", "#...#", "####.",
                "#....",
            ],
        ),
    ];
    // The synthetic clock font of `clockfont::test_font(w, h)`: digit 1 lights rows 0–1, the
    // other digits their whole cell, the colon is one pixel on rows 1 and h − 2 of its frame,
    // centred in the digit rows.
    const STOCK_MIDDLE: [(char, &[&str]); 5] = [
        (
            '1',
            &[
                "####", "####", "....", "....", "....", "....", "....", "....",
            ],
        ),
        (
            '2',
            &[
                "####", "####", "####", "####", "####", "####", "####", "....",
            ],
        ),
        (':', &[".", "#", ".", ".", ".", "#", ".", "."]),
        (
            '3',
            &[
                "####", "####", "####", "####", "####", "####", "####", "....",
            ],
        ),
        (
            '4',
            &[
                "####", "####", "####", "####", "####", "####", "####", "....",
            ],
        ),
    ];
    const STOCK_LARGE: [(char, &[&str]); 5] = [
        (
            '1',
            &[
                "#####", "#####", ".....", ".....", ".....", ".....", ".....", ".....", ".....",
                ".....",
            ],
        ),
        (
            '2',
            &[
                "#####", "#####", "#####", "#####", "#####", "#####", "#####", "#####", "#####",
                ".....",
            ],
        ),
        (':', &[".", "#", ".", ".", ".", ".", ".", "#", ".", "."]),
        (
            '3',
            &[
                "#####", "#####", "#####", "#####", "#####", "#####", "#####", "#####", "#####",
                ".....",
            ],
        ),
        (
            '4',
            &[
                "#####", "#####", "#####", "#####", "#####", "#####", "#####", "#####", "#####",
                ".....",
            ],
        ),
    ];

    fn lit(frame: &Frame, x: usize, y: usize) -> bool {
        frame[(y * WIDTH + x) * 3] != 0
    }

    /// Rows of bits as five-column pictures, bit 0 on the left.
    fn art(rows: &[u16]) -> Vec<String> {
        rows.iter()
            .map(|r| {
                (0..5)
                    .map(|b| if r & (1 << b) != 0 { '#' } else { '.' })
                    .collect()
            })
            .collect()
    }

    /// Pictures as rows of bits, bit 0 on the left, trimmed to the ink columns.
    fn bits(rows: &[&str]) -> Vec<u16> {
        let (left, right) = (
            rows.iter().filter_map(|r| r.find('#')).min().unwrap(),
            rows.iter().filter_map(|r| r.rfind('#')).max().unwrap(),
        );
        rows.iter()
            .map(|r| {
                (left..=right).fold(0, |v, x| {
                    v | u16::from(r.as_bytes()[x] == b'#') << (x - left)
                })
            })
            .collect()
    }

    /// Cells placed at their `x` from the row `y0`: what a line of text should equal.
    fn drawn(cells: &[(char, &[&str])], y0: usize, at: &[(char, usize)]) -> Frame {
        let mut f = [0; FRAME_BYTES];
        for &(c, x) in at {
            let rows = &cells.iter().find(|&&(cc, _)| cc == c).unwrap().1;
            for (y, row) in rows.iter().enumerate() {
                for (dx, ch) in row.chars().enumerate() {
                    if ch == '#' {
                        let i = ((y0 + y) * WIDTH + x + dx) * 3;
                        f[i..i + 3].fill(255);
                    }
                }
            }
        }
        f
    }

    /// The ink columns of a laid one-line text as bit patterns over the cell rows — the
    /// building block of the layout tests: one blank column between characters, five between
    /// words (a separator, the three of a space, a separator).
    fn columns(text: &str, size: TextSize) -> Vec<u16> {
        let mut cols = Vec::new();
        for (n, part) in text.split(' ').filter(|p| !p.is_empty()).enumerate() {
            if n > 0 {
                cols.extend([0; 4]);
            }
            for c in part.chars() {
                let f = Text::layout(&c.to_string(), 400, size, None)
                    .unwrap()
                    .at(0)
                    .0;
                let mut ink = Vec::new();
                for x in 0..WIDTH {
                    ink.push((0..size.cell_rows()).fold(0, |v, y| {
                        v | u16::from(lit(&f, x, size.single_y0() + y)) << y
                    }));
                }
                let (first, last) = (
                    ink.iter().position(|&v| v != 0).unwrap(),
                    ink.iter().rposition(|&v| v != 0).unwrap(),
                );
                cols.extend(&ink[first..=last]);
                cols.push(0);
            }
        }
        cols.pop();
        cols
    }

    /// A frame with `cols` drawn from `x` in the cell rows, as a marquee draws them.
    fn strip(cols: &[u16], x: i64, size: TextSize) -> Frame {
        let mut f = [0; FRAME_BYTES];
        for (i, &col) in cols.iter().enumerate() {
            let sx = x + i as i64;
            if (0..WIDTH as i64).contains(&sx) {
                for y in 0..size.cell_rows() {
                    if col & (1 << y) != 0 {
                        let at = ((size.single_y0() + y) * WIDTH + sx as usize) * 3;
                        f[at..at + 3].fill(255);
                    }
                }
            }
        }
        f
    }

    /// The frame moved by `dy` rows; what leaves the screen is lost.
    fn shifted(f: &Frame, dy: i64) -> Frame {
        let mut out = [0; FRAME_BYTES];
        for y in 0..crate::screen::HEIGHT as i64 {
            if (0..crate::screen::HEIGHT as i64).contains(&(y + dy)) {
                let (a, b) = (y as usize * WIDTH * 3, (y + dy) as usize * WIDTH * 3);
                out[b..b + WIDTH * 3].copy_from_slice(&f[a..a + WIDTH * 3]);
            }
        }
        out
    }

    /// A Middle two-line frame: each half centered in its rows 0–7 / 8–15.
    fn halves(top: &[u16], bottom: &[u16]) -> Frame {
        let (t, b) = (
            strip(top, ((WIDTH - top.len()) / 2) as i64, TextSize::Middle),
            strip(
                bottom,
                ((WIDTH - bottom.len()) / 2) as i64,
                TextSize::Middle,
            ),
        );
        let mut f = [0; FRAME_BYTES];
        for (i, (a, b)) in shifted(&t, -4).iter().zip(shifted(&b, 4)).enumerate() {
            f[i] = a | b;
        }
        f
    }

    #[test]
    fn the_lowercase_short_i_keeps_its_breve_off_the_stems() {
        // The font's й sets its two-row breve right on the и; the owner sees them merge
        // («маленькая буква Й также сливается»), so it gets the capital's shape: a bar, a blank
        // row, the font's и below it.
        assert_eq!(
            Glyph::of('й').map(|g| g.0),
            Some([0x0C, 0x00, 0x12, 0x16, 0x1A, 0x12, 0x00])
        );
        assert_eq!(
            Glyph::of('й').unwrap().row(1),
            0,
            "a blank row between the breve and и"
        );
        assert_eq!(Glyph::of('й').unwrap().ink(), (0, 4));
    }

    #[test]
    fn the_capital_short_i_keeps_its_breve_off_the_stems() {
        // The font draws И's diagonal as a block and Й's breve as one pixel fused with the
        // top-left corner («Й отображается неверно», the owner, 25 December 2026): a capital
        // leaves no row above it. Here Й gives its top row to the breve, leaves a blank row
        // under it — the owner: without the gap the bar merges with the letter — and fits И
        // into the four rows below; both stay as wide as the font's.
        assert_eq!(
            Glyph::of('И').map(|g| g.0),
            Some([0x11, 0x11, 0x13, 0x15, 0x19, 0x11, 0x00])
        );
        assert_eq!(
            Glyph::of('Й').map(|g| g.0),
            Some([0x0E, 0x00, 0x11, 0x13, 0x19, 0x11, 0x00])
        );
        assert_eq!(
            Glyph::of('Й').unwrap().row(0) & 0x11,
            0,
            "the breve is off the stems"
        );
        assert_eq!(
            Glyph::of('Й').unwrap().row(1),
            0,
            "a blank row between the breve and И"
        );
        assert_eq!(Glyph::of('Й').unwrap().ink(), (0, 5));
        assert_eq!(Glyph::of('И').unwrap().ink(), (0, 5));
    }

    #[test]
    fn the_glyphs_are_the_x11_5x7_ones() {
        assert_eq!(
            Glyph::of('A').map(|g| g.0),
            Some([0x0C, 0x12, 0x12, 0x1E, 0x12, 0x12, 0x00])
        );
        assert_eq!(
            Glyph::of('Д').map(|g| g.0),
            Some([0x06, 0x0A, 0x0A, 0x0A, 0x0A, 0x1E, 0x12])
        );
        assert_eq!(
            Glyph::of('1').map(|g| g.0),
            Some([0x04, 0x0C, 0x04, 0x04, 0x04, 0x0E, 0x00])
        );
        assert!(Glyph::of(' ').unwrap().0.iter().all(|&r| r == 0));
        for c in "Ёё№—–…«»„“°ABCabc0".chars() {
            assert!(Glyph::of(c).is_some(), "{c}");
        }
        assert_eq!(Glyph::of('€'), None);
        assert_eq!(GLYPHS.len(), 170);
        for (c, rows) in GLYPHS {
            assert!(rows.iter().all(|&r| r < 32), "U+{:04X}", c as u32);
        }
        // The ink: the first lit column of the cell and how many are lit.
        assert_eq!(Glyph::of('1').unwrap().ink(), (1, 3));
        assert_eq!(Glyph::of(':').unwrap().ink(), (1, 2));
        assert_eq!(Glyph::of('!').unwrap().ink(), (2, 1));
        assert_eq!(Glyph::of('A').unwrap().ink(), (0, 4));
        assert_eq!(Glyph::of(' ').unwrap().ink(), (0, 0));
    }

    #[test]
    fn the_text_size_labels_round_trip() {
        let labels: Vec<_> = TextSize::all().map(TextSize::label).collect();
        assert_eq!(labels, ["Middle", "Large"]);
        assert_eq!(TextSize::parse("Large"), Some(TextSize::Large));
        assert_eq!(TextSize::parse("Small"), None);
        assert_eq!(TextSize::default(), TextSize::Middle);
    }

    #[test]
    fn a_continued_row_keeps_bars_thin_and_diagonals_whole() {
        // The bar of А lies on its stems and stays one row; the diagonal of К gains a step on
        // every added row and is never cut; a descender keeps its own last row. `stretched`
        // keeps the X11 cell, five columns; the pictures below are before the ink is trimmed.
        assert_eq!(
            art(&stretched(Glyph::of('А').unwrap().0, &[4])),
            [
                ".##..", "#..#.", "#..#.", "####.", "#..#.", "#..#.", "#..#.", "....."
            ]
        );
        assert_eq!(
            art(&stretched(Glyph::of('К').unwrap().0, &[1, 3, 5])),
            [
                "#..#.", "#..#.", "#.#..", "##...", "##...", "##...", "#.#..", "#.#..", "#..#.",
                "....."
            ]
        );
        assert_eq!(
            art(&stretched(Glyph::of('р').unwrap().0, &[4])),
            [
                ".....", ".....", "###..", "#..#.", "#..#.", "#..#.", "###..", "#...."
            ]
        );
        // In Large a four-pixel letter gains a column after its second: stems move apart, the
        // bar grows with them.
        assert_eq!(
            art(&widened(&bits(&[
                "#..#", "#..#", "#.#.", "##..", "##..", "##..", "#.#.", "#.#.", "#..#", "....",
            ]))),
            [
                "#...#", "#...#", "#..#.", "###..", "##...", "###..", "#..#.", "#..#.", "#...#",
                "....."
            ]
        );
        // Narrow and wide characters keep their width in Large.
        assert_eq!(shape('Т', TextSize::Large, None).unwrap().w, 3);
        assert_eq!(shape('!', TextSize::Large, None).unwrap().w, 1);
        assert_eq!(shape('Й', TextSize::Large, None).unwrap().w, 5);
        assert_eq!(shape('Ж', TextSize::Large, None).unwrap().w, 5);
    }

    #[test]
    fn the_clock_digits_stand_as_the_clock_draws_them() {
        // Middle: cells four wide, 21 pixels at x 2, the line in the frame rows 4–11; the
        // synthetic colon lands on the cell rows 1 and 5.
        let font = crate::clockfont::test_font(4, 7);
        assert_eq!(
            Text::layout("12:34", 400, TextSize::Middle, Some(&font))
                .unwrap()
                .at(0)
                .0,
            drawn(
                &STOCK_MIDDLE,
                4,
                &[('1', 2), ('2', 7), (':', 12), ('3', 14), ('4', 19)]
            )
        );
        // Large: cells five wide, 25 pixels at x 0, the line in the rows 3–12.
        let font = crate::clockfont::test_font(5, 9);
        assert_eq!(
            Text::layout("12:34", 400, TextSize::Large, Some(&font))
                .unwrap()
                .at(0)
                .0,
            drawn(
                &STOCK_LARGE,
                3,
                &[('1', 0), ('2', 6), (':', 12), ('3', 14), ('4', 20)]
            )
        );
    }

    #[test]
    fn the_letters_are_thin_cells_as_tall_as_the_digits() {
        assert_eq!(
            Text::layout("МОЙКА", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0,
            drawn(
                &MIDDLE,
                4,
                &[('М', 0), ('О', 5), ('Й', 10), ('К', 16), ('А', 21)]
            )
        );
        // One line in Large, 23 pixels at x 1, the cells in the rows 3–12.
        assert_eq!(
            Text::layout("С НГ!", 400, TextSize::Large, None)
                .unwrap()
                .at(0)
                .0,
            drawn(&LARGE, 3, &[('С', 1), ('Н', 11), ('Г', 17), ('!', 23)])
        );
        // Every hand-written cell of both tables equals the rules' shape — the rows as
        // pictures, the ink width the rows' picture width — bit 0 the leftmost column, and
        // nothing lights past the cell's rows.
        for (size, cells) in [
            (TextSize::Middle, &MIDDLE[..]),
            (TextSize::Large, &LARGE[..]),
        ] {
            for (c, rows) in cells.iter() {
                let s = shape(*c, size, None).unwrap();
                let picture = bits(rows);
                assert_eq!(&s.rows[..size.cell_rows()], &picture[..], "{c} {size:?}");
                assert_eq!(s.w, rows[0].len(), "{c} {size:?}");
                assert!(
                    s.rows[size.cell_rows()..].iter().all(|&r| r == 0),
                    "{c} {size:?}"
                );
            }
        }
    }

    #[test]
    fn the_digits_fall_back_to_the_font_when_the_clock_raster_is_missing_or_of_another_height() {
        let with = Text::layout(
            "12:34",
            400,
            TextSize::Middle,
            Some(&crate::clockfont::test_font(4, 7)),
        )
        .unwrap()
        .at(0)
        .0;
        let none = Text::layout("12:34", 400, TextSize::Middle, None)
            .unwrap()
            .at(0)
            .0;
        // The raster's 1 is a four-pixel block; the font's 1 starts one column in.
        assert!(lit(&with, 2, 4) && !lit(&none, 2, 4));
        // A raster of another height is ignored altogether: the same picture as without one.
        let short = crate::clockfont::test_font(3, 5);
        assert_eq!(
            Text::layout("12:34", 400, TextSize::Middle, Some(&short))
                .unwrap()
                .at(0)
                .0,
            none
        );
    }

    #[test]
    fn a_text_that_fits_is_one_line_in_the_middle() {
        // Edge spaces are trimmed, the rest centred: « Hi » is «Hi», eight pixels at x 8.
        assert_eq!(
            Text::layout(" Hi ", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0,
            strip(&columns("Hi", TextSize::Middle), 8, TextSize::Middle)
        );
        assert!(Text::layout("  ", 400, TextSize::Middle, None).is_none());
    }

    #[test]
    fn a_text_lays_out_by_the_same_rules_in_the_new_cells() {
        for size in [TextSize::Middle, TextSize::Large] {
            let cols = columns("Hi", size);
            let f = Text::layout("Hi", 400, size, None).unwrap().at(0).0;
            assert_eq!(
                f,
                strip(&cols, ((WIDTH - cols.len()) / 2) as i64, size),
                "{size:?}"
            );
        }
        // Two lines in Middle at the fitting space: each a one-line picture moved to its half
        // of the screen, no blank row between them.
        assert_eq!(
            Text::layout("С НГ!", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0,
            halves(
                &columns("С", TextSize::Middle),
                &columns("НГ!", TextSize::Middle)
            )
        );
        // In Large the same text is one line.
        assert!(matches!(
            Text::layout("С НГ!", 400, TextSize::Large, None),
            Some(Text::Still(_))
        ));
    }

    #[test]
    fn a_marquee_runs_on_the_new_cells() {
        // «МОЙКА» in Large is 29 columns — a marquee of 29 + 50 = 79 steps; at step 25 its first
        // 25 columns fill the screen from the left edge, from step 54 it is gone.
        let t = Text::layout("МОЙКА", 400, TextSize::Large, None).unwrap();
        let Text::Scroll(s) = &t else {
            panic!("a marquee");
        };
        assert_eq!(s.pass_ms(), 400 * 79);
        assert_eq!(
            t.at(400 * 25).0,
            strip(&columns("МОЙКА", TextSize::Large), 0, TextSize::Large)
        );
        assert_eq!(t.at(400 * 78).0, [0; FRAME_BYTES], "gone to the left");
        // In Middle the same word is still one line.
        assert!(matches!(
            Text::layout("МОЙКА", 400, TextSize::Middle, None),
            Some(Text::Still(_))
        ));
    }

    #[test]
    fn a_text_with_a_fitting_space_is_two_lines_at_the_space_nearest_the_middle() {
        // «Temp 21°»: the space nearest the middle splits it; the halves sit in the rows 0–7
        // and 8–15, no blank row between.
        assert_eq!(
            Text::layout("Temp 21°", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0[..],
            halves(
                &columns("Temp", TextSize::Middle),
                &columns("21°", TextSize::Middle)
            )[..]
        );
        // A run of spaces gives its spaces the same sides; the sides lose their edge spaces.
        assert_eq!(
            Text::layout("Hi  Bob", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0[..],
            halves(
                &columns("Hi", TextSize::Middle),
                &columns("Bob", TextSize::Middle)
            )[..]
        );
        // «123456 7»: the only space's side is 28 pixels — too wide for a line; the cut in
        // half by width gives «1234» / «56 7».
        assert_eq!(
            Text::layout("123456 7", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0[..],
            halves(
                &columns("1234", TextSize::Middle),
                &columns("56 7", TextSize::Middle)
            )[..]
        );
    }

    #[test]
    fn a_text_without_a_space_is_cut_in_half_when_too_wide() {
        assert_eq!(
            Text::layout("ABCDEFGH", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0[..],
            halves(
                &columns("ABCD", TextSize::Middle),
                &columns("EFGH", TextSize::Middle)
            )[..]
        );
        assert_eq!(
            Text::layout("123456", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0[..],
            halves(
                &columns("123", TextSize::Middle),
                &columns("456", TextSize::Middle)
            )[..]
        );
    }

    #[test]
    fn an_unknown_character_takes_no_place() {
        // «A€B»: the character without a glyph takes no place; «AB» centered.
        assert_eq!(
            Text::layout("A€B", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0[..],
            strip(&columns("AB", TextSize::Middle), 8, TextSize::Middle)[..]
        );
        assert!(
            Text::layout(" € ", 400, TextSize::Middle, None).is_none(),
            "nothing to show"
        );
        assert!(Text::layout("  ", 400, TextSize::Middle, None).is_none());
    }

    #[test]
    fn a_long_text_scrolls_one_pixel_a_step_and_goes_round() {
        // Twelve characters, 58 columns of cells; a period of 58 + 50 = 108 steps.
        let cols = columns("ABCDEFGHIJKL", TextSize::Middle);
        assert_eq!(cols.len(), 58);
        let t = Text::layout("ABCDEFGHIJKL", 400, TextSize::Middle, None).unwrap();
        assert!(matches!(t, Text::Scroll(_)));
        assert!(t.moves());
        assert_eq!(t.at(0).1, 400);
        assert_eq!(
            t.at(400 * 25).0,
            strip(&cols[..25], 0, TextSize::Middle),
            "the first 25 columns; F would start at the edge"
        );
        assert_eq!(t.at(400 * 83).0, [0; FRAME_BYTES], "gone to the left");
        assert_eq!(t.at(400 * 107).0, [0; FRAME_BYTES]);
        assert_eq!(
            t.at(400 * 108).0,
            t.at(7).0,
            "one period later: where it began"
        );
        let Text::Scroll(s) = &t else {
            panic!("a marquee");
        };
        assert_eq!(s.pass_ms(), 400 * 108);
    }

    #[test]
    fn a_temporary_text_stays_five_seconds_or_one_pass() {
        let still = Text::layout("Hi", 400, TextSize::Middle, None).unwrap();
        assert_eq!(temporary_text_ms(&still, 0), 5_000);
        assert_eq!(temporary_text_ms(&still, 10), 10_000);
        assert_eq!(temporary_text_ms(&still, 9_999), 3_600_000);
        let scroll = Text::layout("ABCDEFGHIJKL", 400, TextSize::Middle, None).unwrap();
        assert_eq!(temporary_text_ms(&scroll, -1), 400 * 108);
        assert_eq!(temporary_text_ms(&scroll, 3), 3_000);
    }

    #[test]
    fn the_scroll_speed_is_clamped_to_its_range() {
        assert_eq!(scroll_ms(400.0), Some(400));
        assert_eq!(scroll_ms(10.0), Some(100));
        assert_eq!(scroll_ms(9_999.0), Some(2_000));
        assert_eq!(scroll_ms(149.6), Some(150));
        assert_eq!(scroll_ms(f32::NAN), None);
        assert_eq!(scroll_ms(f32::INFINITY), None);
    }

    /// The screen columns a frame lights.
    fn lit_cols(f: &Frame) -> Vec<usize> {
        (0..WIDTH)
            .filter(|&x| (0..crate::screen::HEIGHT).any(|y| lit(f, x, y)))
            .collect()
    }

    /// The columns the runs cover.
    fn covered(runs: &[(usize, usize)]) -> Vec<usize> {
        (0..WIDTH)
            .filter(|&x| runs.iter().any(|&(a, b)| a <= x && x < b))
            .collect()
    }

    #[test]
    fn the_layout_gives_the_cells_of_every_character() {
        // «12:34» in Middle, the stock raster: five cells, the colon one wide, exactly one
        // empty column between neighbours; the cells' union is exactly the frame's lit
        // columns, and `Text::layout` gives the same frame.
        let font = crate::clockfont::test_font(4, 7);
        let (t, runs) = layout_runs("12:34", 400, TextSize::Middle, Some(&font)).unwrap();
        assert_eq!(runs, vec![(2, 6), (7, 11), (12, 13), (14, 18), (19, 23)]);
        let f = t.at(0).0;
        assert_eq!(covered(&runs), lit_cols(&f));
        assert_eq!(
            Text::layout("12:34", 400, TextSize::Middle, Some(&font))
                .unwrap()
                .at(0)
                .0,
            f
        );

        // «С НГ!» on two lines: the cells of both, sorted by x — «С» from the top half, the
        // rest from the bottom one.
        let (t, runs) = layout_runs("С НГ!", 400, TextSize::Middle, None).unwrap();
        let f = t.at(0).0;
        assert_eq!(
            f,
            halves(
                &columns("С", TextSize::Middle),
                &columns("НГ!", TextSize::Middle)
            )
        );
        assert_eq!(
            Text::layout("С НГ!", 400, TextSize::Middle, None)
                .unwrap()
                .at(0)
                .0,
            f
        );
        let w = |c| shape(c, TextSize::Middle, None).unwrap().w;
        let mut want = vec![((WIDTH - w('С')) / 2, (WIDTH - w('С')) / 2 + w('С'))];
        let bx = (WIDTH - (w('Н') + 1 + w('Г') + 1 + w('!'))) / 2;
        want.extend([
            (bx, bx + w('Н')),
            (bx + w('Н') + 1, bx + w('Н') + 1 + w('Г')),
            (bx + w('Н') + w('Г') + 2, bx + w('Н') + w('Г') + 2 + w('!')),
        ]);
        want.sort_unstable_by_key(|&(x, _)| x);
        assert_eq!(runs, want, "the cells of both lines");
        assert_eq!(covered(&runs), lit_cols(&f));

        // «Привет, мир!» is a marquee in Large: the cells of the whole text, as `columns`
        // lays them out.
        let (t, runs) = layout_runs("Привет, мир!", 400, TextSize::Large, None).unwrap();
        assert!(matches!(t, Text::Scroll(_)));
        let mut want = Vec::new();
        let mut x = 0;
        for c in "Привет, мир!".chars() {
            if c == ' ' {
                x += SPACE_W + 1;
            } else {
                let cw = shape(c, TextSize::Large, None).unwrap().w;
                want.push((x, x + cw));
                x += cw + 1;
            }
        }
        assert_eq!(runs, want);
        assert_eq!(
            Text::layout("Привет, мир!", 400, TextSize::Large, None)
                .unwrap()
                .at(0)
                .0,
            t.at(0).0
        );
    }
}
