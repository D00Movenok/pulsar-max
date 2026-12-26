//! The clock is HA's face choice: which of io.sdk's three font sizes draws the time (or the
//! idle picture, or nothing), the format and the blinking colon.

use crate::clockfont::{Font, Size, render_time};
use crate::pixelfont::TextSize;
use crate::screen::{FRAME_BYTES, Frame};

/// What HA puts on the screen when music is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Stock,
    Off,
    Large,
    Middle,
    Small,
    Smile,
    Joy,
    Surprise,
}

impl Face {
    pub fn label(self) -> &'static str {
        match self {
            Face::Stock => "Stock",
            Face::Off => "Off",
            Face::Large => "Large",
            Face::Middle => "Middle",
            Face::Small => "Small",
            Face::Smile => "Smile",
            Face::Joy => "Joy",
            Face::Surprise => "Surprise",
        }
    }

    pub fn all() -> impl Iterator<Item = Face> {
        [
            Face::Stock,
            Face::Off,
            Face::Large,
            Face::Middle,
            Face::Small,
            Face::Smile,
            Face::Joy,
            Face::Surprise,
        ]
        .into_iter()
    }

    pub fn parse(label: &str) -> Option<Face> {
        Face::all().find(|f| f.label() == label)
    }

    pub fn size(self) -> Option<Size> {
        match self {
            Face::Stock | Face::Off | Face::Smile | Face::Joy | Face::Surprise => None,
            Face::Large => Some(Size::Large),
            Face::Middle => Some(Size::Middle),
            Face::Small => Some(Size::Small),
        }
    }

    /// The stock animation the screen thread plays for this face: `Some(0)` is the smile.
    pub fn stock_index(self) -> Option<usize> {
        match self {
            Face::Smile => Some(0),
            Face::Joy => Some(1),
            Face::Surprise => Some(2),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    H24,
    H12,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::H24 => "24h",
            Format::H12 => "12h",
        }
    }

    pub fn all() -> impl Iterator<Item = Format> {
        [Format::H24, Format::H12].into_iter()
    }

    pub fn parse(label: &str) -> Option<Format> {
        Format::all().find(|f| f.label() == label)
    }
}

/// The parsed clock fonts; a missing size leaves its face dark.
pub struct Fonts {
    pub large: Option<Font>,
    pub middle: Option<Font>,
    pub small: Option<Font>,
}

impl Fonts {
    pub fn get(&self, size: Size) -> Option<&Font> {
        match size {
            Size::Large => self.large.as_ref(),
            Size::Middle => self.middle.as_ref(),
            Size::Small => self.small.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub face: Face,
    pub colon_blink: bool,
    pub format: Format,
    /// The step of the text marquee, milliseconds.
    pub text_speed_ms: u16,
    /// The size of the owner's text on the screen.
    pub text_size: TextSize,
    /// The size of the clock raster for the timer countdown and the answer's numbers.
    pub size: Size,
    /// The «Clock spoken numbers» switch: the answer's numbers show on the screen.
    pub spoken_numbers: bool,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            face: Face::Stock,
            colon_blink: true,
            format: Format::H24,
            text_speed_ms: 400,
            text_size: TextSize::Middle,
            size: Size::Middle,
            spoken_numbers: false,
        }
    }
}

/// The hour and minute to show: 12h runs 12, 1..11 with no leading zero hour.
pub fn digits(format: Format, hour: u8, minute: u8) -> (u8, u8) {
    match format {
        Format::H24 => (hour, minute),
        Format::H12 => (
            match hour % 12 {
                0 => 12,
                h => h,
            },
            minute,
        ),
    }
}

/// The colon blinks off in the second half of every second.
pub fn colon_on(blink: bool, ms_of_second: u16) -> bool {
    !blink || ms_of_second < 500
}

/// A frame with every pixel off.
pub fn blank() -> Frame {
    [0; FRAME_BYTES]
}

/// The picture to draw when music is off: `None` leaves io.sdk's own screen. The stock smiles
/// get a blank because the screen thread draws their frames itself.
pub fn rest(clock: &Clock, fonts: &Fonts, hour: u8, minute: u8, colon_on: bool) -> Option<Frame> {
    let (hour, minute) = digits(clock.format, hour, minute);
    match clock.face {
        Face::Stock => None,
        Face::Off => Some(blank()),
        face => match face.size().and_then(|s| fonts.get(s)) {
            Some(font) => Some(render_time(
                font,
                hour,
                minute,
                colon_on,
                clock.format == Format::H24,
            )),
            None => Some(blank()),
        },
    }
}

/// When the picture next changes: the colon's deadline for a sized face, if it blinks.
pub fn picture_step_ms(clock: &Clock, ms_of_second: u16) -> Option<u64> {
    (clock.colon_blink && clock.face.size().is_some()).then(|| {
        let ms = u64::from(ms_of_second);
        if ms < 500 { 500 - ms } else { 1000 - ms }
    })
}

/// A temporary face is shown for `seconds`, five seconds by default, an hour at most.
pub const TEMPORARY_MS: i64 = 5_000;
pub const TEMPORARY_MAX_S: i32 = 3600;

pub fn temporary_ms(seconds: i32) -> i64 {
    if seconds > 0 {
        i64::from(seconds.min(TEMPORARY_MAX_S)) * 1000
    } else {
        TEMPORARY_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clockfont::test_font;

    #[test]
    fn face_labels_round_trip_and_stock_comes_first() {
        let labels: Vec<_> = Face::all().map(Face::label).collect();
        assert_eq!(
            labels,
            [
                "Stock", "Off", "Large", "Middle", "Small", "Smile", "Joy", "Surprise"
            ]
        );
        for f in Face::all() {
            assert_eq!(Face::parse(f.label()), Some(f));
        }
        assert_eq!(Face::parse("Huge"), None);
        assert_eq!(Face::Stock.size(), None);
        assert_eq!(Face::Off.size(), None);
        assert_eq!(Face::Small.size(), Some(Size::Small));
        assert_eq!(Face::Smile.size(), None);
        assert_eq!(Face::Smile.stock_index(), Some(0));
        assert_eq!(Face::Surprise.stock_index(), Some(2));
        assert_eq!(Face::Large.stock_index(), None);
    }

    #[test]
    fn twelve_hour_clock_has_no_leading_zero() {
        assert_eq!(digits(Format::H24, 0, 5), (0, 5));
        assert_eq!(digits(Format::H24, 23, 59), (23, 59));
        assert_eq!(digits(Format::H12, 0, 5), (12, 5), "midnight");
        assert_eq!(digits(Format::H12, 12, 0), (12, 0), "noon");
        assert_eq!(digits(Format::H12, 13, 7), (1, 7));
        assert_eq!(Format::parse("12h"), Some(Format::H12));
    }

    #[test]
    fn the_colon_lights_the_first_half_of_the_second_unless_told_otherwise() {
        assert!(colon_on(true, 0));
        assert!(colon_on(true, 499));
        assert!(!colon_on(true, 500));
        assert!(!colon_on(true, 999));
        assert!(colon_on(false, 750));
    }

    #[test]
    fn rest_picture_follows_the_face() {
        let fonts = Fonts {
            large: Some(test_font(5, 9)),
            middle: None,
            small: Some(test_font(3, 5)),
        };
        let mut c = Clock::default();
        assert_eq!(rest(&c, &fonts, 1, 2, true), None, "Stock: io.sdk's screen");
        c.face = Face::Off;
        assert_eq!(rest(&c, &fonts, 1, 2, true), Some(blank()));
        c.face = Face::Large;
        assert_eq!(
            rest(&c, &fonts, 21, 7, true),
            Some(render_time(
                fonts.large.as_ref().unwrap(),
                21,
                7,
                true,
                true
            ))
        );
        c.face = Face::Middle;
        assert_eq!(
            rest(&c, &fonts, 1, 2, true),
            Some(blank()),
            "no font for the size: dark"
        );
        c.format = Format::H12;
        c.face = Face::Small;
        assert_eq!(
            rest(&c, &fonts, 0, 5, true),
            Some(render_time(
                fonts.small.as_ref().unwrap(),
                12,
                5,
                true,
                false
            ))
        );
        assert_eq!(
            rest(&c, &fonts, 13, 7, true),
            Some(render_time(
                fonts.small.as_ref().unwrap(),
                1,
                7,
                true,
                false
            )),
            "12h: no leading zero"
        );
        c.face = Face::Smile;
        assert_eq!(
            rest(&c, &fonts, 1, 2, true),
            Some(blank()),
            "a stock face is animated: the screen thread plays it"
        );
    }

    #[test]
    fn the_picture_steps_at_the_colon() {
        let mut c = Clock::default();
        assert_eq!(picture_step_ms(&c, 750), None, "Stock");
        c.face = Face::Large;
        assert_eq!(picture_step_ms(&c, 499), Some(1));
        assert_eq!(picture_step_ms(&c, 500), Some(500));
        c.colon_blink = false;
        assert_eq!(picture_step_ms(&c, 499), None);
    }

    #[test]
    fn a_temporary_picture_stays_five_seconds_by_default_and_an_hour_at_most() {
        assert_eq!(temporary_ms(0), TEMPORARY_MS);
        assert_eq!(temporary_ms(-3), TEMPORARY_MS);
        assert_eq!(temporary_ms(30), 30_000);
        assert_eq!(temporary_ms(99_999), 3_600_000);
    }
}
