//! Port of pulsar's `controller/thinking.rs`: the repeating cue while HA processes a request.

/// Upstream's `PERIOD_MS`: the first cue comes 3 s after `IntentStart`, every repeat 3 s later.
pub const PERIOD_MS: u64 = 3_000;

/// The options of HA's «Thinking sound» select, in upstream's order. `file` names the wav
/// upstream embeds; the daemon writes the same files into its data dir.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sound {
    #[default]
    Off,
    Triplet,
    Knock,
    Bamboo,
    Radar,
    Pixel,
    Rise,
}

impl Sound {
    /// The option as HA spells it; also the settings.conf value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Triplet => "Triplet",
            Self::Knock => "Knock",
            Self::Bamboo => "Bamboo",
            Self::Radar => "Radar",
            Self::Pixel => "Pixel",
            Self::Rise => "Rise",
        }
    }

    pub fn parse(label: &str) -> Option<Self> {
        Self::all().into_iter().find(|s| s.label() == label)
    }

    pub fn all() -> [Self; 7] {
        [
            Self::Off,
            Self::Triplet,
            Self::Knock,
            Self::Bamboo,
            Self::Radar,
            Self::Pixel,
            Self::Rise,
        ]
    }

    /// The wav upstream embeds for this option; empty for `Off`.
    pub fn file(self) -> &'static str {
        match self {
            Self::Off => "",
            Self::Triplet => "thinking-cue.wav",
            Self::Knock => "thinking-knock.wav",
            Self::Bamboo => "thinking-bamboo.wav",
            Self::Radar => "thinking-radar.wav",
            Self::Pixel => "thinking-pixel.wav",
            Self::Rise => "thinking-rise.wav",
        }
    }
}

/// The pure state of the cue repeats. Upstream snapshots the selection when the request begins:
/// a sound picked during a request joins on the next tick (or on the next request), and the
/// timer arms only for a sound chosen before `IntentStart`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Thinking {
    selected: Sound,
    /// Set at the request's start; `intent_start` spends it once.
    awaiting_intent: bool,
    armed: bool,
    playing: Option<Sound>,
}

impl Thinking {
    /// `in_request`: the dialog is not idle. Returns whether to play the preview now; during a
    /// request the change takes effect on the next tick instead. `Off` ends the repeats and
    /// forgets the request's arm, as upstream's disarm does.
    pub fn set(&mut self, sound: Sound, in_request: bool) -> bool {
        if sound == self.selected {
            return false;
        }
        self.selected = sound;
        if sound == Sound::Off {
            self.armed = false;
            self.awaiting_intent = false;
            return false;
        }
        !in_request
    }

    /// The request began: the selection in force now carries it.
    pub fn begin_request(&mut self) {
        self.awaiting_intent = self.selected != Sound::Off;
    }

    /// `IntentStart` of a request whose sound was chosen before it: arm the repeats.
    pub fn intent_start(&mut self) -> bool {
        if std::mem::take(&mut self.awaiting_intent) {
            self.armed = true;
            true
        } else {
            false
        }
    }

    /// A timer tick: the sound to play now, when the repeats are armed, nothing blocks them and
    /// none is sounding. The caller plays it and re-arms the timer while `armed` stands.
    pub fn tick(&mut self, blocked: bool) -> Option<Sound> {
        if !self.armed || blocked || self.playing.is_some() || self.selected == Sound::Off {
            return None;
        }
        Some(self.selected)
    }

    /// The glue started the play `tick` handed out (or the preview).
    pub fn play_started(&mut self, sound: Sound) {
        self.playing = Some(sound);
    }

    /// The cue's play ended. `ok == false` (it never started or was cut) cancels the repeats of
    /// the sound still selected, as upstream's failed start does; a failure of a sound the user
    /// has already replaced must not cancel the new one's repeats.
    pub fn sound_ended(&mut self, ok: bool) {
        let Some(played) = self.playing.take() else {
            return;
        };
        if !ok && played == self.selected {
            self.armed = false;
        }
    }

    /// The selection in force; the glue skips a repeated option entirely, as upstream's
    /// `set_thinking_sound` does.
    pub fn selected(self) -> Sound {
        self.selected
    }

    /// Upstream's `disarm`: the repeats end and a sounding cue is forgotten.
    pub fn stop(&mut self) {
        self.awaiting_intent = false;
        self.armed = false;
        self.playing = None;
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    pub fn playing(&self) -> bool {
        self.playing.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_round_trip_and_files_match_upstream() {
        assert_eq!(
            Sound::all().map(Sound::label),
            [
                "Off", "Triplet", "Knock", "Bamboo", "Radar", "Pixel", "Rise"
            ]
        );
        for s in Sound::all() {
            assert_eq!(Sound::parse(s.label()), Some(s));
            assert_eq!(Sound::parse(&format!(" {}", s.label())), None);
        }
        assert_eq!(Sound::parse("huge"), None);
        assert_eq!(Sound::default(), Sound::Off);
        assert_eq!(Sound::Triplet.file(), "thinking-cue.wav");
        assert_eq!(Sound::Knock.file(), "thinking-knock.wav");
        assert_eq!(Sound::Bamboo.file(), "thinking-bamboo.wav");
        assert_eq!(Sound::Radar.file(), "thinking-radar.wav");
        assert_eq!(Sound::Pixel.file(), "thinking-pixel.wav");
        assert_eq!(Sound::Rise.file(), "thinking-rise.wav");
        assert_eq!(Sound::Off.file(), "");
    }

    #[test]
    fn a_sound_chosen_before_the_request_arms_on_intent_start() {
        let mut t = Thinking::default();
        assert!(t.set(Sound::Triplet, false), "the preview plays at once");
        t.begin_request();
        assert!(t.intent_start());
        assert!(t.armed());
        assert!(!t.intent_start(), "the arm is spent once per request");
    }

    #[test]
    fn ticks_repeat_every_period_while_nothing_blocks() {
        let mut t = Thinking::default();
        t.set(Sound::Knock, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(false), Some(Sound::Knock));
        t.play_started(Sound::Knock);
        assert!(t.playing());
        assert_eq!(t.tick(false), None, "still sounding");
        t.sound_ended(true);
        assert!(!t.playing());
        assert!(t.armed(), "the repeats go on");
        assert_eq!(t.tick(false), Some(Sound::Knock));
    }

    #[test]
    fn a_change_during_the_request_takes_over_on_the_next_tick() {
        let mut t = Thinking::default();
        t.set(Sound::Triplet, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(false), Some(Sound::Triplet));
        t.play_started(Sound::Triplet);
        assert!(!t.set(Sound::Rise, true), "no preview mid-request");
        t.sound_ended(true);
        assert_eq!(t.tick(false), Some(Sound::Rise));
    }

    #[test]
    fn a_selection_during_a_request_waits_for_the_next_one() {
        let mut t = Thinking::default();
        t.begin_request();
        assert!(!t.set(Sound::Pixel, true));
        assert!(
            !t.intent_start(),
            "only a sound chosen before the request arms"
        );
        assert!(!t.armed());
        assert_eq!(t.tick(false), None);
    }

    #[test]
    fn off_takes_the_timer_down() {
        let mut t = Thinking::default();
        t.set(Sound::Triplet, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(false), Some(Sound::Triplet));
        t.play_started(Sound::Triplet);
        assert!(!t.set(Sound::Off, false), "Off has no preview");
        assert!(!t.armed());
        assert_eq!(t.tick(false), None);
        t.sound_ended(false);
        assert!(!t.armed(), "the cut of the stopped cue changes nothing");
    }

    #[test]
    fn blocked_ticks_wait_and_keep_the_repeats() {
        let mut t = Thinking::default();
        t.set(Sound::Bamboo, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(true), None);
        assert!(t.armed(), "the repeats survive a blocked tick");
        assert_eq!(t.tick(false), Some(Sound::Bamboo));
    }

    #[test]
    fn a_failed_start_cancels_the_repeats_of_the_same_sound() {
        let mut t = Thinking::default();
        t.set(Sound::Radar, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(false), Some(Sound::Radar));
        t.play_started(Sound::Radar);
        t.sound_ended(false);
        assert!(!t.armed());
        assert_eq!(t.tick(false), None);
    }

    #[test]
    fn a_failure_of_a_replaced_sound_keeps_the_new_repeats() {
        let mut t = Thinking::default();
        t.set(Sound::Radar, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(false), Some(Sound::Radar));
        t.play_started(Sound::Radar);
        t.set(Sound::Pixel, true);
        t.sound_ended(false);
        assert!(t.armed(), "Pixel's repeats stand");
        assert_eq!(t.tick(false), Some(Sound::Pixel));
    }

    #[test]
    fn a_stray_end_and_stop_do_no_harm() {
        let mut t = Thinking::default();
        t.sound_ended(false);
        t.sound_ended(true);
        assert!(!t.armed());
        t.set(Sound::Knock, false);
        t.begin_request();
        t.intent_start();
        assert_eq!(t.tick(false), Some(Sound::Knock));
        t.play_started(Sound::Knock);
        t.stop();
        assert!(!t.armed());
        assert!(!t.playing());
        assert_eq!(t.tick(false), None);
        t.sound_ended(false);
        assert!(!t.armed());
    }
}
