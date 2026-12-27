//! The layers pulsar renders itself on the ring: the lamp, the temporary show, the music.
//!
//! Ported from upstream pulsar v0.9.0's `pulsar-hw/src/leds.rs` `Compositor` (the user light, the
//! temporary show and the music layer, with their timings and arithmetic). The voice states and
//! one-shots stay with the stock patterns in `ring.rs`, and the fades live there too, in the
//! output-byte domain: the stock patterns exist only as bytes, so a fade from them cannot run in
//! the colour domain as upstream's does.

use crate::led_fx::{self, Col, EffectState, LedLayout, MusicInput, MusicState};
use crate::ledpattern::{Color, LEDS, fb_bytes};
use crate::music_spectrum::{MUSIC_STALE_MS, MusicFrame, SENDSPIN_FRESH_MS};
use crate::screen::Viz;
use crate::spectrogram::Style;

/// Between the pulsar layers (the show, the lamp, the music, rest) and into them.
pub const FADE_MS: u64 = 250;
/// One frame of an animated pulsar layer.
pub const FRAME_MS: u64 = 33;
/// The compositor clock advances by at most this much after an io.sdk pause.
pub const MAX_STEP_MS: u64 = 100;
/// The ring's dim factor never drops below this, however dark the room (upstream's `dim()`).
pub const AMBIENT_FLOOR: f32 = 0.3;
/// The Random cycle keeps one style this long, on the wall clock.
pub const STYLE_MS: u64 = 30_000;
/// The crossfade between two styles of the Random cycle.
pub const CROSSFADE_MS: u64 = 1_000;

/// The output cap of upstream's `to_px`.
const MAX_SCALE: f32 = 0.8;

type Frame = [u8; 3 * LEDS];

/// The layer `Layers` showed at the last frame; `ring.rs` fades when it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Layer {
    Off,
    Show,
    User,
    Music,
}

/// The ring's music visualization: Off, the Random cycle, or one fixed style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sel {
    Off,
    Cycle,
    Fixed(led_fx::Style),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// As upstream's `parse_led_color` (`pulsar/src/controller/logic.rs`): "" — white, `#RRGGBB` or
/// `RRGGBB`, hex case-insensitive; None — not a colour.
pub fn parse_led_color(color: &str) -> Option<Rgb> {
    if color.is_empty() {
        return Some(Rgb {
            r: 255,
            g: 255,
            b: 255,
        });
    }
    let hex = color.strip_prefix('#').unwrap_or(color);
    if hex.len() != 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(Rgb {
        r: (v >> 16) as u8,
        g: (v >> 8) as u8,
        b: v as u8,
    })
}

/// The ring style of a select value: Off and Random — none (the cycle is asked separately), the
/// fixed screen styles by the owner's table.
pub fn music_style(viz: Viz) -> Option<led_fx::Style> {
    match viz {
        Viz::Off | Viz::Random => None,
        Viz::Fixed(style) => match style {
            Style::BarsBottom => Some(led_fx::Style::Spectrum),
            Style::BarsCenter | Style::WaveCenter => Some(led_fx::Style::Pulse),
            Style::Pads => Some(led_fx::Style::Polar),
            Style::BricksSmall | Style::Flame => Some(led_fx::Style::Disco),
        },
    }
}

/// One step of the Random cycle: Spectrum → Pulse → Disco → Polar, `STYLE_MS` each by the wall
/// clock, as upstream's `render_music`.
pub fn cycle_style(now: u64, started_at: u64) -> led_fx::Style {
    let t = now.saturating_sub(started_at);
    led_fx::Style::ALL[(t / STYLE_MS % 4) as usize]
}

/// The pixel path of upstream's `to_px` without the case matrix: gamma 2, the ambient dim factor
/// (the ring's floor is the caller's job), the 80 % cap. Bytes in (r, g, b) order; the ring's
/// (B, G, R) pixel order is `fb_bytes`' job.
pub fn to_px(c: Col, dim: f32) -> [u8; 3] {
    let mut p = [
        led_fx::clamp01(c.r) * dim,
        led_fx::clamp01(c.g) * dim,
        led_fx::clamp01(c.b) * dim,
    ];
    for v in &mut p {
        *v *= *v;
    }
    p.map(|v| (v.min(1.0) * MAX_SCALE * 255.0).round() as u8)
}

/// Everything pulsar renders below the stock patterns: the temporary show, the user lamp and the
/// music, with the phase clock, the smoothed music input and the ambient factor. Upstream's
/// `Compositor` without the voice states, one-shots and fades.
#[derive(Debug)]
pub struct Layers {
    // led_show
    show_on: bool,
    show_effect: String,
    show_col: Col,
    show_until: u64,
    show_fx: EffectState,
    // user light
    user_on: bool,
    user_col: Col,
    user_bri: f32,
    user_effect: String,
    user_fx: EffectState,
    user_changed: bool,
    user_transition: u32,
    // music
    style: Sel,
    playing: bool,
    mus_in: MusicFrame,
    mus_in_ms: Option<u64>,
    /// A beat of the last frame, drawn once.
    mus_beat: bool,
    /// Sendspin frames win over the speaker reference until this time.
    sendspin_until: u64,
    mus_shown: MusicInput,
    mus_st: MusicState,
    cycle_t0: u64,
    // time
    speed: f32,
    ambient: f32,
    /// Speed-scaled seconds.
    phase: f64,
    last_ms: Option<u64>,
    // for ring.rs
    shown_layer: Layer,
    animated: bool,
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            show_on: false,
            show_effect: String::new(),
            show_col: Col::default(),
            show_until: 0,
            show_fx: EffectState::default().with_layout(LedLayout::Ring),
            user_on: false,
            user_col: led_fx::rgb(255, 255, 255),
            user_bri: 1.0,
            user_effect: String::new(),
            user_fx: EffectState::default().with_layout(LedLayout::Ring),
            user_changed: false,
            user_transition: 0,
            style: Sel::Off,
            playing: false,
            mus_in: MusicFrame::default(),
            mus_in_ms: None,
            mus_beat: false,
            sendspin_until: 0,
            mus_shown: MusicInput::default(),
            mus_st: MusicState::default(),
            cycle_t0: 0,
            speed: 1.0,
            ambient: 1.0,
            phase: 0.0,
            last_ms: None,
            shown_layer: Layer::Off,
            animated: false,
        }
    }
}

impl Layers {
    pub(crate) fn set_light(
        &mut self,
        on: bool,
        color: [u8; 3],
        brightness: f32,
        effect: &str,
        transition_ms: u32,
    ) {
        self.user_on = on;
        self.user_col = led_fx::rgb(color[0], color[1], color[2]);
        self.user_bri = led_fx::clamp01(brightness);
        self.user_effect = effect.to_string();
        self.user_changed = true;
        self.user_transition = transition_ms;
    }

    /// `seconds <= 0` — 5 s, at most 3600 s; an empty effect — the solid colour. Replaces the
    /// running show.
    pub(crate) fn show_temporary(&mut self, effect: &str, color: [u8; 3], seconds: i32, now: u64) {
        self.show_on = true;
        self.show_effect = effect.to_string();
        self.show_col = led_fx::rgb(color[0], color[1], color[2]);
        let seconds = if seconds <= 0 {
            5
        } else {
            seconds.min(3600) as u64
        };
        self.show_until = now + seconds * 1000;
        self.show_fx = EffectState::default().with_layout(LedLayout::Ring);
    }

    pub(crate) fn clear_temporary(&mut self) {
        self.show_on = false;
    }

    /// 0.25..4: the motion multiplier of the lamp, show and music effects.
    pub(crate) fn set_speed(&mut self, k: f32) {
        self.speed = if k.is_finite() {
            k.clamp(0.25, 4.0)
        } else {
            1.0
        };
    }

    pub(crate) fn set_viz(&mut self, viz: Viz, now: u64) {
        let style = match music_style(viz) {
            Some(s) => Sel::Fixed(s),
            None if viz == Viz::Random => Sel::Cycle,
            None => Sel::Off,
        };
        if style == self.style {
            return;
        }
        self.style = style;
        self.cycle_t0 = now;
    }

    pub(crate) fn set_playing(&mut self, playing: bool, now: u64) {
        if playing == self.playing {
            return;
        }
        self.playing = playing;
        if playing {
            self.cycle_t0 = now;
            self.mus_shown = MusicInput::default();
        }
    }

    /// Music features; Sendspin frames win while they keep coming, as upstream's `Cmd::Music`.
    pub(crate) fn music(&mut self, f: MusicFrame, from_sendspin: bool, now: u64) {
        if from_sendspin {
            self.sendspin_until = now + SENDSPIN_FRESH_MS as u64;
        } else if now < self.sendspin_until {
            return;
        }
        self.mus_in = f;
        self.mus_in_ms = Some(now);
        if f.beat {
            self.mus_beat = true;
        }
    }

    pub(crate) fn set_ambient(&mut self, factor: f32) {
        self.ambient = factor;
    }

    /// Renders the frame at `now`; true when the content moves (a further frame is due).
    pub(crate) fn frame(&mut self, now: u64) -> (Frame, bool) {
        let step = self
            .last_ms
            .map_or(0, |l| now.saturating_sub(l).min(MAX_STEP_MS));
        self.last_ms = Some(now);
        let dt = step as f64 / 1000.0 * f64::from(self.speed);
        self.phase += dt;
        self.expire(now);
        let layer = self.active_layer(now);
        if layer == Layer::Music {
            self.update_music(now, step as f64 / 1000.0);
            led_fx::music_step(
                &mut self.mus_st,
                &self.mus_shown,
                self.mus_beat,
                self.phase,
                dt,
            );
        }
        self.mus_beat = false;
        let mut cols = [Col::default(); LEDS];
        let animated = match layer {
            Layer::Show => led_fx::effect(
                &self.show_effect,
                self.show_col,
                1.0,
                self.phase,
                dt,
                &mut self.show_fx,
                &mut cols,
            ),
            Layer::User => led_fx::effect(
                &self.user_effect,
                self.user_col,
                self.user_bri,
                self.phase,
                dt,
                &mut self.user_fx,
                &mut cols,
            ),
            Layer::Music => {
                self.render_music(now, &mut cols);
                true
            }
            Layer::Off => false,
        };
        let dim = self.dim();
        // LED 0 of the renderer is LED 0 of the stock patterns: the same `fb_bytes` order.
        let colors: [Color; LEDS] = std::array::from_fn(|i| {
            let [r, g, b] = to_px(cols[i], dim);
            Color::from_le_bytes([r, g, b, 0])
        });
        self.shown_layer = layer;
        self.animated = animated;
        (fb_bytes(&colors), animated)
    }

    pub(crate) fn shown_layer(&self) -> Layer {
        self.shown_layer
    }

    pub(crate) fn animated(&self) -> bool {
        self.animated
    }

    /// The lamp's requested transition, once; `ring.rs` uses it as the fade length.
    pub(crate) fn take_user_change(&mut self) -> Option<u32> {
        if !self.user_changed {
            return None;
        }
        self.user_changed = false;
        Some(self.user_transition)
    }

    /// Where the picture changes next on its own: the show's end, the music's staleness.
    pub(crate) fn next_wake(&self, now: u64) -> Option<u64> {
        let mut t: Option<u64> = None;
        let mut take = |e: u64| {
            if e > now && t.is_none_or(|t| e < t) {
                t = Some(e);
            }
        };
        if self.show_on {
            take(self.show_until);
        }
        if self.playing
            && self.style != Sel::Off
            && let Some(ms) = self.mus_in_ms
        {
            take(ms.saturating_add(MUSIC_STALE_MS as u64));
        }
        t
    }

    fn expire(&mut self, now: u64) {
        if self.show_on && now >= self.show_until {
            self.show_on = false;
        }
    }

    fn active_layer(&self, now: u64) -> Layer {
        if self.show_on {
            Layer::Show
        } else if self.user_on && self.user_bri > 0.0 {
            Layer::User
        } else if self.music_shown(now) {
            Layer::Music
        } else {
            Layer::Off
        }
    }

    fn music_shown(&self, now: u64) -> bool {
        self.playing
            && self.style != Sel::Off
            && self
                .mus_in_ms
                .is_some_and(|t| now.saturating_sub(t) < MUSIC_STALE_MS as u64)
    }

    /// Ring brightness from the ambient factor, as upstream's `dim()`.
    fn dim(&self) -> f32 {
        AMBIENT_FLOOR + 0.7 * (self.ambient - 0.02) / 0.98
    }

    /// Smoothed music inputs: the band peaks hold and release over 250 ms, the beat flash dies
    /// over 150 ms (upstream's `update_music`).
    fn update_music(&mut self, now: u64, dt_s: f64) {
        let fresh = self
            .mus_in_ms
            .is_some_and(|t| now.saturating_sub(t) < MUSIC_STALE_MS as u64);
        let rel = (-dt_s / 0.25).exp() as f32;
        let shown = &mut self.mus_shown;
        for (s, v) in shown.bands.iter_mut().zip(self.mus_in.bands) {
            *s = (if fresh { v } else { 0.0 }).max(*s * rel);
        }
        shown.loudness = (if fresh { self.mus_in.loudness } else { 0.0 }).max(shown.loudness * rel);
        shown.flash *= (-dt_s / 0.15).exp() as f32;
        if self.mus_beat {
            shown.flash = 1.0;
        }
    }

    /// The Random cycle: `STYLE_MS` per style on the wall clock, `CROSSFADE_MS` of crossfade into
    /// the next one (upstream's `render_music`).
    fn render_music(&mut self, now: u64, out: &mut [Col]) {
        let style = match self.style {
            Sel::Off => return,
            Sel::Fixed(style) => {
                led_fx::music(style, &self.mus_st, &self.mus_shown, self.phase, out);
                return;
            }
            Sel::Cycle => cycle_style(now, self.cycle_t0),
        };
        led_fx::music(style, &self.mus_st, &self.mus_shown, self.phase, out);
        let into = now.saturating_sub(self.cycle_t0) % STYLE_MS;
        if into < STYLE_MS - CROSSFADE_MS {
            return;
        }
        let next = cycle_style(now + STYLE_MS - into, self.cycle_t0);
        let f = led_fx::smoothstep(
            0.0,
            1.0,
            (into - (STYLE_MS - CROSSFADE_MS)) as f32 / CROSSFADE_MS as f32,
        );
        let mut alt = [Col::default(); LEDS];
        led_fx::music(next, &self.mus_st, &self.mus_shown, self.phase, &mut alt);
        for (o, a) in out.iter_mut().zip(&alt) {
            *o = led_fx::lerp(*o, *a, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::led_fx::Style as FxStyle;
    use crate::spectrogram::Style as ScreenStyle;

    #[test]
    fn parse_led_color_follows_upstream() {
        assert_eq!(
            parse_led_color(""),
            Some(Rgb {
                r: 255,
                g: 255,
                b: 255
            })
        );
        assert_eq!(parse_led_color("#ff0000"), Some(Rgb { r: 255, g: 0, b: 0 }));
        assert_eq!(
            parse_led_color("00FF80"),
            Some(Rgb {
                r: 0,
                g: 255,
                b: 128
            })
        );
        assert_eq!(parse_led_color("#12345g"), None);
        assert_eq!(parse_led_color("12345"), None);
        assert_eq!(parse_led_color("red"), None);
    }

    #[test]
    fn music_style_maps_the_screen_styles() {
        assert_eq!(music_style(Viz::Off), None);
        assert_eq!(music_style(Viz::Random), None);
        assert_eq!(
            music_style(Viz::Fixed(ScreenStyle::BarsBottom)),
            Some(FxStyle::Spectrum)
        );
        assert_eq!(
            music_style(Viz::Fixed(ScreenStyle::BarsCenter)),
            Some(FxStyle::Pulse)
        );
        assert_eq!(
            music_style(Viz::Fixed(ScreenStyle::WaveCenter)),
            Some(FxStyle::Pulse)
        );
        assert_eq!(
            music_style(Viz::Fixed(ScreenStyle::Pads)),
            Some(FxStyle::Polar)
        );
        assert_eq!(
            music_style(Viz::Fixed(ScreenStyle::BricksSmall)),
            Some(FxStyle::Disco)
        );
        assert_eq!(
            music_style(Viz::Fixed(ScreenStyle::Flame)),
            Some(FxStyle::Disco)
        );
    }

    #[test]
    fn cycle_style_walks_spectrum_pulse_disco_polar_every_30_s() {
        let at = |ms: u64| cycle_style(1_000 + ms, 1_000);
        assert_eq!(at(0), FxStyle::Spectrum);
        assert_eq!(
            at(STYLE_MS - 1),
            FxStyle::Spectrum,
            "up to, not into, STYLE_MS"
        );
        assert_eq!(
            at(STYLE_MS),
            FxStyle::Pulse,
            "the change is exactly at STYLE_MS"
        );
        assert_eq!(at(2 * STYLE_MS), FxStyle::Disco);
        assert_eq!(at(3 * STYLE_MS), FxStyle::Polar);
        assert_eq!(at(4 * STYLE_MS), FxStyle::Spectrum, "and round again");
    }

    #[test]
    fn to_px_squares_scales_and_caps() {
        // Gamma 2: 0.5 lands at 0.25·255 = 64 before the dim factor and the 80 % cap.
        assert_eq!(
            to_px(
                Col {
                    r: 0.5,
                    g: 0.0,
                    b: 0.0
                },
                1.0
            ),
            [51, 0, 0]
        );
        // Full white is 204, never 255.
        assert_eq!(
            to_px(
                Col {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0
                },
                1.0
            ),
            [204, 204, 204]
        );
        // The ambient floor is the caller's job: the factor passes through as given.
        assert_eq!(
            to_px(
                Col {
                    r: 1.0,
                    g: 0.0,
                    b: 0.0
                },
                0.1
            ),
            [2, 0, 0]
        );
    }
}
