use crate::dialog::Ui;
use crate::led_fx;
use crate::ledpattern::{Color, LEDS, Pattern, Player, fb_bytes};
use crate::leds::{self, FADE_MS, FRAME_MS};
use crate::music_spectrum::MusicFrame;
use crate::screen::Viz;

pub const FILES: [(Role, &str); 6] = [
    (Role::Listening, "alice_listening.led"),
    (Role::Thinking, "alice_thinking.led"),
    (Role::Speaking, "alice_speaking.led"),
    (Role::Error, "error.led"),
    (Role::Timer, "timer.led"),
    (Role::Mute, "mute_mics.led"),
];

// Timings of io.sdk's ring: docs/max.md, "Светодиоды и экран".
pub const ERROR_MS: u64 = 3_000;
pub const MUTE_MS: u64 = 960;
/// io.sdk's 1000 ms overlay starts after its key handling and debounce.
pub const VOLUME_MS: u64 = 1_200;
/// io.sdk draws over us without notice (its alarms, the volume set from HA): a lit frame is
/// written again this often.
pub const REASSERT_MS: u64 = 200;

const BLACK: [Color; LEDS] = [0; LEDS];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Listening,
    Thinking,
    Speaking,
    Error,
    Timer,
    Mute,
}

#[derive(Debug, Default)]
pub struct Patterns {
    pub listening: Option<Pattern>,
    pub thinking: Option<Pattern>,
    pub speaking: Option<Pattern>,
    pub error: Option<Pattern>,
    pub timer: Option<Pattern>,
    pub mute: Option<Pattern>,
}

impl Patterns {
    pub fn set(&mut self, role: Role, pattern: Pattern) {
        let slot = match role {
            Role::Listening => &mut self.listening,
            Role::Thinking => &mut self.thinking,
            Role::Speaking => &mut self.speaking,
            Role::Error => &mut self.error,
            Role::Timer => &mut self.timer,
            Role::Mute => &mut self.mute,
        };
        *slot = Some(pattern);
    }

    fn get(&self, role: Role) -> Option<&Pattern> {
        match role {
            Role::Listening => self.listening.as_ref(),
            Role::Thinking => self.thinking.as_ref(),
            Role::Speaking => self.speaking.as_ref(),
            Role::Error => self.error.as_ref(),
            Role::Timer => self.timer.as_ref(),
            Role::Mute => self.mute.as_ref(),
        }
    }
}

#[derive(Debug)]
struct Background {
    role: Role,
    player: Player,
    start: u64,
}

#[derive(Debug)]
struct Overlay {
    mute: bool,
    player: Player,
    until: u64,
}

#[derive(Debug)]
pub struct Ring {
    patterns: Patterns,
    voice_indication: bool,
    ui: Ui,
    background: Option<Background>,
    error_until: Option<u64>,
    overlay: Option<Overlay>,
    muted: Option<bool>,
    paused_until: Option<u64>,
    layers: leds::Layers,
    /// The frame last returned: fades start from it.
    last_frame: Option<Frame>,
    fade: Option<FadeRun>,
    /// What the picture came from at the last frame: None — a stock pattern (or nothing yet),
    /// else the pulsar layer.
    shown_layer: Option<leds::Layer>,
    /// The previous call returned None (the io.sdk pause): the next frame returns at once.
    hidden: bool,
}

/// A fade in the output bytes, from the frame last shown to the current one.
#[derive(Debug)]
struct FadeRun {
    from: Frame,
    t0: u64,
    ms: u64,
}

impl Ring {
    pub fn new(patterns: Patterns) -> Self {
        Self {
            patterns,
            voice_indication: true,
            ui: Ui::Idle,
            background: None,
            error_until: None,
            overlay: None,
            muted: None,
            paused_until: None,
            layers: leds::Layers::default(),
            last_frame: None,
            fade: None,
            shown_layer: None,
            hidden: false,
        }
    }

    /// The lamp from Home Assistant; changes fade over `transition_ms` (0 — at once).
    pub fn set_light(
        &mut self,
        on: bool,
        color: [u8; 3],
        brightness: f32,
        effect: &str,
        transition_ms: u32,
        _now: u64,
    ) {
        self.layers
            .set_light(on, color, brightness, effect, transition_ms);
    }

    /// `seconds <= 0` — 5 s; at most 3600 s. An empty effect — the solid colour.
    pub fn show_temporary(&mut self, effect: &str, color: [u8; 3], seconds: i32, now: u64) {
        self.layers.show_temporary(effect, color, seconds, now);
    }

    pub fn clear_temporary(&mut self) {
        self.layers.clear_temporary();
    }

    pub fn set_speed(&mut self, k: f32) {
        self.layers.set_speed(k);
    }

    pub fn set_viz(&mut self, viz: Viz, now: u64) {
        self.layers.set_viz(viz, now);
    }

    pub fn set_playing(&mut self, playing: bool, now: u64) {
        self.layers.set_playing(playing, now);
    }

    pub fn music(&mut self, frame: MusicFrame, from_sendspin: bool, now: u64) {
        self.layers.music(frame, from_sendspin, now);
    }

    pub fn set_ambient(&mut self, factor: f32) {
        self.layers.set_ambient(factor);
    }

    pub fn show(&mut self, ui: Ui, now: u64) {
        self.expire(now);
        if ui == Ui::Error {
            self.ui = Ui::Idle;
            self.error_until = Some(now + ERROR_MS);
            self.background = None;
            self.play(Some(Role::Error), now);
            return;
        }
        self.ui = ui;
        if self.error_until.is_some() && ui == Ui::Idle {
            return;
        }
        self.error_until = None;
        self.play(self.role(), now);
    }

    pub fn set_voice_indication(&mut self, on: bool, now: u64) {
        self.expire(now);
        self.voice_indication = on;
        if self.error_until.is_none() {
            self.play(self.role(), now);
        }
    }

    pub fn set_muted(&mut self, muted: bool, now: u64) {
        self.expire(now);
        if self.muted.replace(muted).is_none_or(|was| was == muted) {
            return;
        }
        self.overlay = Some(Overlay {
            mute: muted,
            player: Player::start(now),
            until: now + MUTE_MS,
        });
        self.defer_unstarted(now);
    }

    /// io.sdk's volume overlay ends in black and does not know our state.
    pub fn foreign_draw(&mut self, now: u64) {
        self.expire(now);
        self.paused_until = Some(now + VOLUME_MS);
        self.defer_unstarted(now);
    }

    pub fn frame(&mut self, now: u64) -> Option<[u8; 3 * LEDS]> {
        self.tick(now);
        if self.paused_until.is_some() {
            self.hidden = true;
            return None;
        }
        let resume = std::mem::take(&mut self.hidden);
        let stock = self.stock_showing(now);
        let (target, _) = self.layers.frame(now);
        let layer = self.layers.shown_layer();
        // Under a stock pattern the lamp's transition waits: it is spent at the first frame no
        // stock pattern covers.
        let user_change = (!stock).then(|| self.layers.take_user_change()).flatten();
        let source = (!stock).then_some(layer);
        let frame = if stock {
            fb_bytes(self.colors())
        } else {
            target
        };
        // Transitions run in the output bytes, from the frame last shown. Into a stock pattern,
        // after an io.sdk pause and on the very first frame the picture appears at once.
        let mut fade_ms: Option<u64> = None;
        if !stock && source != self.shown_layer {
            // Into rest from a stock pattern is instant (the stock tests demand byte-exact
            // frames); between the pulsar layers, also into rest, 250 ms.
            if layer != leds::Layer::Off || self.shown_layer.is_some() {
                fade_ms = Some(FADE_MS);
            }
        }
        if !stock
            && let Some(ms) = user_change
            && (source == Some(leds::Layer::User) || self.shown_layer == Some(leds::Layer::User))
        {
            fade_ms = Some(u64::from(ms));
        }
        self.shown_layer = source;
        let keep = self.fade.take();
        // A transition asked for during the io.sdk pause still runs once the ring is ours.
        self.fade = if stock || (resume && fade_ms.is_none()) {
            None
        } else {
            match (self.last_frame, fade_ms) {
                (_, Some(0)) | (None, _) => None,
                (Some(from), Some(ms)) => Some(FadeRun { from, t0: now, ms }),
                (Some(_), None) => keep,
            }
        };
        let fading = self.fade.as_ref().is_some_and(|f| now < f.t0 + f.ms);
        let frame = if fading {
            let f = self.fade.as_ref().unwrap();
            let (from, ms) = (f.from, f.ms);
            let k = led_fx::smoothstep(0.0, 1.0, (now - f.t0) as f32 / ms as f32);
            std::array::from_fn(|i| {
                ((f32::from(frame[i]) - f32::from(from[i]))
                    .mul_add(k, f32::from(from[i]))
                    .round()) as u8
            })
        } else {
            self.fade = None;
            frame
        };
        self.last_frame = Some(frame);
        Some(frame)
    }

    /// A stock pattern decides by state, never by colour: even the black unmute overlay covers
    /// the pulsar layers for its `MUTE_MS`.
    fn stock_showing(&self, now: u64) -> bool {
        self.overlay.is_some()
            || self.error_until.is_some()
            || self.background.as_ref().is_some_and(|b| now >= b.start)
    }

    pub fn next_change(&mut self, now: u64) -> Option<u64> {
        self.expire(now);
        let patterns = &self.patterns;
        let overlay = self.overlay.as_ref().and_then(|o| {
            patterns
                .get(Role::Mute)
                .filter(|_| o.mute)
                .and_then(|p| o.player.next_change_ms(p))
        });
        let background = self.background.as_ref().and_then(|b| {
            if now < b.start {
                return Some(b.start);
            }
            patterns
                .get(b.role)
                .and_then(|p| b.player.next_change_ms(p))
        });
        // An animated layer, a fade or a lamp transition renders frame by frame.
        let frame = (self.fade.is_some() || self.layers.animated()).then(|| now + FRAME_MS);
        [
            self.error_until,
            self.paused_until,
            self.overlay.as_ref().map(|o| o.until),
            overlay,
            background,
            frame,
            self.layers.next_wake(now),
        ]
        .into_iter()
        .flatten()
        .filter(|&t| t > now)
        .min()
    }

    fn role(&self) -> Option<Role> {
        match self.ui {
            Ui::TimerRing => Some(Role::Timer),
            Ui::Idle | Ui::Error => None,
            _ if !self.voice_indication => None,
            Ui::Listening => Some(Role::Listening),
            Ui::Thinking => Some(Role::Thinking),
            Ui::Speaking => Some(Role::Speaking),
        }
    }

    /// As in io.sdk, a state begun under an overlay starts when nothing hides it any more.
    fn visible_from(&self, now: u64) -> u64 {
        [self.overlay.as_ref().map(|o| o.until), self.paused_until]
            .into_iter()
            .flatten()
            .fold(now, u64::max)
    }

    fn play(&mut self, role: Option<Role>, now: u64) {
        let Some(role) = role.filter(|&r| self.patterns.get(r).is_some()) else {
            self.background = None;
            return;
        };
        if self.background.as_ref().is_some_and(|b| b.role == role) {
            return;
        }
        let start = self.visible_from(now);
        self.background = Some(Background {
            role,
            player: Player::start(start),
            start,
        });
    }

    fn defer_unstarted(&mut self, now: u64) {
        let start = self.visible_from(now);
        if let Some(b) = &mut self.background
            && b.start > now
        {
            b.start = start;
            b.player = Player::start(start);
        }
    }

    fn expire(&mut self, now: u64) {
        if self.paused_until.is_some_and(|t| now >= t) {
            self.paused_until = None;
        }
        if self.overlay.as_ref().is_some_and(|o| now >= o.until) {
            self.overlay = None;
        }
        if self.error_until.is_some_and(|t| now >= t) {
            self.error_until = None;
            self.background = None;
            self.play(self.role(), now);
        }
    }

    /// Hidden players advance too, so a state comes back where it would be, as in io.sdk.
    fn tick(&mut self, now: u64) {
        self.expire(now);
        let patterns = &self.patterns;
        if let Some(b) = &mut self.background
            && now >= b.start
            && let Some(p) = patterns.get(b.role)
        {
            b.player.update(p, now);
        }
        if let Some(o) = &mut self.overlay
            && let Some(p) = patterns.get(Role::Mute)
        {
            o.player.update(p, now);
        }
    }

    fn colors(&self) -> &[Color; LEDS] {
        let patterns = &self.patterns;
        if let Some(o) = &self.overlay {
            return match patterns.get(Role::Mute).filter(|_| o.mute) {
                Some(p) => o.player.colors(p),
                None => &BLACK,
            };
        }
        self.background
            .as_ref()
            .and_then(|b| patterns.get(b.role).map(|p| b.player.colors(p)))
            .unwrap_or(&BLACK)
    }
}

type Frame = [u8; 3 * LEDS];

/// What to write to fb5 and when to look again.
#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub write: Option<Frame>,
    pub wake: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Output {
    written: Option<Frame>,
    written_at: u64,
    /// Remaining rewrites of the dark series: a change to black may be written up to three
    /// times, `REASSERT_MS` apart, until a lit frame interrupts.
    dark_left: u32,
}

impl Output {
    /// The last write failed: the next step writes the frame again.
    pub fn forget(&mut self) {
        self.written = None;
    }

    pub fn step(&mut self, ring: &mut Ring, now: u64) -> Step {
        let write = match ring.frame(now) {
            Some(frame) => {
                let due = if lit(&frame) {
                    self.dark_left = 0;
                    self.written != Some(frame) || now >= self.written_at + REASSERT_MS
                } else if self.written != Some(frame) {
                    self.dark_left = 2;
                    true
                } else if self.dark_left > 0 && now >= self.written_at + REASSERT_MS {
                    self.dark_left -= 1;
                    true
                } else {
                    false
                };
                due.then(|| {
                    self.written = Some(frame);
                    self.written_at = now;
                    frame
                })
            }
            None => {
                self.written = None;
                self.dark_left = 0;
                None
            }
        };
        let reassert = self
            .written
            .as_ref()
            .filter(|f| lit(f) || self.dark_left > 0)
            .map(|_| self.written_at + REASSERT_MS);
        let wake = [ring.next_change(now), reassert]
            .into_iter()
            .flatten()
            .min();
        Step { write, wake }
    }
}

fn lit(frame: &Frame) -> bool {
    frame.iter().any(|&b| b != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::led_fx;
    use crate::leds::{CROSSFADE_MS, FADE_MS, STYLE_MS, to_px};
    use crate::music_spectrum::{MUSIC_STALE_MS, MusicFrame as FxFrame};
    use crate::screen::Viz;
    use crate::spectrogram::Style as ScreenStyle;

    fn solid(rgb: &str, ms: u32) -> String {
        format!("{} {ms}\n", vec![rgb; LEDS].join(" "))
    }

    fn pattern(text: &str) -> Pattern {
        Pattern::parse(text).unwrap()
    }

    fn bytes(rgb: [u8; 3]) -> [u8; 3 * LEDS] {
        let [r, g, b] = rgb;
        let mut out = [0; 3 * LEDS];
        for px in out.as_chunks_mut::<3>().0 {
            *px = [b, g, r];
        }
        out
    }

    const LISTEN_A: [u8; 3] = [0x10, 0, 0];
    const LISTEN_B: [u8; 3] = [0x20, 0, 0];
    const THINK_A: [u8; 3] = [0, 0x10, 0];
    const THINK_B: [u8; 3] = [0, 0x20, 0];
    const SPEAK: [u8; 3] = [0, 0, 0x10];
    const ERROR: [u8; 3] = [0x30, 0, 0];
    const TIMER: [u8; 3] = [0, 0x30, 0];
    const MUTE: [u8; 3] = [0x40, 0, 0x40];
    const BLACK_FRAME: [u8; 3 * LEDS] = [0; 3 * LEDS];

    fn patterns() -> Patterns {
        let mut p = Patterns::default();
        p.set(
            Role::Listening,
            pattern(&(solid("100000", 100) + &solid("200000", 100))),
        );
        p.set(
            Role::Thinking,
            pattern(&format!(
                "loop\n{}{}",
                solid("001000", 100),
                solid("002000", 100)
            )),
        );
        p.set(
            Role::Speaking,
            pattern(&format!("loop\n{}", solid("000010", 50))),
        );
        p.set(
            Role::Error,
            pattern(&format!(
                "loop\n{}{}",
                solid("300000", 500),
                solid("310000", 500)
            )),
        );
        p.set(
            Role::Timer,
            pattern(&format!("loop\n{}", solid("003000", 500))),
        );
        p.set(Role::Mute, pattern(&solid("400040", 2_000)));
        p
    }

    fn ring() -> Ring {
        Ring::new(patterns())
    }

    /// The daemon's schedule: a frame at every change up to `to`.
    fn run_to(r: &mut Ring, from: u64, to: u64) -> Option<[u8; 3 * LEDS]> {
        let mut t = from;
        while let Some(next) = r.next_change(t).filter(|&n| n <= to) {
            r.frame(next);
            t = next;
        }
        r.frame(to)
    }

    fn loud() -> FxFrame {
        FxFrame {
            bands: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            loudness: 1.0,
            beat: false,
        }
    }

    /// The Spectrum frame the compositor renders for `loud()` at `phase`, as bytes.
    fn spectrum_frame(phase: f64) -> [u8; 3 * LEDS] {
        let inp = led_fx::MusicInput {
            bands: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            loudness: 1.0,
            flash: 0.0,
        };
        let mut cols = [led_fx::Col::default(); LEDS];
        led_fx::music(
            led_fx::Style::Spectrum,
            &led_fx::MusicState::default(),
            &inp,
            phase,
            &mut cols,
        );
        let colors: [Color; LEDS] = std::array::from_fn(|i| {
            let [r, g, b] = to_px(cols[i], 1.0);
            Color::from_le_bytes([r, g, b, 0])
        });
        fb_bytes(&colors)
    }

    /// `got` is the byte-wise midpoint of `from` and `to`, within one unit of rounding.
    fn assert_mid(got: Option<&[u8; 3 * LEDS]>, from: &[u8; 3 * LEDS], to: &[u8; 3 * LEDS]) {
        let got = got.expect("a frame mid-fade");
        for i in 0..got.len() {
            let want = (i32::from(from[i]) + i32::from(to[i])) as f32 / 2.0;
            assert!(
                (f32::from(got[i]) - want).abs() <= 1.0,
                "byte {i}: {} vs {want}",
                got[i]
            );
        }
    }

    #[test]
    fn idle_is_black_and_holds() {
        let mut r = ring();
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        assert_eq!(r.next_change(0), None);
    }

    #[test]
    fn entering_a_state_starts_its_pattern_and_staying_does_not_restart_it() {
        let mut r = ring();
        r.show(Ui::Listening, 1_000);
        assert_eq!(r.frame(1_000), Some(bytes(LISTEN_A)));
        assert_eq!(r.next_change(1_000), Some(1_100));
        assert_eq!(r.frame(1_150), Some(bytes(LISTEN_B)));
        assert_eq!(r.next_change(1_150), Some(1_200));
        assert_eq!(
            r.frame(1_200),
            Some(bytes(LISTEN_B)),
            "an unlooped pattern holds"
        );
        assert_eq!(r.next_change(1_200), None);
        r.show(Ui::Listening, 1_300);
        assert_eq!(r.frame(1_300), Some(bytes(LISTEN_B)));
        r.show(Ui::Thinking, 1_400);
        assert_eq!(r.frame(1_400), Some(bytes(THINK_A)));
        assert_eq!(r.frame(1_550), Some(bytes(THINK_B)));
        assert_eq!(r.frame(1_650), Some(bytes(THINK_A)), "the loop wraps");
        r.show(Ui::Listening, 1_700);
        assert_eq!(r.frame(1_700), Some(bytes(LISTEN_A)));
    }

    #[test]
    fn each_state_has_its_pattern() {
        let mut r = ring();
        for (ui, want) in [
            (Ui::Speaking, SPEAK),
            (Ui::TimerRing, TIMER),
            (Ui::Thinking, THINK_A),
        ] {
            r.show(ui, 0);
            assert_eq!(r.frame(0), Some(bytes(want)), "{ui:?}");
        }
        r.show(Ui::Idle, 0);
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
    }

    #[test]
    fn an_error_outlasts_a_following_idle_then_goes_dark() {
        let mut r = ring();
        r.show(Ui::Listening, 0);
        r.show(Ui::Error, 100);
        r.show(Ui::Idle, 200);
        assert_eq!(run_to(&mut r, 200, 500), Some(bytes(ERROR)));
        assert_eq!(
            run_to(&mut r, 500, 99 + ERROR_MS),
            Some(bytes([0x31, 0, 0]))
        );
        assert_eq!(r.next_change(99 + ERROR_MS), Some(100 + ERROR_MS));
        assert_eq!(r.frame(100 + ERROR_MS), Some(BLACK_FRAME));
        assert_eq!(r.next_change(100 + ERROR_MS), None);
    }

    #[test]
    fn an_error_ends_dark_even_without_an_idle() {
        let mut r = ring();
        r.show(Ui::Listening, 0);
        r.show(Ui::Error, 0);
        assert_eq!(r.frame(ERROR_MS), Some(BLACK_FRAME));
    }

    #[test]
    fn another_state_replaces_the_error_at_once() {
        let mut r = ring();
        r.show(Ui::Error, 0);
        r.show(Ui::TimerRing, 10);
        assert_eq!(r.frame(10), Some(bytes(TIMER)));
        assert_eq!(r.next_change(10), Some(510));
    }

    #[test]
    fn voice_indication_hides_voice_states_but_not_errors_or_the_timer() {
        let mut r = ring();
        r.show(Ui::Speaking, 0);
        r.set_voice_indication(false, 10);
        assert_eq!(r.frame(10), Some(BLACK_FRAME));
        r.show(Ui::Listening, 20);
        assert_eq!(r.frame(20), Some(BLACK_FRAME));
        r.show(Ui::Error, 30);
        assert_eq!(r.frame(30), Some(bytes(ERROR)));
        r.set_voice_indication(true, 40);
        assert_eq!(
            r.frame(40),
            Some(bytes(ERROR)),
            "an error is not cut by the switch"
        );
        r.show(Ui::TimerRing, 50);
        r.set_voice_indication(false, 60);
        assert_eq!(r.frame(60), Some(bytes(TIMER)));
        r.set_voice_indication(true, 70);
        r.show(Ui::Thinking, 80);
        assert_eq!(r.frame(80), Some(bytes(THINK_A)));
    }

    #[test]
    fn muting_plays_the_mute_pattern_over_a_state_that_keeps_running() {
        let mut r = ring();
        r.set_muted(false, 0);
        assert_eq!(
            r.frame(0),
            Some(BLACK_FRAME),
            "the first state plays nothing"
        );
        r.show(Ui::Thinking, 0);
        r.set_muted(true, 150);
        assert_eq!(r.frame(150), Some(bytes(MUTE)));
        assert_eq!(
            run_to(&mut r, 150, 150 + MUTE_MS),
            Some(bytes(THINK_B)),
            "1110 ms into a 200 ms loop, not its restart"
        );
        r.set_muted(true, 2_000);
        assert_eq!(
            r.frame(2_000),
            Some(bytes(THINK_A)),
            "no change, no overlay"
        );
    }

    #[test]
    fn listening_that_ends_under_the_overlay_holds_its_last_frame() {
        let mut r = ring();
        r.set_muted(false, 0);
        r.show(Ui::Listening, 0);
        r.set_muted(true, 50);
        assert_eq!(r.frame(60), Some(bytes(MUTE)));
        assert_eq!(r.frame(50 + MUTE_MS), Some(bytes(LISTEN_B)));
    }

    #[test]
    fn unmuting_keeps_the_ring_dark_while_the_state_runs_on() {
        let mut r = ring();
        r.set_muted(true, 0);
        r.show(Ui::Thinking, 0);
        r.set_muted(false, 150);
        assert_eq!(r.frame(150), Some(BLACK_FRAME));
        assert_eq!(run_to(&mut r, 150, 150 + MUTE_MS - 1), Some(BLACK_FRAME));
        assert_eq!(run_to(&mut r, 150, 150 + MUTE_MS), Some(bytes(THINK_B)));
    }

    #[test]
    fn a_state_entered_under_an_overlay_starts_when_it_ends() {
        let mut r = ring();
        r.set_muted(false, 0);
        r.set_muted(true, 0);
        r.show(Ui::Listening, 500);
        assert_eq!(r.frame(500), Some(bytes(MUTE)));
        assert_eq!(r.frame(MUTE_MS), Some(bytes(LISTEN_A)));
        assert_eq!(r.next_change(MUTE_MS), Some(MUTE_MS + 100));
        assert_eq!(r.frame(MUTE_MS + 100), Some(bytes(LISTEN_B)));
    }

    #[test]
    fn io_sdk_owns_the_ring_while_it_shows_the_volume() {
        let mut r = ring();
        r.show(Ui::Thinking, 0);
        r.foreign_draw(150);
        assert_eq!(r.frame(150), None);
        assert_eq!(run_to(&mut r, 150, 150 + VOLUME_MS - 1), None);
        assert_eq!(run_to(&mut r, 150, 150 + VOLUME_MS), Some(bytes(THINK_B)));
    }

    #[test]
    fn a_state_shown_under_io_sdk_volume_starts_after_it() {
        let mut r = ring();
        r.foreign_draw(0);
        r.show(Ui::Listening, 500);
        assert_eq!(run_to(&mut r, 500, VOLUME_MS), Some(bytes(LISTEN_A)));
        assert_eq!(
            run_to(&mut r, VOLUME_MS, VOLUME_MS + 100),
            Some(bytes(LISTEN_B))
        );
    }

    #[test]
    fn a_second_overlay_before_a_state_shows_moves_its_start() {
        let mut r = ring();
        r.set_muted(false, 0);
        r.set_muted(true, 0);
        r.show(Ui::Listening, 100);
        r.set_muted(false, 800);
        assert_eq!(run_to(&mut r, 100, 800 + MUTE_MS), Some(bytes(LISTEN_A)));
        r.foreign_draw(800 + MUTE_MS + 50);
        assert_eq!(
            run_to(&mut r, 800 + MUTE_MS, 800 + MUTE_MS + 50 + VOLUME_MS),
            Some(bytes(LISTEN_B)),
            "a state already shown keeps running under the volume"
        );
    }

    #[test]
    fn a_state_waiting_for_an_overlay_also_waits_for_io_sdk_volume() {
        let mut r = ring();
        r.set_muted(false, 0);
        r.set_muted(true, 0);
        r.show(Ui::Listening, 100);
        r.foreign_draw(900);
        let shown = 900 + VOLUME_MS;
        assert_eq!(run_to(&mut r, 100, shown), Some(bytes(LISTEN_A)));
        assert_eq!(run_to(&mut r, shown, shown + 100), Some(bytes(LISTEN_B)));

        let mut r = ring();
        r.set_muted(false, 0);
        r.set_muted(true, 0);
        r.foreign_draw(500);
        r.show(Ui::Listening, 600);
        assert_eq!(run_to(&mut r, 600, 500 + VOLUME_MS), Some(bytes(LISTEN_A)));
    }

    #[test]
    fn a_replaced_error_lets_idle_through_and_a_new_error_restarts() {
        let mut r = ring();
        r.show(Ui::Error, 0);
        r.show(Ui::Listening, 100);
        r.show(Ui::Idle, 200);
        assert_eq!(r.frame(200), Some(BLACK_FRAME));
        assert_eq!(r.next_change(200), None);

        r.show(Ui::Error, 1_000);
        assert_eq!(run_to(&mut r, 1_000, 1_600), Some(bytes([0x31, 0, 0])));
        r.show(Ui::Error, 1_600);
        assert_eq!(r.frame(1_600), Some(bytes(ERROR)));
        assert_eq!(r.next_change(1_600), Some(2_100));
    }

    #[test]
    fn output_writes_changes_once_and_dark_frames_three_times() {
        let mut r = ring();
        let mut out = Output::default();
        r.show(Ui::Listening, 0);
        assert_eq!(out.step(&mut r, 0).write, Some(bytes(LISTEN_A)));
        r.show(Ui::Idle, 100);
        let dark = out.step(&mut r, 100);
        assert_eq!(dark.write, Some(BLACK_FRAME));
        assert_eq!(dark.wake, Some(100 + REASSERT_MS));
        assert_eq!(out.step(&mut r, 150).write, None);
        assert_eq!(out.step(&mut r, 300).write, Some(BLACK_FRAME));
        assert_eq!(out.step(&mut r, 500).write, Some(BLACK_FRAME));
        assert_eq!(
            out.step(&mut r, 700).write,
            None,
            "the dark series stops at three writes"
        );
        // A lit frame interrupts the series.
        r.set_light(true, [255, 0, 0], 1.0, "", 0, 750);
        assert_eq!(out.step(&mut r, 750).write, Some(bytes([204, 0, 0])));
        assert_eq!(out.step(&mut r, 940).write, None);
    }

    #[test]
    fn output_rewrites_a_lit_frame_that_did_not_change() {
        let mut r = ring();
        let mut out = Output::default();
        r.show(Ui::Listening, 0);
        assert_eq!(out.step(&mut r, 0).write, Some(bytes(LISTEN_A)));
        let held = out.step(&mut r, 200);
        assert_eq!(held.write, Some(bytes(LISTEN_B)));
        assert_eq!(held.wake, Some(200 + REASSERT_MS));
        assert_eq!(out.step(&mut r, 300).write, None);
        let again = out.step(&mut r, 200 + REASSERT_MS);
        assert_eq!(again.write, Some(bytes(LISTEN_B)));
        assert_eq!(again.wake, Some(200 + 2 * REASSERT_MS));
    }

    #[test]
    fn output_wakes_for_the_next_frame_before_the_reassert() {
        let mut r = ring();
        let mut out = Output::default();
        r.show(Ui::Thinking, 0);
        assert_eq!(
            out.step(&mut r, 0),
            Step {
                write: Some(bytes(THINK_A)),
                wake: Some(100)
            }
        );
    }

    #[test]
    fn output_retries_a_frame_whose_write_failed() {
        let mut r = ring();
        let mut out = Output::default();
        assert_eq!(out.step(&mut r, 0).write, Some(BLACK_FRAME));
        out.forget();
        assert_eq!(out.step(&mut r, 10).write, Some(BLACK_FRAME));
        assert_eq!(out.step(&mut r, 20).write, None);
    }

    #[test]
    fn output_redraws_after_io_sdk_drew_even_the_same_frame() {
        let mut r = ring();
        let mut out = Output::default();
        r.show(Ui::Speaking, 0);
        assert_eq!(out.step(&mut r, 0).write, Some(bytes(SPEAK)));
        r.foreign_draw(10);
        let paused = out.step(&mut r, 10);
        assert_eq!(paused.write, None);
        assert_eq!(paused.wake, Some(50), "the hidden state keeps its time");
        assert_eq!(out.step(&mut r, 10 + VOLUME_MS).write, Some(bytes(SPEAK)));
    }

    #[test]
    fn a_missing_pattern_leaves_its_state_dark() {
        let mut r = Ring::new(Patterns::default());
        for ui in [Ui::Listening, Ui::Error, Ui::TimerRing] {
            r.show(ui, 0);
            assert_eq!(r.frame(0), Some(BLACK_FRAME), "{ui:?}");
        }
        r.set_muted(false, 0);
        r.set_muted(true, 0);
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
    }

    #[test]
    fn every_role_has_a_stock_file() {
        let mut p = Patterns::default();
        for (role, file) in FILES {
            assert!(file.ends_with(".led"));
            p.set(role, pattern(&solid("010101", 10)));
        }
        for role in [
            Role::Listening,
            Role::Thinking,
            Role::Speaking,
            Role::Error,
            Role::Timer,
            Role::Mute,
        ] {
            assert!(p.get(role).is_some(), "{role:?}");
        }
    }

    #[test]
    fn rest_the_lamp_and_the_music_fade_over_250_ms() {
        let mut r = ring();
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        r.set_light(true, [255, 0, 0], 1.0, "", 250, 1_000);
        assert_eq!(r.frame(1_000), Some(BLACK_FRAME), "the fade starts at rest");
        assert_mid(r.frame(1_125).as_ref(), &BLACK_FRAME, &bytes([204, 0, 0]));
        assert_eq!(r.frame(1_250), Some(bytes([204, 0, 0])));
        // The lamp goes off with a 250 ms transition while the music starts: the layer flips to
        // Music and the fade runs from the red lamp.
        r.set_playing(true, 1_300);
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 1_300);
        r.music(loud(), false, 1_300);
        r.set_light(false, [255, 0, 0], 1.0, "", 250, 1_300);
        let music = spectrum_frame(0.525);
        assert_eq!(
            r.frame(1_300),
            Some(bytes([204, 0, 0])),
            "the fade to music starts at the lamp"
        );
        assert_mid(r.frame(1_425).as_ref(), &bytes([204, 0, 0]), &music);
        assert_eq!(r.frame(1_550), Some(spectrum_frame(0.65)));
    }

    #[test]
    fn the_lamp_fades_over_its_own_transition_ms() {
        let mut r = ring();
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        r.set_light(true, [255, 0, 0], 1.0, "", 500, 1_000);
        assert_eq!(r.frame(1_000), Some(BLACK_FRAME));
        assert_eq!(
            r.frame(1_125),
            Some(bytes([32, 0, 0])),
            "a quarter into 500 ms"
        );
        let red = bytes([204, 0, 0]);
        assert_mid(r.frame(1_250).as_ref(), &BLACK_FRAME, &red);
        assert_eq!(r.frame(1_500), Some(red));
        // Turning off fades over the same transition.
        r.set_light(false, [255, 0, 0], 1.0, "", 500, 2_000);
        assert_eq!(r.frame(2_000), Some(red));
        assert_mid(r.frame(2_250).as_ref(), &red, &BLACK_FRAME);
        assert_eq!(r.frame(2_500), Some(BLACK_FRAME));
        // transition_ms = 0 cuts at once.
        r.set_light(true, [0, 0, 255], 1.0, "", 0, 3_000);
        assert_eq!(r.frame(3_000), Some(bytes([0, 0, 204])));
    }

    #[test]
    fn a_lamp_at_brightness_zero_hides_behind_the_music() {
        let mut r = ring();
        r.set_light(true, [255, 0, 0], 0.0, "", 0, 0);
        r.set_playing(true, 0);
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 0);
        r.music(loud(), false, 0);
        r.music(loud(), false, 100);
        let shown = run_to(&mut r, 0, 200).unwrap();
        assert_ne!(shown, BLACK_FRAME, "the music shows at brightness 0");
        let mut r = ring();
        r.set_light(true, [255, 0, 0], 0.0, "", 0, 0);
        assert_eq!(
            run_to(&mut r, 0, 100),
            Some(BLACK_FRAME),
            "rest without music"
        );
    }

    #[test]
    fn the_show_covers_the_lamp_and_the_music() {
        let mut r = ring();
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        r.set_light(true, [255, 0, 0], 1.0, "", 0, 0);
        r.set_playing(true, 0);
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 0);
        r.music(loud(), false, 0);
        r.frame(10);
        r.show_temporary("", [0, 255, 0], 10, 1_000);
        r.frame(1_000);
        assert_eq!(
            run_to(&mut r, 1_000, 1_300),
            Some(bytes([0, 204, 0])),
            "the show, above lamp and music"
        );
    }

    #[test]
    fn led_show_ends_back_to_the_lamp() {
        let mut r = ring();
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        r.set_light(true, [255, 0, 0], 1.0, "", 0, 0);
        r.frame(10);
        r.show_temporary("", [0, 255, 0], 10, 1_000);
        r.frame(1_000);
        assert_eq!(run_to(&mut r, 1_000, 1_300), Some(bytes([0, 204, 0])));
        assert_mid(
            run_to(&mut r, 1_300, 11_125).as_ref(),
            &bytes([0, 204, 0]),
            &bytes([204, 0, 0]),
        );
        assert_eq!(
            run_to(&mut r, 11_125, 11_000 + FADE_MS),
            Some(bytes([204, 0, 0]))
        );
    }

    #[test]
    fn the_mute_overlay_hides_the_lamp_byte_for_byte() {
        let mut r = ring();
        r.set_muted(false, 0);
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        r.set_light(true, [255, 0, 0], 1.0, "", 0, 0);
        assert_eq!(run_to(&mut r, 0, 300), Some(bytes([204, 0, 0])));
        r.set_muted(true, 500);
        assert_eq!(
            r.frame(500),
            Some(bytes(MUTE)),
            "the overlay covers the lamp at once"
        );
        assert_eq!(run_to(&mut r, 500, 500 + MUTE_MS - 1), Some(bytes(MUTE)));
        let lamp = bytes([204, 0, 0]);
        assert_mid(
            run_to(&mut r, 500 + MUTE_MS - 1, 500 + MUTE_MS + 125).as_ref(),
            &bytes(MUTE),
            &lamp,
        );
        assert_eq!(
            run_to(&mut r, 500 + MUTE_MS + 125, 500 + MUTE_MS + 250),
            Some(lamp)
        );
        // The unmute overlay is black by the stock's design and still hides the lamp.
        r.set_muted(false, 2_000);
        assert_eq!(r.frame(2_000), Some(BLACK_FRAME));
        assert_eq!(
            run_to(&mut r, 2_000, 2_000 + MUTE_MS - 1),
            Some(BLACK_FRAME)
        );
        assert_eq!(
            run_to(&mut r, 2_000 + MUTE_MS - 1, 2_000 + MUTE_MS + 250),
            Some(lamp)
        );
    }

    #[test]
    fn speed_doubles_the_phase_of_the_effects() {
        let mut slow = ring();
        let mut fast = ring();
        for r in [&mut slow, &mut fast] {
            r.frame(0);
            r.set_light(true, [255, 255, 255], 1.0, "Rainbow", 0, 0);
            r.frame(0);
        }
        fast.set_speed(2.0);
        assert_eq!(
            run_to(&mut slow, 0, 2_000),
            run_to(&mut fast, 0, 1_000),
            "2× speed covers twice the phase in the same wall time"
        );
    }

    #[test]
    fn random_music_cycles_by_the_wall_clock_whatever_the_speed() {
        let mut r = ring();
        r.set_viz(Viz::Random, 0);
        r.set_playing(true, 0);
        r.set_speed(4.0);
        let silent = FxFrame {
            bands: [0.0; 8],
            loudness: 0.0,
            beat: false,
        };
        r.music(silent, true, 10);
        assert_eq!(r.frame(10), Some(BLACK_FRAME), "silent Spectrum is black");
        assert_eq!(
            run_to(&mut r, 10, STYLE_MS - CROSSFADE_MS - 1),
            Some(BLACK_FRAME),
            "still Spectrum before the crossfade"
        );
        r.music(silent, false, 29_500);
        r.frame(29_500);
        let switched = run_to(&mut r, 29_500, STYLE_MS).unwrap();
        assert!(
            switched[33..36].iter().any(|&b| b != 0),
            "Pulse at exactly STYLE_MS, speed 4 notwithstanding"
        );
    }

    #[test]
    fn music_needs_playing_the_style_and_a_fresh_frame() {
        let mut r = ring();
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 0);
        assert_eq!(r.frame(0), Some(BLACK_FRAME), "not playing: rest");
        r.set_playing(true, 10);
        assert_eq!(
            run_to(&mut r, 10, 200),
            Some(BLACK_FRAME),
            "no frame yet: rest"
        );
        r.music(loud(), false, 200);
        r.frame(200);
        let on = run_to(&mut r, 200, 500).unwrap();
        assert_ne!(on, BLACK_FRAME, "playing, fixed style, fresh frame");
        r.set_viz(Viz::Off, 500);
        assert_eq!(
            run_to(&mut r, 500, 500 + FADE_MS + 100),
            Some(BLACK_FRAME),
            "the style Off fades out"
        );
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 900);
        r.music(loud(), false, 900);
        r.frame(900);
        let on = run_to(&mut r, 900, 1_200).unwrap();
        let stale = 900 + MUSIC_STALE_MS as u64;
        assert_eq!(
            run_to(&mut r, 1_200, stale),
            Some(on),
            "the fade back starts at the music"
        );
        assert_eq!(
            run_to(&mut r, stale, stale + FADE_MS),
            Some(BLACK_FRAME),
            "a stale frame is as no music"
        );
    }

    fn feed_music(r: &mut Ring, b: usize, now: u64, sendspin: bool) {
        let mut bands = [0.0; 8];
        bands[b] = 1.0;
        r.music(
            FxFrame {
                bands,
                loudness: 1.0,
                beat: false,
            },
            sendspin,
            now,
        );
    }

    #[test]
    fn sendspin_frames_win_until_they_stop_coming() {
        let mut r = ring();
        r.set_playing(true, 0);
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 0);
        let leds = |f: Option<&[u8; 3 * LEDS]>, i: usize| {
            let f = f.expect("a frame");
            f[3 * (23 - i)..3 * (23 - i) + 3].to_vec()
        };
        feed_music(&mut r, 7, 0, true);
        assert_eq!(
            leds(r.frame(10).as_ref(), 0),
            [0, 0, 0],
            "band 7 leaves LED 0 dark"
        );
        feed_music(&mut r, 0, 100, false);
        assert_eq!(
            leds(r.frame(150).as_ref(), 0),
            [0, 0, 0],
            "the speaker frame is dropped while Sendspin is fresh"
        );
        feed_music(&mut r, 0, 600, false);
        assert_ne!(
            leds(r.frame(610).as_ref(), 0),
            [0, 0, 0],
            "the speaker reference takes over"
        );
    }

    #[test]
    fn a_lamp_command_under_io_sdk_volume_keeps_its_transition() {
        let mut r = ring();
        assert_eq!(r.frame(0), Some(BLACK_FRAME));
        r.foreign_draw(10);
        r.set_light(true, [255, 0, 0], 1.0, "", 1_000, 500);
        assert_eq!(r.frame(500), None, "io.sdk owns the ring");
        let back = 10 + VOLUME_MS;
        assert_eq!(
            r.frame(back),
            Some(BLACK_FRAME),
            "the lamp fades in from the frame shown before the pause"
        );
        let mid = run_to(&mut r, back, back + 500).unwrap();
        assert_mid(Some(&mid), &BLACK_FRAME, &bytes([204, 0, 0]));
    }

    #[test]
    fn a_lamp_changed_under_a_stock_pattern_keeps_its_transition() {
        let mut r = ring();
        r.set_muted(false, 0);
        r.set_muted(true, 0);
        // The lamp is turned on while the mute overlay covers the ring.
        r.set_light(true, [255, 0, 0], 1.0, "", 1_000, 500);
        r.frame(500);
        let from = r.frame(MUTE_MS).unwrap();
        assert_eq!(
            from,
            bytes(MUTE),
            "the overlay holds its last frame until it ends"
        );
        let mid = run_to(&mut r, MUTE_MS, MUTE_MS + 500).unwrap();
        assert_mid(Some(&mid), &from, &bytes([204, 0, 0]));
    }

    #[test]
    fn led_zero_of_the_renderer_sits_where_the_stock_led_zero_sits() {
        // A stock pattern lighting LED 0 alone puts its byte on the last fb5 pixel.
        let mut p = Patterns::default();
        p.set(
            Role::Timer,
            pattern(&format!("ff0000 {} 100", vec!["000000"; 23].join(" "))),
        );
        let mut stock = Ring::new(p);
        stock.show(Ui::TimerRing, 0);
        let stock = stock.frame(0).unwrap();
        assert_eq!(&stock[69..], &[0, 0, 255]);
        assert!(stock[..69].iter().all(|&b| b == 0));
        // Disco at phase 0 lights unevenly around LEDs 0, 8 and 16: an asymmetric frame, so a
        // byte-exact comparison pins every renderer LED to the stock's pixel.
        let mut r = ring();
        r.set_playing(true, 0);
        r.set_viz(Viz::Fixed(ScreenStyle::BricksSmall), 0);
        r.music(
            FxFrame {
                bands: [0.0; 8],
                loudness: 0.0,
                beat: false,
            },
            false,
            0,
        );
        let fx = r.frame(0).unwrap();
        let inp = led_fx::MusicInput {
            bands: [0.0; 8],
            loudness: 0.0,
            flash: 0.0,
        };
        let mut cols = [led_fx::Col::default(); LEDS];
        led_fx::music(
            led_fx::Style::Disco,
            &led_fx::MusicState::default(),
            &inp,
            0.0,
            &mut cols,
        );
        let colors: [Color; LEDS] = std::array::from_fn(|i| {
            let [r, g, b] = to_px(cols[i], 1.0);
            Color::from_le_bytes([r, g, b, 0])
        });
        assert_ne!(&stock[69..], &fx[69..72], "the two pictures differ");
        assert_eq!(
            fx,
            fb_bytes(&colors),
            "LED 0 of the renderer on the stock's LED 0 pixel"
        );
    }

    #[test]
    fn after_the_volume_pause_the_frame_returns_at_once_and_the_clock_moved_100_ms() {
        let mut paused = ring();
        let mut plain = ring();
        for r in [&mut paused, &mut plain] {
            r.set_light(true, [255, 255, 255], 1.0, "Rainbow", 0, 0);
        }
        assert_eq!(run_to(&mut paused, 0, 1_000), run_to(&mut plain, 0, 1_000));
        paused.foreign_draw(1_000);
        assert_eq!(paused.frame(1_100), None, "io.sdk owns the ring");
        let resumed = paused.frame(1_000 + VOLUME_MS).unwrap();
        assert_eq!(
            resumed,
            plain.frame(1_100).unwrap(),
            "the clock advanced 100 ms and the frame returned without a fade"
        );
        assert_ne!(resumed, BLACK_FRAME);
    }

    #[test]
    fn every_frame_of_the_stock_patterns_stays_byte_exact() {
        // Walked through run_to, the stock frames arrive byte for byte with the compositor below.
        let mut r = ring();
        r.set_light(true, [255, 0, 0], 1.0, "Rainbow", 0, 0);
        r.set_playing(true, 0);
        r.set_viz(Viz::Fixed(ScreenStyle::BarsBottom), 0);
        r.music(loud(), false, 0);
        r.set_muted(false, 0);
        r.show(Ui::Thinking, 0);
        assert_eq!(run_to(&mut r, 0, 1_100), Some(bytes(THINK_B)));
        r.set_muted(true, 1_100);
        assert_eq!(
            run_to(&mut r, 1_100, 1_100 + MUTE_MS - 1),
            Some(bytes(MUTE))
        );
        assert_eq!(
            run_to(&mut r, 1_100 + MUTE_MS - 1, 1_100 + MUTE_MS),
            Some(bytes(THINK_A)),
            "back to the stock state, byte for byte"
        );
    }
}
