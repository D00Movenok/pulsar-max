//! The roll of a number's still picture, the way the stock's answer about the time shows it:
//! the picture's strips of columns enter from the right edge one after another and brake
//! into their places; on a change they leave to the left the same way.

use crate::screen::{FRAME_BYTES, Frame, HEIGHT, WIDTH};
use std::time::Duration;

/// The roll's frame period, in milliseconds: the stock films' period.
pub const FRAME_MS: i64 = 20;

// The stock's entry easing, from clock-0-9-0-0.gif of its cloud animation for the time
// answer (in frontal_animation's cache): of the 23 parts of the way this many remain after
// each frame of a full-width entry.
const IN: [u32; 23] = [
    23, 22, 20, 18, 16, 14, 12, 11, 9, 8, 7, 6, 5, 4, 4, 3, 3, 2, 2, 1, 1, 1, 0,
];
// The same animation's exit easing: of 100 parts of the way this many are gone after each
// frame.
const OUT: [u32; 10] = [0, 0, 5, 8, 13, 24, 32, 47, 66, 100];

/// Rounds half away from zero, as the design's formulas read.
fn r(v: f64) -> i64 {
    v.round() as i64
}

/// The frames a strip's entry takes: the full 23 for a way of 17 px or more, a shorter — but
/// not too short — run for the strips near the right edge.
fn entry_len(d: i64) -> i64 {
    if d >= 17 {
        23
    } else {
        r(8.0 + 0.9 * d as f64).max(10)
    }
}

/// The frame a strip's exit starts at: the strips follow each other at 1.5-frame steps, the
/// first one as the exit begins.
fn exit_start(i: usize) -> i64 {
    r(1.5 * i as f64)
}

/// The frames a strip's exit takes: longer for a wider strip. The rounding never gives fewer
/// than 4, so the `e − 1` divisor of the table below always has a positive denominator.
fn exit_len(de: i64) -> i64 {
    r(3.5 + 0.33 * de as f64)
}

/// The columns of a still picture that travel together: `x..x + w`. Overlapping and touching
/// runs go into one; the result is sorted by `x`.
pub fn merge(runs: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    let mut runs = runs;
    runs.sort_unstable_by_key(|&(x, _)| x);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (x, w) in runs {
        match merged.last_mut() {
            Some(last) if x <= last.0 + last.1 => last.1 = last.1.max(x + w - last.0),
            _ => merged.push((x, w)),
        }
    }
    merged
}

/// The strip `i`'s offset to the right of its rest place at entry frame `fr`; `None` while it
/// has not started (not drawn).
fn entry_offset(i: usize, x: usize, fr: i64) -> Option<i64> {
    let f = fr - 5 * i as i64;
    if f < 0 {
        return None;
    }
    let d = WIDTH as i64 - x as i64;
    let l = entry_len(d);
    if f >= l - 1 {
        return Some(0);
    }
    let idx = r(f as f64 * 22.0 / (l - 1) as f64) as usize;
    Some(r(IN[idx] as f64 * d as f64 / 23.0))
}

/// The strip `i`'s offset to the left of its rest place at exit frame `g`; `Some(0)` before
/// its turn, `None` once it has left the screen.
fn exit_offset(i: usize, x: usize, w: usize, g: i64) -> Option<i64> {
    let f = g - exit_start(i);
    if f < 0 {
        return Some(0);
    }
    let de = (x + w) as i64;
    let e = exit_len(de);
    if f >= e - 1 {
        return None;
    }
    let idx = r(f as f64 * 9.0 / (e - 1) as f64) as usize;
    Some(-r(OUT[idx] as f64 * de as f64 / 100.0))
}

/// Copies the still frame's columns `x..x + w`, whole rows, by `off` columns, clipped to the
/// screen.
fn blit(out: &mut Frame, still: &Frame, x: usize, w: usize, off: i64) {
    for c in x..(x + w).min(WIDTH) {
        let d = c as i64 + off;
        if !(0..WIDTH as i64).contains(&d) {
            continue;
        }
        let d = d as usize;
        for y in 0..HEIGHT {
            let (s, t) = ((y * WIDTH + c) * 3, (y * WIDTH + d) * 3);
            out[t..t + 3].copy_from_slice(&still[s..s + 3]);
        }
    }
}

/// Milliseconds to the next frame boundary counted from `since_ms`.
fn till_next(now_ms: i64, since_ms: i64) -> Duration {
    Duration::from_millis((FRAME_MS - (now_ms - since_ms).rem_euclid(FRAME_MS)) as u64)
}

/// A still picture rolling in and out: the frame at a moment and its term — see [`Roll::at`].
pub struct Roll {
    still: Frame,
    runs: Vec<(usize, usize)>,
    since_ms: i64,
    /// `Some` from `leaves` on: the moment the exit began.
    out_ms: Option<i64>,
}

impl Roll {
    /// The picture enters from the right edge from `now_ms`. The strips travel as given —
    /// merge them first if two lines overlapped them (see [`merge`]).
    pub fn enters(still: Frame, runs: Vec<(usize, usize)>, now_ms: i64) -> Self {
        Roll {
            still,
            runs,
            since_ms: now_ms,
            out_ms: None,
        }
    }

    /// The whole picture leaves to the left from `now_ms`. Whatever is on the screen is
    /// forgotten: the exit always starts from the picture whole, so a number cut short in its
    /// entry is shown whole for the exit's first frame.
    pub fn leaves(&mut self, now_ms: i64) {
        self.out_ms = Some(now_ms);
    }

    /// The last moving frame of the phase: the first at rest — or, for the exit, the first
    /// blank one — is one past it.
    fn moving_end(&self) -> i64 {
        match self.out_ms {
            None => self
                .runs
                .iter()
                .enumerate()
                .map(|(i, &(x, _))| 5 * i as i64 + entry_len(WIDTH as i64 - x as i64) - 1)
                .max()
                .unwrap_or(0),
            Some(_) => self
                .runs
                .iter()
                .enumerate()
                .map(|(i, &(x, w))| exit_start(i) + exit_len((x + w) as i64) - 1)
                .max()
                .unwrap_or(0),
        }
    }

    /// The frame at `now_ms` and when it changes next: `None` at rest or once the exit is
    /// over — after it the frame is blank.
    pub fn at(&self, now_ms: i64) -> (Frame, Option<Duration>) {
        let mut f = [0; FRAME_BYTES];
        if self.runs.is_empty() {
            return (f, None);
        }
        let since = self.out_ms.unwrap_or(self.since_ms);
        let f_n = (now_ms - since).div_euclid(FRAME_MS);
        for (i, &(x, w)) in self.runs.iter().enumerate() {
            let off = match self.out_ms {
                None => entry_offset(i, x, f_n),
                Some(_) => exit_offset(i, x, w, f_n),
            };
            if let Some(off) = off {
                blit(&mut f, &self.still, x, w, off);
            }
        }
        let until = (f_n < self.moving_end()).then(|| till_next(now_ms, since));
        (f, until)
    }

    /// Whether some strip is still travelling: the entry and the exit are films, the rest is
    /// a still frame.
    pub fn moving(&self, now_ms: i64) -> bool {
        if self.runs.is_empty() {
            return false;
        }
        let since = self.out_ms.unwrap_or(self.since_ms);
        (now_ms - since).div_euclid(FRAME_MS) < self.moving_end()
    }

    /// Whether the exit is over.
    pub fn over(&self, now_ms: i64) -> bool {
        let Some(out) = self.out_ms else {
            return false;
        };
        self.runs.is_empty() || (now_ms - out).div_euclid(FRAME_MS) >= self.moving_end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::WIDTH;

    fn still(runs: &[(usize, usize)]) -> Frame {
        let mut f = [0; FRAME_BYTES];
        for &(x, w) in runs {
            for y in 0..HEIGHT {
                for dx in 0..w {
                    let at = ((y * WIDTH + x + dx) * 3)..((y * WIDTH + x + dx) * 3 + 3);
                    f[at].fill(255);
                }
            }
        }
        f
    }

    fn lit(f: &Frame) -> Vec<usize> {
        (0..WIDTH)
            .filter(|&x| (0..HEIGHT).any(|y| f[(y * WIDTH + x) * 3] > 0))
            .collect()
    }

    #[test]
    fn the_roll_starts_empty_ends_at_rest_and_leaves_empty() {
        // «09:00» of the stock: two 5-wide digits, a 2-wide colon, two 5-wide digits.
        let runs = vec![(0, 5), (6, 5), (12, 2), (14, 5), (20, 5)];
        let s = still(&runs);
        let roll = Roll::enters(s, runs, 1000);
        assert!(roll.moving(1000));
        assert_eq!(
            lit(&roll.at(1000).0),
            vec![],
            "nothing on screen at the first frame"
        );
        assert_eq!(roll.at(1000).1, Some(Duration::from_millis(20)));
        // The first strip's very first step shows its leftmost column at the right edge — as the stock's.
        assert_eq!(lit(&roll.at(1020).0), vec![24]);
        // The first strip rests after 23 frames; the last starts 20 frames later and needs 13:
        // frame 32 is the first at rest.
        assert!(roll.moving(1000 + 20 * 31));
        let (f, until) = roll.at(1000 + 20 * 32);
        assert_eq!(f, s, "at rest");
        assert_eq!(until, None);
        assert!(!roll.moving(1000 + 20 * 32));
        let mut roll = roll;
        // The exit starts from the picture whole, even ten milliseconds into an entry.
        roll.leaves(1010);
        assert_eq!(
            roll.at(1010).0,
            s,
            "mid-entry the exit begins with the picture whole"
        );
        roll.leaves(3000);
        assert!(roll.moving(3000));
        let (f, until) = roll.at(3000);
        assert_eq!(f, s, "the exit begins with the picture still whole");
        assert_eq!(until, Some(Duration::from_millis(20)));
        // At frame 4 the first strip is gone, the second has moved one pixel, the rest is
        // whole (column 19 is the blank between the digits and stays blank).
        let mut want = (5..=9).collect::<Vec<_>>();
        want.extend(12..=18);
        want.extend(20..=24);
        assert_eq!(lit(&roll.at(3000 + 80).0), want);
        // The last strip starts 6 frames late (round(1,5 · 4)) and needs round(3,5 + 0,33 · 25) = 12.
        let (f, until) = roll.at(3000 + 20 * 17);
        assert_eq!(lit(&f), vec![]);
        assert_eq!(until, None);
        assert!(roll.over(3000 + 20 * 17));
        assert!(!roll.over(3000 + 20 * 16));
    }

    #[test]
    fn a_short_strip_takes_a_shorter_time_and_still_lands() {
        // One strip at the right edge: D = 5, L = round(8 + 4,5) = 13 frames.
        let runs = vec![(20, 5)];
        let s = still(&runs);
        let roll = Roll::enters(s, runs, 0);
        let mut moved = 0;
        for f in 0..13 {
            let (frame, _) = roll.at(20 * f);
            assert!(lit(&frame).len() <= 5);
            if f > 0 && lit(&frame) != lit(&roll.at(20 * (f - 1)).0) {
                moved += 1;
            }
        }
        assert_eq!(roll.at(20 * 12).0, s);
        assert!(moved >= 4, "it travels, not jumps: {moved} moving frames");
        assert_eq!(roll.at(20 * 12).1, None);
    }

    #[test]
    fn the_easing_follows_the_stock_tables() {
        // One strip at the left edge: D = 25, L = 23.
        let runs = vec![(0, 5)];
        let s = still(&runs);
        let roll = Roll::enters(s, runs, 1000);
        assert_eq!(
            lit(&roll.at(1000 + 20 * 2).0),
            [22, 23, 24],
            "IN[2] = 20 of 23 parts remain"
        );
        assert_eq!(
            lit(&roll.at(1000 + 20 * 10).0),
            [8, 9, 10, 11, 12],
            "IN[10] = 7"
        );
        assert_eq!(
            lit(&roll.at(1000 + 20 * 22).0),
            [0, 1, 2, 3, 4],
            "IN[22] = 0: at rest"
        );
        let mut roll = roll;
        roll.leaves(2000);
        // De = 5: E = round(3,5 + 0,33 · 5) = 5 frames; OUT by way of 100 parts.
        assert_eq!(
            lit(&roll.at(2000 + 20 * 2).0),
            [0, 1, 2, 3],
            "OUT[5] = 24: one column gone"
        );
        assert_eq!(
            lit(&roll.at(2000 + 20 * 3).0),
            [0, 1, 2],
            "OUT[7] = 47: two gone"
        );
        let (f, until) = roll.at(2000 + 20 * 4);
        assert_eq!(lit(&f), Vec::<usize>::new(), "gone at E");
        assert_eq!(until, None);
    }

    #[test]
    fn the_deadline_is_the_next_frame_boundary() {
        let roll = Roll::enters(still(&[(0, 5)]), vec![(0, 5)], 1000);
        assert_eq!(roll.at(1007).1, Some(Duration::from_millis(13)));
        assert_eq!(roll.at(1019).1, Some(Duration::from_millis(1)));
        // Before the entry began: nothing on screen, the first frame at the start.
        assert_eq!(lit(&roll.at(993).0), Vec::<usize>::new());
        assert_eq!(roll.at(993).1, Some(Duration::from_millis(7)));
    }

    #[test]
    fn a_run_past_the_right_edge_rests_at_the_clipped_cell() {
        // (23, 5): D = 2, L = max(10, round(8 + 1,8)) = 10; the columns past the edge never
        // light, so the still keeps the visible ones only — the screen ends at 25.
        let s = still(&[(23, 2)]);
        let roll = Roll::enters(s, vec![(23, 5)], 0);
        assert_eq!(lit(&roll.at(180).0), [23, 24], "rests at frame 9");
        assert_eq!(roll.at(180).1, None);
    }

    #[test]
    fn strips_merge_when_they_touch_or_overlap() {
        assert_eq!(
            merge(vec![(0, 4), (4, 2), (8, 3), (20, 5), (21, 2)]),
            vec![(0, 6), (8, 3), (20, 5)]
        );
        assert!(merge(Vec::new()).is_empty());
    }

    #[test]
    fn every_entry_of_the_stock_tables_is_used() {
        // The full-width strip (D = 25, L = 23): one table value per frame.
        for f in 0..22 {
            assert_eq!(
                entry_offset(0, 0, f),
                Some(r(IN[f as usize] as f64 * 25.0 / 23.0)),
                "frame {f}"
            );
        }
        assert_eq!(entry_offset(0, 0, 22), Some(0));
        // The exit of a 20-px way (E = 10): one table value per frame.
        for g in 0..9 {
            assert_eq!(
                exit_offset(0, 0, 20, g),
                Some(-r(OUT[g as usize] as f64 * 20.0 / 100.0)),
                "frame {g}"
            );
        }
        assert_eq!(exit_offset(0, 0, 20, 9), None);
    }
}
