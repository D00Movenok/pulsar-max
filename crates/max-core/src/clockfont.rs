//! The station's clock fonts are the GIF files io.sdk draws its clock with: frame 0 is the colon,
//! frames 1-10 are the digits (2026-12-23-clock-face-design.md, "Шрифты и рендер"). This decodes
//! that subset on the host and lays `HH:MM` out on the 25x16 screen.

use crate::screen::{FRAME_BYTES, Frame, HEIGHT, WIDTH};

/// Which of the station's three clock fonts a face uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Large,
    Middle,
    Small,
}

impl Size {
    pub fn file(self) -> &'static str {
        match self {
            Size::Large => "clock_large.gif",
            Size::Middle => "clock_middle.gif",
            Size::Small => "clock_small.gif",
        }
    }
}

/// A glyph row by row: `lit` marks the pixels drawn white; everything else stays black.
#[derive(Debug)]
pub struct Glyph {
    pub w: usize,
    pub h: usize,
    pub lit: Vec<bool>,
}

impl Glyph {
    /// The bounding rectangle of the lit pixels: the colon is its two dots, not the whole frame.
    fn trimmed(pixels: &[bool], w: usize) -> Option<Glyph> {
        let (mut top, mut bottom, mut left, mut right) = (usize::MAX, 0, usize::MAX, 0);
        for (i, &lit) in pixels.iter().enumerate() {
            if lit {
                let (x, y) = (i % w, i / w);
                top = top.min(y);
                bottom = bottom.max(y);
                left = left.min(x);
                right = right.max(x);
            }
        }
        if top == usize::MAX {
            return None;
        }
        let (cw, ch) = (right - left + 1, bottom - top + 1);
        let mut lit = vec![false; cw * ch];
        for y in top..=bottom {
            for x in left..=right {
                lit[(y - top) * cw + (x - left)] = pixels[y * w + x];
            }
        }
        Some(Glyph { w: cw, h: ch, lit })
    }
}

/// A parsed font: the colon and the ten digits, all the digits one size.
#[derive(Debug)]
pub struct Font {
    colon: Glyph,
    digits: [Glyph; 10],
}

impl Font {
    /// Decodes a font GIF. The global palette is required; extensions other than the graphics
    /// control block are skipped; interlaced frames and local color tables are errors. At least
    /// 11 frames must parse, extra ones are ignored. A pixel is lit when it is not transparent,
    /// its index is in the palette and max(r, g, b) >= 128.
    pub fn parse(gif: &[u8]) -> Result<Font, String> {
        if gif.len() < 13 || (!gif.starts_with(b"GIF87a") && !gif.starts_with(b"GIF89a")) {
            return Err("not a GIF87a/GIF89a file".into());
        }
        let flags = gif[10];
        if flags & 0x80 == 0 {
            return Err("no global color table".into());
        }
        let colors = 2usize << (flags & 7);
        if gif.len() < 13 + colors * 3 {
            return Err("truncated GIF".into());
        }
        let mut palette = Vec::with_capacity(colors);
        for i in 0..colors {
            palette.push([gif[13 + i * 3], gif[13 + i * 3 + 1], gif[13 + i * 3 + 2]]);
        }
        let mut p = 13 + colors * 3;
        let mut transparent: Option<u8> = None;
        let mut frames: Vec<(usize, usize, Vec<bool>)> = Vec::new();
        while p < gif.len() {
            match gif[p] {
                0x21 => {
                    let label = *gif.get(p + 1).ok_or("truncated GIF")?;
                    p += 2;
                    let block = sub_blocks(gif, &mut p)?;
                    if label == 0xF9 {
                        // Every new GCE replaces the previous one; without the transparency flag
                        // there is no transparent index, and a too short block says the same.
                        if block.len() >= 4 {
                            transparent = (block[0] & 1 != 0).then_some(block[3]);
                        } else {
                            transparent = None;
                        }
                    }
                }
                0x2C => {
                    if p + 11 > gif.len() {
                        return Err("truncated GIF".into());
                    }
                    let (iw, ih) = (
                        u16::from_le_bytes([gif[p + 5], gif[p + 6]]) as usize,
                        u16::from_le_bytes([gif[p + 7], gif[p + 8]]) as usize,
                    );
                    // A corrupt size must not reach decode_lzw, which would allocate for w * h.
                    if iw == 0 || ih == 0 || iw > WIDTH || ih > HEIGHT {
                        return Err(format!(
                            "frame {iw}x{ih} does not fit the {WIDTH}x{HEIGHT} screen"
                        ));
                    }
                    let f = gif[p + 9];
                    if f & 0x40 != 0 {
                        return Err("interlaced frames are not supported".into());
                    }
                    if f & 0x80 != 0 {
                        return Err("local color tables are not supported".into());
                    }
                    let min_code_size = gif[p + 10];
                    if !(2..=8).contains(&min_code_size) {
                        return Err(format!(
                            "minimal LZW code size {min_code_size} out of range"
                        ));
                    }
                    p += 11;
                    let data = sub_blocks(gif, &mut p)?;
                    let pixels = decode_lzw(&data, min_code_size, iw * ih)?;
                    // A short frame would make render_time index past the glyph and panic.
                    if pixels.len() < iw * ih {
                        return Err(format!("frame {iw}x{ih} holds {} pixels", pixels.len()));
                    }
                    let lit = pixels
                        .into_iter()
                        .map(|i| {
                            Some(i) != transparent
                                && usize::from(i) < palette.len()
                                && palette[usize::from(i)].iter().max().copied() >= Some(128)
                        })
                        .collect();
                    frames.push((iw, ih, lit));
                    transparent = None;
                }
                0x3B => break,
                other => return Err(format!("unexpected block {other:#x} at byte {p}")),
            }
        }
        if frames.len() < 11 {
            return Err(format!(
                "a clock font needs 11 frames, got {}",
                frames.len()
            ));
        }
        let (digit_w, digit_h) = (frames[1].0, frames[1].1);
        if digit_w == 0 || digit_h == 0 || 4 * digit_w + 5 > WIDTH || digit_h > HEIGHT {
            return Err(format!(
                "digits {digit_w}x{digit_h} do not fit the {WIDTH}x{HEIGHT} screen"
            ));
        }
        let mut digits: [Glyph; 10] = std::array::from_fn(|_| Glyph {
            w: 0,
            h: 0,
            lit: Vec::new(),
        });
        for (i, frame) in frames[1..11].iter().enumerate() {
            if (frame.0, frame.1) != (digit_w, digit_h) {
                return Err("the digit frames differ in size".into());
            }
            // Frame k (1-10) holds digit k - 1, like the stock fonts: frame 1 is `0`, frame 10
            // is `9`.
            digits[i] = Glyph {
                w: frame.0,
                h: frame.1,
                lit: frame.2.clone(),
            };
        }
        let colon =
            Glyph::trimmed(&frames[0].2, frames[0].0).ok_or("the colon frame has no lit pixels")?;
        if colon.w != 1 {
            return Err(format!("the colon is {} pixels wide", colon.w));
        }
        if colon.h > digit_h {
            return Err("the colon is taller than the digits".into());
        }
        Ok(Font { colon, digits })
    }

    /// The digit `d`, 0..=9.
    pub fn digit(&self, d: u8) -> &Glyph {
        &self.digits[usize::from(d)]
    }

    pub fn colon(&self) -> &Glyph {
        &self.colon
    }
}

/// Lays `HH:MM` out, centered on the screen, lit pixels white and the rest black. Without the
/// leading zero an hour below ten drops its tens: three cells instead of four.
pub fn render_time(font: &Font, hour: u8, minute: u8, colon_on: bool, leading_zero: bool) -> Frame {
    let digit0 = font.digit(0);
    let (w, h) = (digit0.w, digit0.h);
    let short = !leading_zero && hour < 10;
    // One blank column between every pair of neighbours and on both sides of the colon, like
    // io.sdk's own clock (measured on the station, "23:18", middle font: digits 2, 7, 14, 19,
    // colon 12); digits drawn cell to cell touch where a glyph fills its cell.
    let x0 = if short {
        (WIDTH - (3 * w + 4)) / 2
    } else {
        (WIDTH - (4 * w + 5)) / 2
    };
    let y0 = (HEIGHT - h) / 2;
    let mut frame = [0u8; FRAME_BYTES];
    let draw = |glyph: &Glyph, x: usize, y: usize, frame: &mut Frame| {
        for row in 0..glyph.h {
            for col in 0..glyph.w {
                if !glyph.lit[row * glyph.w + col] {
                    continue;
                }
                let at = ((y + row) * WIDTH + x + col) * 3;
                frame[at..at + 3].fill(255);
            }
        }
    };
    if short {
        // The hour's ones, the minute's tens, the minute's ones.
        for (d, dx) in [
            (hour % 10, 0),
            (minute / 10, w + 3),
            (minute % 10, 2 * w + 4),
        ] {
            draw(font.digit(d), x0 + dx, y0, &mut frame);
        }
    } else {
        for (d, dx) in [
            (hour / 10, 0),
            (hour % 10, w + 1),
            (minute / 10, 2 * w + 4),
            (minute % 10, 3 * w + 5),
        ] {
            draw(font.digit(d), x0 + dx, y0, &mut frame);
        }
    }
    if colon_on {
        let colon = font.colon();
        // Centering the trimmed colon in the digit cell puts its rows where they were in the
        // file only while its dots are symmetric in the cell; the stock fonts' are (rows 2 and
        // 6 of 9, 2 and 4 of 7, 1 and 3 of 5).
        let cx = if short { x0 + w + 1 } else { x0 + 2 * w + 2 };
        draw(colon, cx, y0 + (h - colon.h) / 2, &mut frame);
    }
    frame
}

fn sub_blocks(gif: &[u8], p: &mut usize) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    loop {
        let len = *gif.get(*p).ok_or("truncated GIF")?;
        *p += 1;
        if len == 0 {
            return Ok(data);
        }
        let end = *p + usize::from(len);
        if end > gif.len() {
            return Err("truncated GIF".into());
        }
        data.extend_from_slice(&gif[*p..end]);
        *p = end;
    }
}

fn decode_lzw(data: &[u8], min_code_size: u8, count: usize) -> Result<Vec<u8>, String> {
    let clear = 1 << min_code_size;
    let end = clear + 1;
    let mut table: Vec<Vec<u8>> = vec![Vec::new(); 4096];
    for (i, slot) in table.iter_mut().enumerate().take(clear) {
        *slot = vec![i as u8];
    }
    let (mut size, mut next) = (min_code_size as usize + 1, end + 1);
    let (mut out, mut prev, mut acc, mut bits) =
        (Vec::with_capacity(count), None::<usize>, 0u32, 0usize);
    let mut data = data.iter();
    loop {
        while bits < size {
            let Some(&b) = data.next() else {
                return Err("truncated LZW data".into());
            };
            acc |= u32::from(b) << bits;
            bits += 8;
        }
        let code = (acc & ((1 << size) - 1)) as usize;
        acc >>= size;
        bits -= size;
        if code == clear {
            size = min_code_size as usize + 1;
            next = end + 1;
            prev = None;
            continue;
        }
        if code == end {
            break;
        }
        let entry = match prev {
            Some(p) if code == next => {
                let mut e = table[p].clone();
                e.push(table[p][0]);
                e
            }
            _ if code < next => table[code].clone(),
            _ => return Err(format!("LZW code {code} out of range")),
        };
        if let Some(p) = prev
            && next < 4096
        {
            table[next] = table[p].clone();
            table[next].push(entry[0]);
            next += 1;
            if next == 1 << size && size < 12 {
                size += 1;
            }
        }
        out.extend_from_slice(&entry);
        prev = Some(code);
        if out.len() >= count {
            break;
        }
    }
    out.truncate(count);
    Ok(out)
}

/// Builds a synthetic font for other modules' tests: `font_gif` and its helpers stay private
/// to `tests`.
#[cfg(test)]
pub(crate) fn test_font(w: usize, h: usize) -> Font {
    Font::parse(&tests::font_gif(w, h, None, 0)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAL: [[u8; 3]; 3] = [[14, 14, 14], [255, 255, 255], [100, 100, 100]];

    /// Greedy GIF LZW encoder: a prefix+byte table, a growing code size, LSB-first bits and no
    /// sub-blocks (gif() wraps the result into sub-blocks).
    fn lzw(pixels: &[u8], min_code_size: u8) -> Vec<u8> {
        let clear = 1u16 << min_code_size;
        let end = clear + 1;
        let mut table: std::collections::HashMap<(u16, u8), u16> = std::collections::HashMap::new();
        let mut next = end + 1;
        let mut size = usize::from(min_code_size) + 1;
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0usize);
        fn push_code(out: &mut Vec<u8>, acc: &mut u32, bits: &mut usize, size: usize, code: u16) {
            *acc |= u32::from(code) << *bits;
            *bits += size;
            while *bits >= 8 {
                out.push((*acc & 0xFF) as u8);
                *acc >>= 8;
                *bits -= 8;
            }
        }
        push_code(&mut out, &mut acc, &mut bits, size, clear);
        let mut prefix: Option<u16> = None;
        for &b in pixels {
            match prefix {
                None => prefix = Some(u16::from(b)),
                Some(p) => {
                    if let Some(&code) = table.get(&(p, b)) {
                        prefix = Some(code);
                    } else {
                        push_code(&mut out, &mut acc, &mut bits, size, p);
                        if next < 4096 {
                            table.insert((p, b), next);
                            next += 1;
                            // The GIF encoder grows the code size one code later than the decoder.
                            if next > (1 << size) as u16 && size < 12 {
                                size += 1;
                            }
                        }
                        prefix = Some(u16::from(b));
                    }
                }
            }
        }
        if let Some(p) = prefix {
            push_code(&mut out, &mut acc, &mut bits, size, p);
        }
        push_code(&mut out, &mut acc, &mut bits, size, end);
        if bits > 0 {
            out.push((acc & 0xFF) as u8);
        }
        out
    }

    /// Build a GIF89a file with a 5x9 logical screen, the palette padded to a power of two, a
    /// NETSCAPE2.0 loop extension and, per frame, a GCE (disposal 2, `transparent`) and a
    /// descriptor with `image_flags`; the pixels go into <=255-byte sub-blocks.
    fn gif(
        palette: &[[u8; 3]],
        transparent: Option<u8>,
        image_flags: u8,
        frames: &[(u16, u16, usize, usize, Vec<u8>)],
    ) -> Vec<u8> {
        let mut bits = 1usize;
        while (1usize << bits) < palette.len() {
            bits += 1;
        }
        let mut out = Vec::from(b"GIF89a".as_slice());
        out.extend(5u16.to_le_bytes());
        out.extend(9u16.to_le_bytes());
        out.push(0x80 | ((bits - 1) as u8));
        out.extend([0, 0]);
        for i in 0..(1usize << bits) {
            out.extend(palette.get(i).copied().unwrap_or([0; 3]));
        }
        out.extend([0x21, 0xFF, 0x0B]);
        out.extend(b"NETSCAPE2.0");
        out.extend([0x03, 0x01, 0x00, 0x00, 0x00]);
        for &(left, top, w, h, ref pixels) in frames {
            out.extend([0x21, 0xF9, 0x04]);
            out.push((2 << 2) | u8::from(transparent.is_some()));
            out.extend(0u16.to_le_bytes());
            out.push(transparent.unwrap_or(0));
            out.push(0x00);
            out.push(0x2C);
            out.extend(left.to_le_bytes());
            out.extend(top.to_le_bytes());
            out.extend((w as u16).to_le_bytes());
            out.extend((h as u16).to_le_bytes());
            out.push(image_flags);
            out.push(2);
            let data = lzw(pixels, 2);
            for chunk in data.chunks(255) {
                out.push(chunk.len() as u8);
                out.extend(chunk);
            }
            out.push(0x00);
        }
        out.push(0x3B);
        out
    }

    /// Frame 0: the colon, 1 pixel wide at x = 1, rows 1 and h - 2 lit. Frame k (1-10) holds
    /// digit k - 1 at (0, 0); digit 1 lights rows 0-1 and every other digit lights its whole
    /// cell, so "09:09" is full and 0 stays distinguishable from 1 — like the stock fonts,
    /// where frame 1 is `0` and frame 10 is `9`; `extra` recolors each digit's bottom-right
    /// pixel.
    fn font_frames(
        w: usize,
        h: usize,
        extra: Option<u8>,
    ) -> Vec<(u16, u16, usize, usize, Vec<u8>)> {
        let mut frames = Vec::new();
        let mut colon = vec![0u8; h];
        colon[1] = 1;
        colon[h - 2] = 1;
        frames.push((1, 0, 1, h, colon));
        for k in 1..=10usize {
            let mut pixels = vec![0u8; w * h];
            let bottom = if k == 2 { 1 } else { h - 1 };
            for row in 0..=bottom {
                for col in 0..w {
                    pixels[row * w + col] = 1;
                }
            }
            if let Some(e) = extra {
                pixels[w * h - 1] = e;
            }
            frames.push((0, 0, w, h, pixels));
        }
        frames
    }

    pub(super) fn font_gif(w: usize, h: usize, extra: Option<u8>, image_flags: u8) -> Vec<u8> {
        gif(&PAL, Some(0), image_flags, &font_frames(w, h, extra))
    }

    #[test]
    fn font_frames_are_the_colon_and_the_digits() {
        let font = Font::parse(&font_gif(4, 7, None, 0)).unwrap();
        let f = render_time(&font, 9, 9, true, true);
        // The digits are the whole frames, the first one starts at x 2, y 4; the colon is trimmed to
        // its lit pixels and its x = 1 in the file is ignored.
        assert_eq!(f[(4 * WIDTH + 2) * 3], 255);
        assert_eq!(
            f[(4 * WIDTH + 6) * 3],
            0,
            "blank column between the hour's digits"
        );
        assert_eq!(f[(4 * WIDTH + 11) * 3], 0, "blank column before the colon");
        assert_eq!(f[(5 * WIDTH + 12) * 3], 255);
        assert_eq!(f[(4 * WIDTH + 12) * 3], 0);
        assert_eq!(
            render_time(&font, 9, 9, false, true)[(5 * WIDTH + 12) * 3],
            0,
            "blink: no colon"
        );
        assert_ne!(
            render_time(&font, 0, 0, true, true),
            render_time(&font, 1, 0, true, true)
        );
        // Frame k holds digit k - 1: "01" has the full 0 on the left and the two-row 1 on the
        // right.
        let f = render_time(&font, 1, 0, true, true);
        assert_eq!(f[(6 * WIDTH + 3) * 3], 255, "digit 0 fills its cell");
        assert_eq!(f[(6 * WIDTH + 7) * 3], 0, "digit 1: third row dark");
    }

    #[test]
    fn an_hour_below_ten_in_12h_drops_the_leading_zero() {
        let font = Font::parse(&font_gif(4, 7, None, 0)).unwrap();
        let f = render_time(&font, 1, 7, true, false);
        let lit = |x: usize, y: usize| f[(y * WIDTH + x) * 3] == 255;
        // Three cells from x0 = 4: the two-row 1 at x 4-7, the colon at x 9 and the whole
        // minute at x 11-19.
        for yy in [4, 5] {
            for xx in 4..8 {
                assert!(lit(xx, yy), "the 1 lights {xx},{yy}");
            }
        }
        for xx in 16..20 {
            for yy in 4..11 {
                assert!(lit(xx, yy), "the last 7 lights {xx},{yy}");
            }
        }
        for xx in [2, 3] {
            assert!(!lit(xx, 4), "no leading zero at {xx}");
        }
        // The inner columns: the colon at x 9, the minute's tens at x 11-14, gaps at 8, 10, 15.
        assert!(lit(9, 5) && lit(9, 9), "the colon at x 9");
        for xx in 11..15 {
            for yy in 4..11 {
                assert!(lit(xx, yy), "the 0 lights {xx},{yy}");
            }
        }
        for xx in [8, 10, 15] {
            assert!(!lit(xx, 4), "blank column {xx}");
        }
        let count = (0..WIDTH * HEIGHT).filter(|&i| f[i * 3] == 255).count();
        assert_eq!(count, 66, "the 1: 8, the 0 and the 7: 56, the colon: 2");
    }

    #[test]
    fn render_centres_the_time_in_all_three_sizes() {
        for (w, h, x0, y0) in [(5, 9, 0, 3), (4, 7, 2, 4), (3, 5, 4, 5)] {
            let font = Font::parse(&font_gif(w, h, None, 0)).unwrap();
            let f = render_time(&font, 9, 9, true, true);
            let lit = |x: usize, y: usize| f[(y * WIDTH + x) * 3] == 255;
            for dx in [0, w + 1, 2 * w + 4, 3 * w + 5] {
                for yy in 0..h {
                    for xx in 0..w {
                        assert!(
                            lit(x0 + dx + xx, y0 + yy),
                            "{w}x{h} digit at {dx}, {xx},{yy}"
                        );
                    }
                }
            }
            assert!(
                lit(12, y0 + 1) && lit(12, y0 + h - 2) && !lit(12, y0),
                "{w}x{h} colon"
            );
            let count = (0..WIDTH * HEIGHT).filter(|&i| f[i * 3] == 255).count();
            assert_eq!(count, 4 * w * h + 2, "{w}x{h}: nothing outside the block");
        }
    }

    #[test]
    fn transparent_and_dim_pixels_stay_dark() {
        // Index 0 (14, 14, 14) is transparent, index 2 (100, 100, 100) is below the threshold.
        let f = render_time(
            &Font::parse(&font_gif(3, 5, Some(2), 0)).unwrap(),
            9,
            9,
            true,
            true,
        );
        assert_eq!(f[(5 * WIDTH + 4) * 3], 255, "a white pixel lights");
        assert_eq!(
            f[(9 * WIDTH + 6) * 3],
            0,
            "the dim bottom-right pixel stays dark"
        );
    }

    #[test]
    fn bad_fonts_are_errors_not_panics() {
        let good = font_gif(3, 5, None, 0);
        assert!(Font::parse(&good[..good.len() - 20]).is_err(), "truncated");
        assert!(Font::parse(b"GIF89a").is_err());
        assert!(
            Font::parse(&font_gif(3, 5, None, 0x40)).is_err(),
            "interlaced"
        );
        assert!(
            Font::parse(&font_gif(3, 5, None, 0x80)).is_err(),
            "local color table"
        );
        let ten = gif(&PAL, Some(0), 0, &font_frames(3, 5, None)[..10]);
        assert!(
            Font::parse(&ten).unwrap_err().contains("11"),
            "a frame short"
        );
        let mut short = font_frames(3, 5, None);
        short[1].4.truncate(7);
        assert!(
            Font::parse(&gif(&PAL, Some(0), 0, &short)).is_err(),
            "a frame holding fewer pixels than its w x h"
        );
        let mut wide = font_frames(3, 5, None);
        wide[1].2 = WIDTH + 1;
        assert!(
            Font::parse(&gif(&PAL, Some(0), 0, &wide)).is_err(),
            "a frame wider than the screen"
        );
        assert_eq!(
            decode_lzw(&[0x7C, 0x01], 2, 4).unwrap_err(),
            "LZW code 7 out of range"
        );
        assert_eq!(decode_lzw(&[], 2, 4).unwrap_err(), "truncated LZW data");
    }

    #[test]
    fn decode_lzw_grows_the_code_width() {
        // 300 identical pixels: the greedy encoder leaves the 3- and 4-bit codes behind.
        let pixels = vec![1u8; 300];
        assert_eq!(
            decode_lzw(&lzw(&pixels, 2), 2, pixels.len()).unwrap(),
            pixels
        );
    }

    #[test]
    fn the_stock_fonts_parse_when_their_reference_copies_are_present() {
        // dump/fonts/ holds copies of the station's fonts; it is not part of the repository.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../dump/fonts/");
        for (size, w, h) in [
            (Size::Large, 5, 9),
            (Size::Middle, 4, 7),
            (Size::Small, 3, 5),
        ] {
            let Ok(gif) = std::fs::read(format!("{}{}", dir, size.file())) else {
                eprintln!("stock font copies missing at {dir}: skipped");
                return;
            };
            let font = Font::parse(&gif).unwrap();
            assert_eq!((font.digit(0).w, font.digit(0).h), (w, h), "{size:?}");
            assert_eq!(font.colon().w, 1, "{size:?}");
            let lit = |d: u8| font.digit(d).lit.iter().filter(|&&p| p).count();
            // In the stock fonts the 1 is the sparsest digit and the 8 the densest: frame k is
            // digit k - 1.
            assert_eq!((0u8..10).min_by_key(|&d| lit(d)), Some(1), "{size:?}");
            assert_eq!((0u8..10).max_by_key(|&d| lit(d)), Some(8), "{size:?}");
            if size == Size::Middle {
                // io.sdk's own frame for "23:18", station, 24 December 2026: the layout's
                // witness (these are positions, not glyph shapes).
                let f = render_time(&font, 23, 18, true, true);
                let lit = |x: usize, y: usize| f[(y * WIDTH + x) * 3] == 255;
                for (x, y) in [(2, 4), (22, 4), (2, 10), (22, 10)] {
                    assert!(lit(x, y), "the outer digits reach {x},{y}");
                }
                for x in [6, 11, 13, 18] {
                    for y in 0..HEIGHT {
                        assert!(!lit(x, y), "column {x} stays blank");
                    }
                }
                for y in 0..HEIGHT {
                    assert_eq!(lit(12, y), y == 6 || y == 8, "colon column 12, row {y}");
                }
            }
        }
    }
}
