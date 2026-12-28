use std::collections::VecDeque;

/// The wake thread scores behind the live stream: this holds what followed the detected frame.
#[derive(Debug)]
pub struct Preroll {
    buf: VecDeque<i16>,
    end: u64,
    cap: usize,
}

impl Preroll {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap),
            end: 0,
            cap,
        }
    }

    pub fn push(&mut self, pos: u64, samples: &[i16]) {
        if pos != self.end {
            self.buf.clear();
        }
        self.buf.extend(samples);
        self.end = pos + samples.len() as u64;
        let excess = self.buf.len().saturating_sub(self.cap);
        self.buf.drain(..excess);
    }

    pub fn since(&self, pos: u64) -> Vec<i16> {
        let start = self.end - self.buf.len() as u64;
        let skip = usize::try_from(pos.saturating_sub(start)).unwrap_or(usize::MAX);
        self.buf.iter().skip(skip).copied().collect()
    }

    /// The last `len` samples at or before `end_pos`: fewer when the ring holds less or is
    /// younger than that.
    pub fn tail(&self, end_pos: u64, len: usize) -> Vec<i16> {
        let start = self.end - self.buf.len() as u64;
        let avail = end_pos
            .saturating_add(1)
            .saturating_sub(start)
            .min(self.buf.len() as u64) as usize;
        let n = len.min(avail);
        self.buf.iter().skip(avail - n).copied().take(n).collect()
    }
}

pub const LEVEL_FRAME: usize = 512;
/// The level window: the last 47 frames of 512 samples, 1.5 s at 16 kHz.
pub const LEVEL_FRAMES: usize = 47;
pub const LEVEL_LOUDEST: usize = 8;
/// Calibration between this station's processed `vqe_0` and pulsar's raw microphones; set by
/// comparing the logged levels of two stations on one phrase.
pub const ARBITER_LEVEL_OFFSET_DB: f32 = 0.0;

/// Port of pulsar-audio's `wake_level_db` (frontend.rs): mean squares of the last
/// `LEVEL_FRAMES` frames of `LEVEL_FRAME` samples aligned to the stream position, the mean of
/// the `LEVEL_LOUDEST` loudest of them, in dBFS clamped to -100..0 and rounded to 0.1 dB.
/// Stations compare the printed "%.1f" values, so this must be the same number the peers see.
pub fn wake_level_db(samples: &[i16], first_pos: u64) -> f32 {
    let frame = LEVEL_FRAME as u64;
    let end = first_pos.saturating_add(samples.len() as u64);
    let first_full = first_pos.div_ceil(frame) * frame;
    let count = end.saturating_sub(first_full) / frame;
    let keep = (count as usize).min(LEVEL_FRAMES);
    // Frames before the pre-roll's start count as silence, as upstream's zero-filled history.
    let mut means = vec![0.0f32; LEVEL_FRAMES - keep];
    let mut at = first_full + (count - keep as u64) * frame;
    while at + frame <= end {
        let from = (at - first_pos) as usize;
        means.push(mean_square(&samples[from..from + LEVEL_FRAME]));
        at += frame;
    }
    means.sort_unstable_by(|a, b| b.total_cmp(a));
    let mut sum = 0.0f32;
    for &v in &means[..LEVEL_LOUDEST] {
        sum += v;
    }
    let db = (10.0 * (sum / LEVEL_LOUDEST as f32 + 1e-10).log10()).clamp(-100.0, 0.0);
    ((db * 10.0).round() / 10.0 + ARBITER_LEVEL_OFFSET_DB).clamp(-100.0, 0.0)
}

/// Upstream's `mean_square` over the [-1, 1] VQE scale; the fused multiply-add is upstream's.
fn mean_square(d: &[i16]) -> f32 {
    let mut sq = 0.0f64;
    for &v in d {
        let v = f32::from(v) * (1.0 / 32768.0);
        sq = f64::from(v).mul_add(f64::from(v), sq);
    }
    (sq / d.len() as f64) as f32
}

const SAMPLES_PER_MS: i64 = 16;

/// pulsar's "Command start offset": positive moves the start later, toward the command.
pub fn command_start(wake_end: u64, offset_ms: i32) -> u64 {
    let shift = i64::from(offset_ms) * SAMPLES_PER_MS;
    let pos = i64::try_from(wake_end)
        .unwrap_or(i64::MAX)
        .saturating_add(shift);
    u64::try_from(pos).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn ramp(from: i16, n: usize) -> Vec<i16> {
        (0..n).map(|i| from + i as i16).collect()
    }

    fn sine(amplitude: f64, len: usize) -> Vec<i16> {
        (0..len)
            .map(|n| (amplitude * (2.0 * PI * 440.0 * n as f64 / 16_000.0).sin()).round() as i16)
            .collect()
    }

    #[test]
    fn tail_gives_the_last_len_samples_at_or_before_a_position() {
        let mut p = Preroll::new(100);
        p.push(0, &ramp(0, 10));
        assert_eq!(p.tail(9, 4), ramp(6, 4), "positions 6..=9");
        assert_eq!(p.tail(5, 4), ramp(2, 4));
        assert_eq!(p.tail(3, 10), ramp(0, 4), "younger than asked");
        assert_eq!(p.tail(99, 4), ramp(6, 4), "older than the ring holds");
        assert_eq!(p.tail(9, 0), Vec::<i16>::new());
        p.push(10, &ramp(10, 4));
        assert_eq!(p.tail(12, 2), ramp(11, 2));
        let p = Preroll::new(4);
        assert!(p.tail(9, 4).is_empty(), "an empty ring");
    }

    #[test]
    fn a_quiet_sine_reads_its_mean_square_level() {
        // 47 frames of a -20 dBFS-peak sine: its mean square is half the peak power, -23 dB.
        let s = sine(3277.0, LEVEL_FRAMES * LEVEL_FRAME);
        let db = wake_level_db(&s, 0);
        assert!((db + 23.0).abs() <= 0.3, "{db}");
    }

    #[test]
    fn the_loudest_frames_win_over_the_silence_before() {
        let mut s = vec![0i16; 24_000];
        s.extend(sine(3277.0, LEVEL_FRAMES * LEVEL_FRAME));
        let db = wake_level_db(&s, 0);
        assert!((db + 23.0).abs() <= 0.3, "{db}");
    }

    #[test]
    fn silence_and_an_empty_tail_clamp_to_minus_100() {
        assert_eq!(wake_level_db(&[0; LEVEL_FRAMES * LEVEL_FRAME], 0), -100.0);
        assert_eq!(wake_level_db(&[], 0), -100.0);
    }

    #[test]
    fn frames_align_to_the_stream_position() {
        // A partial lead-in drops; the full frames keep the sine's level.
        let s = sine(3277.0, LEVEL_FRAMES * LEVEL_FRAME);
        let db = wake_level_db(&s, 100);
        assert!((db + 23.0).abs() <= 0.3, "{db}");
    }

    #[test]
    fn a_young_ring_counts_what_it_has() {
        // Fewer than 47 frames: the missing older ones read as silence and lose to the sine.
        let s = sine(3277.0, 9 * LEVEL_FRAME);
        let db = wake_level_db(&s, 0);
        assert!((db + 23.0).abs() <= 0.3, "{db}");
    }

    #[test]
    fn returns_the_samples_after_a_position() {
        let mut p = Preroll::new(100);
        p.push(0, &ramp(0, 10));
        p.push(10, &ramp(10, 10));
        assert_eq!(p.since(15), ramp(15, 5));
        assert_eq!(p.since(20), Vec::<i16>::new());
        assert_eq!(p.since(99), Vec::<i16>::new());
    }

    #[test]
    fn a_position_older_than_the_ring_gives_everything_held() {
        let mut p = Preroll::new(8);
        p.push(0, &ramp(0, 10));
        p.push(10, &ramp(10, 4));
        assert_eq!(p.since(0), ramp(6, 8));
    }

    #[test]
    fn a_gap_drops_the_audio_before_it() {
        let mut p = Preroll::new(100);
        p.push(0, &ramp(0, 10));
        p.push(25, &ramp(25, 5));
        assert_eq!(p.since(0), ramp(25, 5));
        assert_eq!(p.since(27), ramp(27, 3));
    }

    #[test]
    fn empty_ring_returns_nothing() {
        let p = Preroll::new(4);
        assert!(p.since(0).is_empty());
    }

    #[test]
    fn command_start_shifts_by_16_samples_per_ms() {
        assert_eq!(command_start(16_000, 0), 16_000);
        assert_eq!(command_start(16_000, 200), 19_200);
        assert_eq!(command_start(16_000, -100), 14_400);
        assert_eq!(command_start(800, -100), 0);
    }
}
