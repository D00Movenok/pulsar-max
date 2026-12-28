//! Unknown, missing or bad keys keep their default: a build rolled back to `prev/` and a newer one
//! read each other's file.

use crate::clock::{Clock, Face, Format};
use crate::clockfont::Size;
use crate::dialog::FOLLOWUP_DURATION_MAX_S;
use crate::pixelfont::{TextSize, scroll_ms};
use crate::screen::Viz;
use crate::thinking::Sound;

/// The lamp from Home Assistant, persisted under upstream's key names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Light {
    pub on: bool,
    /// Percent 0–100.
    pub brightness: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// Empty: solid colour.
    pub effect: String,
}

impl Default for Light {
    fn default() -> Self {
        // First switch-on after an update: off, so the ring rests dark as the stock leaves it.
        Self {
            on: false,
            brightness: 100,
            r: 255,
            g: 255,
            b: 255,
            effect: String::new(),
        }
    }
}

/// At 1-2 m `vqe_0` speech sits near -62 dBFS (docs/max.md, "Звук"); with 24 dB faster-whisper
/// (large-v3) dropped such requests as silence, with 36 dB it heard them.
pub const DEFAULT_MIC_GAIN_DB: u32 = 36;
/// Hundredths of the LED speed: 0.25–4 as HA sends it.
pub const LED_SPEED_MIN: u16 = 25;
pub const LED_SPEED_MAX: u16 = 400;
pub const MIC_GAIN_MAX_DB: u32 = 40;
pub const DEFAULT_FOLLOWUP_S: u32 = 10;
pub const COMMAND_OFFSET_MIN_MS: i32 = -100;
pub const COMMAND_OFFSET_MAX_MS: i32 = 200;
pub const ASSIST_GAIN_MIN_DB: i32 = -12;
pub const ASSIST_GAIN_MAX_DB: i32 = 12;
/// A change is written this long after the last one: a slider or an automation burst is one flash
/// write, as in pulsar's `state.conf`.
pub const SAVE_DELAY_MS: u64 = 1000;

// `Copy` was dropped for `tz: String`; pass settings by reference or clone explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub viz: Viz,
    pub voice_indication: bool,
    pub wake_sound: bool,
    pub mic_gain_db: u32,
    pub followup_s: u32,
    pub command_offset_ms: i32,
    pub clock: Clock,
    /// Empty: no time zone set.
    pub tz: String,
    pub light: Light,
    /// Hundredths (25..=400), so `Settings` stays `Eq`.
    pub led_speed: u16,
    /// The Assist answer's gain, −12..12 dB; above 0 dB the helper's enhancer applies it.
    pub assist_gain_db: i32,
    pub thinking_sound: Sound,
    /// Nearest station answers: the arbitration of a wake claim decides who starts the dialog.
    pub nearest_station_answers: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            viz: Viz::Random,
            voice_indication: true,
            wake_sound: true,
            mic_gain_db: DEFAULT_MIC_GAIN_DB,
            followup_s: DEFAULT_FOLLOWUP_S,
            command_offset_ms: 0,
            clock: Clock::default(),
            tz: String::new(),
            light: Light::default(),
            led_speed: 100,
            assist_gain_db: 0,
            thinking_sound: Sound::Off,
            nearest_station_answers: true,
        }
    }
}

impl Settings {
    /// A missing file is a first start, not an error to report.
    pub fn from_read(read: std::io::Result<String>) -> (Self, Option<std::io::Error>) {
        match read {
            Ok(text) => (Self::parse(&text), None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(e) => (Self::default(), Some(e)),
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        // A previous build wrote no clock_size key: the countdown takes the selected face's size.
        let mut clock_size_read = false;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            let num = || value.parse::<f32>().ok();
            match key.trim() {
                "music_viz" => s.viz = Viz::parse(value).unwrap_or(s.viz),
                "voice_indication" => {
                    s.voice_indication = flag(value).unwrap_or(s.voice_indication)
                }
                "wake_sound" => s.wake_sound = flag(value).unwrap_or(s.wake_sound),
                "mic_gain_db" => {
                    s.mic_gain_db = num().and_then(mic_gain_db).unwrap_or(s.mic_gain_db)
                }
                "followup_duration_s" => {
                    s.followup_s = num().and_then(followup_s).unwrap_or(s.followup_s);
                }
                "command_start_offset_ms" => {
                    s.command_offset_ms = num()
                        .and_then(command_offset_ms)
                        .unwrap_or(s.command_offset_ms);
                }
                "clock_face" => s.clock.face = Face::parse(value).unwrap_or(s.clock.face),
                "colon_blink" => s.clock.colon_blink = flag(value).unwrap_or(s.clock.colon_blink),
                "clock_format" => s.clock.format = Format::parse(value).unwrap_or(s.clock.format),
                "clock_text_speed" => {
                    s.clock.text_speed_ms =
                        num().and_then(scroll_ms).unwrap_or(s.clock.text_speed_ms);
                }
                "clock_text_size" => {
                    s.clock.text_size = TextSize::parse(value).unwrap_or(s.clock.text_size);
                }
                "clock_size" => {
                    clock_size_read = true;
                    s.clock.size = Size::parse(value).unwrap_or(s.clock.size);
                }
                "clock_spoken_numbers" => {
                    s.clock.spoken_numbers = flag(value).unwrap_or(s.clock.spoken_numbers);
                }
                "tz" => s.tz = value.to_string(),
                "light_on" => s.light.on = flag(value).unwrap_or(s.light.on),
                "light_brightness" => {
                    s.light.brightness = num()
                        .and_then(light_brightness)
                        .unwrap_or(s.light.brightness);
                }
                "light_r" => s.light.r = num().and_then(color_byte).unwrap_or(s.light.r),
                "light_g" => s.light.g = num().and_then(color_byte).unwrap_or(s.light.g),
                "light_b" => s.light.b = num().and_then(color_byte).unwrap_or(s.light.b),
                "light_effect" => s.light.effect = value.to_string(),
                "led_speed" => {
                    s.led_speed = value
                        .parse::<u16>()
                        .ok()
                        .filter(|v| (LED_SPEED_MIN..=LED_SPEED_MAX).contains(v))
                        .unwrap_or(s.led_speed);
                }
                "assist_gain_db" => {
                    s.assist_gain_db = value
                        .parse::<i32>()
                        .ok()
                        .filter(|v| (ASSIST_GAIN_MIN_DB..=ASSIST_GAIN_MAX_DB).contains(v))
                        .unwrap_or(s.assist_gain_db);
                }
                "thinking_sound" => {
                    s.thinking_sound = Sound::parse(value).unwrap_or(s.thinking_sound);
                }
                "nearest_station_answers" => {
                    s.nearest_station_answers = flag(value).unwrap_or(s.nearest_station_answers);
                }
                _ => {}
            }
        }
        // Without the key the countdown takes the selected face's size, so a conf from a
        // previous build with clock_face=Large gives a large countdown at once.
        if !clock_size_read && let Some(size) = s.clock.face.size() {
            s.clock.size = size;
        }
        s
    }

    pub fn serialize(&self) -> String {
        format!(
            "music_viz={}\nvoice_indication={}\nwake_sound={}\nmic_gain_db={}\n\
             followup_duration_s={}\ncommand_start_offset_ms={}\nclock_face={}\n\
             colon_blink={}\nclock_format={}\ntz={}\nclock_text_speed={}\nclock_text_size={}\n\
             clock_size={}\nclock_spoken_numbers={}\nlight_on={}\nlight_brightness={}\n\
             light_r={}\nlight_g={}\nlight_b={}\nlight_effect={}\nled_speed={}\n\
             assist_gain_db={}\nthinking_sound={}\nnearest_station_answers={}\n",
            self.viz.label(),
            u8::from(self.voice_indication),
            u8::from(self.wake_sound),
            self.mic_gain_db,
            self.followup_s,
            self.command_offset_ms,
            self.clock.face.label(),
            u8::from(self.clock.colon_blink),
            self.clock.format.label(),
            self.tz,
            self.clock.text_speed_ms,
            self.clock.text_size.label(),
            self.clock.size.label(),
            u8::from(self.clock.spoken_numbers),
            u8::from(self.light.on),
            self.light.brightness,
            self.light.r,
            self.light.g,
            self.light.b,
            self.light.effect,
            self.led_speed,
            self.assist_gain_db,
            self.thinking_sound.label(),
            u8::from(self.nearest_station_answers),
        )
    }
}

/// What is on disk. A failed write keeps the old value, so the next `flush` retries it.
#[derive(Debug)]
pub struct Store {
    saved: Settings,
    failing: bool,
}

impl Store {
    pub fn new(saved: Settings) -> Self {
        Self {
            saved,
            failing: false,
        }
    }

    pub fn saved(&self) -> Settings {
        self.saved.clone()
    }

    /// Writes `s` unless it is already on disk. Returns the error to log: only the first one of a
    /// run of failures.
    pub fn flush<E>(
        &mut self,
        s: &Settings,
        write: impl FnOnce(&str) -> Result<(), E>,
    ) -> Option<E> {
        if *s == self.saved {
            return None;
        }
        match write(&s.serialize()) {
            Ok(()) => {
                self.saved = s.clone();
                self.failing = false;
                None
            }
            Err(e) => (!std::mem::replace(&mut self.failing, true)).then_some(e),
        }
    }
}

fn flag(v: &str) -> Option<bool> {
    match v {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

pub fn mic_gain_db(v: f32) -> Option<u32> {
    v.is_finite()
        .then(|| v.round().clamp(0.0, MIC_GAIN_MAX_DB as f32) as u32)
}

pub fn followup_s(v: f32) -> Option<u32> {
    v.is_finite()
        .then(|| v.round().clamp(0.0, FOLLOWUP_DURATION_MAX_S as f32) as u32)
}

pub fn command_offset_ms(v: f32) -> Option<i32> {
    v.is_finite().then(|| {
        v.round()
            .clamp(COMMAND_OFFSET_MIN_MS as f32, COMMAND_OFFSET_MAX_MS as f32) as i32
    })
}

pub fn light_brightness(v: f32) -> Option<u8> {
    v.is_finite().then(|| v.round().clamp(0.0, 100.0) as u8)
}

fn color_byte(v: f32) -> Option<u8> {
    v.is_finite().then(|| v.round().clamp(0.0, 255.0) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectrogram::Style;
    use crate::thinking::Sound;

    fn custom() -> Settings {
        Settings {
            viz: Viz::Fixed(Style::BarsCenter),
            voice_indication: false,
            wake_sound: false,
            mic_gain_db: 0,
            followup_s: 3,
            command_offset_ms: -40,
            clock: Clock {
                spoken_numbers: true,
                ..Clock::default()
            },
            tz: String::new(),
            light: Light {
                on: true,
                brightness: 60,
                r: 10,
                g: 20,
                b: 30,
                effect: "Rainbow".to_string(),
            },
            led_speed: 250,
            assist_gain_db: 3,
            thinking_sound: Sound::Bamboo,
            nearest_station_answers: false,
        }
    }

    #[test]
    fn voice_keys_round_trip_and_bad_values_keep_the_default() {
        let s = Settings {
            assist_gain_db: -6,
            thinking_sound: Sound::Knock,
            nearest_station_answers: false,
            ..custom()
        };
        assert_eq!(Settings::parse(&s.serialize()), s);
        let d = Settings::default();
        assert_eq!(
            (
                d.assist_gain_db,
                d.thinking_sound,
                d.nearest_station_answers
            ),
            (0, Sound::Off, true)
        );
        for text in [
            "assist_gain_db=13",
            "assist_gain_db=-13",
            "assist_gain_db=loud",
            "assist_gain_db=nan",
            "thinking_sound=Huge",
            "nearest_station_answers=yes",
        ] {
            assert_eq!(Settings::parse(text), Settings::default(), "{text}");
        }
        assert_eq!(Settings::parse("assist_gain_db=+6").assist_gain_db, 6);
        assert_eq!(
            Settings::parse("thinking_sound=Rise").thinking_sound,
            Sound::Rise
        );
        assert!(Settings::parse("nearest_station_answers=1").nearest_station_answers);
        assert!(!Settings::parse("nearest_station_answers=0").nearest_station_answers);
        assert!(
            Settings::default().serialize().contains(
                "led_speed=100\nassist_gain_db=0\nthinking_sound=Off\n\
                 nearest_station_answers=1\n"
            ),
            "{}",
            Settings::default().serialize()
        );
    }

    #[test]
    fn round_trip_keeps_every_value() {
        assert_eq!(Settings::parse(&custom().serialize()), custom());
        for viz in Viz::all() {
            let s = Settings { viz, ..custom() };
            assert_eq!(Settings::parse(&s.serialize()), s);
        }
    }

    #[test]
    fn defaults() {
        let d = Settings::default();
        assert_eq!(d.viz, Viz::Random);
        assert!(d.voice_indication);
        assert!(d.wake_sound);
        assert_eq!(
            (d.mic_gain_db, d.followup_s, d.command_offset_ms),
            (36, 10, 0)
        );
        assert_eq!(
            d.light,
            Light {
                on: false,
                brightness: 100,
                r: 255,
                g: 255,
                b: 255,
                effect: String::new(),
            }
        );
        assert_eq!(d.led_speed, 100);
    }

    #[test]
    fn empty_or_garbage_text_gives_defaults() {
        assert_eq!(Settings::parse(""), Settings::default());
        assert_eq!(
            Settings::parse("\n\nno equals sign\n=\n"),
            Settings::default()
        );
    }

    #[test]
    fn missing_keys_keep_defaults() {
        let s = Settings::parse("mic_gain_db=12\n");
        assert_eq!(
            s,
            Settings {
                mic_gain_db: 12,
                ..Settings::default()
            }
        );
    }

    #[test]
    fn unknown_keys_are_skipped() {
        let text = format!(
            "from_a_newer_build=7\nring_pixels=24\n{}",
            custom().serialize()
        );
        assert_eq!(Settings::parse(&text), custom());
    }

    #[test]
    fn light_and_speed_keys_round_trip_bad_values_default() {
        let s = Settings {
            light: Light {
                on: true,
                brightness: 60,
                r: 1,
                g: 2,
                b: 3,
                effect: "Rainbow".to_string(),
            },
            led_speed: LED_SPEED_MAX,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(&s.serialize()), s);
        let text = "light_on=yes\nlight_brightness=300\nlight_r=x\nlight_g=nan\nlight_b=inf\n\
                    led_speed=24\nled_speed=401\nled_speed=2\nled_speed=abc\n";
        assert_eq!(Settings::parse(text), Settings::default());
        let (s, err) = Settings::from_read(Err(std::io::Error::from(std::io::ErrorKind::NotFound)));
        assert_eq!(
            (s.light, s.led_speed, err.is_none()),
            (Light::default(), 100, true)
        );
        assert!(
            Settings::default().serialize().contains(
                "light_on=0\nlight_brightness=100\nlight_r=255\nlight_g=255\n\
                 light_b=255\nlight_effect=\nled_speed=100\n"
            ),
            "{}",
            Settings::default().serialize()
        );
    }

    #[test]
    fn bad_values_keep_the_default() {
        let text = "music_viz=Spiral\nvoice_indication=yes\nmic_gain_db=loud\n\
                    followup_duration_s=NaN\ncommand_start_offset_ms=inf\n\
                    clock_face=Huge\ncolon_blink=yes\nclock_format=am\ntz=\n";
        assert_eq!(Settings::parse(text), Settings::default());
    }

    #[test]
    fn numbers_are_rounded_and_clamped_like_ha_commands() {
        let s = Settings::parse(
            "mic_gain_db=99\nfollowup_duration_s=-3\ncommand_start_offset_ms=-500\n",
        );
        assert_eq!(
            (s.mic_gain_db, s.followup_s, s.command_offset_ms),
            (40, 0, -100)
        );
        let s = Settings::parse(
            "mic_gain_db=-1\nfollowup_duration_s=60\ncommand_start_offset_ms=999\n",
        );
        assert_eq!(
            (s.mic_gain_db, s.followup_s, s.command_offset_ms),
            (0, 10, 200)
        );
        let s = Settings::parse("mic_gain_db=17.6\ncommand_start_offset_ms=20.4\n");
        assert_eq!((s.mic_gain_db, s.command_offset_ms), (18, 20));
    }

    #[test]
    fn non_finite_gain_and_word_booleans_are_bad_values() {
        for v in ["nan", "inf", "-inf"] {
            let s = Settings::parse(&format!("mic_gain_db={v}\n"));
            assert_eq!(s.mic_gain_db, DEFAULT_MIC_GAIN_DB, "{v}");
        }
        assert!(Settings::parse("voice_indication=false\n").voice_indication);
        assert!(!Settings::parse("voice_indication=0\nvoice_indication=true\n").voice_indication);
    }

    #[test]
    fn followup_is_rounded() {
        let parse = |v: &str| Settings::parse(&format!("followup_duration_s={v}\n")).followup_s;
        assert_eq!((parse("9.6"), parse("2.4")), (10, 2));
    }

    #[test]
    fn a_bad_later_line_keeps_the_earlier_value() {
        let text = format!(
            "{}music_viz=Spiral\nvoice_indication=yes\nmic_gain_db=nan\n\
             followup_duration_s=x\ncommand_start_offset_ms=inf\n\
             clock_face=Huge\ncolon_blink=yes\nclock_format=am\n",
            custom().serialize()
        );
        assert_eq!(Settings::parse(&text), custom());
    }

    #[test]
    fn a_missing_file_is_silent_other_read_errors_are_reported() {
        use std::io::{Error, ErrorKind};
        let (s, err) = Settings::from_read(Ok(custom().serialize()));
        assert_eq!((s, err.is_none()), (custom(), true));
        let (s, err) = Settings::from_read(Err(Error::from(ErrorKind::NotFound)));
        assert_eq!((s, err.is_none()), (Settings::default(), true));
        let (s, err) = Settings::from_read(Err(Error::from(ErrorKind::InvalidData)));
        assert_eq!(s, Settings::default());
        assert_eq!(err.map(|e| e.kind()), Some(ErrorKind::InvalidData));
    }

    #[test]
    fn store_writes_only_what_is_not_on_disk() {
        let mut store = Store::new(Settings::default());
        let mut written = Vec::new();
        let mut write = |text: &str| {
            written.push(text.to_owned());
            Ok::<(), ()>(())
        };
        assert_eq!(store.flush(&Settings::default(), &mut write), None);
        assert_eq!(store.flush(&custom(), &mut write), None);
        assert_eq!(store.flush(&custom(), &mut write), None);
        assert_eq!(written, [custom().serialize()]);
        assert_eq!(store.saved(), custom());
    }

    #[test]
    fn store_retries_a_failed_write_and_reports_once_per_run() {
        let mut store = Store::new(Settings::default());
        let mut tries = 0;
        let mut fail = |_: &str| {
            tries += 1;
            Err::<(), u32>(tries)
        };
        assert_eq!(store.flush(&custom(), &mut fail), Some(1));
        assert_eq!(store.flush(&custom(), &mut fail), None);
        assert_eq!(tries, 2);
        assert_eq!(store.saved(), Settings::default());
        assert_eq!(store.flush(&Settings::default(), |_| Err(9)), None);

        assert_eq!(store.flush(&custom(), |_| Ok::<(), u32>(())), None);
        assert_eq!(store.saved(), custom());
        assert_eq!(store.flush(&Settings::default(), |_| Err(3)), Some(3));
    }

    #[test]
    fn the_clock_settings_and_tz_round_trip_and_the_unknown_keeps_defaults() {
        let d = Settings::default();
        assert_eq!(d.clock, Clock::default());
        assert_eq!(d.tz, "");
        let s = Settings::parse("clock_face=Small\ncolon_blink=0\nclock_format=12h\ntz=MSK-3\n");
        assert_eq!(s.clock.face, Face::Small);
        assert!(!s.clock.colon_blink);
        assert_eq!(s.clock.format, Format::H12);
        assert_eq!(s.tz, "MSK-3");
        assert_eq!(
            Settings::parse("clock_face=Huge\nclock_format=am\n").clock,
            Clock::default()
        );
        assert_eq!(Settings::parse("").clock, Clock::default());
        let text = Settings::parse("clock_face=Small\n").serialize();
        assert!(
            text.contains("voice_indication=1\nwake_sound=1\nmic_gain_db=36\n"),
            "{text}"
        );
        assert!(
            text.contains("clock_face=Small\ncolon_blink=1\nclock_format=24h\ntz=\n"),
            "{text}"
        );
        assert_eq!(
            Settings::parse("clock_text_speed=150\n")
                .clock
                .text_speed_ms,
            150
        );
        assert_eq!(
            Settings::parse("clock_text_speed=5\n").clock.text_speed_ms,
            100
        );
        assert_eq!(
            Settings::parse("clock_text_speed=abc\n")
                .clock
                .text_speed_ms,
            400
        );
        assert!(
            Settings::parse("clock_text_speed=150\n")
                .serialize()
                .contains("clock_text_speed=150\n"),
        );
        assert_eq!(
            Settings::parse("clock_text_size=Large\n").clock.text_size,
            TextSize::Large
        );
        assert_eq!(
            Settings::parse("clock_text_size=Huge\n").clock.text_size,
            TextSize::Middle
        );
        assert!(
            Settings::parse("clock_text_size=Large\n")
                .serialize()
                .contains("clock_text_size=Large\n"),
        );
        assert_eq!(
            Settings::parse("clock_size=Large\n").clock.size,
            Size::Large
        );
        assert_eq!(
            Settings::parse("clock_size=Huge\n").clock.size,
            Size::Middle
        );
        assert!(
            Settings::parse("clock_size=Small\n")
                .serialize()
                .contains("clock_size=Small\n"),
        );
        // A conf without the key takes the selected face's size, when it has one.
        assert_eq!(
            Settings::parse("clock_face=Large\n").clock.size,
            Size::Large
        );
        assert_eq!(
            Settings::parse("clock_face=Smile\n").clock.size,
            Size::Middle
        );
        // A bad value keeps the size: the face's size is not applied over an explicit one.
        assert_eq!(
            Settings::parse("clock_face=Large\nclock_size=Huge\n")
                .clock
                .size,
            Size::Middle
        );
        assert!(
            Settings::parse("clock_spoken_numbers=1\n")
                .clock
                .spoken_numbers
        );
        assert!(
            !Settings::parse("clock_spoken_numbers=0\n")
                .clock
                .spoken_numbers
        );
        assert!(
            !Settings::parse("clock_spoken_numbers=maybe\n")
                .clock
                .spoken_numbers
        );
        assert!(
            Settings::parse("clock_spoken_numbers=1\nclock_spoken_numbers=maybe\n")
                .clock
                .spoken_numbers
        );
        assert!(!Settings::parse("").clock.spoken_numbers);
        let text = Settings::parse("").serialize();
        assert!(
            text.contains("clock_size=Middle\nclock_spoken_numbers=0\n"),
            "{text}"
        );
    }

    #[test]
    fn whitespace_and_crlf_are_tolerated() {
        let s = Settings::parse(" music_viz = Bars center \r\nvoice_indication=0\r\n");
        assert_eq!(s.viz, Viz::Fixed(Style::BarsCenter));
        assert!(!s.voice_indication);
    }

    #[test]
    fn a_later_line_wins() {
        assert_eq!(
            Settings::parse("followup_duration_s=2\nfollowup_duration_s=5\n").followup_s,
            5
        );
    }
}
