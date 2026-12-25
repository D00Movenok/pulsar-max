//! The station's screen animations are GIF files of 25x16 frames: smiles, emotions, voice
//! states. This parses them into composited RGB24 pictures by the GIF rules — a frame's own
//! rectangle and palette, transparent pixels, disposal methods — with their delays and the
//! loop flag, and plays the smile as a reel: an intro once, then rounds of a body with an
//! aside.

use crate::gif::{decode_lzw, sub_blocks};
use crate::screen::{FRAME_BYTES, Frame, HEIGHT, WIDTH};

/// A parsed animation: its frames composited onto a black `WIDTH x HEIGHT` canvas, their
/// delays in milliseconds and whether the file asks to loop forever.
pub struct Animation {
    frames: Vec<Frame>,
    delays: Vec<u16>,
    // Cumulative frame starts, `starts[0] == 0`, one entry more than there are frames.
    starts: Vec<u64>,
    len_ms: u64,
    loops: bool,
}

impl Animation {
    /// Parses a GIF file into composited frames. A frame with a bad code size, a broken LZW
    /// stream or a pixel count other than `w x h` is skipped; everything else broken —
    /// interlacing, truncation, unknown blocks, no frames left — is an error.
    pub fn parse(gif: &[u8]) -> Result<Animation, String> {
        if gif.len() < 13 || (!gif.starts_with(b"GIF87a") && !gif.starts_with(b"GIF89a")) {
            return Err("not a GIF87a/GIF89a file".into());
        }
        let (sw, sh) = (
            u16::from_le_bytes([gif[6], gif[7]]),
            u16::from_le_bytes([gif[8], gif[9]]),
        );
        if usize::from(sw) > WIDTH || usize::from(sh) > HEIGHT {
            return Err(format!(
                "logical screen {sw}x{sh} does not fit the {WIDTH}x{HEIGHT} screen"
            ));
        }
        let flags = gif[10];
        let gct = if flags & 0x80 == 0 {
            0
        } else {
            2usize << (flags & 7)
        };
        if gif.len() < 13 + gct * 3 {
            return Err("truncated GIF".into());
        }
        let global: Vec<[u8; 3]> = (0..gct)
            .map(|i| [gif[13 + i * 3], gif[13 + i * 3 + 1], gif[13 + i * 3 + 2]])
            .collect();
        let mut p = 13 + gct * 3;
        let mut gce: Option<(u8, u16, Option<u8>)> = None;
        let mut loop_count: Option<u16> = None;
        let mut frames: Vec<Frame> = Vec::new();
        let mut delays: Vec<u16> = Vec::new();
        let mut canvas = [0u8; FRAME_BYTES];
        while p < gif.len() {
            match gif[p] {
                0x21 => {
                    let label = *gif.get(p + 1).ok_or("truncated GIF")?;
                    p += 2;
                    let block = sub_blocks(gif, &mut p)?;
                    if label == 0xF9 {
                        // Every new GCE replaces the previous one; a too short block leaves the
                        // frame it precedes without disposal, delay or transparency.
                        gce = if block.len() >= 4 {
                            Some((
                                (block[0] >> 2) & 7,
                                u16::from_le_bytes([block[1], block[2]]),
                                (block[0] & 1 != 0).then_some(block[3]),
                            ))
                        } else {
                            None
                        };
                    } else if label == 0xFF
                        && block.starts_with(b"NETSCAPE2.0")
                        && block.len() >= 14
                    {
                        loop_count = Some(u16::from_le_bytes([block[12], block[13]]));
                    }
                }
                0x2C => {
                    if gif.len() < p + 10 {
                        return Err("truncated GIF".into());
                    }
                    let f = gif[p + 9];
                    if f & 0x40 != 0 {
                        return Err("interlaced frames are not supported".into());
                    }
                    let lct = if f & 0x80 == 0 { 0 } else { 2usize << (f & 7) };
                    if gif.len() < p + 11 + lct * 3 {
                        return Err("truncated GIF".into());
                    }
                    let palette = if lct == 0 {
                        global.clone()
                    } else {
                        (0..lct)
                            .map(|i| {
                                [
                                    gif[p + 10 + i * 3],
                                    gif[p + 11 + i * 3],
                                    gif[p + 12 + i * 3],
                                ]
                            })
                            .collect::<Vec<_>>()
                    };
                    let (left, top, w, h) = (
                        u16::from_le_bytes([gif[p + 1], gif[p + 2]]),
                        u16::from_le_bytes([gif[p + 3], gif[p + 4]]),
                        u16::from_le_bytes([gif[p + 5], gif[p + 6]]),
                        u16::from_le_bytes([gif[p + 7], gif[p + 8]]),
                    );
                    let min_code_size = gif[p + 10 + lct * 3];
                    p += 11 + lct * 3;
                    let data = sub_blocks(gif, &mut p)?;
                    let (disposal, delay_cs, transparent) = gce.take().unwrap_or((0, 0, None));
                    let count = usize::from(w) * usize::from(h);
                    // A corrupt size must not reach decode_lzw, which allocates for `count`.
                    let pixels = if count == 0 || count > WIDTH * HEIGHT {
                        Err("frame does not fit the screen".to_string())
                    } else if !(2..=8).contains(&min_code_size) {
                        Err(format!(
                            "minimal LZW code size {min_code_size} out of range"
                        ))
                    } else {
                        decode_lzw(&data, min_code_size, count)
                    };
                    let pixels = match pixels {
                        Ok(px) if px.len() == count => px,
                        _ => continue, // a broken frame is skipped, not fatal
                    };
                    let before = (disposal == 3).then_some(canvas);
                    for y in 0..usize::from(h) {
                        let cy = usize::from(top) + y;
                        if cy >= HEIGHT {
                            break;
                        }
                        for x in 0..usize::from(w) {
                            let cx = usize::from(left) + x;
                            if cx >= WIDTH {
                                break;
                            }
                            let idx = pixels[y * usize::from(w) + x];
                            if transparent == Some(idx) || usize::from(idx) >= palette.len() {
                                continue;
                            }
                            let at = (cy * WIDTH + cx) * 3;
                            canvas[at..at + 3].copy_from_slice(&palette[usize::from(idx)]);
                        }
                    }
                    frames.push(canvas);
                    delays.push(match delay_cs {
                        0 => 100,
                        cs => (u32::from(cs) * 10).min(65_535) as u16,
                    });
                    match disposal {
                        // 2 clears the frame's rectangle, 3 puts back what the frame replaced.
                        2 => {
                            for y in
                                usize::from(top)..(usize::from(top) + usize::from(h)).min(HEIGHT)
                            {
                                for x in usize::from(left)
                                    ..(usize::from(left) + usize::from(w)).min(WIDTH)
                                {
                                    let at = (y * WIDTH + x) * 3;
                                    canvas[at..at + 3].fill(0);
                                }
                            }
                        }
                        3 => canvas = before.unwrap_or(canvas),
                        _ => {}
                    }
                }
                0x3B => break,
                other => return Err(format!("unexpected block {other:#x} at byte {p}")),
            }
        }
        // Without the trailer the file ran out, not ended: an error even with frames decoded.
        if p >= gif.len() {
            return Err("truncated GIF".into());
        }
        if frames.is_empty() {
            return Err("a GIF animation needs at least one frame".into());
        }
        let mut starts = Vec::with_capacity(frames.len() + 1);
        starts.push(0);
        for &d in &delays {
            starts.push(starts[starts.len() - 1] + u64::from(d));
        }
        let len_ms = starts[frames.len()];
        Ok(Animation {
            frames,
            delays,
            starts,
            len_ms,
            loops: loop_count == Some(0),
        })
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn delays(&self) -> &[u16] {
        &self.delays
    }

    pub fn len_ms(&self) -> u64 {
        self.len_ms
    }

    pub fn loops_forever(&self) -> bool {
        self.loops
    }

    /// The frame in the moment `t_ms` from the start and how long until it changes (>= 1);
    /// for a looping file the time wraps, for a one-time file it is `None` after the end.
    pub fn at(&self, t_ms: u64) -> Option<(usize, u64)> {
        self.at_once(if self.loops { t_ms % self.len_ms } else { t_ms })
    }

    /// The same, always stopping at the end of the file.
    pub fn at_once(&self, t_ms: u64) -> Option<(usize, u64)> {
        if t_ms >= self.len_ms {
            return None;
        }
        let i = self.starts.partition_point(|&s| s <= t_ms) - 1;
        Some((i, self.starts[i + 1] - t_ms))
    }

    /// This film, then `next`, as one film: frames and delays one after another, looping only
    /// if both parts loop.
    pub fn then(self, next: Animation) -> Animation {
        let loops = self.loops && next.loops;
        let mut frames = self.frames;
        frames.extend(next.frames);
        let mut delays = self.delays;
        delays.extend(next.delays);
        Self::from_parts(frames, delays, loops)
    }

    /// Builds a film from already composited frames and their delays; `then` joins two films
    /// through it.
    fn from_parts(frames: Vec<Frame>, delays: Vec<u16>, loops: bool) -> Animation {
        let mut starts = Vec::with_capacity(frames.len() + 1);
        starts.push(0);
        let mut len_ms = 0u64;
        for &d in &delays {
            len_ms += u64::from(d);
            starts.push(len_ms);
        }
        Animation {
            frames,
            delays,
            starts,
            len_ms,
            loops,
        }
    }

    /// The part of the emotion meant to loop: the stock's films open with Alice's dot growing
    /// into the face and close by exactly reversing their opening — frame `s` matches frame
    /// `249 - s` in lit pixels — so the face is cut where its ends match: over all pairs `(s, e)`
    /// with `s` in the first half of the frames and `e` in the second, the fewest differing lit
    /// pixels win, then the wider pair, then the longer run, then the smaller `s`. Fewer than
    /// two frames come back as they are. The rule trims any film whose ends differ in lit pixels,
    /// dot or not: it is meant for the two stock emotions and nothing else calls it.
    pub fn seamless_run(self) -> Animation {
        let n = self.frames.len();
        if n < 2 {
            return self;
        }
        // The lit mask of every frame, so the double loop below compares bits, not canvases.
        let masks: Vec<Vec<bool>> = self
            .frames
            .iter()
            .map(|f| {
                f.as_chunks::<3>()
                    .0
                    .iter()
                    .map(|p| p.iter().any(|&c| c > 24))
                    .collect()
            })
            .collect();
        let widths: Vec<usize> = masks
            .iter()
            .map(|m| {
                let (mut min, mut max) = (WIDTH, 0);
                for (i, &lit) in m.iter().enumerate() {
                    if lit {
                        let x = i % WIDTH;
                        min = min.min(x);
                        max = max.max(x);
                    }
                }
                if min == WIDTH { 0 } else { max - min + 1 }
            })
            .collect();
        // Fewest differing lit pixels, then the wider pair, then the longer run; the sentinel's
        // `diff` loses to every real pair, and equal keys keep the earlier, smaller `s`.
        let mut best = (usize::MAX, 0usize, 0usize, 0usize, 0usize);
        for s in 0..n / 2 {
            for e in n / 2..n {
                let diff = masks[s]
                    .iter()
                    .zip(&masks[e])
                    .filter(|(a, b)| a != b)
                    .count();
                let cand = (diff, widths[s].min(widths[e]), e - s + 1, s, e);
                let (d, w, l, ..) = best;
                if (diff, std::cmp::Reverse(cand.1), std::cmp::Reverse(cand.2))
                    < (d, std::cmp::Reverse(w), std::cmp::Reverse(l))
                {
                    best = cand;
                }
            }
        }
        let (.., s, e) = best;
        let range = s..=e;
        let frames = self.frames[range.clone()].to_vec();
        let delays = self.delays[range].to_vec();
        let mut starts = Vec::with_capacity(frames.len() + 1);
        starts.push(0);
        let mut acc = 0u64;
        for &d in &delays {
            acc += u64::from(d);
            starts.push(acc);
        }
        Animation {
            frames,
            delays,
            starts,
            len_ms: acc,
            loops: self.loops,
        }
    }
}

/// The stock smile's player: the intro once, then forever rounds of a body with an aside.
pub struct Reel {
    intro: Option<Animation>,
    body: Animation,
    aside: Option<Animation>,
    intro_ms: u64,
    // One round's body part: `body` played `body_rounds` times.
    body_ms: u64,
    round_ms: u64,
}

pub const SMILE_ROUNDS: u32 = 5;

impl Reel {
    pub fn new(
        intro: Option<Animation>,
        body: Animation,
        body_rounds: u32,
        aside: Option<Animation>,
    ) -> Result<Reel, String> {
        if body_rounds == 0 {
            return Err("a reel needs at least one body round".into());
        }
        let body_ms = u64::from(body_rounds) * body.len_ms();
        Ok(Reel {
            intro_ms: intro.as_ref().map_or(0, |a| a.len_ms()),
            round_ms: body_ms + aside.as_ref().map_or(0, |a| a.len_ms()),
            body_ms,
            intro,
            body,
            aside,
        })
    }

    /// The frame in the moment `t_ms` and how long until the picture changes (>= 1).
    pub fn at(&self, t_ms: u64) -> (&Frame, u64) {
        if let Some(intro) = &self.intro
            && t_ms < self.intro_ms
        {
            let (i, rem) = intro.at(t_ms).expect("t is inside the intro");
            return (&intro.frames()[i], rem);
        }
        let p = (t_ms - self.intro_ms) % self.round_ms;
        if p < self.body_ms {
            let len = self.body.len_ms();
            let last = self.body.frames().len() - 1;
            let (i, rem) = if !self.body.loops_forever() && p >= len {
                // A body that plays once holds its last frame until the round's end.
                (last, self.body_ms - p)
            } else {
                let (i, rem) = self.body.at_once(p % len).expect("p is inside the body");
                if i == last && !self.body.loops_forever() {
                    // The film stops there and is held: its own end is not a change.
                    (i, self.body_ms - p)
                } else {
                    (i, rem)
                }
            };
            (&self.body.frames()[i], rem)
        } else {
            match self.aside.as_ref() {
                Some(aside) => {
                    let (i, rem) = aside
                        .at_once(p - self.body_ms)
                        .expect("p is inside the aside");
                    (&aside.frames()[i], rem)
                }
                // Without an aside the round is the body alone and `p` cannot pass it.
                None => unreachable!("the round is the body when there is no aside"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gif::test::{FrameSpec, animation_gif};
    use crate::screen::HEIGHT;

    const PAL: [[u8; 3]; 4] = [[0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255]];

    /// A frame of one colour index: disposal "leave", no transparency.
    fn solid(at: (u16, u16), size: (u16, u16), color: u8, delay_cs: u16) -> FrameSpec {
        FrameSpec {
            at,
            size,
            palette: None,
            disposal: 0,
            transparent: None,
            delay_cs,
            interlace: false,
            code_size: None,
            pixels: vec![color; usize::from(size.0) * usize::from(size.1)],
        }
    }

    fn red(f: &Frame, x: usize, y: usize) -> u8 {
        f[(y * WIDTH + x) * 3]
    }

    fn green(f: &Frame, x: usize, y: usize) -> u8 {
        f[(y * WIDTH + x) * 3 + 1]
    }

    fn blue(f: &Frame, x: usize, y: usize) -> u8 {
        f[(y * WIDTH + x) * 3 + 2]
    }

    #[test]
    fn frames_come_composited_with_their_delays_and_the_loop_flag() {
        let gif = animation_gif(
            (2, 2),
            &PAL,
            Some(0),
            &[
                solid((0, 0), (2, 2), 1, 2),
                solid((0, 0), (2, 2), 2, 2),
                solid((0, 0), (2, 2), 3, 4),
            ],
        );
        let a = Animation::parse(&gif).unwrap();
        assert_eq!(a.delays(), [20, 20, 40]);
        assert_eq!(a.len_ms(), 80);
        assert!(a.loops_forever());
        let f = a.frames();
        assert_eq!(f.len(), 3);
        assert_eq!(
            (red(&f[0], 0, 0), green(&f[1], 0, 0), blue(&f[2], 0, 0)),
            (255, 255, 255)
        );
        assert_eq!(
            f[2][((HEIGHT - 1) * WIDTH + WIDTH - 1) * 3],
            0,
            "black outside the frame"
        );
    }

    #[test]
    fn the_seamless_run_cuts_the_dot_an_emotion_opens_and_closes_with() {
        // A dot, the face three frames wide (each frame restores the background, as the stock's
        // emotions do), and another dot elsewhere: the face is the part that loops.
        let face = |color: u8, delay_cs: u16| FrameSpec {
            disposal: 2,
            ..solid((1, 5), (23, 6), color, delay_cs)
        };
        let gif = animation_gif(
            (25, 16),
            &PAL,
            Some(0),
            &[
                solid((11, 7), (3, 2), 1, 1),
                face(1, 2),
                face(2, 3),
                face(3, 4),
                solid((10, 8), (2, 1), 1, 1),
            ],
        );
        let a = Animation::parse(&gif).unwrap().seamless_run();
        assert_eq!(a.delays(), [20, 30, 40]);
        assert_eq!(a.len_ms(), 90);
        assert_eq!(red(&a.frames()[0], 1, 5), 255);
        assert_eq!(blue(&a.frames()[2], 1, 5), 255);
        assert_eq!(a.at(90), Some((0, 20)), "it still loops");
        // A film without a dot keeps all its frames; so does a single frame.
        let whole = animation_gif(
            (2, 2),
            &PAL,
            Some(0),
            &[solid((0, 0), (2, 2), 1, 1), solid((0, 0), (2, 2), 2, 1)],
        );
        let a = Animation::parse(&whole).unwrap().seamless_run();
        assert_eq!(a.frames().len(), 2);
        let one = animation_gif((2, 2), &PAL, None, &[solid((0, 0), (2, 2), 1, 1)]);
        assert_eq!(
            Animation::parse(&one)
                .unwrap()
                .seamless_run()
                .frames()
                .len(),
            1
        );
    }

    #[test]
    fn a_frame_with_its_own_rectangle_and_palette_lands_where_it_says() {
        // Two 2x1 frames at (3, 4); the second brings a palette in which index 1 is white.
        let white = vec![[9, 9, 9], [250, 250, 250]];
        let second = FrameSpec {
            palette: Some(white),
            ..solid((3, 4), (2, 1), 1, 1)
        };
        let a = Animation::parse(&animation_gif(
            (25, 16),
            &PAL,
            Some(0),
            &[solid((3, 4), (2, 1), 1, 1), second],
        ))
        .unwrap();
        let f = &a.frames()[1];
        assert_eq!(
            (red(f, 3, 4), green(f, 3, 4), blue(f, 4, 4), red(f, 3, 5)),
            (250, 250, 250, 0)
        );
    }

    #[test]
    fn transparent_pixels_keep_what_was_there_and_disposal_clears_or_restores() {
        // Red; a transparent frame over it; green on one pixel that is cleared afterwards; blue
        // on another.
        let clear = FrameSpec {
            transparent: Some(0),
            delay_cs: 0,
            ..solid((0, 0), (2, 2), 0, 1)
        };
        let green_dot = FrameSpec {
            disposal: 2,
            ..solid((1, 1), (1, 1), 2, 1)
        };
        let gif = animation_gif(
            (2, 2),
            &PAL,
            None,
            &[
                solid((0, 0), (2, 2), 1, 1),
                clear.clone(),
                green_dot,
                solid((0, 0), (1, 1), 3, 1),
            ],
        );
        let a = Animation::parse(&gif).unwrap();
        assert!(!a.loops_forever(), "no loop extension: once");
        assert_eq!(
            a.delays(),
            [10, 100, 10, 10],
            "a zero delay is a tenth of a second"
        );
        let f = a.frames();
        assert_eq!(
            red(&f[1], 0, 0),
            255,
            "transparent pixels keep what was there"
        );
        assert_eq!(
            green(&f[2], 1, 1),
            255,
            "the green pixel shows on its own frame"
        );
        assert_eq!(
            green(&f[3], 1, 1),
            0,
            "and is cleared before the next frame"
        );
        assert_eq!(blue(&f[3], 0, 0), 255);
        // Disposal 3 puts back what was there before the frame.
        let back = FrameSpec {
            disposal: 3,
            ..solid((0, 0), (2, 2), 2, 1)
        };
        let a = Animation::parse(&animation_gif(
            (2, 2),
            &PAL,
            Some(0),
            &[solid((0, 0), (2, 2), 1, 1), back, clear],
        ))
        .unwrap();
        assert_eq!(red(&a.frames()[2], 0, 0), 255, "restored to red");
    }

    #[test]
    fn a_broken_frame_is_skipped_and_a_broken_file_is_an_error() {
        let bad = FrameSpec {
            code_size: Some(1),
            ..solid((0, 0), (2, 2), 2, 1)
        };
        let a = Animation::parse(&animation_gif(
            (2, 2),
            &PAL,
            Some(0),
            &[
                solid((0, 0), (2, 2), 1, 1),
                bad,
                solid((0, 0), (2, 2), 3, 1),
            ],
        ))
        .unwrap();
        assert_eq!(
            a.delays(),
            [10, 10],
            "the frame with the bad code size is skipped"
        );
        assert_eq!(blue(&a.frames()[1], 0, 0), 255);
        let gif = animation_gif((2, 2), &PAL, Some(0), &[solid((0, 0), (2, 2), 1, 1)]);
        assert!(
            Animation::parse(&gif[..gif.len() - 5]).is_err(),
            "truncated"
        );
        assert!(
            Animation::parse(&gif[..gif.len() - 1]).is_err(),
            "no trailer: the file ran out"
        );
        assert!(Animation::parse(b"GIF89a").is_err());
        let interlaced = FrameSpec {
            interlace: true,
            ..solid((0, 0), (2, 2), 1, 1)
        };
        assert!(
            Animation::parse(&animation_gif((2, 2), &PAL, None, &[interlaced])).is_err(),
            "interlaced"
        );
        assert!(
            Animation::parse(&animation_gif(
                (26, 16),
                &PAL,
                None,
                &[solid((0, 0), (1, 1), 1, 1)]
            ))
            .is_err(),
            "too big for the screen"
        );
        assert!(
            Animation::parse(&animation_gif((2, 2), &PAL, None, &[])).is_err(),
            "no frames"
        );
    }

    #[test]
    fn at_finds_the_frame_and_the_next_change() {
        let two = Animation::parse(&animation_gif(
            (2, 2),
            &PAL,
            Some(0),
            &[solid((0, 0), (2, 2), 1, 2), solid((0, 0), (2, 2), 2, 4)],
        ))
        .unwrap();
        assert_eq!(two.at(0), Some((0, 20)));
        assert_eq!(two.at(19), Some((0, 1)));
        assert_eq!(two.at(20), Some((1, 40)));
        assert_eq!(two.at(59), Some((1, 1)));
        assert_eq!(two.at(60), Some((0, 20)), "it loops");
        assert_eq!(two.at_once(60), None, "played once it is over");
        let once = Animation::parse(&animation_gif(
            (2, 2),
            &PAL,
            None,
            &[solid((0, 0), (2, 2), 1, 2)],
        ))
        .unwrap();
        assert_eq!(once.at(10), Some((0, 10)));
        assert_eq!(once.at(20), None);
    }

    #[test]
    fn the_smile_plays_its_intro_once_then_rounds_of_the_body_with_a_wink() {
        // Films of single pixels, ten milliseconds a frame: an intro of two, a body of three, a
        // wink of one.
        let film = |colors: &[u8]| {
            let frames: Vec<_> = colors
                .iter()
                .map(|&c| solid((0, 0), (1, 1), c, 1))
                .collect();
            Animation::parse(&animation_gif((1, 1), &PAL, Some(0), &frames)).unwrap()
        };
        let smile = Reel::new(
            Some(film(&[1, 1])),
            film(&[2, 2, 2]),
            SMILE_ROUNDS,
            Some(film(&[3])),
        )
        .unwrap();
        assert_eq!(red(smile.at(0).0, 0, 0), 255, "the intro, once");
        assert_eq!(smile.at(19).1, 1);
        assert_eq!(green(smile.at(20).0, 0, 0), 255, "then the body");
        let wink = 20 + u64::from(SMILE_ROUNDS) * 30;
        assert_eq!(smile.at(wink - 1).1, 1);
        assert_eq!(
            blue(smile.at(wink).0, 0, 0),
            255,
            "the wink after the last round"
        );
        assert_eq!(smile.at(wink + 9).1, 1);
        assert_eq!(
            green(smile.at(wink + 10).0, 0, 0),
            255,
            "and the body again"
        );
        let joy = Reel::new(None, film(&[2, 2]), 1, None).unwrap();
        assert_eq!(joy.at(19).1, 1);
        assert_eq!(joy.at(20).1, 10, "a body alone simply loops");
    }

    #[test]
    fn a_film_then_another_plays_in_order_and_loops_only_if_both_do() {
        let film = |color: u8, delay_cs: u16, forever: bool| {
            Animation::parse(&animation_gif(
                (2, 2),
                &PAL,
                forever.then_some(0),
                &[solid((0, 0), (2, 2), color, delay_cs)],
            ))
            .unwrap()
        };
        let both = film(1, 2, true).then(film(2, 3, true));
        assert_eq!(both.delays(), [20, 30]);
        assert_eq!(both.len_ms(), 50);
        assert_eq!(red(&both.frames()[0], 0, 0), 255);
        assert_eq!(green(&both.frames()[1], 0, 0), 255);
        assert_eq!(both.at(19), Some((0, 1)));
        assert_eq!(both.at(20), Some((1, 30)));
        assert_eq!(
            both.at(50),
            Some((0, 20)),
            "both parts loop: the whole does"
        );
        assert!(
            !film(1, 2, true).then(film(2, 3, false)).loops_forever(),
            "one part plays once: so does the whole"
        );
    }

    #[test]
    fn the_stock_animations_decode_when_their_reference_copies_are_present() {
        // dump/anim/ holds copies from the station; it is not part of the repository.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../dump/anim/");
        let read = |rel: &str| std::fs::read(format!("{dir}{rel}"));
        if read("emotion/joy.gif").is_err() {
            eprintln!("stock animation copies missing at {dir}: skipped");
            return;
        }
        // Pixels that are not black, on the first frame, the quarters and the last: counted on the
        // reference compositor (probes/clockfont/gifdump.py), 25 December 2026.
        for (rel, frames, ms, lit) in [
            ("emotion/joy.gif", 252, 5_040, [20, 91, 113, 120, 53]),
            ("emotion/surprise.gif", 252, 5_040, [20, 138, 134, 121, 53]),
            (
                "scenario_emotion/25x16_Smile_AnimateIn_Output.gif",
                27,
                540,
                [67, 63, 137, 190, 218],
            ),
            (
                "scenario_emotion/25x16_Smile_Neutral_Output.gif",
                50,
                1_000,
                [215, 212, 200, 210, 213],
            ),
            (
                "scenario_emotion/25x16_Smile_Wink_Output.gif",
                39,
                780,
                [215, 184, 193, 215, 215],
            ),
            ("oknix/01-activation.gif", 38, 760, [8, 23, 58, 127, 277]),
            (
                "oknix/02-activation-to-listening.gif",
                63,
                1_260,
                [276, 105, 99, 60, 55],
            ),
            (
                "oknix/03-listening-loop.gif",
                167,
                3_340,
                [53, 98, 41, 58, 53],
            ),
            ("oknix/05-thinking-loop.gif", 62, 1_240, [6, 9, 10, 6, 6]),
            (
                "oknix/06-answer-loop.gif",
                167,
                3_340,
                [272, 224, 108, 114, 272],
            ),
            ("oknix/00-out.gif", 38, 760, [108, 143, 133, 0, 0]),
            ("25x16_Error.gif", 100, 2_000, [43, 43, 43, 43, 43]),
            (
                "timer/25x16_timer_bell.gif",
                152,
                3_040,
                [128, 373, 380, 377, 0],
            ),
        ] {
            let a = Animation::parse(&read(rel).unwrap()).unwrap();
            assert_eq!(a.frames().len(), frames, "{rel}");
            assert_eq!(a.len_ms(), ms, "{rel}");
            assert!(a.loops_forever(), "{rel}");
            let n = a.frames().len();
            for (i, want) in [
                (0, lit[0]),
                (n / 4, lit[1]),
                (n / 2, lit[2]),
                (3 * n / 4, lit[3]),
                (n - 1, lit[4]),
            ] {
                let got = a.frames()[i]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .filter(|p| p.iter().any(|&c| c > 0))
                    .count();
                assert_eq!(got, want, "{rel} frame {i}: pixels that are not black");
            }
        }
        // The emotions open with Alice's dot and close by collapsing into it; the face alone
        // loops: frames 18..=231 of the stock's files, full width, equal at both ends.
        for rel in ["emotion/joy.gif", "emotion/surprise.gif"] {
            let face = Animation::parse(&read(rel).unwrap())
                .unwrap()
                .seamless_run();
            assert_eq!(face.frames().len(), 214, "{rel}: the dot is cut");
            assert_eq!(face.len_ms(), 4_280, "{rel}");
            let lit = |p: &[u8; 3]| p.iter().any(|&c| c > 24);
            let (first, last) = (face.frames()[0], face.frames()[213]);
            let seam = first
                .as_chunks::<3>()
                .0
                .iter()
                .zip(last.as_chunks::<3>().0)
                .filter(|(a, b)| lit(a) != lit(b))
                .count();
            assert_eq!(seam, 0, "{rel}: the loop closes seamlessly");
        }
        let joy = Animation::parse(&read("emotion/joy.gif").unwrap()).unwrap();
        assert_eq!(joy.at(5_040), Some((0, 20)));
        assert_eq!(joy.at_once(5_040), None);
        // The voice layer's once-films end by these lengths; listening opens with the stock's
        // activation and its transition into the listening loop.
        assert_eq!(
            Animation::parse(&read("25x16_Error.gif").unwrap())
                .unwrap()
                .len_ms(),
            crate::screen::ERROR_FILM_MS
        );
        assert_eq!(
            Animation::parse(&read("oknix/00-out.gif").unwrap())
                .unwrap()
                .len_ms(),
            crate::screen::OUT_FILM_MS
        );
        let into_listening = Animation::parse(&read("oknix/01-activation.gif").unwrap())
            .unwrap()
            .then(
                Animation::parse(&read("oknix/02-activation-to-listening.gif").unwrap()).unwrap(),
            );
        assert_eq!(into_listening.frames().len(), 101);
        assert_eq!(into_listening.len_ms(), 2_020);
    }
}
