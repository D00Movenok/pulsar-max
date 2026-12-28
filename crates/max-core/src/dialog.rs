use std::collections::HashMap;

use crate::commands::{
    COMMAND_AFTER_WAKE_MS, MusicAction, VoiceCommand, command_allowed, stt_stop, stt_volume,
};
use crate::speech_numbers::{CLOCK_GRACE_MS, SpeechDisplay, clock_text};
use crate::thinking::{PERIOD_MS, Sound, Thinking};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Va {
    Error,
    RunStart,
    RunEnd,
    SttStart,
    SttEnd,
    IntentStart,
    IntentEnd,
    TtsStart,
    TtsEnd,
    WakeWordStart,
    WakeWordEnd,
    SttVadStart,
    SttVadEnd,
    TtsStreamStart,
    TtsStreamEnd,
    IntentProgress,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Listening,
    Processing,
    Speaking,
}

/// pulsar's `UiState`: what the ring shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ui {
    Idle,
    Listening,
    Thinking,
    Speaking,
    Error,
    TimerRing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    Music,
    Announce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlayId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Timer {
    Watchdog,
    FollowupWait,
    RingTick,
    RingTimeout,
    /// pulsar's `UiAfterNotSubscribed`: the ring gets the real state back.
    ErrorShown,
    CommandWindow,
    /// The hold of the shown number of the answer ran out.
    SpeechNumber,
    /// The answer's playback got no track length within the grace: the numbers fall back to
    /// wall time.
    SpeechClock,
    /// The repeating thinking-cue tick.
    ThinkingCue,
    /// The block on commands after losing the wake arbitration.
    CommandBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaTimerEvent {
    Started,
    Updated,
    Cancelled,
    Finished,
}

/// Without `timer` a finished HA timer does not ring.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sounds {
    pub start: Option<String>,
    pub cancel: Option<String>,
    pub error: Option<String>,
    pub timer: Option<String>,
    /// The click after a voice volume step; Dialog itself never plays it.
    pub volume: Option<String>,
}

pub const LISTEN_TIMEOUT_MS: u64 = 30_000;
pub const PROCESS_TIMEOUT_MS: u64 = 120_000;
pub const FOLLOWUP_DURATION_MAX_S: u32 = 10;
pub const RING_TICK_MS: u64 = 300;
pub const TIMER_RING_MAX_MS: u64 = 15 * 60 * 1000;
pub const NOT_SUBSCRIBED_ERROR_MS: u64 = 1_500;

// HA's VAD sends STT_VAD_START only after 0.3 s of speech.
const FOLLOWUP_VAD_GRACE_MS: u64 = 1000;

pub trait Effects {
    fn voice_subscribed(&self) -> bool;
    fn start_run(&mut self, phrase: &str) -> u64;
    fn stop_run(&mut self);
    fn answer_finished(&mut self, ok: bool);
    fn announce_finished(&mut self, ok: bool);
    fn set_streaming(&mut self, on: bool);
    /// The superseded play still gets `on_play_done(id, false)`.
    fn play(&mut self, ch: Channel, urls: Vec<String>) -> PlayId;
    /// The answer through the helper's own PCM output — for a gain above 0 dB that a player
    /// cannot multiply; only `play_tts` picks it.
    fn play_pcm(&mut self, ch: Channel, urls: Vec<String>) -> PlayId;
    fn stop_play(&mut self, ch: Channel);
    fn arm(&mut self, timer: Timer, ms: u64);
    fn cancel(&mut self, timer: Timer);
    fn set_duck(&mut self, on: bool);
    fn set_announcing(&mut self, on: bool);
    /// pulsar's ring holds `Error` for its own time and keeps it over a following `Idle`.
    fn show(&mut self, ui: Ui);
    fn music(&mut self, action: MusicAction);
    /// The numbers layer of the answer being spoken; `""` takes it off.
    fn speech_number(&mut self, text: &str);
    /// The numbers layer goes off at once (a cancel); `speech_number("")` keeps the stock's
    /// roll-out.
    fn speech_number_gone(&mut self);
    /// The multiplier for the answer's track only: minus is player gain, plus the helper's
    /// enhancer. Never for earcons, announcements or the ring.
    fn speech_boost(&mut self, id: PlayId, mb: i32);
    /// Plays only when the announce channel is free; the id answers anyway.
    fn play_cue(&mut self, urls: Vec<String>) -> PlayId;
    /// A like or dislike of the Sendspin stream, as HA's `VoiceCommand` event.
    fn voice_command(&mut self, name: &str);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Done,
    /// Within the window after a run start: the run was ended first.
    AfterWake,
    /// "стоп" in a dialog past the window.
    InDialog,
    PartOfRequest,
    /// A word after the wake word that pulsar leaves to Assist: «играй», «продолжи», the ratings.
    ToAssist,
    NotForThisStation,
    MicOff,
}

/// Pipeline events carry no run id. HA ends a run it replaces with a RUN_END sent before the new
/// run's RUN_START, so until RUN_START every event belongs to the replaced run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RunBinding {
    awaiting_run_start: bool,
    run_active: bool,
    stale_run_end: bool,
}

impl RunBinding {
    fn start(&mut self) {
        self.stale_run_end = self.run_active;
        self.awaiting_run_start = true;
    }

    fn accept(&mut self, ev: Va) -> bool {
        if ev == Va::RunStart {
            self.run_active = true;
            self.awaiting_run_start = false;
        } else if self.awaiting_run_start {
            if ev != Va::RunEnd || self.stale_run_end {
                if ev == Va::RunEnd {
                    self.stale_run_end = false;
                    self.run_active = false;
                }
                return false;
            }
            self.awaiting_run_start = false;
        } else if ev == Va::RunEnd {
            self.run_active = false;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Followup {
    requested: bool,
    failed: bool,
    vad_seen: bool,
    awaiting_speech: bool,
    /// Only after a run that sent STT_VAD_START: without it nothing cancels the timer, and
    /// ESPHome does not tell the VAD type at STT_START.
    timed: bool,
}

impl Followup {
    fn on_event(&mut self, ev: Va, continue_conversation: bool) {
        match ev {
            Va::RunStart => {
                self.requested = false;
                self.failed = false;
                self.vad_seen = false;
            }
            Va::IntentEnd => self.requested = continue_conversation && !self.failed,
            Va::Error => {
                self.failed = true;
                self.requested = false;
            }
            Va::SttVadStart => {
                self.vad_seen = true;
                self.awaiting_speech = false;
            }
            _ => {}
        }
    }

    fn should_continue(&self, ok: bool, seconds: u32, blocked: bool) -> bool {
        ok && self.requested && !blocked && seconds > 0
    }

    fn next_turn(self) -> Self {
        Self {
            awaiting_speech: true,
            timed: self.vad_seen,
            ..Self::default()
        }
    }

    fn window_ms(&self, seconds: u32) -> Option<u64> {
        (self.awaiting_speech && self.timed && seconds > 0)
            .then(|| u64::from(seconds) * 1000 + FOLLOWUP_VAD_GRACE_MS)
    }
}

#[derive(Clone, Copy, Debug)]
enum Pending {
    Tts {
        dialog: u64,
    },
    Earcon {
        seq: u64,
    },
    Announce {
        conv: bool,
        seq: u64,
    },
    MediaAnnounce {
        seq: u64,
    },
    Ring {
        cycle: u64,
    },
    /// The thinking cue played through the free-channel `cue` command.
    Cue,
}

/// Port of pulsar's controller/voice.rs and controller/logic.rs (tag v0.6.1; the answer's
/// numbers and the quiet end of a run HA closes itself are from v0.9.0).
/// What a wake word does now, for the controller's arbitration before the dialog starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeArbitration {
    /// No claim: the word is the same request as the running dialog, or the microphones are off.
    NoClaim,
    /// The timer rings: the word only stops it; a busy claim keeps the peers quiet.
    StopRing,
    /// The word may start a dialog; `busy` — the station speaks or announces now.
    Dialog { busy: bool },
}

pub struct Dialog {
    phase: Phase,
    followup_s: u32,
    mic_enabled: bool,
    announcing: bool,
    dialog: u64,
    announce_seq: u64,
    run: RunBinding,
    voice_run: u64,
    stop_sent: bool,
    tts_url: String,
    tts_played: bool,
    tts_report_owed: bool,
    followup: Followup,
    pending: HashMap<PlayId, Pending>,
    sounds: Sounds,
    closing_earcon: bool,
    earcon_seq: u64,
    timer_ringing: bool,
    ring_yielded: bool,
    ring_tick_armed: bool,
    /// Checked only between rounds, as pulsar does: the timeout never cuts a sound.
    ring_expired: bool,
    /// Bumped when a ring ends: the cut round's late `done` must not tick the next ring.
    ring_cycle: u64,
    shown: Ui,
    /// pulsar's `error_shown`: the failed dialog's later states stay off the ring.
    error_shown: bool,
    /// pulsar's `now - listen_started_ms < COMMAND_AFTER_WAKE_MS`.
    command_window: bool,
    wake_dialog: bool,
    ring_stopped_in_dialog: bool,
    /// The answer's numbers queue; it outlives its dialog until a new dialog or the switch
    /// takes it off.
    speech: SpeechDisplay,
    /// The milliseconds the armed `Timer::SpeechNumber` was last asked for; a tick without it
    /// is a cancelled timer firing and does nothing.
    speech_armed_ms: Option<u32>,
    /// The answer's URL and the last position the player reported in it: for the log line that
    /// names a track which never told its length.
    speech_track: Option<(String, u32)>,
    spoken_numbers: bool,
    hour12: bool,
    /// The station's media mute: it holds the cue ticks back.
    muted: bool,
    /// A wake claim is awaiting the arbitration's decision.
    arbitrating: bool,
    /// The block after losing an arbitration; a new dialog takes it off.
    commands_blocked: bool,
    /// The Assist answer's gain in dB, −12..12.
    assist_gain_db: i32,
    /// The cue wav per select option; a sound without an entry never plays.
    cues: Vec<(Sound, String)>,
    thinking: Thinking,
    /// The cue play whose end the dialog awaits; a replaced cue's late `done` is not it.
    cue: Option<PlayId>,
}

impl Dialog {
    pub fn new(followup_s: u32, sounds: Sounds) -> Self {
        Self {
            phase: Phase::Idle,
            followup_s: followup_s.min(FOLLOWUP_DURATION_MAX_S),
            mic_enabled: true,
            announcing: false,
            dialog: 0,
            announce_seq: 0,
            run: RunBinding::default(),
            voice_run: 0,
            stop_sent: false,
            tts_url: String::new(),
            tts_played: false,
            tts_report_owed: false,
            followup: Followup::default(),
            pending: HashMap::new(),
            sounds,
            closing_earcon: false,
            earcon_seq: 0,
            timer_ringing: false,
            ring_yielded: false,
            ring_tick_armed: false,
            ring_expired: false,
            ring_cycle: 0,
            shown: Ui::Idle,
            error_shown: false,
            command_window: false,
            wake_dialog: false,
            ring_stopped_in_dialog: false,
            speech: SpeechDisplay::default(),
            speech_armed_ms: None,
            speech_track: None,
            spoken_numbers: false,
            hour12: false,
            muted: false,
            arbitrating: false,
            commands_blocked: false,
            assist_gain_db: 0,
            cues: Vec::new(),
            thinking: Thinking::default(),
            cue: None,
        }
    }

    pub fn set_followup_duration(&mut self, seconds: u32, fx: &mut impl Effects) {
        self.followup_s = seconds.min(FOLLOWUP_DURATION_MAX_S);
        if self.followup_s == 0 && self.awaiting_followup_speech() {
            self.end_interaction(self.speech.started(), fx);
        }
        self.update_ui(fx);
    }

    pub fn set_mic_enabled(&mut self, on: bool, fx: &mut impl Effects) {
        self.mic_enabled = on;
        if !on && self.phase == Phase::Listening {
            self.end_interaction(false, fx);
        }
        self.update_ui(fx);
    }

    /// The «Wake sound» switch: `None` silences the start earcon; the cancel, error and timer
    /// sounds stay.
    pub fn set_start_earcon(&mut self, url: Option<String>) {
        self.sounds.start = url;
    }

    /// The «Clock spoken numbers» switch; the controller applies the clock format with it.
    pub fn set_spoken_numbers(&mut self, on: bool, hour12: bool, fx: &mut impl Effects) {
        // Only the on → off transition takes the queue off: off again has nothing to clear.
        if self.spoken_numbers && !on {
            self.clear_speech_display(fx);
        }
        self.spoken_numbers = on;
        self.hour12 = hour12;
    }

    /// The «Assist response gain» slider, in dB; the running answer gets the new multiplier at
    /// once, the next one at its `play_tts`.
    pub fn set_assist_gain(&mut self, db: i32, fx: &mut impl Effects) {
        self.assist_gain_db = db;
        if self.phase == Phase::Speaking
            && let Some((id, _)) = self
                .pending
                .iter()
                .find(|(_, p)| matches!(p, Pending::Tts { dialog } if *dialog == self.dialog))
        {
            fx.speech_boost(*id, db * 100);
        }
    }

    /// The station's media mute; only the cue ticks consult it here.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// A wake claim awaits the arbitration's decision; no cue starts meanwhile.
    pub fn set_arbitrating(&mut self, on: bool) {
        self.arbitrating = on;
    }

    /// The cue wav per select option, as `<url>` per sound.
    pub fn set_thinking_cues(&mut self, cues: Vec<(Sound, String)>) {
        self.cues = cues;
    }

    /// The saved selection at startup: it takes force without a preview.
    pub fn restore_thinking_sound(&mut self, sound: Sound) {
        self.thinking.set(sound, true);
    }

    /// The «Thinking sound» select: a change outside a request plays its preview once, during
    /// a request the next tick uses the new sound, and `Off` ends the repeats.
    pub fn set_thinking_sound(&mut self, sound: Sound, fx: &mut impl Effects) {
        if sound == self.thinking.selected() {
            return;
        }
        let in_request = self.phase != Phase::Idle;
        let preview = self.thinking.set(sound, in_request);
        if sound == Sound::Off || (!in_request && self.thinking.playing()) {
            self.stop_thinking(fx);
        }
        if preview && self.cue_allowed() {
            self.start_cue(sound, fx);
        }
        // The preview ducks like the cue; a change must not release the duck between them.
        self.update_duck(fx);
    }

    /// The 2.5 s block of the station that lost the wake arbitration.
    pub fn block_commands(&mut self, ms: u64, fx: &mut impl Effects) {
        self.commands_blocked = true;
        fx.arm(Timer::CommandBlock, ms);
    }

    pub fn button(&mut self, fx: &mut impl Effects) {
        if self.timer_ringing {
            self.stop_timer_ring(fx);
        } else if matches!(self.phase, Phase::Listening | Phase::Processing) {
            self.cancel_dialog(fx);
        } else if self.phase == Phase::Speaking || self.announcing {
            self.interrupt_speech(fx);
            self.end_interaction(false, fx);
        } else {
            self.start("", fx);
        }
        self.update_ui(fx);
    }

    /// While the timer rings this only stops the ring: the wake word is a stop word then.
    pub fn start(&mut self, phrase: &str, fx: &mut impl Effects) -> bool {
        let started = if self.timer_ringing && self.mic_enabled {
            self.ring_stopped_in_dialog = self.in_run();
            self.stop_timer_ring(fx);
            false
        } else {
            self.begin_dialog(phrase, true, fx)
        };
        self.update_ui(fx);
        started
    }

    /// pulsar's `on_wake`: a word heard while listening or processing is the same request, unless
    /// the timer rings over it.
    pub fn wake(&mut self, phrase: &str, fx: &mut impl Effects) -> bool {
        let stops_ring = self.timer_ringing && self.mic_enabled;
        if !stops_ring && matches!(self.phase, Phase::Listening | Phase::Processing) {
            return false;
        }
        self.start(phrase, fx)
    }

    /// For the controller's wake arbitration: a claim is made only for a word that may start a
    /// dialog, on the conditions `wake` itself uses — plus a claim already awaiting its decision.
    pub fn wake_arbitration(&self, fx: &impl Effects) -> WakeArbitration {
        if self.timer_ringing && self.mic_enabled {
            WakeArbitration::StopRing
        } else if self.arbitrating
            || matches!(self.phase, Phase::Listening | Phase::Processing)
            || !self.mic_enabled
            || !fx.voice_subscribed()
        {
            WakeArbitration::NoClaim
        } else {
            WakeArbitration::Dialog {
                busy: self.phase == Phase::Speaking || self.announcing,
            }
        }
    }

    pub fn on_va(&mut self, ev: Va, data: &HashMap<String, String>, fx: &mut impl Effects) {
        let get = |k: &str| data.get(k).map_or("", String::as_str);
        if !self.run.accept(ev) {
            return;
        }
        if self.phase == Phase::Idle {
            // A TTS_START that got out before our stop still leaves HA waiting for the report.
            if ev == Va::TtsStart {
                self.tts_report_owed = true;
                self.send_tts_report(false, fx);
            }
            return;
        }
        self.followup
            .on_event(ev, get("continue_conversation") == "1");
        match ev {
            Va::RunStart => {
                self.tts_url = get("url").to_owned();
                self.tts_played = false;
            }
            Va::SttStart => {
                if self.phase == Phase::Listening
                    && let Some(ms) = self.followup.window_ms(self.followup_s)
                {
                    fx.arm(Timer::FollowupWait, ms);
                }
            }
            Va::SttVadStart => fx.cancel(Timer::FollowupWait),
            Va::SttEnd if self.in_run() => self.stt_text(get("text"), fx),
            Va::SttVadEnd | Va::SttEnd => self.stop_streaming(fx),
            Va::IntentStart => {
                if self.phase == Phase::Listening {
                    self.stop_streaming(fx);
                }
                // The repeats arm only for a sound chosen before the request began.
                if self.thinking.intent_start() {
                    fx.arm(Timer::ThinkingCue, PERIOD_MS);
                }
            }
            Va::IntentProgress => {
                if get("tts_start_streaming") == "1" {
                    self.play_tts(fx);
                }
            }
            Va::IntentEnd if self.spoken_numbers => {
                self.speech_text(get("speech"), fx);
            }
            Va::TtsStart => {
                self.tts_report_owed = true;
                if self.spoken_numbers {
                    self.speech_text(get("text"), fx);
                }
            }
            Va::TtsEnd => {
                let url = get("url");
                if !url.is_empty() {
                    self.tts_url = url.to_owned();
                }
                self.play_tts(fx);
            }
            Va::Error => {
                self.stop_thinking(fx);
                self.stop_streaming(fx);
                let code = get("code");
                let silent_followup =
                    self.followup.awaiting_speech && code == "stt-no-text-recognized";
                // HA takes one wake word per 2 s across satellites: on a duplicate another answers.
                if code != "duplicate_wake_up_detected" && !silent_followup {
                    self.show_error(fx);
                    if code != "stt-no-text-recognized" {
                        self.play_closing_earcon(self.sounds.error.clone(), fx);
                    }
                }
            }
            Va::RunEnd => {
                self.stop_thinking(fx);
                self.stop_streaming(fx);
                if !self.tts_played {
                    // A quiet end of a follow-up turn reads the queue on; an error on the ring
                    // does not.
                    let keep = self.followup.awaiting_speech && !self.error_shown;
                    self.end_interaction(keep && self.speech.started(), fx);
                }
            }
            _ => {}
        }
        self.arm_watchdog(fx);
        self.update_ui(fx);
    }

    pub fn on_start_failed(&mut self, run: u64, fx: &mut impl Effects) {
        if !self.is_current_run(run) {
            return;
        }
        self.run.awaiting_run_start = false;
        self.abort(fx);
    }

    /// The server already sent the stop.
    pub fn on_audio_overflow(&mut self, run: u64, fx: &mut impl Effects) {
        if !self.is_current_run(run) {
            return;
        }
        self.stop_sent = true;
        self.abort(fx);
    }

    pub fn on_link_lost(&mut self, fx: &mut impl Effects) {
        self.run = RunBinding::default();
        self.followup = Followup::default();
        // The owed report would reach the next client and could end its announcement's wait.
        self.tts_report_owed = false;
        // The next client did not send these announcements: no AnnounceFinished or conversation.
        for p in self.pending.values_mut() {
            if let Pending::Announce { seq, .. } = *p {
                *p = Pending::MediaAnnounce { seq };
            }
        }
        if matches!(self.phase, Phase::Listening | Phase::Processing) {
            self.end_interaction(false, fx);
        }
        self.update_ui(fx);
    }

    pub fn on_announce(
        &mut self,
        urls: Vec<String>,
        start_conversation: bool,
        fx: &mut impl Effects,
    ) {
        let seq = self.begin_announce(fx);
        let id = fx.play(Channel::Announce, urls);
        self.pending.insert(
            id,
            Pending::Announce {
                conv: start_conversation,
                seq,
            },
        );
        self.update_ui(fx);
    }

    /// Media player announcement: no AnnounceFinished, HA follows the media state.
    pub fn on_media_announce(&mut self, url: String, fx: &mut impl Effects) {
        let seq = self.begin_announce(fx);
        let id = fx.play(Channel::Announce, vec![url]);
        self.pending.insert(id, Pending::MediaAnnounce { seq });
        self.update_ui(fx);
    }

    pub fn on_play_done(&mut self, id: PlayId, ok: bool, fx: &mut impl Effects) {
        let Some(p) = self.pending.remove(&id) else {
            return;
        };
        match p {
            Pending::Tts { dialog } => {
                if dialog == self.dialog && self.phase == Phase::Speaking {
                    if let Some((url, at_ms)) = &self.speech_track
                        && !self.speech.has_duration()
                        && self.spoken_numbers
                    {
                        // The numbers fell back to wall time. Naming the track tells from the
                        // log whether its player ever learns a length.
                        log::info!("voice: answer ended at {at_ms} ms without a length: {url}");
                    }
                    fx.cancel(Timer::SpeechClock);
                    if ok {
                        // The track's end is the last position; the numbers still owed run on
                        // by wall time.
                        let change = self.speech.ended();
                        self.show_speech_number(change, fx);
                    }
                    self.tts_finished(ok, fx);
                }
                self.resume_ring(fx);
            }
            Pending::Earcon { seq } => {
                if seq == self.earcon_seq {
                    self.closing_earcon = false;
                    self.update_duck(fx);
                }
            }
            Pending::Cue => {
                if self.cue != Some(id) {
                    // A sample the next one replaced reports its cut late: it ended long ago.
                    return;
                }
                self.cue = None;
                self.thinking.sound_ended(ok);
                if !self.thinking.armed() {
                    // The failed start (or Off) cancelled the repeats, as upstream does.
                    fx.cancel(Timer::ThinkingCue);
                }
                self.update_duck(fx);
            }
            Pending::Announce { conv, seq } => {
                fx.announce_finished(ok);
                if seq == self.announce_seq {
                    self.announcing = false;
                    if ok && conv && self.phase == Phase::Idle && !self.timer_ringing {
                        self.begin_dialog("", false, fx);
                    }
                    self.end_announce(fx);
                }
                self.resume_ring(fx);
            }
            Pending::MediaAnnounce { seq } => {
                if seq == self.announce_seq {
                    self.announcing = false;
                    self.end_announce(fx);
                }
                self.resume_ring(fx);
            }
            Pending::Ring { cycle } => {
                if cycle == self.ring_cycle && !self.ring_tick_armed {
                    self.ring_tick_armed = true;
                    fx.arm(Timer::RingTick, RING_TICK_MS);
                }
            }
        }
        self.update_ui(fx);
    }

    /// As in pulsar, the ring belongs to no single timer, so `Cancelled` does not stop it.
    pub fn on_ha_timer(&mut self, ev: HaTimerEvent, fx: &mut impl Effects) {
        if ev != HaTimerEvent::Finished || self.timer_ringing || self.sounds.timer.is_none() {
            return;
        }
        self.timer_ringing = true;
        self.error_shown = false;
        self.ring_expired = false;
        fx.arm(Timer::RingTimeout, TIMER_RING_MAX_MS);
        self.update_duck(fx);
        self.ring_timer(fx);
        self.update_ui(fx);
    }

    pub fn on_timer(&mut self, timer: Timer, fx: &mut impl Effects) {
        // Effects does not promise that a cancelled timer never fires.
        match timer {
            Timer::Watchdog => {
                if matches!(self.phase, Phase::Listening | Phase::Processing) {
                    log::warn!(
                        "voice: no pipeline progress while {:?}, giving up",
                        self.phase
                    );
                    self.abort(fx);
                }
            }
            Timer::FollowupWait => {
                if self.awaiting_followup_speech() {
                    self.end_interaction(self.speech.started(), fx);
                }
            }
            Timer::RingTick => {
                if self.ring_tick_armed {
                    self.ring_timer(fx);
                }
            }
            Timer::RingTimeout => self.ring_expired = self.timer_ringing,
            Timer::ErrorShown => self.error_shown = false,
            Timer::CommandWindow => self.command_window = false,
            Timer::SpeechNumber => {
                if let Some(ms) = self.speech_armed_ms.take() {
                    let change = self.speech.advance(ms);
                    self.show_speech_number(change, fx);
                }
            }
            Timer::SpeechClock => {
                // The answer is still playing and got no length in time: wall time from now.
                if self
                    .pending
                    .values()
                    .any(|p| matches!(p, Pending::Tts { .. }))
                {
                    let change = self.speech.clock_lost();
                    self.show_speech_number(change, fx);
                }
            }
            Timer::ThinkingCue => {
                let blocked = self.muted
                    || self.announcing
                    || self.timer_ringing
                    || self.closing_earcon
                    || self.arbitrating
                    || self.thinking.playing()
                    || self.phase != Phase::Processing;
                if let Some(sound) = self.thinking.tick(blocked) {
                    self.start_cue(sound, fx);
                }
                // Blocked and busy ticks retry: the repeats stay armed until something ends.
                if self.thinking.armed() {
                    fx.arm(Timer::ThinkingCue, PERIOD_MS);
                }
            }
            Timer::CommandBlock => self.commands_blocked = false,
        }
        self.update_ui(fx);
    }

    /// Playback of the answer began (`state announce playing`): its numbers' clock gets a
    /// grace for the track's length to arrive.
    pub fn on_speech_playing(&mut self, fx: &mut impl Effects) {
        if self
            .pending
            .values()
            .any(|p| matches!(p, Pending::Tts { .. }))
            && !self.speech.has_duration()
        {
            fx.arm(Timer::SpeechClock, u64::from(CLOCK_GRACE_MS));
        }
    }

    /// The player reported the answer track's length: the numbers' queue switches to the
    /// track's clock and the grace timer dies.
    pub fn on_speech_duration(&mut self, id: PlayId, ms: u32, fx: &mut impl Effects) {
        if matches!(
            self.pending.get(&id),
            Some(Pending::Tts { dialog }) if *dialog == self.dialog
        ) {
            self.speech.duration(ms);
            fx.cancel(Timer::SpeechClock);
            log::info!("voice: answer track {ms} ms long");
        }
    }

    /// The player's position in the answer track: the numbers' moments live on it.
    pub fn on_speech_position(&mut self, id: PlayId, ms: u32, fx: &mut impl Effects) {
        if matches!(
            self.pending.get(&id),
            Some(Pending::Tts { dialog }) if *dialog == self.dialog
        ) {
            log::debug!("voice: answer at {ms} ms");
            if let Some(track) = &mut self.speech_track {
                track.1 = ms;
            }
            let change = self.speech.position(ms);
            if let Some(text) = &change {
                log::info!("voice: number layer {text:?} at {ms} ms");
                // Only a change re-arms: on the fallback clock a report without one would push
                // the deadline ahead of every poll, and the number would never leave.
                self.show_speech_number(change, fx);
            }
        }
    }

    /// A word of the command spotter. pulsar's arbitration of commands (its Bluetooth windows) is
    /// left out; the wake arbiter and the loser's block live in the controller that calls this.
    pub fn command(
        &mut self,
        c: VoiceCommand,
        owns_music: bool,
        sendspin_streaming: bool,
        fx: &mut impl Effects,
    ) -> CommandOutcome {
        if !self.mic_enabled {
            return CommandOutcome::MicOff;
        }
        if self.commands_blocked {
            return CommandOutcome::NotForThisStation;
        }
        let after_wake = self.after_wake();
        let in_dialog = self.in_run() && !after_wake;
        let sounding = self.phase == Phase::Speaking || self.announcing || self.timer_ringing;
        if !command_allowed(
            c,
            after_wake,
            in_dialog,
            owns_music,
            sounding,
            sendspin_streaming,
        ) {
            return if in_dialog {
                CommandOutcome::PartOfRequest
            } else if after_wake {
                CommandOutcome::ToAssist
            } else {
                CommandOutcome::NotForThisStation
            };
        }
        if after_wake {
            self.end_interaction(false, fx);
        }
        match c {
            VoiceCommand::Stop => self.stop_word(in_dialog, fx),
            VoiceCommand::Pause => fx.music(MusicAction::Pause),
            VoiceCommand::Resume => fx.music(MusicAction::Resume),
            VoiceCommand::Louder | VoiceCommand::Quieter => fx.music(MusicAction::Volume {
                up: c == VoiceCommand::Louder,
                click: self.volume_click_allowed(),
            }),
            VoiceCommand::Next => fx.music(MusicAction::Next),
            VoiceCommand::Prev => fx.music(MusicAction::Prev),
            VoiceCommand::Like | VoiceCommand::Dislike => {
                fx.voice_command(if c == VoiceCommand::Like {
                    "like"
                } else {
                    "dislike"
                });
            }
        }
        self.update_ui(fx);
        if after_wake {
            CommandOutcome::AfterWake
        } else if in_dialog {
            CommandOutcome::InDialog
        } else {
            CommandOutcome::Done
        }
    }

    /// The click shares ANNOUNCE with speech, earcons and the ring, and would cut them; while
    /// listening the mic streams to STT.
    pub fn volume_click_allowed(&self) -> bool {
        matches!(self.phase, Phase::Idle | Phase::Processing)
            && !self.announcing
            && !self.timer_ringing
            && !self.closing_earcon
    }

    fn in_run(&self) -> bool {
        matches!(self.phase, Phase::Listening | Phase::Processing)
    }

    fn after_wake(&self) -> bool {
        self.in_run() && self.command_window
    }

    fn stop_word(&mut self, in_dialog: bool, fx: &mut impl Effects) {
        if self.timer_ringing {
            self.ring_stopped_in_dialog = in_dialog;
            self.stop_timer_ring(fx);
        } else if in_dialog {
            self.cancel_dialog(fx);
        } else if self.phase == Phase::Speaking {
            self.interrupt_speech(fx);
            self.end_interaction(false, fx);
        } else if self.announcing {
            self.interrupt_speech(fx);
            self.update_duck(fx);
        } else {
            // As stock: "стоп" with nothing else to stop pauses the music.
            fx.music(MusicAction::Pause);
        }
    }

    /// The command spotter has no numbers, so "Алиса, громкость 5" comes only as text; with the
    /// mic off it stays a request, as spotter commands are ignored then.
    fn stt_text(&mut self, text: &str, fx: &mut impl Effects) {
        if stt_stop(text) {
            self.stt_stop_word(fx);
        } else if let Some(volume) = stt_volume(text).filter(|_| self.mic_enabled) {
            self.end_interaction(false, fx);
            fx.music(MusicAction::Level {
                volume,
                click: self.volume_click_allowed(),
            });
        } else {
            self.stop_streaming(fx);
        }
    }

    /// The text does not tell when the word was said: after the wake word it is "Алиса, стоп",
    /// otherwise "стоп" mid-dialog. A ring stopped in this dialog keeps it from pausing music.
    fn stt_stop_word(&mut self, fx: &mut impl Effects) {
        if self.wake_dialog {
            self.end_interaction(false, fx);
            if self.timer_ringing || !self.ring_stopped_in_dialog {
                self.stop_word(false, fx);
            }
            return;
        }
        if self.timer_ringing {
            self.stop_timer_ring(fx);
        }
        self.cancel_dialog(fx);
    }

    fn can_listen(&self, fx: &impl Effects) -> bool {
        fx.voice_subscribed() && self.mic_enabled
    }

    fn begin_dialog(&mut self, phrase: &str, earcon: bool, fx: &mut impl Effects) -> bool {
        if !self.can_listen(fx) {
            if self.mic_enabled {
                self.show_error(fx);
                fx.arm(Timer::ErrorShown, NOT_SUBSCRIBED_ERROR_MS);
            }
            return false;
        }
        if self.phase == Phase::Speaking || self.announcing {
            self.interrupt_speech(fx);
        }
        // A new dialog drops the previous answer's numbers; a follow-up turn (tts_finished's
        // own listen) keeps them.
        self.clear_speech_display(fx);
        self.listen(phrase, earcon, fx);
        true
    }

    fn listen(&mut self, phrase: &str, earcon: bool, fx: &mut impl Effects) {
        fx.cancel(Timer::FollowupWait);
        self.error_shown = false;
        self.phase = Phase::Listening;
        self.dialog += 1;
        self.run.start();
        self.stop_sent = false;
        self.tts_url.clear();
        self.tts_played = false;
        self.followup = Followup::default();
        // Upstream's start_pipeline stops the repeats before the request and lets a lost
        // arbitration answer the next wake.
        self.stop_thinking(fx);
        self.thinking.begin_request();
        self.commands_blocked = false;
        self.update_duck(fx);
        if earcon && let Some(url) = self.sounds.start.clone() {
            fx.play(Channel::Announce, vec![url]);
        }
        // HA applies AnnounceFinished by forcing idle: an answer's report must not arrive over the
        // new dialog's listening state.
        self.send_tts_report(false, fx);
        self.voice_run = fx.start_run(phrase);
        fx.set_streaming(true);
        self.arm_watchdog(fx);
        self.wake_dialog = !phrase.is_empty();
        self.ring_stopped_in_dialog = false;
        self.command_window = true;
        fx.arm(Timer::CommandWindow, COMMAND_AFTER_WAKE_MS);
    }

    fn is_current_run(&self, run: u64) -> bool {
        run == self.voice_run && matches!(self.phase, Phase::Listening | Phase::Processing)
    }

    fn awaiting_followup_speech(&self) -> bool {
        self.phase == Phase::Listening && self.followup.awaiting_speech
    }

    fn stop_streaming(&mut self, fx: &mut impl Effects) {
        fx.cancel(Timer::FollowupWait);
        fx.set_streaming(false);
        if self.phase == Phase::Listening {
            self.phase = Phase::Processing;
        }
    }

    fn play_tts(&mut self, fx: &mut impl Effects) {
        if self.tts_played || self.tts_url.is_empty() {
            return;
        }
        // The answer replaces the cue on the channel: the repeats end, the sounding cue stays
        // until its own done or the replacement cuts it.
        fx.cancel(Timer::ThinkingCue);
        self.cue = None;
        self.thinking.stop();
        // pulsar forwards audio only while LISTENING; here streaming is the only gate.
        if self.phase == Phase::Listening {
            self.stop_streaming(fx);
        }
        self.tts_played = true;
        self.phase = Phase::Speaking;
        let id = if self.assist_gain_db > 0 {
            fx.play_pcm(Channel::Announce, vec![self.tts_url.clone()])
        } else {
            fx.play(Channel::Announce, vec![self.tts_url.clone()])
        };
        fx.speech_boost(id, self.assist_gain_db * 100);
        self.pending.insert(
            id,
            Pending::Tts {
                dialog: self.dialog,
            },
        );
        // Numbers show only while the answer sounds; the first one waits for the player's
        // clock.
        self.speech.start();
        self.speech_track = Some((self.tts_url.clone(), 0));
    }

    fn tts_finished(&mut self, ok: bool, fx: &mut impl Effects) {
        self.send_tts_report(ok, fx);
        let followup = self.followup;
        let blocked = self.timer_ringing || !self.can_listen(fx);
        // Not start(): it would cut an announcement that began after the answer. Unlike pulsar, a
        // refused follow-up start ends the dialog instead of leaving it SPEAKING.
        if followup.should_continue(ok, self.followup_s, blocked) {
            self.listen("", false, fx);
            // The numbers of the answer just ended stay up until the next answer's text.
            self.speech.followup();
            self.followup = followup.next_turn();
            return;
        }
        self.end_interaction(ok, fx);
    }

    // Not while an HA announcement is pending: its own AnnounceFinished ends HA's wait too, and
    // one more would end the announcement's wait early.
    fn send_tts_report(&mut self, ok: bool, fx: &mut impl Effects) {
        if !std::mem::take(&mut self.tts_report_owed)
            || self
                .pending
                .values()
                .any(|p| matches!(p, Pending::Announce { .. }))
        {
            return;
        }
        fx.answer_finished(ok);
    }

    fn end_interaction(&mut self, keep_numbers: bool, fx: &mut impl Effects) {
        self.stop_thinking(fx);
        fx.cancel(Timer::FollowupWait);
        if (self.run.run_active || self.run.awaiting_run_start) && !self.stop_sent {
            fx.stop_run();
            self.stop_sent = true;
        }
        self.run.awaiting_run_start = false;
        self.send_tts_report(false, fx);
        fx.set_streaming(false);
        self.error_shown = false;
        self.phase = Phase::Idle;
        self.dialog += 1;
        self.tts_played = false;
        self.tts_url.clear();
        self.followup = Followup::default();
        // The end of an answer (`ok`) lets its numbers hold out past the dialog.
        if !keep_numbers {
            self.clear_speech_display(fx);
        }
        self.update_duck(fx);
        self.arm_watchdog(fx);
    }

    /// A dialog that failed without a pipeline run to end it.
    fn abort(&mut self, fx: &mut impl Effects) {
        self.show_error(fx);
        self.end_interaction(false, fx);
        self.update_ui(fx);
    }

    fn ui(&self) -> Ui {
        if self.timer_ringing {
            return Ui::TimerRing;
        }
        match self.phase {
            Phase::Listening => Ui::Listening,
            Phase::Processing => Ui::Thinking,
            Phase::Speaking => Ui::Speaking,
            Phase::Idle if self.announcing => Ui::Speaking,
            Phase::Idle => Ui::Idle,
        }
    }

    fn update_ui(&mut self, fx: &mut impl Effects) {
        let ui = self.ui();
        if !self.error_shown && ui != self.shown {
            self.shown = ui;
            fx.show(ui);
        }
    }

    fn show_error(&mut self, fx: &mut impl Effects) {
        self.shown = Ui::Error;
        self.error_shown = true;
        fx.show(Ui::Error);
    }

    fn arm_watchdog(&self, fx: &mut impl Effects) {
        match self.phase {
            Phase::Listening => fx.arm(Timer::Watchdog, LISTEN_TIMEOUT_MS),
            Phase::Processing => fx.arm(Timer::Watchdog, PROCESS_TIMEOUT_MS),
            Phase::Speaking | Phase::Idle => fx.cancel(Timer::Watchdog),
        }
    }

    fn interrupt_speech(&mut self, fx: &mut impl Effects) {
        fx.stop_play(Channel::Announce);
        if self.announcing {
            self.announcing = false;
            self.announce_seq += 1;
            fx.set_announcing(false);
        }
    }

    /// Error and cancel sounds outlive the dialog they close; music stays ducked until they end.
    fn play_closing_earcon(&mut self, url: Option<String>, fx: &mut impl Effects) {
        let Some(url) = url else {
            return;
        };
        self.closing_earcon = true;
        self.earcon_seq += 1;
        let id = fx.play(Channel::Announce, vec![url]);
        self.pending.insert(
            id,
            Pending::Earcon {
                seq: self.earcon_seq,
            },
        );
    }

    fn cancel_dialog(&mut self, fx: &mut impl Effects) {
        self.interrupt_speech(fx);
        self.play_closing_earcon(self.sounds.cancel.clone(), fx);
        self.end_interaction(false, fx);
    }

    /// Takes the numbers layer off and stops the queue's timers.
    fn clear_speech_display(&mut self, fx: &mut impl Effects) {
        fx.cancel(Timer::SpeechNumber);
        fx.cancel(Timer::SpeechClock);
        self.speech_armed_ms = None;
        if self.speech.clear().is_some() {
            fx.speech_number_gone();
        }
    }

    /// The answer's text arrived: stores the numbers, gives the clock one more grace when the
    /// text found the queue on wall time (the length of a measured stream comes after its
    /// text), and drops the stale timer when the text reset the queue.
    fn speech_text(&mut self, text: &str, fx: &mut impl Effects) {
        let started = self.speech.started();
        self.speech.text(text);
        if self.speech.waits_for_length() {
            fx.arm(Timer::SpeechClock, u64::from(CLOCK_GRACE_MS));
        }
        if started && !self.speech.started() {
            self.speech_armed_ms = None;
            fx.cancel(Timer::SpeechNumber);
        }
    }

    /// Shows the queue's decision (`""` takes the layer off) and re-arms its timer; a call
    /// without a change leaves an armed timer that still fits, and on the track's clock cancels
    /// the timer the positions have replaced.
    fn show_speech_number(&mut self, change: Option<String>, fx: &mut impl Effects) {
        let unchanged = change.is_none();
        if let Some(text) = change {
            if text.is_empty() {
                fx.speech_number("");
            } else {
                fx.speech_number(&clock_text(text, self.hour12));
            }
        }
        match self.speech.wake() {
            // Nothing changed and the armed tick still carries this very wait: it stands. On
            // wall time the position only moves when that tick fires, so arming it anew would
            // count the time already waited once more.
            Some(ms) if unchanged && self.speech_armed_ms == Some(ms) => {}
            Some(ms) => {
                self.speech_armed_ms = Some(ms);
                fx.arm(Timer::SpeechNumber, u64::from(ms));
            }
            None => {
                self.speech_armed_ms = None;
                fx.cancel(Timer::SpeechNumber);
            }
        }
    }

    fn begin_announce(&mut self, fx: &mut impl Effects) -> u64 {
        self.error_shown = false;
        self.announcing = true;
        self.announce_seq += 1;
        self.update_duck(fx);
        fx.set_announcing(true);
        self.announce_seq
    }

    fn end_announce(&self, fx: &mut impl Effects) {
        self.update_duck(fx);
        fx.set_announcing(false);
    }

    fn update_duck(&self, fx: &mut impl Effects) {
        fx.set_duck(
            self.phase != Phase::Idle
                || self.announcing
                || self.timer_ringing
                || self.closing_earcon
                || self.thinking.playing(),
        );
    }

    /// Upstream's `stop_thinking_sound`: the repeats end and a sounding cue is cut — by id
    /// there, by the channel here, but only when no other play (an earcon, an answer) still
    /// holds the channel.
    fn stop_thinking(&mut self, fx: &mut impl Effects) {
        fx.cancel(Timer::ThinkingCue);
        self.cue = None;
        if self.thinking.playing() && !self.pending.values().any(|p| !matches!(p, Pending::Cue)) {
            fx.stop_play(Channel::Announce);
        }
        self.thinking.stop();
    }

    /// A cue needs the idle phase and a free, unmuted, unarbitrated station, as upstream's
    /// `Cue::allowed` does for the preview.
    fn cue_allowed(&self) -> bool {
        self.phase == Phase::Idle
            && !self.muted
            && !self.announcing
            && !self.timer_ringing
            && !self.closing_earcon
            && !self.arbitrating
            && !self.thinking.playing()
    }

    fn start_cue(&mut self, sound: Sound, fx: &mut impl Effects) {
        let Some(url) = self
            .cues
            .iter()
            .find(|(s, _)| *s == sound)
            .map(|(_, url)| url.clone())
        else {
            // Upstream cancels the repeats when the cue cannot start at all.
            fx.cancel(Timer::ThinkingCue);
            self.thinking.stop();
            return;
        };
        let id = fx.play_cue(vec![url]);
        self.pending.insert(id, Pending::Cue);
        self.cue = Some(id);
        self.thinking.play_started(sound);
        self.update_duck(fx);
    }

    fn ring_timer(&mut self, fx: &mut impl Effects) {
        fx.cancel(Timer::RingTick);
        self.ring_tick_armed = false;
        if self.ring_expired {
            return self.end_ring(fx);
        }
        if self.announcing || self.phase == Phase::Speaking {
            self.ring_yielded = true;
            return;
        }
        if let Some(url) = self.sounds.timer.clone() {
            let id = fx.play(Channel::Announce, vec![url]);
            self.pending.insert(
                id,
                Pending::Ring {
                    cycle: self.ring_cycle,
                },
            );
        }
    }

    fn resume_ring(&mut self, fx: &mut impl Effects) {
        if std::mem::take(&mut self.ring_yielded) {
            self.ring_timer(fx);
        }
    }

    fn stop_timer_ring(&mut self, fx: &mut impl Effects) {
        self.interrupt_speech(fx); // the ring, or the speech it yielded to
        self.end_ring(fx);
    }

    fn end_ring(&mut self, fx: &mut impl Effects) {
        self.timer_ringing = false;
        self.ring_yielded = false;
        self.ring_tick_armed = false;
        self.ring_cycle += 1;
        fx.cancel(Timer::RingTick);
        fx.cancel(Timer::RingTimeout);
        self.update_duck(fx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    enum Call {
        StartRun(String),
        StopRun,
        AnswerFinished(bool),
        AnnounceFinished(bool),
        Streaming(bool),
        Play(Channel, Vec<String>),
        Pcm(Channel, Vec<String>),
        StopPlay(Channel),
        Arm(Timer, u64),
        Cancel(Timer),
        Duck(bool),
        Announcing(bool),
        Music(MusicAction),
        SpeechNumber(String),
        SpeechGone,
        Boost(PlayId, i32),
        Cue(String),
        VoiceCommand(String),
    }

    struct Fx {
        subscribed: bool,
        calls: Vec<Call>,
        shows: Vec<Ui>,
        runs: u64,
        plays: u64,
    }

    impl Fx {
        fn index(&self, call: &Call) -> Option<usize> {
            self.calls.iter().position(|c| c == call)
        }

        fn count(&self, call: &Call) -> usize {
            self.calls.iter().filter(|c| *c == call).count()
        }

        fn stops(&self) -> usize {
            self.count(&Call::StopRun)
        }

        fn answers(&self) -> Vec<bool> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::AnswerFinished(ok) => Some(*ok),
                    _ => None,
                })
                .collect()
        }

        fn acks(&self) -> Vec<bool> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::AnnounceFinished(ok) => Some(*ok),
                    _ => None,
                })
                .collect()
        }

        fn runs_started(&self) -> Vec<&str> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::StartRun(p) => Some(p.as_str()),
                    _ => None,
                })
                .collect()
        }

        fn plays(&self) -> Vec<(Channel, Vec<String>)> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::Play(ch, urls) => Some((*ch, urls.clone())),
                    _ => None,
                })
                .collect()
        }

        fn pcms(&self) -> Vec<(Channel, Vec<String>)> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::Pcm(ch, urls) => Some((*ch, urls.clone())),
                    _ => None,
                })
                .collect()
        }

        fn last_flag(&self, pick: fn(&Call) -> Option<bool>) -> Option<bool> {
            self.calls.iter().rev().find_map(pick)
        }

        fn streaming(&self) -> Option<bool> {
            self.last_flag(|c| match c {
                Call::Streaming(on) => Some(*on),
                _ => None,
            })
        }

        fn duck(&self) -> Option<bool> {
            self.last_flag(|c| match c {
                Call::Duck(on) => Some(*on),
                _ => None,
            })
        }

        fn shown_announcing(&self) -> Option<bool> {
            self.last_flag(|c| match c {
                Call::Announcing(on) => Some(*on),
                _ => None,
            })
        }

        fn armed(&self, timer: Timer) -> Option<u64> {
            self.calls
                .iter()
                .rev()
                .find_map(|c| match c {
                    Call::Arm(t, ms) if *t == timer => Some(Some(*ms)),
                    Call::Cancel(t) if *t == timer => Some(None),
                    _ => None,
                })
                .flatten()
        }

        fn last_play(&self) -> PlayId {
            PlayId(self.plays)
        }

        fn music(&self) -> Vec<MusicAction> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::Music(a) => Some(*a),
                    _ => None,
                })
                .collect()
        }

        fn numbers(&self) -> Vec<&str> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::SpeechNumber(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect()
        }

        fn gone(&self) -> bool {
            self.calls.iter().any(|c| matches!(c, Call::SpeechGone))
        }

        fn arm_count(&self, timer: Timer) -> usize {
            self.calls
                .iter()
                .filter(|c| matches!(c, Call::Arm(t, _) if *t == timer))
                .count()
        }

        fn boosts(&self) -> Vec<(PlayId, i32)> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::Boost(id, mb) => Some((*id, *mb)),
                    _ => None,
                })
                .collect()
        }

        fn cues(&self) -> Vec<String> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::Cue(url) => Some(url.clone()),
                    _ => None,
                })
                .collect()
        }

        fn voice_commands(&self) -> Vec<&str> {
            self.calls
                .iter()
                .filter_map(|c| match c {
                    Call::VoiceCommand(name) => Some(name.as_str()),
                    _ => None,
                })
                .collect()
        }
    }

    impl Effects for Fx {
        fn voice_subscribed(&self) -> bool {
            self.subscribed
        }
        fn speech_boost(&mut self, id: PlayId, mb: i32) {
            self.calls.push(Call::Boost(id, mb));
        }
        fn play_cue(&mut self, urls: Vec<String>) -> PlayId {
            self.plays += 1;
            let url = urls.into_iter().next().unwrap_or_default();
            self.calls.push(Call::Cue(url));
            PlayId(self.plays)
        }
        fn voice_command(&mut self, name: &str) {
            self.calls.push(Call::VoiceCommand(name.to_owned()));
        }
        fn speech_number(&mut self, text: &str) {
            self.calls.push(Call::SpeechNumber(text.to_owned()));
        }
        fn speech_number_gone(&mut self) {
            self.calls.push(Call::SpeechGone);
        }
        fn start_run(&mut self, phrase: &str) -> u64 {
            self.runs += 1;
            self.calls.push(Call::StartRun(phrase.to_owned()));
            self.runs
        }
        fn stop_run(&mut self) {
            self.calls.push(Call::StopRun);
        }
        fn answer_finished(&mut self, ok: bool) {
            self.calls.push(Call::AnswerFinished(ok));
        }
        fn announce_finished(&mut self, ok: bool) {
            self.calls.push(Call::AnnounceFinished(ok));
        }
        fn set_streaming(&mut self, on: bool) {
            self.calls.push(Call::Streaming(on));
        }
        fn play(&mut self, ch: Channel, urls: Vec<String>) -> PlayId {
            self.plays += 1;
            self.calls.push(Call::Play(ch, urls));
            PlayId(self.plays)
        }
        fn play_pcm(&mut self, ch: Channel, urls: Vec<String>) -> PlayId {
            self.plays += 1;
            self.calls.push(Call::Pcm(ch, urls));
            PlayId(self.plays)
        }
        fn stop_play(&mut self, ch: Channel) {
            self.calls.push(Call::StopPlay(ch));
        }
        fn arm(&mut self, timer: Timer, ms: u64) {
            self.calls.push(Call::Arm(timer, ms));
        }
        fn cancel(&mut self, timer: Timer) {
            self.calls.push(Call::Cancel(timer));
        }
        fn set_duck(&mut self, on: bool) {
            self.calls.push(Call::Duck(on));
        }
        fn set_announcing(&mut self, on: bool) {
            self.calls.push(Call::Announcing(on));
        }
        fn show(&mut self, ui: Ui) {
            self.shows.push(ui);
        }
        fn music(&mut self, action: MusicAction) {
            self.calls.push(Call::Music(action));
        }
    }

    const URL: &str = "http://ha.local/tts/answer.flac";

    struct Rig {
        d: Dialog,
        fx: Fx,
    }

    const START: &str = "start.wav";
    const CANCEL: &str = "cancel.wav";
    const ERROR: &str = "error.wav";
    const RING: &str = "timer.wav";

    fn sound(url: &str) -> (Channel, Vec<String>) {
        (Channel::Announce, vec![url.to_owned()])
    }

    impl Rig {
        fn new(followup_s: u32) -> Self {
            Self::with_sounds(followup_s, Sounds::default())
        }

        fn loud() -> Self {
            Self::with_sounds(
                5,
                Sounds {
                    start: Some(START.into()),
                    cancel: Some(CANCEL.into()),
                    error: Some(ERROR.into()),
                    timer: Some(RING.into()),
                    volume: None,
                },
            )
        }

        fn with_sounds(followup_s: u32, sounds: Sounds) -> Self {
            Self {
                d: Dialog::new(followup_s, sounds),
                fx: Fx {
                    subscribed: true,
                    calls: Vec::new(),
                    shows: Vec::new(),
                    runs: 0,
                    plays: 0,
                },
            }
        }

        fn phase(&self) -> Phase {
            self.d.phase
        }

        fn ev(&mut self, ev: Va, kv: &[(&str, &str)]) {
            let data = kv
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            self.d.on_va(ev, &data, &mut self.fx);
        }

        fn wake(&mut self, phrase: &str) -> bool {
            self.d.wake(phrase, &mut self.fx)
        }

        fn start(&mut self, phrase: &str) -> bool {
            self.d.start(phrase, &mut self.fx)
        }

        fn button(&mut self) {
            self.d.button(&mut self.fx);
        }

        fn timer(&mut self, t: Timer) {
            self.d.on_timer(t, &mut self.fx);
        }

        /// Playback of the answer began.
        fn playing(&mut self) {
            self.d.on_speech_playing(&mut self.fx);
        }

        fn clock(&mut self, id: PlayId, ms: u32) {
            self.d.on_speech_duration(id, ms, &mut self.fx);
        }

        fn at(&mut self, id: PlayId, ms: u32) {
            self.d.on_speech_position(id, ms, &mut self.fx);
        }

        /// Fires the numbers timer when the dialog remembers its value, and records nothing
        /// otherwise.
        fn wall(&mut self) {
            if self.d.speech_armed_ms.is_some() {
                self.d.on_timer(Timer::SpeechNumber, &mut self.fx);
            }
        }

        fn grace(&mut self) {
            self.d.on_timer(Timer::SpeechClock, &mut self.fx);
        }

        fn ha_timer(&mut self, ev: HaTimerEvent) {
            self.d.on_ha_timer(ev, &mut self.fx);
        }

        fn cmd(&mut self, c: VoiceCommand, owns_music: bool) -> CommandOutcome {
            self.cmd_ss(c, owns_music, false)
        }

        fn cmd_ss(
            &mut self,
            c: VoiceCommand,
            owns_music: bool,
            sendspin_streaming: bool,
        ) -> CommandOutcome {
            self.d
                .command(c, owns_music, sendspin_streaming, &mut self.fx)
        }

        fn think(&mut self, sound: Sound) {
            self.d.set_thinking_sound(sound, &mut self.fx);
        }

        fn stt(&mut self, text: &str) {
            self.ev(Va::SttEnd, &[("text", text)]);
        }

        fn ringing() -> (Self, PlayId) {
            let mut r = Self::loud();
            r.ha_timer(HaTimerEvent::Finished);
            assert!(r.d.timer_ringing);
            let ring = r.fx.last_play();
            (r, ring)
        }

        fn run_started(&mut self) {
            assert!(self.start(""));
            self.ev(Va::RunStart, &[("url", URL)]);
        }

        fn done(&mut self, id: PlayId, ok: bool) {
            self.d.on_play_done(id, ok, &mut self.fx);
        }

        fn announce(&mut self, conv: bool) -> PlayId {
            self.d
                .on_announce(vec!["pre".into(), "media".into()], conv, &mut self.fx);
            self.fx.last_play()
        }

        fn clear(&mut self) {
            self.fx.calls.clear();
            self.fx.shows.clear();
        }

        fn listening(followup_s: u32) -> Self {
            let mut r = Self::new(followup_s);
            assert!(r.start(""));
            r.ev(Va::RunStart, &[("url", URL)]);
            r
        }

        fn processing() -> Self {
            let mut r = Self::listening(5);
            r.ev(Va::SttEnd, &[]);
            assert_eq!(r.phase(), Phase::Processing);
            r
        }

        fn answer(&mut self, vad: bool, continue_conversation: bool) -> PlayId {
            self.ev(Va::RunStart, &[("url", URL)]);
            self.ev(Va::SttStart, &[]);
            if vad {
                self.ev(Va::SttVadStart, &[]);
            }
            self.ev(Va::SttVadEnd, &[]);
            self.ev(Va::SttEnd, &[]);
            self.ev(Va::IntentStart, &[]);
            let cont = if continue_conversation { "1" } else { "0" };
            self.ev(Va::IntentEnd, &[("continue_conversation", cont)]);
            self.ev(Va::TtsStart, &[]);
            self.ev(Va::TtsEnd, &[]);
            assert_eq!(self.phase(), Phase::Speaking);
            self.fx.last_play()
        }

        /// `speaking` with the assist gain at `db` from before the request.
        fn speaking_at(db: i32, continue_conversation: bool) -> (Self, PlayId) {
            let mut r = Self::new(5);
            r.d.set_assist_gain(db, &mut r.fx);
            assert!(r.start(""));
            let tts = r.answer(true, continue_conversation);
            (r, tts)
        }

        fn speaking(followup_s: u32, continue_conversation: bool) -> (Self, PlayId) {
            let mut r = Self::new(followup_s);
            assert!(r.start(""));
            let tts = r.answer(true, continue_conversation);
            (r, tts)
        }

        fn followup_turn() -> Self {
            let (mut r, tts) = Self::speaking(5, true);
            r.done(tts, true);
            assert_eq!(r.phase(), Phase::Listening);
            r.ev(Va::RunStart, &[("url", URL)]);
            r
        }

        fn assert_ended(&self) {
            assert_eq!(self.phase(), Phase::Idle);
            assert_eq!(self.fx.streaming(), Some(false));
            assert_eq!(self.fx.duck(), Some(false));
            assert_eq!(self.fx.armed(Timer::Watchdog), None);
            assert_eq!(self.fx.armed(Timer::FollowupWait), None);
        }
    }

    #[test]
    fn run_binding_table() {
        #[derive(Clone, Copy)]
        enum Step {
            Start,
            Ev(Va, bool),
            Reset,
        }
        use Step::*;
        use Va::*;
        let b = |awaiting_run_start, run_active, stale_run_end| RunBinding {
            awaiting_run_start,
            run_active,
            stale_run_end,
        };
        let scenarios: &[(&str, &[(Step, RunBinding)])] = &[
            (
                "normal run",
                &[
                    (Start, b(true, false, false)),
                    (Ev(RunStart, true), b(false, true, false)),
                    (Ev(SttEnd, true), b(false, true, false)),
                    (Ev(TtsEnd, true), b(false, true, false)),
                    (Ev(RunEnd, true), b(false, false, false)),
                ],
            ),
            (
                "barge-in: the replaced run's events and RUN_END come first",
                &[
                    (Start, b(true, false, false)),
                    (Ev(RunStart, true), b(false, true, false)),
                    (Start, b(true, true, true)),
                    (Ev(TtsEnd, false), b(true, true, true)),
                    (Ev(Other, false), b(true, true, true)),
                    (Ev(RunEnd, false), b(true, false, false)),
                    (Ev(RunStart, true), b(false, true, false)),
                    (Ev(SttEnd, true), b(false, true, false)),
                    (Ev(RunEnd, true), b(false, false, false)),
                ],
            ),
            (
                "HA ends the request without a run",
                &[
                    (Start, b(true, false, false)),
                    (Ev(RunEnd, true), b(false, false, false)),
                ],
            ),
            (
                "voice link lost",
                &[
                    (Start, b(true, false, false)),
                    (Ev(RunStart, true), b(false, true, false)),
                    (Start, b(true, true, true)),
                    (Reset, b(false, false, false)),
                    (Ev(RunEnd, true), b(false, false, false)),
                ],
            ),
            (
                "events with no dialog pass (the phase check drops them)",
                &[
                    (Ev(SttEnd, true), b(false, false, false)),
                    (Ev(RunStart, true), b(false, true, false)),
                ],
            ),
        ];
        for (name, steps) in scenarios {
            let mut rb = RunBinding::default();
            for (i, (step, want)) in steps.iter().enumerate() {
                match *step {
                    Start => rb.start(),
                    Reset => rb = RunBinding::default(),
                    Ev(ev, accepted) => assert_eq!(rb.accept(ev), accepted, "{name}: step {i}"),
                }
                assert_eq!(rb, *want, "{name}: step {i}");
            }
        }
    }

    #[test]
    fn followup_needs_ha_request_success_and_nonzero_duration() {
        let mut f = Followup::default();
        assert!(!f.should_continue(true, 10, false));
        f.on_event(Va::IntentEnd, true);
        assert!(f.should_continue(true, 10, false));
        assert!(!f.should_continue(true, 10, true));
        assert!(!f.should_continue(true, 0, false));
        assert!(!f.should_continue(false, 10, false));
        f.on_event(Va::IntentEnd, false);
        assert!(!f.should_continue(true, 10, false));
    }

    #[test]
    fn followup_late_intent_end_does_not_undo_an_error() {
        let mut f = Followup::default();
        f.on_event(Va::IntentEnd, true);
        f.on_event(Va::Error, false);
        assert!(!f.should_continue(true, 10, false));
        f.on_event(Va::IntentEnd, true);
        assert!(!f.should_continue(true, 10, false));
        f.on_event(Va::RunStart, false);
        f.on_event(Va::IntentEnd, true);
        assert!(f.should_continue(true, 10, false));
    }

    #[test]
    fn followup_window_needs_vad_events_of_the_previous_run() {
        assert_eq!(Followup::default().window_ms(7), None);

        let mut f = Followup::default();
        for ev in [Va::RunStart, Va::SttStart, Va::SttVadStart, Va::IntentEnd] {
            f.on_event(ev, true);
        }
        let mut f = f.next_turn();
        f.on_event(Va::RunStart, false);
        assert_eq!(f.window_ms(7), Some(8_000));
        assert_eq!(f.window_ms(0), None);
        f.on_event(Va::SttVadStart, false);
        assert_eq!(f.window_ms(7), None);
        assert!(!f.awaiting_speech);

        let mut f = Followup::default();
        for ev in [Va::RunStart, Va::SttStart, Va::IntentEnd] {
            f.on_event(ev, true);
        }
        let mut f = f.next_turn();
        f.on_event(Va::RunStart, false);
        assert_eq!(f.window_ms(7), None);
        assert!(f.awaiting_speech);
    }

    #[test]
    fn start_needs_voice_subscription() {
        let mut r = Rig::new(5);
        r.fx.subscribed = false;
        assert!(!r.start("alice"));
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(
            r.fx.calls,
            [Call::Arm(Timer::ErrorShown, NOT_SUBSCRIBED_ERROR_MS)]
        );
    }

    #[test]
    fn start_needs_enabled_mic() {
        let mut r = Rig::new(5);
        r.d.set_mic_enabled(false, &mut r.fx);
        assert!(!r.start("alice"));
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.runs_started().is_empty());
        r.d.set_mic_enabled(true, &mut r.fx);
        assert!(r.start("alice"));
        assert_eq!(r.phase(), Phase::Listening);
    }

    #[test]
    fn start_listens_streams_ducks_and_arms_the_listen_watchdog() {
        let mut r = Rig::new(5);
        assert!(r.start("alice"));
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.runs_started(), vec!["alice"]);
        assert_eq!(r.fx.streaming(), Some(true));
        assert_eq!(r.fx.duck(), Some(true));
        assert_eq!(r.fx.armed(Timer::Watchdog), Some(LISTEN_TIMEOUT_MS));
        assert!(r.fx.answers().is_empty());
    }

    #[test]
    fn owed_answer_report_goes_out_before_the_next_start() {
        let (mut r, tts) = Rig::speaking(5, false);
        r.clear();
        assert!(r.start("alice"));
        assert_eq!(r.fx.answers(), vec![false]);
        assert!(
            r.fx.index(&Call::AnswerFinished(false)) < r.fx.index(&Call::StartRun("alice".into()))
        );
        r.done(tts, false);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.answers(), vec![false]);
    }

    #[test]
    fn events_before_run_start_are_dropped() {
        let mut r = Rig::new(5);
        r.start("");
        r.clear();
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::TtsEnd, &[("url", URL)]);
        assert_eq!(r.phase(), Phase::Listening);
        assert!(r.fx.calls.is_empty());
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        assert_eq!(r.phase(), Phase::Processing);
        assert_eq!(r.fx.streaming(), Some(false));
        assert_eq!(r.fx.armed(Timer::Watchdog), Some(PROCESS_TIMEOUT_MS));
    }

    #[test]
    fn start_while_speaking_cuts_the_answer_short() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.clear();
        assert!(r.start("alice"));
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert!(
            r.fx.index(&Call::StopPlay(Channel::Announce))
                < r.fx.index(&Call::StartRun("alice".into()))
        );
        assert_eq!(r.fx.duck(), Some(true));
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.runs_started(), vec!["alice"]);
        assert_eq!(r.fx.answers(), vec![false]);
    }

    #[test]
    fn start_during_an_announcement_ends_it() {
        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.clear();
        assert!(r.start("alice"));
        assert_eq!(r.phase(), Phase::Listening);
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert!(
            r.fx.index(&Call::StopPlay(Channel::Announce))
                < r.fx.index(&Call::StartRun("alice".into()))
        );
        assert_eq!(r.fx.duck(), Some(true));
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert_eq!(r.fx.runs_started(), vec!["alice"]);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.duck(), Some(true));
        assert_eq!(r.fx.shown_announcing(), Some(false));
    }

    #[test]
    fn refused_start_leaves_the_answer_playing() {
        let (mut r, _) = Rig::speaking(5, false);
        r.fx.subscribed = false;
        r.clear();
        assert!(!r.start("alice"));
        assert_eq!(
            r.fx.calls,
            [Call::Arm(Timer::ErrorShown, NOT_SUBSCRIBED_ERROR_MS)]
        );
        assert_eq!(r.phase(), Phase::Speaking);
    }

    #[test]
    fn run_end_of_a_replaced_run_does_not_end_the_new_dialog() {
        let (mut r, _) = Rig::speaking(5, false);
        assert!(r.start("again"));
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.phase(), Phase::Listening);
        r.ev(Va::RunStart, &[]);
        r.ev(Va::RunEnd, &[]);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn run_end_without_run_start_ends_a_request_ha_did_not_run() {
        let mut r = Rig::new(5);
        r.start("");
        r.ev(Va::RunEnd, &[]);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn idle_drops_events_of_the_stopped_run_but_reports_its_tts_start() {
        let mut r = Rig::listening(5);
        r.button();
        assert_eq!(r.fx.stops(), 1);
        r.clear();
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::TtsEnd, &[("url", URL)]);
        assert!(r.fx.calls.is_empty());
        r.ev(Va::TtsStart, &[]);
        assert_eq!(r.fx.calls, vec![Call::AnswerFinished(false)]);
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn idle_tts_start_is_not_reported_while_an_announcement_is_pending() {
        let mut r = Rig::listening(5);
        r.button();
        let ann = r.announce(false);
        r.ev(Va::TtsStart, &[]);
        assert!(r.fx.answers().is_empty());
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(r.fx.answers().is_empty());
    }

    #[test]
    fn speech_end_events_stop_streaming() {
        for ev in [Va::SttVadEnd, Va::SttEnd, Va::IntentStart] {
            let mut r = Rig::listening(5);
            r.ev(ev, &[]);
            assert_eq!(r.phase(), Phase::Processing, "{ev:?}");
            assert_eq!(r.fx.streaming(), Some(false), "{ev:?}");
            assert_eq!(r.fx.armed(Timer::Watchdog), Some(PROCESS_TIMEOUT_MS));
        }
    }

    #[test]
    fn intent_start_in_processing_only_rearms_the_watchdog() {
        let mut r = Rig::processing();
        r.clear();
        r.ev(Va::IntentStart, &[]);
        assert_eq!(r.phase(), Phase::Processing);
        assert_eq!(
            r.fx.calls,
            vec![Call::Arm(Timer::Watchdog, PROCESS_TIMEOUT_MS)]
        );
    }

    #[test]
    fn other_events_only_rearm_the_watchdog() {
        for ev in [
            Va::IntentEnd,
            Va::TtsStart,
            Va::WakeWordStart,
            Va::WakeWordEnd,
            Va::TtsStreamStart,
            Va::TtsStreamEnd,
            Va::Other,
        ] {
            let mut r = Rig::processing();
            r.clear();
            r.ev(ev, &[]);
            assert_eq!(r.phase(), Phase::Processing, "{ev:?}");
            assert_eq!(
                r.fx.calls,
                vec![Call::Arm(Timer::Watchdog, PROCESS_TIMEOUT_MS)],
                "{ev:?}"
            );
        }
    }

    #[test]
    fn tts_end_url_overrides_the_run_start_url() {
        let mut r = Rig::processing();
        r.ev(Va::TtsEnd, &[("url", "http://ha.local/tts/late.flac")]);
        assert_eq!(r.phase(), Phase::Speaking);
        assert_eq!(
            r.fx.plays(),
            vec![(
                Channel::Announce,
                vec!["http://ha.local/tts/late.flac".into()]
            )]
        );
        assert_eq!(r.fx.armed(Timer::Watchdog), None);
    }

    #[test]
    fn streamed_tts_plays_once_per_dialog() {
        let mut r = Rig::processing();
        r.ev(Va::IntentProgress, &[("tts_start_streaming", "1")]);
        assert_eq!(r.phase(), Phase::Speaking);
        r.ev(Va::IntentProgress, &[("tts_start_streaming", "1")]);
        r.ev(Va::TtsEnd, &[("url", "http://ha.local/tts/late.flac")]);
        assert_eq!(r.fx.plays(), vec![(Channel::Announce, vec![URL.into()])]);
    }

    #[test]
    fn intent_progress_without_streaming_flag_waits_for_tts_end() {
        let mut r = Rig::processing();
        r.ev(Va::IntentProgress, &[("tts_start_streaming", "0")]);
        r.ev(Va::IntentProgress, &[]);
        assert_eq!(r.phase(), Phase::Processing);
        assert!(r.fx.plays().is_empty());
        r.ev(Va::TtsEnd, &[]);
        assert_eq!(r.fx.plays(), vec![(Channel::Announce, vec![URL.into()])]);
    }

    #[test]
    fn run_without_tts_url_ends_at_run_end() {
        let mut r = Rig::new(5);
        r.start("");
        r.ev(Va::RunStart, &[]);
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::TtsEnd, &[]);
        assert_eq!(r.phase(), Phase::Processing);
        assert!(r.fx.plays().is_empty());
        r.ev(Va::RunEnd, &[]);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn answer_without_speech_events_stops_streaming() {
        let mut r = Rig::listening(5);
        r.ev(Va::TtsEnd, &[]);
        assert_eq!(r.phase(), Phase::Speaking);
        assert_eq!(r.fx.streaming(), Some(false));
    }

    #[test]
    fn answer_end_reports_once_and_ends_the_dialog() {
        let (mut r, tts) = Rig::speaking(5, false);
        assert_eq!(r.fx.armed(Timer::Watchdog), None);
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.phase(), Phase::Speaking);
        r.done(tts, true);
        r.assert_ended();
        assert_eq!(r.fx.answers(), vec![true]);
        assert_eq!(r.fx.stops(), 0);
        r.done(tts, true);
        assert_eq!(r.fx.answers(), vec![true]);
    }

    #[test]
    fn answer_ending_before_run_end_stops_the_run_once() {
        let (mut r, tts) = Rig::speaking(5, false);
        r.done(tts, true);
        assert_eq!(r.fx.stops(), 1);
        r.announce(false);
        r.button();
        assert_eq!(r.fx.stops(), 1);
        assert_eq!(r.fx.answers(), vec![true]);
    }

    #[test]
    fn answer_report_is_dropped_while_an_announcement_is_pending() {
        let (mut r, tts) = Rig::speaking(5, false);
        let ann = r.announce(false);
        r.done(tts, false);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.answers().is_empty());
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(r.fx.answers().is_empty());
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn watchdog_follows_the_phase() {
        let mut r = Rig::new(5);
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        assert_eq!(
            r.fx.count(&Call::Arm(Timer::Watchdog, LISTEN_TIMEOUT_MS)),
            2
        );
        r.ev(Va::SttEnd, &[]);
        assert_eq!(r.fx.armed(Timer::Watchdog), Some(PROCESS_TIMEOUT_MS));
        r.ev(Va::TtsEnd, &[]);
        assert_eq!(r.fx.armed(Timer::Watchdog), None);
        r.timer(Timer::Watchdog);
        assert_eq!(r.phase(), Phase::Speaking);
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn watchdog_aborts_a_dialog_waiting_for_its_run() {
        let mut r = Rig::new(5);
        r.start("");
        r.timer(Timer::Watchdog);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 1);
        r.ev(Va::RunStart, &[]);
        r.ev(Va::SttEnd, &[]);
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn watchdog_aborts_a_processing_dialog() {
        let mut r = Rig::processing();
        r.timer(Timer::Watchdog);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 1);
    }

    #[test]
    fn watchdog_fire_while_idle_is_ignored() {
        let mut r = Rig::new(5);
        r.timer(Timer::Watchdog);
        assert!(r.fx.calls.is_empty());
    }

    #[test]
    fn pipeline_errors_stop_streaming_and_wait_for_run_end() {
        for code in [
            "duplicate_wake_up_detected",
            "stt-no-text-recognized",
            "stt-stream-failed",
        ] {
            let mut r = Rig::listening(5);
            r.ev(Va::Error, &[("code", code)]);
            assert_eq!(r.phase(), Phase::Processing, "{code}");
            assert_eq!(r.fx.streaming(), Some(false), "{code}");
            assert_eq!(r.fx.armed(Timer::Watchdog), Some(PROCESS_TIMEOUT_MS));
            r.ev(Va::RunEnd, &[]);
            r.assert_ended();
            assert_eq!(r.fx.stops(), 0, "{code}");
        }
    }

    #[test]
    fn requested_follow_up_listens_again_without_phrase() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.clear();
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.answers(), vec![true]);
        assert_eq!(r.fx.runs_started(), vec![""]);
        assert!(r.fx.index(&Call::AnswerFinished(true)) < r.fx.index(&Call::StartRun("".into())));
        assert_eq!(r.fx.stops(), 0);
        assert_eq!(r.fx.streaming(), Some(true));
        assert_eq!(r.fx.duck(), Some(true));
        assert!(r.fx.plays().is_empty());

        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.phase(), Phase::Listening);
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttStart, &[]);
        assert_eq!(r.fx.armed(Timer::FollowupWait), Some(6_000));
        r.ev(Va::SttVadStart, &[]);
        assert_eq!(r.fx.armed(Timer::FollowupWait), None);
        r.timer(Timer::FollowupWait);
        assert_eq!(r.phase(), Phase::Listening);
    }

    #[test]
    fn follow_up_leaves_an_announcement_that_began_after_the_answer_playing() {
        let (mut r, tts) = Rig::speaking(5, true);
        let ann = r.announce(false);
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        assert!(r.d.announcing);
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(!r.d.announcing);
        assert_eq!(r.phase(), Phase::Listening);
    }

    #[test]
    fn silent_follow_up_ends_when_the_wait_runs_out() {
        let mut r = Rig::followup_turn();
        r.ev(Va::SttStart, &[]);
        assert_eq!(r.fx.armed(Timer::FollowupWait), Some(6_000));
        r.timer(Timer::FollowupWait);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 1);
        assert_eq!(r.fx.answers(), vec![true]);
    }

    #[test]
    fn follow_up_wait_needs_vad_events_in_the_previous_run() {
        let mut r = Rig::new(5);
        r.start("");
        let tts = r.answer(false, true);
        r.done(tts, true);
        r.ev(Va::RunStart, &[]);
        r.ev(Va::SttStart, &[]);
        assert_eq!(r.phase(), Phase::Listening);
        assert!(
            !r.fx
                .calls
                .iter()
                .any(|c| matches!(c, Call::Arm(Timer::FollowupWait, _)))
        );
    }

    #[test]
    fn follow_up_window_needs_listening() {
        let mut r = Rig::followup_turn();
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::SttStart, &[]);
        assert_eq!(r.fx.armed(Timer::FollowupWait), None);
        r.timer(Timer::FollowupWait);
        assert_eq!(r.phase(), Phase::Processing);
    }

    #[test]
    fn follow_up_silence_error_waits_for_run_end() {
        let mut r = Rig::followup_turn();
        r.ev(Va::SttStart, &[]);
        r.ev(Va::Error, &[("code", "stt-no-text-recognized")]);
        assert_eq!(r.phase(), Phase::Processing);
        assert_eq!(r.fx.armed(Timer::FollowupWait), None);
        r.ev(Va::RunEnd, &[]);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn follow_up_duration_is_capped() {
        let mut r = Rig::new(60);
        r.start("");
        let tts = r.answer(true, true);
        r.done(tts, true);
        r.ev(Va::RunStart, &[]);
        r.d.set_followup_duration(99, &mut r.fx);
        r.ev(Va::SttStart, &[]);
        assert_eq!(
            r.fx.armed(Timer::FollowupWait),
            Some(u64::from(FOLLOWUP_DURATION_MAX_S) * 1000 + FOLLOWUP_VAD_GRACE_MS)
        );
        assert_eq!(r.phase(), Phase::Listening);
    }

    #[test]
    fn follow_up_is_not_continued_after_a_failed_answer() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.done(tts, false);
        r.assert_ended();
        assert_eq!(r.fx.answers(), vec![false]);
        assert_eq!(r.fx.runs_started().len(), 1);
    }

    #[test]
    fn follow_up_is_not_continued_unless_ha_asks() {
        let (mut r, tts) = Rig::speaking(5, false);
        r.done(tts, true);
        r.assert_ended();
        assert_eq!(r.fx.runs_started().len(), 1);
    }

    #[test]
    fn follow_up_is_not_continued_with_zero_duration() {
        let (mut r, tts) = Rig::speaking(0, true);
        r.done(tts, true);
        r.assert_ended();
        assert_eq!(r.fx.runs_started().len(), 1);
    }

    #[test]
    fn follow_up_is_not_continued_after_a_pipeline_error() {
        let mut r = Rig::listening(5);
        r.ev(Va::Error, &[("code", "intent-failed")]);
        r.ev(Va::IntentEnd, &[("continue_conversation", "1")]);
        r.ev(Va::TtsEnd, &[]);
        let tts = r.fx.last_play();
        r.done(tts, true);
        r.assert_ended();
        assert_eq!(r.fx.runs_started().len(), 1);
    }

    #[test]
    fn follow_up_is_not_continued_with_the_mic_disabled() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.d.set_mic_enabled(false, &mut r.fx);
        assert_eq!(r.phase(), Phase::Speaking);
        r.done(tts, true);
        r.assert_ended();
        assert_eq!(r.fx.answers(), vec![true]);
        assert_eq!(r.fx.runs_started().len(), 1);
    }

    #[test]
    fn follow_up_refused_for_lost_subscription_ends_the_dialog() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.fx.subscribed = false;
        r.done(tts, true);
        r.assert_ended();
        assert_eq!(r.fx.runs_started().len(), 1);
        assert_eq!(r.fx.answers(), vec![true]);
    }

    #[test]
    fn turning_follow_up_off_ends_a_turn_waiting_for_speech() {
        let mut r = Rig::followup_turn();
        r.d.set_followup_duration(0, &mut r.fx);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 1);
    }

    #[test]
    fn turning_follow_up_off_leaves_other_dialogs_alone() {
        let mut r = Rig::listening(5);
        r.d.set_followup_duration(0, &mut r.fx);
        assert_eq!(r.phase(), Phase::Listening);

        let mut r = Rig::followup_turn();
        r.ev(Va::SttVadStart, &[]);
        r.d.set_followup_duration(0, &mut r.fx);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn start_failure_of_the_current_run_ends_the_dialog_without_stop() {
        let mut r = Rig::new(5);
        r.start("");
        r.d.on_start_failed(2, &mut r.fx);
        assert_eq!(r.phase(), Phase::Listening);
        r.d.on_start_failed(1, &mut r.fx);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn start_failure_in_processing_ends_the_dialog() {
        let mut r = Rig::processing();
        r.d.on_start_failed(1, &mut r.fx);
        r.assert_ended();
    }

    #[test]
    fn start_failure_after_the_dialog_ended_is_ignored() {
        let mut r = Rig::new(5);
        r.start("");
        r.ev(Va::RunEnd, &[]);
        r.clear();
        r.d.on_start_failed(1, &mut r.fx);
        assert!(r.fx.calls.is_empty());
    }

    #[test]
    fn audio_overflow_ends_the_dialog_without_a_second_stop() {
        let mut r = Rig::listening(5);
        r.d.on_audio_overflow(2, &mut r.fx);
        assert_eq!(r.phase(), Phase::Listening);
        r.d.on_audio_overflow(1, &mut r.fx);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn audio_overflow_of_a_replaced_run_is_ignored() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.done(tts, true);
        r.d.on_audio_overflow(1, &mut r.fx);
        assert_eq!(r.phase(), Phase::Listening);
        r.d.on_audio_overflow(2, &mut r.fx);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn audio_overflow_while_speaking_is_ignored() {
        let (mut r, _) = Rig::speaking(5, false);
        r.d.on_audio_overflow(1, &mut r.fx);
        assert_eq!(r.phase(), Phase::Speaking);
    }

    #[test]
    fn link_lost_ends_listening_and_processing_without_stop() {
        for mut r in [Rig::listening(5), Rig::processing()] {
            r.d.on_link_lost(&mut r.fx);
            r.assert_ended();
            assert_eq!(r.fx.stops(), 0);
        }
    }

    #[test]
    fn link_lost_lets_a_playing_answer_finish_without_report() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.d.on_link_lost(&mut r.fx);
        assert_eq!(r.phase(), Phase::Speaking);
        r.done(tts, true);
        r.assert_ended();
        assert!(r.fx.answers().is_empty());
        assert_eq!(r.fx.stops(), 0);
        assert_eq!(r.fx.runs_started().len(), 1);
    }

    #[test]
    fn link_lost_announcement_is_neither_acked_nor_continued() {
        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.d.on_link_lost(&mut r.fx);
        assert!(r.d.announcing);
        r.done(ann, true);
        assert!(r.fx.acks().is_empty());
        assert!(r.fx.runs_started().is_empty());
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(false));
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn link_lost_announcement_does_not_hold_back_the_next_answer_report() {
        let mut r = Rig::new(5);
        let ann = r.announce(false);
        r.d.on_link_lost(&mut r.fx);
        assert!(r.start(""));
        let tts = r.answer(true, false);
        r.done(tts, true);
        assert_eq!(r.fx.answers(), vec![true]);
        r.done(ann, false);
        assert!(r.fx.acks().is_empty());
    }

    #[test]
    fn link_lost_while_idle_changes_nothing() {
        let mut r = Rig::new(5);
        r.d.on_link_lost(&mut r.fx);
        assert!(r.fx.calls.is_empty());
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn button_in_idle_starts_a_dialog_without_phrase() {
        let mut r = Rig::new(5);
        r.button();
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.runs_started(), vec![""]);
    }

    #[test]
    fn button_without_subscription_does_nothing() {
        let mut r = Rig::new(5);
        r.fx.subscribed = false;
        r.button();
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(
            r.fx.calls,
            [Call::Arm(Timer::ErrorShown, NOT_SUBSCRIBED_ERROR_MS)]
        );
    }

    #[test]
    fn button_cancels_listening_and_processing() {
        for mut r in [Rig::listening(5), Rig::processing()] {
            r.button();
            r.assert_ended();
            assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
            assert_eq!(r.fx.stops(), 1);
            assert!(r.fx.plays().is_empty());
        }
    }

    #[test]
    fn button_cuts_the_answer_short() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.button();
        r.assert_ended();
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert_eq!(r.fx.stops(), 1);
        assert_eq!(r.fx.answers(), vec![false]);
        r.done(tts, false);
        assert_eq!(r.fx.answers(), vec![false]);
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn button_stops_an_announcement_without_starting_a_dialog() {
        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.button();
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        r.assert_ended();
        r.done(ann, false);
        assert_eq!(r.fx.acks(), vec![false]);
        assert!(r.fx.runs_started().is_empty());
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn disabling_the_mic_ends_only_a_listening_dialog() {
        let mut r = Rig::listening(5);
        r.d.set_mic_enabled(false, &mut r.fx);
        r.assert_ended();
        assert_eq!(r.fx.stops(), 1);

        let mut r = Rig::processing();
        r.d.set_mic_enabled(false, &mut r.fx);
        assert_eq!(r.phase(), Phase::Processing);
        assert_eq!(r.fx.stops(), 0);
    }

    #[test]
    fn announcement_plays_ducked_and_is_acked_once() {
        let mut r = Rig::new(5);
        let ann = r.announce(false);
        assert!(r.d.announcing);
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(
            r.fx.plays(),
            vec![(Channel::Announce, vec!["pre".into(), "media".into()])]
        );
        assert_eq!(r.fx.shown_announcing(), Some(true));
        assert_eq!(r.fx.duck(), Some(true));
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(false));
        assert!(r.fx.runs_started().is_empty());
    }

    #[test]
    fn announcement_with_start_conversation_listens_after_it() {
        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.done(ann, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.runs_started(), vec![""]);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(r.fx.index(&Call::AnnounceFinished(true)) < r.fx.index(&Call::StartRun("".into())));
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(true));
    }

    #[test]
    fn announcement_conversation_needs_success_idle_and_mic() {
        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.done(ann, false);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.runs_started().is_empty());

        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.d.set_mic_enabled(false, &mut r.fx);
        r.done(ann, true);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.runs_started().is_empty());

        let mut r = Rig::processing();
        let ann = r.announce(true);
        r.done(ann, true);
        assert_eq!(r.phase(), Phase::Processing);
        assert_eq!(r.fx.runs_started().len(), 1);
        assert_eq!(r.fx.duck(), Some(true));
    }

    #[test]
    fn superseded_announcement_is_acked_once_and_keeps_announcing() {
        let mut r = Rig::new(5);
        let first = r.announce(true);
        let second = r.announce(false);
        r.done(first, false);
        assert_eq!(r.fx.acks(), vec![false]);
        assert!(r.d.announcing);
        assert_eq!(r.fx.duck(), Some(true));
        r.done(second, true);
        assert_eq!(r.fx.acks(), vec![false, true]);
        assert!(!r.d.announcing);
        assert!(r.fx.runs_started().is_empty());
    }

    #[test]
    fn answer_superseding_an_announcement_ends_it() {
        let mut r = Rig::processing();
        let ann = r.announce(false);
        r.ev(Va::TtsEnd, &[]);
        r.done(ann, false);
        assert_eq!(r.fx.acks(), vec![false]);
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.phase(), Phase::Speaking);
        assert_eq!(r.fx.duck(), Some(true));
    }

    #[test]
    fn media_announcement_is_not_acked() {
        let mut r = Rig::new(5);
        r.d.on_media_announce("http://ha.local/doorbell.mp3".into(), &mut r.fx);
        let id = r.fx.last_play();
        assert!(r.d.announcing);
        assert_eq!(
            r.fx.plays(),
            vec![(
                Channel::Announce,
                vec!["http://ha.local/doorbell.mp3".into()]
            )]
        );
        assert_eq!(r.fx.shown_announcing(), Some(true));
        assert_eq!(r.fx.duck(), Some(true));
        r.done(id, true);
        assert!(r.fx.acks().is_empty());
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn superseded_media_announcement_keeps_the_newer_one_announcing() {
        let mut r = Rig::new(5);
        r.d.on_media_announce("a".into(), &mut r.fx);
        let first = r.fx.last_play();
        r.d.on_media_announce("b".into(), &mut r.fx);
        let second = r.fx.last_play();
        r.done(first, false);
        assert!(r.d.announcing);
        r.done(second, true);
        assert!(!r.d.announcing);
        assert!(r.fx.acks().is_empty());
    }

    #[test]
    fn button_and_outside_start_play_the_start_earcon_before_the_run() {
        for button in [true, false] {
            let mut r = Rig::loud();
            if button {
                r.button();
            } else {
                assert!(r.start("alice"));
            }
            assert_eq!(r.phase(), Phase::Listening);
            assert_eq!(r.fx.plays(), vec![sound(START)]);
            let earcon = Call::Play(Channel::Announce, vec![START.into()]);
            assert!(r.fx.index(&Call::Duck(true)) < r.fx.index(&earcon));
            assert!(r.fx.index(&earcon) < r.fx.index(&Call::Streaming(true)));
            let id = r.fx.last_play();
            r.clear();
            r.done(id, true);
            assert!(r.fx.calls.is_empty());
        }
    }

    #[test]
    fn start_earcon_waits_for_the_cut_answer_to_stop() {
        let mut r = Rig::loud();
        r.start("");
        r.answer(true, false);
        r.clear();
        assert!(r.start("again"));
        assert!(
            r.fx.index(&Call::StopPlay(Channel::Announce))
                < r.fx
                    .index(&Call::Play(Channel::Announce, vec![START.into()]))
        );
    }

    #[test]
    fn no_start_earcon_without_its_sound() {
        let mut r = Rig::new(5);
        r.button();
        assert_eq!(r.phase(), Phase::Listening);
        assert!(r.fx.plays().is_empty());
    }

    #[test]
    fn wake_sound_off_silences_only_the_start_earcon() {
        let mut r = Rig::loud();
        r.d.set_start_earcon(None);
        r.button();
        assert_eq!(r.phase(), Phase::Listening);
        assert!(
            r.fx.plays().is_empty(),
            "no start earcon while the switch is off"
        );
        let mut r = Rig::loud();
        r.d.set_start_earcon(Some(START.into()));
        r.button();
        assert_eq!(r.fx.plays().len(), 1, "back on: the start earcon plays");
        let mut r = Rig::loud();
        r.d.set_start_earcon(None);
        r.run_started();
        r.button();
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(
            r.fx.plays(),
            vec![sound(CANCEL)],
            "only the start earcon is silenced"
        );
    }

    #[test]
    fn follow_up_turn_has_no_start_earcon() {
        let mut r = Rig::loud();
        r.start("");
        let tts = r.answer(true, true);
        r.clear();
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert!(r.fx.plays().is_empty());
    }

    #[test]
    fn announcement_conversation_has_no_start_earcon() {
        let mut r = Rig::loud();
        let ann = r.announce(true);
        r.clear();
        r.done(ann, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert!(r.fx.plays().is_empty());
    }

    #[test]
    fn button_cancel_plays_the_cancel_earcon_and_keeps_music_ducked_until_it_ends() {
        for processing in [false, true] {
            let mut r = Rig::loud();
            r.run_started();
            if processing {
                r.ev(Va::SttEnd, &[]);
            }
            r.clear();
            r.button();
            assert_eq!(r.phase(), Phase::Idle);
            assert_eq!(r.fx.stops(), 1);
            assert_eq!(r.fx.streaming(), Some(false));
            assert_eq!(r.fx.plays(), vec![sound(CANCEL)]);
            assert!(
                r.fx.index(&Call::StopPlay(Channel::Announce))
                    < r.fx
                        .index(&Call::Play(Channel::Announce, vec![CANCEL.into()]))
            );
            assert_eq!(r.fx.duck(), Some(true));
            let earcon = r.fx.last_play();
            r.done(earcon, false);
            assert_eq!(r.fx.duck(), Some(false));
        }
    }

    #[test]
    fn button_cutting_an_answer_or_announcement_plays_no_earcon() {
        let mut r = Rig::loud();
        r.start("");
        r.answer(true, false);
        r.clear();
        r.button();
        assert!(r.fx.plays().is_empty());
        r.assert_ended();

        let mut r = Rig::loud();
        r.announce(false);
        r.clear();
        r.button();
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn pipeline_error_plays_the_error_earcon_and_keeps_music_ducked_until_it_ends() {
        for code in ["stt-stream-failed", "intent-failed", ""] {
            let mut r = Rig::loud();
            r.run_started();
            r.clear();
            r.ev(Va::Error, &[("code", code)]);
            assert_eq!(r.fx.plays(), vec![sound(ERROR)], "{code}");
            assert_eq!(r.phase(), Phase::Processing, "{code}");
            let earcon = r.fx.last_play();
            r.ev(Va::RunEnd, &[]);
            assert_eq!(r.phase(), Phase::Idle, "{code}");
            assert_eq!(r.fx.duck(), Some(true), "{code}");
            r.done(earcon, true);
            assert_eq!(r.fx.duck(), Some(false), "{code}");
        }
    }

    #[test]
    fn duplicate_wake_and_no_text_errors_play_no_earcon() {
        for code in ["duplicate_wake_up_detected", "stt-no-text-recognized"] {
            let mut r = Rig::loud();
            r.run_started();
            r.clear();
            r.ev(Va::Error, &[("code", code)]);
            r.ev(Va::RunEnd, &[]);
            assert!(r.fx.plays().is_empty(), "{code}");
            r.assert_ended();
        }
    }

    #[test]
    fn only_the_latest_closing_earcon_releases_the_duck() {
        let mut r = Rig::loud();
        r.run_started();
        r.ev(Va::Error, &[("code", "intent-failed")]);
        let error = r.fx.last_play();
        r.button();
        let cancel = r.fx.last_play();
        assert_eq!(r.fx.plays()[1..], [sound(ERROR), sound(CANCEL)]);
        r.clear();
        r.done(error, false);
        assert!(r.fx.calls.is_empty());
        r.done(cancel, true);
        assert_eq!(r.fx.calls, vec![Call::Duck(false)]);
    }

    #[test]
    fn closing_earcon_cut_by_an_announcement_hands_the_duck_to_it() {
        let mut r = Rig::loud();
        r.run_started();
        r.button();
        let cancel = r.fx.last_play();
        let ann = r.announce(false);
        r.done(cancel, false);
        assert_eq!(r.fx.duck(), Some(true));
        r.done(ann, true);
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn only_a_finished_timer_rings() {
        let mut r = Rig::loud();
        for ev in [
            HaTimerEvent::Started,
            HaTimerEvent::Updated,
            HaTimerEvent::Cancelled,
        ] {
            r.ha_timer(ev);
            assert!(!r.d.timer_ringing, "{ev:?}");
        }
        assert!(r.fx.calls.is_empty());
        r.ha_timer(HaTimerEvent::Finished);
        assert!(r.d.timer_ringing);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
    }

    #[test]
    fn finished_timer_rings_ducked_within_the_ring_timeout() {
        let (r, _) = Rig::ringing();
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
        assert_eq!(r.fx.duck(), Some(true));
        assert!(
            r.fx.index(&Call::Duck(true))
                < r.fx
                    .index(&Call::Play(Channel::Announce, vec![RING.into()]))
        );
        assert_eq!(r.fx.armed(Timer::RingTimeout), Some(TIMER_RING_MAX_MS));
        assert_eq!(r.phase(), Phase::Idle);
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), None);
    }

    #[test]
    fn finished_timer_without_a_timer_sound_does_not_ring() {
        let mut r = Rig::new(5);
        r.ha_timer(HaTimerEvent::Finished);
        assert!(!r.d.timer_ringing);
        assert!(r.fx.calls.is_empty());
        r.button();
        assert_eq!(r.phase(), Phase::Listening);
    }

    #[test]
    fn ring_repeats_after_a_pause() {
        let (mut r, ring) = Rig::ringing();
        r.clear();
        r.done(ring, true);
        assert_eq!(r.fx.calls, vec![Call::Arm(Timer::RingTick, RING_TICK_MS)]);
        r.timer(Timer::RingTick);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
        assert_eq!(r.fx.armed(Timer::RingTick), None);
        let ring = r.fx.last_play();
        r.done(ring, false);
        assert_eq!(r.fx.armed(Timer::RingTick), Some(RING_TICK_MS));
        assert!(r.d.timer_ringing);
    }

    #[test]
    fn ring_tick_is_ignored_unless_armed() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        r.timer(Timer::RingTick);
        assert!(r.fx.calls.is_empty());
        r.button();
        r.clear();
        r.timer(Timer::RingTick);
        r.timer(Timer::RingTimeout);
        assert!(r.fx.calls.is_empty());
    }

    #[test]
    fn second_finished_timer_joins_the_running_ring() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        r.ha_timer(HaTimerEvent::Finished);
        assert!(r.fx.calls.is_empty());
        assert!(r.d.timer_ringing);
    }

    #[test]
    fn cancelled_or_updated_timer_does_not_stop_the_ring() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        for ev in [
            HaTimerEvent::Started,
            HaTimerEvent::Updated,
            HaTimerEvent::Cancelled,
        ] {
            r.ha_timer(ev);
            assert!(r.d.timer_ringing, "{ev:?}");
        }
        assert!(r.fx.calls.is_empty());
    }

    #[test]
    fn ring_gives_up_after_the_round_that_outlives_the_timeout() {
        let (mut r, ring) = Rig::ringing();
        r.timer(Timer::RingTimeout);
        assert!(r.d.timer_ringing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        r.done(ring, true);
        r.clear();
        r.timer(Timer::RingTick);
        assert!(!r.d.timer_ringing);
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        assert_eq!(r.fx.count(&Call::Cancel(Timer::RingTimeout)), 1);
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn ring_timeout_does_not_cut_the_speech_the_ring_yielded_to() {
        let (mut r, ring) = Rig::ringing();
        let ann = r.announce(false);
        r.done(ring, false);
        r.timer(Timer::RingTick);
        r.timer(Timer::RingTimeout);
        assert!(r.d.announcing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        r.clear();
        r.done(ann, true);
        assert!(!r.d.timer_ringing);
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn expired_ring_leaves_the_announcement_that_cut_its_round() {
        let (mut r, ring) = Rig::ringing();
        r.timer(Timer::RingTimeout);
        let ann = r.announce(false);
        r.done(ring, false);
        r.clear();
        r.timer(Timer::RingTick);
        assert!(!r.d.timer_ringing);
        assert!(r.d.announcing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        assert_eq!(r.fx.shown_announcing(), None);
        assert_eq!(r.fx.duck(), Some(true));
        r.clear();
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn expired_ring_leaves_the_announcement_that_superseded_the_one_it_yielded_to() {
        let (mut r, ring) = Rig::ringing();
        let first = r.announce(false);
        r.done(ring, false);
        r.timer(Timer::RingTick);
        r.timer(Timer::RingTimeout);
        let second = r.announce(false);
        r.clear();
        r.done(first, false);
        assert!(!r.d.timer_ringing);
        assert!(r.d.announcing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        assert_eq!(r.fx.shown_announcing(), None);
        assert_eq!(r.fx.duck(), Some(true));
        r.clear();
        r.done(second, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn late_round_of_a_stopped_ring_does_not_tick_the_next_ring() {
        let (mut r, old) = Rig::ringing();
        r.button();
        r.ha_timer(HaTimerEvent::Finished);
        let new = r.fx.last_play();
        r.clear();
        r.done(old, false);
        assert!(r.fx.calls.is_empty());
        r.timer(Timer::RingTick);
        assert!(r.fx.calls.is_empty());
        r.done(new, true);
        assert_eq!(r.fx.calls, vec![Call::Arm(Timer::RingTick, RING_TICK_MS)]);
    }

    #[test]
    fn stopped_expired_ring_does_not_expire_the_next_one() {
        let (mut r, _) = Rig::ringing();
        r.timer(Timer::RingTimeout);
        r.button();
        r.ha_timer(HaTimerEvent::Finished);
        let ring = r.fx.last_play();
        r.done(ring, true);
        r.clear();
        r.timer(Timer::RingTick);
        assert!(r.d.timer_ringing);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
    }

    #[test]
    fn ring_yields_to_an_answer_and_blocks_its_follow_up() {
        let mut r = Rig::loud();
        r.run_started();
        r.ev(Va::SttEnd, &[]);
        r.ha_timer(HaTimerEvent::Finished);
        let ring = r.fx.last_play();
        assert_eq!(r.fx.plays().last(), Some(&sound(RING)));
        r.ev(Va::IntentEnd, &[("continue_conversation", "1")]);
        r.ev(Va::TtsStart, &[]);
        r.ev(Va::TtsEnd, &[]);
        let tts = r.fx.last_play();
        r.done(ring, false);
        r.clear();
        r.timer(Timer::RingTick);
        assert!(r.fx.plays().is_empty());
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.runs_started().is_empty());
        assert_eq!(r.fx.answers(), vec![true]);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
        assert_eq!(r.fx.duck(), Some(true));
        assert!(r.d.timer_ringing);
    }

    #[test]
    fn follow_up_is_not_continued_while_the_timer_rings() {
        let mut r = Rig::loud();
        r.start("");
        let tts = r.answer(true, true);
        r.clear();
        r.ha_timer(HaTimerEvent::Finished);
        assert!(r.fx.plays().is_empty());
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.runs_started().is_empty());
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
    }

    #[test]
    fn ring_yields_to_an_announcement_whose_conversation_is_blocked() {
        let (mut r, ring) = Rig::ringing();
        let ann = r.announce(true);
        r.done(ring, false);
        r.clear();
        r.timer(Timer::RingTick);
        assert!(r.fx.plays().is_empty());
        r.done(ann, true);
        assert_eq!(r.fx.acks(), vec![true]);
        assert!(r.fx.runs_started().is_empty());
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(true));
    }

    #[test]
    fn ring_waits_for_the_last_of_overlapping_announcements() {
        let (mut r, ring) = Rig::ringing();
        let first = r.announce(false);
        r.done(ring, false);
        r.timer(Timer::RingTick);
        let second = r.announce(false);
        r.clear();
        r.done(first, false);
        assert!(r.fx.plays().is_empty());
        r.done(second, true);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
    }

    #[test]
    fn ring_resumes_after_a_media_announcement() {
        let (mut r, ring) = Rig::ringing();
        r.d.on_media_announce("doorbell".into(), &mut r.fx);
        let ann = r.fx.last_play();
        r.done(ring, false);
        r.timer(Timer::RingTick);
        r.clear();
        r.done(ann, true);
        assert_eq!(r.fx.plays(), vec![sound(RING)]);
        assert!(r.d.timer_ringing);
    }

    #[test]
    fn button_while_ringing_only_stops_the_ring() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        r.button();
        assert!(!r.d.timer_ringing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert_eq!(r.fx.armed(Timer::RingTick), None);
        assert_eq!(r.fx.armed(Timer::RingTimeout), None);
        assert_eq!(r.fx.duck(), Some(false));
        assert!(r.fx.runs_started().is_empty());
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn button_while_ringing_in_a_dialog_leaves_the_dialog() {
        let mut r = Rig::loud();
        r.run_started();
        r.ha_timer(HaTimerEvent::Finished);
        assert_eq!(r.fx.plays().last(), Some(&sound(RING)));
        r.clear();
        r.button();
        assert!(!r.d.timer_ringing);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.stops(), 0);
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.duck(), Some(true));
    }

    #[test]
    fn button_while_ringing_cuts_the_answer_the_ring_yielded_to() {
        let mut r = Rig::loud();
        r.start("");
        let tts = r.answer(true, false);
        r.ha_timer(HaTimerEvent::Finished);
        r.button();
        assert!(!r.d.timer_ringing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        r.clear();
        r.done(tts, false);
        r.assert_ended();
        assert!(r.fx.plays().is_empty());
    }

    #[test]
    fn start_while_ringing_only_stops_the_ring() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        assert!(!r.start("alice"));
        assert!(!r.d.timer_ringing);
        assert!(r.fx.runs_started().is_empty());
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn start_with_the_mic_off_leaves_the_ring() {
        let (mut r, _) = Rig::ringing();
        r.d.set_mic_enabled(false, &mut r.fx);
        r.clear();
        assert!(!r.start("alice"));
        assert!(r.d.timer_ringing);
        assert!(r.fx.calls.is_empty());
    }

    #[test]
    fn wake_in_idle_starts_a_dialog_with_the_phrase() {
        let mut r = Rig::new(5);
        assert!(r.wake("Алиса"));
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.runs_started(), vec!["Алиса"]);
    }

    #[test]
    fn wake_while_listening_or_processing_is_ignored() {
        let mut r = Rig::new(5);
        assert!(r.wake("Алиса"));
        r.clear();
        assert!(!r.wake("Алиса"));
        assert!(r.fx.calls.is_empty());
        r.ev(Va::RunStart, &[]);
        r.ev(Va::SttVadEnd, &[]);
        assert_eq!(r.phase(), Phase::Processing);
        r.clear();
        assert!(!r.wake("Алиса"));
        assert!(r.fx.calls.is_empty());
        assert_eq!(r.phase(), Phase::Processing);
    }

    #[test]
    fn wake_while_speaking_cuts_the_answer() {
        let (mut r, _) = Rig::speaking(5, true);
        r.clear();
        assert!(r.wake("Алиса"));
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert_eq!(r.fx.runs_started(), vec!["Алиса"]);
    }

    #[test]
    fn wake_while_ringing_only_stops_the_ring() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        assert!(!r.wake("Алиса"));
        assert!(!r.d.timer_ringing);
        assert!(r.fx.runs_started().is_empty());
    }

    #[test]
    fn stopping_the_ring_by_wake_word_clears_the_ring_state() {
        let (mut r, _) = Rig::ringing();
        assert!(!r.wake("Алиса"));
        assert_eq!(r.fx.shows, [Ui::TimerRing, Ui::Idle]);
    }

    #[test]
    fn a_wake_word_claims_only_when_it_may_start_a_dialog() {
        let mut r = Rig::new(5);
        assert_eq!(
            r.d.wake_arbitration(&r.fx),
            WakeArbitration::Dialog { busy: false }
        );
        r.fx.subscribed = false;
        assert_eq!(
            r.d.wake_arbitration(&r.fx),
            WakeArbitration::NoClaim,
            "without the voice pipeline the word cannot start a dialog"
        );
        r.fx.subscribed = true;
        r.d.set_arbitrating(true);
        assert_eq!(
            r.d.wake_arbitration(&r.fx),
            WakeArbitration::NoClaim,
            "a claim already awaits its decision"
        );
        r.d.set_arbitrating(false);
        assert!(r.start(""));
        assert_eq!(r.d.wake_arbitration(&r.fx), WakeArbitration::NoClaim);
        let mut r = Rig::new(5);
        let _ann = r.announce(true);
        assert_eq!(
            r.d.wake_arbitration(&r.fx),
            WakeArbitration::Dialog { busy: true }
        );
        let (r, _) = Rig::ringing();
        assert_eq!(r.d.wake_arbitration(&r.fx), WakeArbitration::StopRing);
        let (mut r, _) = Rig::speaking(5, true);
        assert_eq!(
            r.d.wake_arbitration(&r.fx),
            WakeArbitration::Dialog { busy: true }
        );
        r.d.set_mic_enabled(false, &mut r.fx);
        assert_eq!(r.d.wake_arbitration(&r.fx), WakeArbitration::NoClaim);
    }

    #[test]
    fn wake_stops_a_ring_that_started_during_the_dialog() {
        let mut r = Rig::loud();
        r.run_started();
        r.ha_timer(HaTimerEvent::Finished);
        assert!(r.d.timer_ringing);
        r.clear();
        assert!(!r.wake("Алиса"));
        assert!(!r.d.timer_ringing);
        assert_eq!(r.phase(), Phase::Listening);
        assert!(r.fx.runs_started().is_empty());
    }

    #[test]
    fn wake_with_the_mic_off_does_nothing() {
        let mut r = Rig::new(5);
        r.d.set_mic_enabled(false, &mut r.fx);
        r.clear();
        assert!(!r.wake("Алиса"));
        assert!(r.fx.calls.is_empty());
    }

    #[test]
    fn the_ring_follows_a_dialog() {
        let (mut r, tts) = Rig::speaking(5, false);
        assert_eq!(
            r.fx.shows,
            [Ui::Listening, Ui::Thinking, Ui::Speaking],
            "no repeats while a phase lasts"
        );
        r.done(tts, true);
        assert_eq!(r.fx.shows.last(), Some(&Ui::Idle));
    }

    #[test]
    fn a_follow_up_turn_listens_again_and_ends_quietly() {
        let mut r = Rig::followup_turn();
        assert_eq!(r.fx.shows.last(), Some(&Ui::Listening));
        r.clear();
        r.ev(Va::Error, &[("code", "stt-no-text-recognized")]);
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.fx.shows, [Ui::Thinking, Ui::Idle]);
    }

    #[test]
    fn a_pipeline_error_holds_the_ring_until_the_dialog_ends() {
        let mut r = Rig::listening(5);
        r.clear();
        r.ev(Va::Error, &[("code", "stt-provider-unsupported")]);
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.fx.shows, [Ui::Error, Ui::Idle]);
    }

    #[test]
    fn no_text_outside_a_follow_up_is_an_error_without_a_sound() {
        let mut r = Rig::loud();
        assert!(r.start(""));
        r.ev(Va::RunStart, &[("url", URL)]);
        r.clear();
        r.ev(Va::Error, &[("code", "stt-no-text-recognized")]);
        assert_eq!(r.fx.shows, [Ui::Error]);
        assert!(r.fx.plays().is_empty());
    }

    #[test]
    fn a_duplicate_wake_is_not_an_error() {
        let mut r = Rig::listening(5);
        r.clear();
        r.ev(Va::Error, &[("code", "duplicate_wake_up_detected")]);
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.fx.shows, [Ui::Thinking, Ui::Idle]);
    }

    #[test]
    fn a_start_without_ha_shows_an_error_but_not_with_the_mic_off() {
        let mut r = Rig::new(5);
        r.fx.subscribed = false;
        assert!(!r.start(""));
        assert_eq!(r.fx.shows, [Ui::Error]);
        r.clear();
        r.button();
        assert_eq!(r.fx.shows, [Ui::Error]);

        let mut r = Rig::new(5);
        r.fx.subscribed = false;
        r.d.set_mic_enabled(false, &mut r.fx);
        assert!(!r.start(""));
        assert!(r.fx.shows.is_empty());
    }

    #[test]
    fn failed_runs_and_the_watchdog_show_an_error() {
        let mut r = Rig::listening(5);
        r.clear();
        r.d.on_start_failed(r.fx.runs, &mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Error, Ui::Idle]);

        let mut r = Rig::listening(5);
        r.clear();
        r.d.on_audio_overflow(r.fx.runs, &mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Error, Ui::Idle]);

        let mut r = Rig::processing();
        r.clear();
        r.timer(Timer::Watchdog);
        assert_eq!(r.fx.shows, [Ui::Error, Ui::Idle]);
    }

    #[test]
    fn a_new_dialog_replaces_the_error() {
        let mut r = Rig::new(5);
        r.fx.subscribed = false;
        r.start("");
        r.fx.subscribed = true;
        r.clear();
        assert!(r.start(""));
        assert_eq!(r.fx.shows, [Ui::Listening]);
    }

    #[test]
    fn announcements_and_the_timer_ring_show_on_the_ring() {
        let mut r = Rig::new(5);
        r.d.on_announce(vec!["a".into()], false, &mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Speaking]);
        let id = r.fx.last_play();
        r.done(id, true);
        assert_eq!(r.fx.shows, [Ui::Speaking, Ui::Idle]);

        let (mut r, _) = Rig::ringing();
        assert_eq!(r.fx.shows, [Ui::TimerRing]);
        r.button();
        assert_eq!(r.fx.shows, [Ui::TimerRing, Ui::Idle]);
    }

    #[test]
    fn the_timer_ring_replaces_an_error() {
        let mut r = Rig::loud();
        r.fx.subscribed = false;
        r.start("");
        r.clear();
        r.ha_timer(HaTimerEvent::Finished);
        assert_eq!(r.fx.shows, [Ui::TimerRing]);
    }

    #[test]
    fn the_real_state_returns_after_an_error_without_ha() {
        let mut r = Rig::new(5);
        r.d.on_media_announce("a".into(), &mut r.fx);
        r.fx.subscribed = false;
        r.clear();
        assert!(!r.wake("Алиса"));
        assert_eq!(r.fx.shows, [Ui::Error]);
        assert_eq!(r.fx.armed(Timer::ErrorShown), Some(NOT_SUBSCRIBED_ERROR_MS));
        r.timer(Timer::ErrorShown);
        assert_eq!(r.fx.shows, [Ui::Error, Ui::Speaking]);
    }

    #[test]
    fn ending_a_dialog_any_way_shows_idle() {
        let mut r = Rig::listening(5);
        r.clear();
        r.d.set_mic_enabled(false, &mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Idle], "mic off while listening");

        let mut r = Rig::listening(5);
        r.clear();
        r.d.on_link_lost(&mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Idle], "link lost");

        let mut r = Rig::followup_turn();
        r.clear();
        r.timer(Timer::FollowupWait);
        assert_eq!(r.fx.shows, [Ui::Idle], "nothing said in the follow-up");

        let mut r = Rig::followup_turn();
        r.clear();
        r.d.set_followup_duration(0, &mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Idle], "follow-up turned off");
    }

    #[test]
    fn the_ring_timeout_ends_the_ring_state() {
        let (mut r, ring) = Rig::ringing();
        r.clear();
        r.timer(Timer::RingTimeout);
        r.done(ring, true);
        r.timer(Timer::RingTick);
        assert_eq!(r.fx.shows, [Ui::Idle]);
    }

    #[test]
    fn an_announcement_after_an_error_is_shown() {
        let mut r = Rig::new(5);
        r.fx.subscribed = false;
        r.start("");
        r.clear();
        r.d.on_media_announce("a".into(), &mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Speaking]);
    }

    #[test]
    fn an_error_is_remembered_as_shown() {
        let mut r = Rig::listening(5);
        r.ev(Va::Error, &[("code", "stt-provider-unsupported")]);
        r.ev(Va::RunEnd, &[]);
        r.clear();
        assert!(r.start(""));
        assert_eq!(r.fx.shows, [Ui::Listening]);
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::Error, &[("code", "stt-provider-unsupported")]);
        r.clear();
        r.d.on_link_lost(&mut r.fx);
        assert_eq!(r.fx.shows, [Ui::Idle], "Error was shown, so Idle follows");
    }

    const WORDS: [VoiceCommand; 7] = [
        VoiceCommand::Stop,
        VoiceCommand::Pause,
        VoiceCommand::Resume,
        VoiceCommand::Louder,
        VoiceCommand::Quieter,
        VoiceCommand::Next,
        VoiceCommand::Prev,
    ];

    fn action(c: VoiceCommand, click: bool) -> MusicAction {
        match c {
            VoiceCommand::Stop | VoiceCommand::Pause => MusicAction::Pause,
            VoiceCommand::Resume => MusicAction::Resume,
            VoiceCommand::Louder => MusicAction::Volume { up: true, click },
            VoiceCommand::Quieter => MusicAction::Volume { up: false, click },
            VoiceCommand::Next => MusicAction::Next,
            VoiceCommand::Prev => MusicAction::Prev,
            VoiceCommand::Like | VoiceCommand::Dislike => {
                unreachable!("the ratings fire events, not music actions")
            }
        }
    }

    impl Rig {
        fn woken() -> Self {
            let mut r = Self::loud();
            assert!(r.wake("Алиса"));
            r.ev(Va::RunStart, &[("url", URL)]);
            r
        }
    }

    #[test]
    fn command_window_opens_at_every_run_start_until_its_timer() {
        let mut r = Rig::new(5);
        assert!(!r.d.after_wake());
        r.timer(Timer::CommandWindow);
        assert!(r.fx.calls.is_empty());
        r.run_started();
        assert_eq!(
            r.fx.armed(Timer::CommandWindow),
            Some(COMMAND_AFTER_WAKE_MS)
        );
        assert!(r.d.after_wake());
        r.ev(Va::SttEnd, &[]);
        assert_eq!(r.phase(), Phase::Processing);
        assert!(r.d.after_wake());
        r.timer(Timer::CommandWindow);
        assert!(!r.d.after_wake());
        assert_eq!(r.phase(), Phase::Processing);

        let (mut r, tts) = Rig::speaking(5, true);
        assert!(r.d.command_window);
        assert!(!r.d.after_wake(), "speaking");
        r.timer(Timer::CommandWindow);
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Listening);
        assert!(r.d.after_wake(), "follow-up turn");
        r.button();
        assert!(r.d.command_window);
        assert!(!r.d.after_wake(), "idle");

        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.done(ann, true);
        assert_eq!(
            r.fx.armed(Timer::CommandWindow),
            Some(COMMAND_AFTER_WAKE_MS)
        );
        assert!(r.d.after_wake(), "start_conversation");
    }

    #[test]
    fn idle_without_own_music_takes_only_stop() {
        for c in WORDS {
            let mut r = Rig::new(5);
            if c == VoiceCommand::Stop {
                assert_eq!(r.cmd(c, false), CommandOutcome::Done);
                assert_eq!(r.fx.calls, [Call::Music(MusicAction::Pause)]);
            } else {
                assert_eq!(r.cmd(c, false), CommandOutcome::NotForThisStation, "{c:?}");
                assert!(r.fx.calls.is_empty(), "{c:?}");
            }
            assert_eq!(r.phase(), Phase::Idle);
        }
    }

    #[test]
    fn idle_with_own_music_acts_on_every_word_with_a_click() {
        for c in WORDS {
            let mut r = Rig::new(5);
            assert_eq!(r.cmd(c, true), CommandOutcome::Done, "{c:?}");
            assert_eq!(r.fx.calls, [Call::Music(action(c, true))], "{c:?}");
            assert!(r.fx.shows.is_empty());
        }
    }

    #[test]
    fn a_word_within_the_window_ends_the_run_first_and_acts_as_in_idle() {
        for processing in [false, true] {
            for c in WORDS {
                let mut r = Rig::woken();
                if processing {
                    r.ev(Va::SttEnd, &[]);
                }
                r.clear();
                if c == VoiceCommand::Resume {
                    // pulsar v0.9.0: «играй» after the wake word stays part of Assist's request.
                    assert_eq!(r.cmd(c, true), CommandOutcome::ToAssist, "{c:?}");
                    assert!(r.fx.calls.is_empty(), "{c:?}");
                    assert!(r.d.after_wake(), "{c:?}: the run goes on");
                    continue;
                }
                assert_eq!(r.cmd(c, false), CommandOutcome::AfterWake, "{c:?}");
                r.assert_ended();
                assert_eq!(r.fx.stops(), 1);
                assert!(r.fx.plays().is_empty(), "no cancel earcon");
                let music = Call::Music(action(c, true));
                assert_eq!(r.fx.count(&music), 1, "{c:?}");
                assert!(r.fx.index(&Call::StopRun) < r.fx.index(&music));
                assert!(r.fx.index(&Call::Duck(false)) < r.fx.index(&music));
                assert_eq!(r.fx.shows, [Ui::Idle]);
            }
        }
    }

    #[test]
    fn past_the_window_only_stop_counts_and_cancels_the_dialog() {
        for processing in [false, true] {
            for c in WORDS {
                let mut r = Rig::loud();
                r.run_started();
                if processing {
                    r.ev(Va::SttEnd, &[]);
                }
                r.timer(Timer::CommandWindow);
                let phase = r.phase();
                r.clear();
                if c != VoiceCommand::Stop {
                    assert_eq!(r.cmd(c, true), CommandOutcome::PartOfRequest, "{c:?}");
                    assert!(r.fx.calls.is_empty(), "{c:?}");
                    assert_eq!(r.phase(), phase);
                    continue;
                }
                assert_eq!(r.cmd(c, true), CommandOutcome::InDialog);
                assert_eq!(r.phase(), Phase::Idle);
                assert_eq!(r.fx.stops(), 1);
                assert_eq!(r.fx.plays(), vec![sound(CANCEL)]);
                assert!(r.fx.music().is_empty());
                assert_eq!(r.fx.duck(), Some(true));
                let earcon = r.fx.last_play();
                r.done(earcon, true);
                assert_eq!(r.fx.duck(), Some(false));
            }
        }
    }

    #[test]
    fn stop_past_the_window_only_stops_a_ring() {
        let mut r = Rig::loud();
        r.run_started();
        r.timer(Timer::CommandWindow);
        r.ha_timer(HaTimerEvent::Finished);
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::InDialog);
        assert!(!r.d.timer_ringing);
        assert_eq!(r.phase(), Phase::Listening);
        assert_eq!(r.fx.stops(), 0);
        assert!(r.fx.plays().is_empty());
        assert!(r.fx.music().is_empty());
        assert_eq!(r.fx.duck(), Some(true));
    }

    #[test]
    fn stop_cuts_the_answer_and_leaves_the_music() {
        let (mut r, tts) = Rig::speaking(5, true);
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::Done);
        r.assert_ended();
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert_eq!(r.fx.stops(), 1);
        assert_eq!(r.fx.answers(), vec![false]);
        assert!(r.fx.music().is_empty());
        r.done(tts, false);
        assert!(r.fx.runs_started().is_empty());
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn while_speaking_volume_words_act_without_a_click() {
        for owns_music in [false, true] {
            for c in [VoiceCommand::Louder, VoiceCommand::Quieter] {
                let (mut r, _) = Rig::speaking(5, false);
                r.clear();
                assert_eq!(r.cmd(c, owns_music), CommandOutcome::Done);
                assert_eq!(r.fx.calls, [Call::Music(action(c, false))]);
                assert_eq!(r.phase(), Phase::Speaking);
            }
        }
    }

    #[test]
    fn while_speaking_transport_words_need_own_music_and_leave_the_answer_playing() {
        for c in [
            VoiceCommand::Pause,
            VoiceCommand::Resume,
            VoiceCommand::Next,
            VoiceCommand::Prev,
        ] {
            let (mut r, _) = Rig::speaking(5, false);
            r.clear();
            assert_eq!(r.cmd(c, false), CommandOutcome::NotForThisStation);
            assert!(r.fx.calls.is_empty(), "{c:?}");
            assert_eq!(r.cmd(c, true), CommandOutcome::Done);
            assert_eq!(r.fx.calls, [Call::Music(action(c, false))], "{c:?}");
            assert_eq!(r.phase(), Phase::Speaking);
        }
    }

    #[test]
    fn stop_cuts_an_announcement_and_leaves_the_music() {
        let mut r = Rig::new(5);
        let ann = r.announce(true);
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::Done);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert!(!r.d.announcing);
        assert_eq!(r.fx.shown_announcing(), Some(false));
        assert_eq!(r.fx.duck(), Some(false));
        assert!(r.fx.music().is_empty());
        assert_eq!(r.fx.shows, [Ui::Idle]);
        r.done(ann, false);
        assert_eq!(r.fx.acks(), vec![false]);
        assert!(r.fx.runs_started().is_empty());
    }

    #[test]
    fn during_an_announcement_volume_words_do_not_click_and_transport_needs_own_music() {
        let mut r = Rig::new(5);
        r.announce(false);
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Louder, false), CommandOutcome::Done);
        assert_eq!(
            r.fx.calls,
            [Call::Music(action(VoiceCommand::Louder, false))]
        );
        r.clear();
        assert_eq!(
            r.cmd(VoiceCommand::Next, false),
            CommandOutcome::NotForThisStation
        );
        assert!(r.fx.calls.is_empty());
        assert_eq!(r.cmd(VoiceCommand::Next, true), CommandOutcome::Done);
        assert_eq!(r.fx.calls, [Call::Music(MusicAction::Next)]);
        assert!(r.d.announcing);
    }

    #[test]
    fn stop_ends_the_ring_and_leaves_the_music() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::Done);
        assert!(!r.d.timer_ringing);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert_eq!(r.fx.duck(), Some(false));
        assert!(r.fx.music().is_empty());
        assert_eq!(r.fx.shows, [Ui::Idle]);
    }

    #[test]
    fn while_ringing_volume_words_do_not_click_and_transport_needs_own_music() {
        let (mut r, _) = Rig::ringing();
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Quieter, false), CommandOutcome::Done);
        assert_eq!(
            r.fx.calls,
            [Call::Music(action(VoiceCommand::Quieter, false))]
        );
        r.clear();
        assert_eq!(
            r.cmd(VoiceCommand::Pause, false),
            CommandOutcome::NotForThisStation
        );
        assert!(r.fx.calls.is_empty());
        assert!(r.d.timer_ringing);
    }

    #[test]
    fn wake_word_and_stop_over_an_answer_cut_it_and_pause_the_music() {
        let (mut r, _) = Rig::speaking(5, false);
        assert!(r.wake("Алиса"));
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::AfterWake);
        r.assert_ended();
        assert_eq!(r.fx.music(), [MusicAction::Pause]);
    }

    #[test]
    fn commands_are_ignored_with_the_mic_off() {
        for c in WORDS {
            let mut r = Rig::woken();
            r.d.set_mic_enabled(false, &mut r.fx);
            r.clear();
            assert_eq!(r.cmd(c, true), CommandOutcome::MicOff);
            assert!(r.fx.calls.is_empty(), "{c:?}");
        }
    }

    #[test]
    fn volume_click_needs_idle_or_processing_and_a_free_announce_channel() {
        let mut r = Rig::loud();
        assert!(r.d.volume_click_allowed());
        r.run_started();
        assert!(!r.d.volume_click_allowed(), "listening");
        r.ev(Va::SttEnd, &[]);
        assert!(r.d.volume_click_allowed(), "processing");
        r.ev(Va::TtsEnd, &[]);
        assert!(!r.d.volume_click_allowed(), "speaking");
        r.button();
        assert!(r.d.volume_click_allowed());
        r.announce(false);
        assert!(!r.d.volume_click_allowed(), "announcing");
        r.button();
        assert!(r.d.volume_click_allowed());
        r.ha_timer(HaTimerEvent::Finished);
        assert!(!r.d.volume_click_allowed(), "ringing");
        r.button();
        assert!(r.d.volume_click_allowed());
        r.run_started();
        r.button();
        let earcon = r.fx.last_play();
        assert!(!r.d.volume_click_allowed(), "closing earcon");
        r.done(earcon, true);
        assert!(r.d.volume_click_allowed());
    }

    #[test]
    fn stt_stop_after_the_wake_word_ends_the_run_and_pauses_the_music() {
        for processing in [false, true] {
            let mut r = Rig::woken();
            r.timer(Timer::CommandWindow);
            if processing {
                r.ev(Va::SttVadEnd, &[]);
            }
            r.clear();
            r.stt("Алиса, стоп!");
            r.assert_ended();
            assert_eq!(r.fx.stops(), 1);
            assert!(r.fx.plays().is_empty());
            assert_eq!(r.fx.music(), [MusicAction::Pause]);
            assert_eq!(r.fx.shows.last(), Some(&Ui::Idle));
        }
    }

    #[test]
    fn stt_stop_after_the_wake_word_stops_a_ring_instead_of_the_music() {
        let mut r = Rig::woken();
        r.ha_timer(HaTimerEvent::Finished);
        r.clear();
        r.stt("стоп");
        r.assert_ended();
        assert!(!r.d.timer_ringing);
        assert_eq!(r.fx.stops(), 1);
        assert!(r.fx.music().is_empty());
        assert!(r.fx.plays().is_empty());
    }

    #[test]
    fn stt_stop_leaves_the_music_once_the_dialog_stopped_a_ring() {
        for by_wake in [true, false] {
            let mut r = Rig::woken();
            r.ha_timer(HaTimerEvent::Finished);
            if by_wake {
                assert!(!r.wake("Алиса"));
            } else {
                r.timer(Timer::CommandWindow);
                assert_eq!(r.cmd(VoiceCommand::Stop, false), CommandOutcome::InDialog);
            }
            assert!(!r.d.timer_ringing);
            assert_eq!(r.phase(), Phase::Listening);
            r.clear();
            r.stt("хватит");
            r.assert_ended();
            assert_eq!(r.fx.stops(), 1);
            assert!(r.fx.music().is_empty(), "by_wake {by_wake}");
        }
    }

    #[test]
    fn stt_stop_in_a_dialog_without_the_wake_word_cancels_it() {
        for ring in [false, true] {
            let mut r = Rig::loud();
            r.button();
            r.ev(Va::RunStart, &[("url", URL)]);
            if ring {
                r.ha_timer(HaTimerEvent::Finished);
            }
            r.clear();
            r.stt("стоп-стоп");
            assert!(!r.d.timer_ringing);
            assert_eq!(r.phase(), Phase::Idle);
            assert_eq!(r.fx.stops(), 1);
            assert_eq!(r.fx.plays(), vec![sound(CANCEL)], "ring {ring}");
            assert!(r.fx.music().is_empty());
            assert_eq!(r.fx.duck(), Some(true));
        }

        let mut r = Rig::woken();
        r.timer(Timer::CommandWindow);
        let tts = r.answer(true, true);
        r.done(tts, true);
        r.ev(Va::RunStart, &[("url", URL)]);
        r.clear();
        r.stt("стоп");
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(r.fx.plays(), vec![sound(CANCEL)], "follow-up turn");
        assert!(r.fx.music().is_empty());
    }

    #[test]
    fn stt_text_beyond_stop_words_stays_a_request() {
        for (ev, text) in [
            (Va::SttEnd, "стоп музыку"),
            (Va::SttEnd, "хватит ли времени"),
            (Va::SttVadEnd, "стоп"),
        ] {
            let mut r = Rig::woken();
            r.clear();
            r.ev(ev, &[("text", text)]);
            assert_eq!(r.phase(), Phase::Processing, "{text}");
            assert_eq!(r.fx.stops(), 0);
            assert!(r.fx.music().is_empty());
        }
    }

    fn level(volume: f32, click: bool) -> MusicAction {
        MusicAction::Level { volume, click }
    }

    impl Rig {
        fn assert_volume_set_silently(&self, music: MusicAction) {
            self.assert_ended();
            assert_eq!(self.fx.stops(), 1);
            assert!(self.fx.plays().is_empty(), "no cancel earcon");
            assert_eq!(self.fx.music(), [music]);
            let music = Call::Music(music);
            assert!(self.fx.index(&Call::StopRun) < self.fx.index(&music));
            assert!(self.fx.index(&Call::Duck(false)) < self.fx.index(&music));
            assert_eq!(self.fx.shows.last(), Some(&Ui::Idle));
        }
    }

    #[test]
    fn stt_volume_after_the_wake_word_ends_the_run_silently_and_sets_the_level() {
        for (window, processing) in [(true, false), (false, false), (false, true)] {
            let mut r = Rig::woken();
            if !window {
                r.timer(Timer::CommandWindow);
            }
            if processing {
                r.ev(Va::SttVadEnd, &[]);
            }
            r.clear();
            r.stt("Алиса, громкость 5.");
            r.assert_volume_set_silently(level(0.5, true));
        }
    }

    #[test]
    fn stt_volume_ends_any_dialog_silently() {
        let mut r = Rig::loud();
        r.button();
        r.ev(Va::RunStart, &[("url", URL)]);
        r.timer(Timer::CommandWindow);
        r.clear();
        r.stt("громкость 3");
        r.assert_volume_set_silently(level(0.3, true));

        let mut r = Rig::woken();
        let tts = r.answer(true, true);
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Listening);
        r.ev(Va::RunStart, &[("url", URL)]);
        r.clear();
        r.stt("Поставь громкость на 7");
        r.assert_volume_set_silently(level(0.7, true));

        let mut r = Rig::loud();
        let ann = r.announce(true);
        r.done(ann, true);
        r.ev(Va::RunStart, &[("url", URL)]);
        r.clear();
        r.stt("громкость пять");
        r.assert_volume_set_silently(level(0.5, true));
    }

    #[test]
    fn stt_volume_leaves_a_ringing_timer_and_does_not_click_over_it() {
        let mut r = Rig::woken();
        r.ha_timer(HaTimerEvent::Finished);
        r.clear();
        r.stt("громкость два");
        assert!(r.d.timer_ringing);
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(r.fx.stops(), 1);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 0);
        assert!(r.fx.plays().is_empty());
        assert_eq!(r.fx.music(), [level(0.2, false)]);
        assert_eq!(r.fx.duck(), Some(true));
        assert_eq!(r.d.ui(), Ui::TimerRing);
    }

    #[test]
    fn stt_text_beyond_a_volume_phrase_stays_a_request() {
        for (ev, text) in [
            (Va::SttEnd, "какая громкость сейчас"),
            (Va::SttEnd, "громкость пять и выключи свет"),
            (Va::SttEnd, "громкость 150"),
            (Va::SttEnd, "громкость"),
            (Va::SttVadEnd, "громкость 5"),
        ] {
            let mut r = Rig::woken();
            r.clear();
            r.ev(ev, &[("text", text)]);
            assert_eq!(r.phase(), Phase::Processing, "{text}");
            assert_eq!(r.fx.stops(), 0, "{text}");
            assert!(r.fx.music().is_empty(), "{text}");
        }
    }

    #[test]
    fn stt_volume_is_ignored_with_the_mic_off() {
        let mut r = Rig::woken();
        r.ev(Va::SttVadEnd, &[]);
        r.d.set_mic_enabled(false, &mut r.fx);
        r.clear();
        r.stt("громкость 5");
        assert_eq!(r.phase(), Phase::Processing, "stays an HA request");
        assert_eq!(r.fx.stops(), 0);
        assert!(r.fx.music().is_empty());

        let mut r = Rig::woken();
        r.d.set_mic_enabled(false, &mut r.fx);
        assert_eq!(r.phase(), Phase::Idle);
        r.clear();
        r.stt("громкость 5");
        assert!(r.fx.calls.is_empty(), "the run ended with the mic");
    }

    impl Rig {
        /// A request whose answer carries the given «speech» text; the answer plays.
        fn say(&mut self, speech: &str, continue_conversation: bool) -> PlayId {
            self.ev(Va::RunStart, &[("url", URL)]);
            self.ev(Va::SttStart, &[]);
            self.ev(Va::SttVadStart, &[]);
            self.ev(Va::SttVadEnd, &[]);
            self.ev(Va::SttEnd, &[]);
            self.ev(Va::IntentStart, &[]);
            let cont = if continue_conversation { "1" } else { "0" };
            self.ev(
                Va::IntentEnd,
                &[("continue_conversation", cont), ("speech", speech)],
            );
            self.ev(Va::TtsStart, &[("text", speech)]);
            self.ev(Va::TtsEnd, &[]);
            assert_eq!(self.phase(), Phase::Speaking);
            self.fx.last_play()
        }

        /// A follow-up turn, with the numbers of the answer that just ended on screen.
        fn followup_with_numbers() -> Self {
            let mut r = Self::new(5);
            r.d.set_spoken_numbers(true, false, &mut r.fx);
            assert!(r.start(""));
            let tts = r.say("Сейчас 21 градус, завтра 25", true);
            r.playing();
            r.clock(tts, 2_000);
            r.at(tts, 311);
            r.done(tts, true);
            assert_eq!(r.phase(), Phase::Listening);
            assert_eq!(r.fx.numbers(), ["21°C"]);
            r.ev(Va::RunStart, &[("url", URL)]);
            r
        }
    }

    #[test]
    fn a_disabled_speech_numbers_switch_leaves_the_answer_text_alone() {
        let mut r = Rig::new(5);
        assert!(r.start(""));
        let tts = r.say("Сейчас 21 градус, завтра 25", false);
        r.timer(Timer::SpeechNumber);
        assert!(r.fx.numbers().is_empty());
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        r.done(tts, true);
    }

    #[test]
    fn a_number_waits_for_the_speech_to_reach_it() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("Сейчас 21 градус, завтра 25", false);
        assert!(r.fx.numbers().is_empty(), "nothing before the clock");
        r.playing();
        assert_eq!(r.fx.armed(Timer::SpeechClock), Some(1000));
        r.clock(tts, 10_000);
        assert_eq!(
            r.fx.armed(Timer::SpeechClock),
            None,
            "the length came in time"
        );
        r.at(tts, 1000);
        assert!(r.fx.numbers().is_empty());
        r.at(tts, 1600);
        assert_eq!(r.fx.numbers(), ["21°C"]);
        r.at(tts, 4600);
        assert_eq!(r.fx.numbers(), ["21°C", ""]);
        r.at(tts, 7800);
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
        // The track ends at 10 s with «25» inside its hold: 800 ms remain, by wall time.
        r.done(tts, true);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(800));
    }

    #[test]
    fn numbers_only_count_for_their_own_play() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("21", false);
        r.playing();
        r.clock(PlayId(99), 10_000);
        r.at(PlayId(99), 9000);
        assert!(r.fx.numbers().is_empty(), "another play's clock is ignored");
        r.clock(tts, 10_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["21"]);
    }

    #[test]
    fn the_legacy_clock_of_the_dialog() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("5 6", false);
        r.playing();
        r.grace();
        assert_eq!(r.fx.numbers(), ["5"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(3000));
        // Positions may flow on the fallback clock too (a streaming answer, no length): a
        // report without a change must not push the deadline ahead of every poll.
        r.at(tts, 250);
        r.at(tts, 2500);
        assert_eq!(r.fx.numbers(), ["5"]);
        assert_eq!(r.fx.arm_count(Timer::SpeechNumber), 1);
        r.wall();
        assert_eq!(r.fx.numbers(), ["5", ""]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(0));
        r.wall();
        assert_eq!(r.fx.numbers(), ["5", "", "6"]);
    }

    #[test]
    fn a_stray_tick_or_the_tracks_end_does_not_postpone_a_fallback_number() {
        // On the fallback clock the position only moves when the numbers timer fires, so a call
        // that changes nothing must leave that timer as it is: arming it anew would count the
        // time already waited once more.
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("5 6", false);
        r.playing();
        r.grace();
        assert_eq!(r.fx.numbers(), ["5"]);
        assert_eq!(r.fx.arm_count(Timer::SpeechNumber), 1);
        r.grace();
        assert_eq!(r.fx.numbers(), ["5"], "a stray grace tick changes nothing");
        r.done(tts, true);
        assert_eq!(r.fx.numbers(), ["5"], "its hold has not run");
        assert_eq!(
            r.fx.arm_count(Timer::SpeechNumber),
            1,
            "the armed tick stands"
        );
        r.wall();
        assert_eq!(r.fx.numbers(), ["5", ""]);
        r.wall();
        assert_eq!(r.fx.numbers(), ["5", "", "6"]);
    }

    #[test]
    fn a_short_answer_never_meets_the_fallback_clock() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("21", false);
        r.playing();
        r.grace();
        assert_eq!(r.fx.numbers(), ["21"]);
        r.done(tts, true);
        assert_eq!(r.fx.armed(Timer::SpeechClock), None);
        r.grace();
        assert_eq!(r.fx.numbers(), ["21"], "the clock is dead after the answer");
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(3000));
    }

    #[test]
    fn a_number_leaves_by_its_deadline_and_a_cancel_drops_it_at_once() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        r.say("21", false);
        r.playing();
        r.grace();
        r.wall();
        assert_eq!(r.fx.numbers(), ["21", ""], "the deadline rolls it out");
        assert!(!r.fx.gone());
        assert!(r.start(""));
        r.say("5", false);
        r.playing();
        r.grace();
        r.button();
        assert!(r.fx.gone(), "a cancel takes it off at once");
    }

    #[test]
    fn the_previous_number_leaves_as_the_new_answer_plays() {
        let mut r = Rig::followup_with_numbers();
        let tts = r.say("Хорошо", false);
        r.playing();
        r.clock(tts, 4_000);
        assert_eq!(r.fx.numbers(), ["21°C"]);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["21°C", ""]);
        r.done(tts, true);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        assert_eq!(r.phase(), Phase::Idle);
    }

    #[test]
    fn the_previous_number_leaves_and_the_new_one_waits_for_its_moment() {
        let mut r = Rig::followup_with_numbers();
        let tts = r.say("Сейчас 21 градус, завтра 25", false);
        r.playing();
        r.clock(tts, 10_000);
        r.at(tts, 0);
        assert_eq!(
            r.fx.numbers(),
            ["21°C", ""],
            "the old number leaves at once"
        );
        r.at(tts, 1600);
        assert_eq!(r.fx.numbers(), ["21°C", "", "21°C"]);
        r.done(tts, true);
    }

    #[test]
    fn a_late_text_waits_for_the_length_once_more() {
        // A stream's text comes after its playback began and the clock was given up: the
        // length may still be measured, so the fallback waits another grace.
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::TtsEnd, &[]);
        let tts = r.fx.last_play();
        r.playing();
        r.grace();
        assert!(r.fx.numbers().is_empty(), "nothing to show yet");
        r.ev(Va::TtsStart, &[("text", "Сейчас 21 градус")]);
        assert!(r.fx.numbers().is_empty(), "the length may still come");
        assert_eq!(r.fx.armed(Timer::SpeechClock), Some(1000));
        r.grace();
        assert_eq!(r.fx.numbers(), ["21°C"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(3000));
        r.done(tts, true);
    }

    #[test]
    fn a_length_measured_after_the_text_returns_the_numbers_to_the_speech() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::IntentProgress, &[("tts_start_streaming", "1")]);
        let tts = r.fx.last_play();
        r.playing();
        r.grace();
        assert!(r.fx.numbers().is_empty(), "nothing to show yet");
        r.ev(Va::TtsStart, &[("text", "Сейчас 21 градус, завтра 25")]);
        assert!(r.fx.numbers().is_empty(), "the length may still come");
        assert_eq!(r.fx.armed(Timer::SpeechClock), Some(1000));
        // The helper measured the stream: the queue is back on the player's clock.
        r.at(tts, 500);
        r.clock(tts, 10_000);
        assert_eq!(r.fx.armed(Timer::SpeechClock), None);
        r.at(tts, 1000);
        assert!(r.fx.numbers().is_empty());
        r.at(tts, 1600);
        assert_eq!(r.fx.numbers(), ["21°C"]);
        r.at(tts, 4600);
        assert_eq!(r.fx.numbers(), ["21°C", ""]);
        r.at(tts, 7800);
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
        r.done(tts, true);
    }

    #[test]
    fn an_interrupted_answers_clock_is_ignored() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let old = r.say("21", false);
        // A new dialog straight over the answer: the old play stays pending until its `done`.
        assert!(r.start(""));
        let tts = r.say("5", false);
        r.playing();
        assert_eq!(
            r.fx.armed(Timer::SpeechClock),
            Some(1000),
            "the new answer waits for its own length"
        );
        // The interrupted answer's clock arrives: nothing of it reaches the new one.
        r.clock(old, 9_000);
        r.at(old, 0);
        assert!(r.fx.numbers().is_empty());
        assert_eq!(r.fx.armed(Timer::SpeechClock), Some(1000));
        r.done(old, false);
        r.clock(tts, 3_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["5"]);
        r.done(tts, true);
    }

    #[test]
    fn the_numbers_of_an_answer_show_once_it_plays_and_step_every_hold() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("Сейчас 21 градус, завтра 25", false);
        // Playback began: the first number waits for the track's clock.
        assert!(r.fx.numbers().is_empty());
        r.playing();
        r.clock(tts, 10_000);
        r.at(tts, 1600);
        assert_eq!(r.fx.numbers(), ["21°C"]);
        r.at(tts, 4600);
        assert_eq!(r.fx.numbers(), ["21°C", ""]);
        r.at(tts, 7800);
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
        // A timer that fires after the cancel sends nothing.
        r.timer(Timer::SpeechNumber);
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        r.done(tts, true);
    }

    #[test]
    fn a_twelve_hour_clock_shows_the_time_without_the_leading_zero() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, true, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("Сейчас 9:05", false);
        r.playing();
        r.clock(tts, 10_000);
        r.at(tts, 2800);
        assert_eq!(r.fx.numbers(), ["9:05"]);
        r.done(tts, true);
    }

    #[test]
    fn a_new_dialog_and_a_cancel_clear_the_numbers_the_end_of_an_answer_keeps_them() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("21", false);
        r.playing();
        r.clock(tts, 1_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["21"]);
        // The answer ended: the number stays its hold out after the dialog.
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(r.fx.numbers(), ["21"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(2_000));
        // A new dialog takes it off at once.
        assert!(r.start(""));
        assert!(r.fx.gone());
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        // The button cuts the answer: the number goes with it.
        r.clear();
        let tts = r.say("5", false);
        r.playing();
        r.clock(tts, 1_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["5"]);
        r.button();
        assert!(r.fx.gone(), "a cancel takes the number off at once");
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        // An answer that did not finish drops it too.
        r.clear();
        assert!(r.start(""));
        let tts = r.say("5", false);
        r.playing();
        r.clock(tts, 1_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["5"]);
        r.done(tts, false);
        assert!(r.fx.gone(), "a failed answer drops the number too");
    }

    #[test]
    fn a_followup_turn_carries_the_queue_and_a_quiet_end_reads_it_on() {
        let mut r = Rig::followup_with_numbers();
        // The queue the answer left runs on by wall time.
        r.wall();
        assert_eq!(r.fx.numbers(), ["21°C", ""]);
        r.wall();
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
        // The turn ends without an answer: nothing is cleared, the timer goes on.
        r.timer(Timer::FollowupWait);
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(3_000));
    }

    #[test]
    fn a_run_ha_ends_without_an_answer_keeps_the_numbers_unless_an_error_was_shown() {
        let mut r = Rig::followup_with_numbers();
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.phase(), Phase::Idle);
        assert_eq!(r.fx.numbers(), ["21°C"], "kept: the queue was not reset");
        assert!(!r.fx.gone());

        let mut r = Rig::followup_with_numbers();
        r.ev(Va::Error, &[("code", "intent-not-known")]);
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.gone(), "an error takes the number off at once");
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
    }

    #[test]
    fn an_answer_text_that_never_plays_leaves_no_number_behind() {
        let mut r = Rig::followup_with_numbers();
        r.ev(Va::SttEnd, &[]);
        r.ev(
            Va::IntentEnd,
            &[
                ("continue_conversation", "0"),
                ("speech", "Хорошо, 5 минут"),
            ],
        );
        // Nothing plays yet: the old number stays; its stale timer goes with the reset.
        assert_eq!(r.fx.numbers(), ["21°C"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        // Nor is the answer's text under the other key.
        r.ev(Va::TtsStart, &[("text", "Хорошо, 5 минут")]);
        assert_eq!(r.fx.numbers(), ["21°C"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        r.ev(Va::RunEnd, &[]);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.gone());
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
    }

    #[test]
    fn the_text_under_tts_start_is_read_alone_too() {
        let mut r = Rig::processing();
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        r.ev(Va::TtsStart, &[("text", "Сейчас 21 градус")]);
        assert!(r.fx.numbers().is_empty(), "nothing plays yet");
        r.ev(Va::TtsEnd, &[]);
        assert!(
            r.fx.numbers().is_empty(),
            "the first number waits for the clock"
        );
        let tts = r.fx.last_play();
        r.playing();
        r.clock(tts, 10_000);
        r.at(tts, 3_000);
        assert_eq!(r.fx.numbers(), ["21°C"]);
    }

    #[test]
    fn a_streaming_answer_starts_the_queue_before_its_text_arrives() {
        let mut r = Rig::processing();
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        // HA streams the answer: playback begins before the text of the answer is known.
        r.ev(Va::IntentProgress, &[("tts_start_streaming", "1")]);
        let tts = r.fx.last_play();
        assert!(r.fx.numbers().is_empty());
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        r.ev(
            Va::IntentEnd,
            &[
                ("continue_conversation", "0"),
                ("speech", "Сейчас 21 градус"),
            ],
        );
        r.ev(Va::TtsStart, &[("text", "Сейчас 21 градус")]);
        assert!(
            r.fx.numbers().is_empty(),
            "the first number waits for the clock"
        );
        r.playing();
        r.clock(tts, 10_000);
        r.at(tts, 3_000);
        assert_eq!(r.fx.numbers(), ["21°C"]);
    }

    #[test]
    fn switching_the_numbers_off_clears_the_queue_once() {
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("21", false);
        r.playing();
        r.clock(tts, 1_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["21"]);
        r.d.set_spoken_numbers(false, false, &mut r.fx);
        assert!(r.fx.gone());
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        // Off again, and the queue's timer: nothing more.
        let gones = r.fx.count(&Call::SpeechGone);
        r.d.set_spoken_numbers(false, true, &mut r.fx);
        r.timer(Timer::SpeechNumber);
        assert_eq!(r.fx.numbers(), ["21"]);
        assert_eq!(
            r.fx.count(&Call::SpeechGone),
            gones,
            "the second switch-off has nothing to clear"
        );
        r.done(tts, true);
    }

    #[test]
    fn every_cancel_drops_the_numbers_and_the_second_quiet_end_keeps_them() {
        // A follow-up turn with «21°C» on screen: each cancel ends the number with the dialog.
        for (i, name) in [
            "the button",
            "the microphone switch",
            "the lost connection",
            "the watchdog",
            "«стоп» in the wake window",
            "the volume phrase",
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = Rig::followup_with_numbers();
            match i {
                0 => r.button(),
                1 => r.d.set_mic_enabled(false, &mut r.fx),
                2 => r.d.on_link_lost(&mut r.fx),
                3 => r.timer(Timer::Watchdog),
                5 => r.stt("громкость 5"),
                _ => {
                    r.cmd(VoiceCommand::Stop, false);
                }
            }
            assert_eq!(r.phase(), Phase::Idle, "{name}");
            assert!(r.fx.gone(), "{name}");
            assert_eq!(r.fx.armed(Timer::SpeechNumber), None, "{name}");
            assert_eq!(r.fx.numbers(), ["21°C"], "{name}");
        }
        // «стоп» over the answer cuts it like the button does.
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("21", false);
        r.playing();
        r.clock(tts, 1_000);
        r.at(tts, 0);
        r.cmd(VoiceCommand::Stop, false);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(r.fx.gone());
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
        // The second quiet end — the follow-up duration set to zero while waiting for speech —
        // keeps them.
        let mut r = Rig::followup_with_numbers();
        r.d.set_followup_duration(0, &mut r.fx);
        assert_eq!(r.phase(), Phase::Idle);
        assert!(!r.fx.gone());
        assert_eq!(r.fx.numbers(), ["21°C"]);
        assert_eq!(r.fx.armed(Timer::SpeechNumber), Some(311));
        // After the dialog the queue goes on by its timer alone.
        let mut r = Rig::new(5);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("Сейчас 21 градус, завтра 25", false);
        r.playing();
        r.clock(tts, 2_000);
        r.at(tts, 311);
        r.done(tts, true);
        assert_eq!(r.phase(), Phase::Idle);
        r.wall();
        assert_eq!(r.fx.numbers(), ["21°C", ""]);
        r.wall();
        assert_eq!(r.fx.numbers(), ["21°C", "", "25"]);
    }

    impl Rig {
        /// Off plus the two sounds the cue tests switch between.
        fn with_cues() -> Self {
            let mut r = Self::new(5);
            r.d.set_thinking_cues(vec![
                (Sound::Triplet, TRIPLET.into()),
                (Sound::Knock, KNOCK.into()),
            ]);
            r
        }
    }

    const TRIPLET: &str = "/data/thinking/thinking-cue.wav";
    const KNOCK: &str = "/data/thinking/thinking-knock.wav";

    #[test]
    fn the_answer_gets_its_boost_right_after_the_play() {
        let (r, tts) = Rig::speaking(5, false);
        assert_eq!(r.fx.boosts(), [(tts, 0)], "even at 0 dB the boost goes out");
        assert!(
            r.fx.index(&Call::Play(Channel::Announce, vec![URL.into()]))
                < r.fx.index(&Call::Boost(tts, 0))
        );
    }

    #[test]
    fn the_start_earcon_and_announcements_get_no_boost() {
        let mut r = Rig::loud();
        r.button();
        assert!(r.fx.boosts().is_empty());
        r.announce(false);
        assert!(r.fx.boosts().is_empty());
    }

    #[test]
    fn moving_the_slider_during_the_answer_boosts_the_playing_track() {
        let (mut r, tts) = Rig::speaking(5, false);
        r.clear();
        r.d.set_assist_gain(6, &mut r.fx);
        assert_eq!(r.fx.boosts(), [(tts, 600)]);
        r.d.set_assist_gain(-12, &mut r.fx);
        assert_eq!(r.fx.boosts(), [(tts, 600), (tts, -1200)]);
    }

    #[test]
    fn a_slider_move_before_the_answer_waits_for_its_play() {
        let mut r = Rig::listening(5);
        r.d.set_assist_gain(6, &mut r.fx);
        assert!(r.fx.boosts().is_empty(), "only remembered");
        let tts = r.answer(true, false);
        assert_eq!(r.fx.boosts(), [(tts, 600)]);
    }

    #[test]
    fn an_answer_with_a_plus_goes_out_as_pcm() {
        // +1 dB is the smallest plus the entity offers: it takes the path too.
        for db in [1, 6] {
            let (r, tts) = Rig::speaking_at(db, false);
            assert!(r.fx.plays().is_empty(), "{db} dB: the player is bypassed");
            assert_eq!(
                r.fx.pcms(),
                [(Channel::Announce, vec![URL.into()])],
                "{db} dB"
            );
            assert_eq!(r.fx.boosts(), [(tts, db * 100)], "{db} dB");
            assert!(
                r.fx.index(&Call::Pcm(Channel::Announce, vec![URL.into()]))
                    < r.fx.index(&Call::Boost(tts, db * 100)),
                "{db} dB"
            );
        }
    }

    #[test]
    fn an_answer_at_zero_or_minus_goes_out_as_play() {
        for db in [0, -6] {
            let (r, tts) = Rig::speaking_at(db, false);
            assert_eq!(
                r.fx.plays(),
                [(Channel::Announce, vec![URL.into()])],
                "{db} dB"
            );
            assert!(r.fx.pcms().is_empty(), "{db} dB");
            // The boost goes out on the player's path too: 0 dB as is, the minus as millibels.
            assert_eq!(r.fx.boosts(), [(tts, db * 100)], "{db} dB");
        }
    }

    #[test]
    fn the_pcm_answer_gets_its_boost_live() {
        let (mut r, tts) = Rig::speaking_at(6, false);
        assert!(r.fx.plays().is_empty(), "the player is bypassed");
        assert_eq!(r.fx.pcms(), [(Channel::Announce, vec![URL.into()])]);
        r.clear();
        r.d.set_assist_gain(12, &mut r.fx);
        assert_eq!(r.fx.boosts(), [(tts, 1200)]);
    }

    #[test]
    fn a_failed_pcm_answer_ends_like_a_failed_play() {
        let (mut r, tts) = Rig::speaking_at(6, true);
        assert!(r.fx.plays().is_empty(), "the player is bypassed");
        assert_eq!(r.fx.pcms(), [(Channel::Announce, vec![URL.into()])]);
        r.done(tts, false);
        r.assert_ended();
        assert_eq!(r.fx.answers(), vec![false]);
        assert_eq!(r.fx.runs_started().len(), 1);
        // A number the failed answer showed goes with it.
        let mut r = Rig::new(5);
        r.d.set_assist_gain(6, &mut r.fx);
        r.d.set_spoken_numbers(true, false, &mut r.fx);
        assert!(r.start(""));
        let tts = r.say("5", false);
        r.playing();
        r.clock(tts, 1_000);
        r.at(tts, 0);
        assert_eq!(r.fx.numbers(), ["5"]);
        r.done(tts, false);
        assert!(r.fx.gone(), "a failed answer drops the number too");
        assert_eq!(r.fx.armed(Timer::SpeechNumber), None);
    }

    #[test]
    fn the_boost_of_a_past_answer_does_not_follow_the_next_sound() {
        // The replaced answer still holds a pending play until its done, but the boost belongs
        // to the dialog's own answer only.
        let (mut r, old) = Rig::speaking(5, true);
        assert!(r.start("again"));
        r.clear();
        r.d.set_assist_gain(6, &mut r.fx);
        assert!(r.fx.boosts().is_empty());
        r.done(old, false);

        let (mut r, tts) = Rig::speaking(5, false);
        r.done(tts, true);
        r.clear();
        r.d.set_assist_gain(6, &mut r.fx);
        assert!(r.fx.boosts().is_empty(), "no answer of this dialog plays");
    }

    #[test]
    fn a_sound_chosen_before_the_request_arms_the_cue_and_ticks() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        assert_eq!(r.fx.cues(), [TRIPLET], "the preview");
        r.clear();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.clear();
        r.ev(Va::IntentStart, &[]);
        assert_eq!(r.fx.armed(Timer::ThinkingCue), Some(3_000));
        r.clear();
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.cues(), [TRIPLET], "the first tick");
        assert_eq!(r.fx.armed(Timer::ThinkingCue), Some(3_000), "re-armed");
        let cue = r.fx.last_play();
        r.clear();
        r.done(cue, true);
        assert_eq!(r.fx.calls, [Call::Duck(true)], "the repeats go on");
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.cues(), [TRIPLET], "the repeat");
    }

    #[test]
    fn without_a_selection_no_cue_timer_is_armed() {
        let mut r = Rig::with_cues();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.clear();
        r.ev(Va::IntentStart, &[]);
        assert_eq!(r.fx.armed(Timer::ThinkingCue), None);
        r.timer(Timer::ThinkingCue);
        assert!(r.fx.cues().is_empty());
    }

    #[test]
    fn a_change_outside_a_request_previews_once() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        assert_eq!(r.fx.cues(), [TRIPLET]);
        r.clear();
        r.think(Sound::Triplet);
        assert!(r.fx.calls.is_empty(), "the same option again: nothing");
        r.clear();
        r.think(Sound::Knock);
        assert_eq!(r.fx.cues(), [KNOCK], "each change previews once");
    }

    #[test]
    fn a_change_during_processing_takes_over_on_the_next_tick() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        r.clear();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::IntentStart, &[]);
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.cues(), [TRIPLET]);
        let cue = r.fx.last_play();
        r.clear();
        r.think(Sound::Knock);
        assert_eq!(r.fx.calls, [Call::Duck(true)], "no preview mid-request");
        r.done(cue, true);
        r.clear();
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.cues(), [KNOCK], "the next tick uses the new sound");
    }

    #[test]
    fn the_saved_thinking_sound_comes_back_without_a_preview() {
        let mut r = Rig::new(5);
        r.d.set_thinking_cues(vec![(Sound::Knock, "knock.wav".to_owned())]);
        r.d.restore_thinking_sound(Sound::Knock);
        assert!(r.fx.calls.is_empty());
        assert_eq!(r.d.thinking.selected(), Sound::Knock);
    }

    #[test]
    fn off_takes_the_cue_timer_down_and_cuts_a_preview() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        r.clear();
        r.think(Sound::Off);
        assert_eq!(r.fx.armed(Timer::ThinkingCue), None);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        r.timer(Timer::ThinkingCue);
        assert!(r.fx.cues().is_empty());
    }

    #[test]
    fn blocked_ticks_wait_and_keep_the_timer() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        r.clear();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::IntentStart, &[]);
        r.clear();
        r.d.set_muted(true);
        r.timer(Timer::ThinkingCue);
        assert!(r.fx.cues().is_empty(), "muted");
        assert_eq!(r.fx.armed(Timer::ThinkingCue), Some(3_000), "kept armed");
        r.d.set_muted(false);
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.cues(), [TRIPLET]);
    }

    #[test]
    fn a_replaced_preview_does_not_end_the_one_after_it() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        let first = r.fx.last_play();
        // The next option arrives while the first sample still sounds: it is cut...
        r.think(Sound::Knock);
        let second = r.fx.last_play();
        assert_ne!(first, second);
        // ...and the helper reports that cut only after the second has begun.
        r.done(first, false);
        // The second still sounds: the third option cuts it, or the helper would refuse it.
        r.clear();
        r.think(Sound::Triplet);
        assert_eq!(r.fx.count(&Call::StopPlay(Channel::Announce)), 1);
        assert!(
            r.fx.index(&Call::StopPlay(Channel::Announce)) < r.fx.index(&Call::Cue(TRIPLET.into())),
            "the cut precedes the third sample"
        );
        let third = r.fx.last_play();
        r.done(second, false);
        assert_eq!(r.fx.duck(), Some(true), "the third sample holds the duck");
        r.done(third, true);
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn a_cue_playing_holds_the_next_tick_back() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        r.clear();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::IntentStart, &[]);
        r.timer(Timer::ThinkingCue);
        let cue = r.fx.last_play();
        r.clear();
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.count(&Call::Cue(TRIPLET.into())), 0, "still sounding");
        r.done(cue, true);
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.count(&Call::Cue(TRIPLET.into())), 1);
    }

    #[test]
    fn a_failed_cue_cancels_the_repeats() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        r.clear();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::IntentStart, &[]);
        r.timer(Timer::ThinkingCue);
        let cue = r.fx.last_play();
        r.clear();
        r.done(cue, false);
        assert_eq!(r.fx.armed(Timer::ThinkingCue), None);
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.count(&Call::Cue(TRIPLET.into())), 0, "no repeat");
    }

    #[test]
    fn a_cue_ducks_the_music_like_the_start_earcon() {
        let mut r = Rig::with_cues();
        r.think(Sound::Triplet);
        assert_eq!(r.fx.duck(), Some(true), "the preview ducks");
        let cue = r.fx.last_play();
        r.done(cue, true);
        assert_eq!(r.fx.duck(), Some(false), "idle again, no cue");
    }

    #[test]
    fn the_cancel_earcon_survives_the_cue_it_cuts() {
        let mut r = Rig::loud();
        r.d.set_thinking_cues(vec![(Sound::Triplet, TRIPLET.to_owned())]);
        // The selection made before the request: no preview sounds.
        r.d.restore_thinking_sound(Sound::Triplet);
        r.clear();
        r.start("");
        r.ev(Va::RunStart, &[("url", URL)]);
        r.ev(Va::SttEnd, &[]);
        r.ev(Va::IntentStart, &[]);
        r.timer(Timer::ThinkingCue);
        assert_eq!(r.fx.count(&Call::Cue(TRIPLET.into())), 1, "the cue sounds");
        let cue = r.fx.last_play();
        r.clear();
        r.button();
        assert_eq!(r.fx.plays(), [sound(CANCEL)], "the earcon is not cut back");
        assert_eq!(
            r.fx.count(&Call::StopPlay(Channel::Announce)),
            1,
            "the cue is cut once"
        );
        let cut = r.fx.index(&Call::StopPlay(Channel::Announce));
        let cancel =
            r.fx.index(&Call::Play(Channel::Announce, vec![CANCEL.to_owned()]));
        assert!(cut < cancel, "the cut precedes the earcon");
        let earcon = r.fx.last_play();
        // The helper reports a replaced track as not played to its end.
        r.done(cue, false);
        assert_eq!(
            r.fx.count(&Call::StopPlay(Channel::Announce)),
            1,
            "the late done cuts nothing"
        );
        assert_eq!(r.fx.duck(), Some(true), "the earcon still holds the duck");
        r.done(earcon, true);
        assert_eq!(r.fx.duck(), Some(false));
    }

    #[test]
    fn a_lost_arbitration_blocks_commands_for_its_window() {
        let mut r = Rig::new(5);
        r.d.block_commands(2_500, &mut r.fx);
        assert_eq!(r.fx.armed(Timer::CommandBlock), Some(2_500));
        r.clear();
        assert_eq!(
            r.cmd(VoiceCommand::Stop, true),
            CommandOutcome::NotForThisStation
        );
        assert!(r.fx.calls.is_empty());
        r.timer(Timer::CommandBlock);
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::Done);
        // A new dialog unblocks the station that lost the last arbitration.
        r.d.block_commands(2_500, &mut r.fx);
        assert!(r.start(""));
        r.timer(Timer::CommandWindow);
        r.clear();
        assert_eq!(r.cmd(VoiceCommand::Stop, true), CommandOutcome::InDialog);
        assert_eq!(r.fx.stops(), 1, "the word acted, not refused");
    }

    #[test]
    fn ratings_fire_their_events_while_a_stream_plays() {
        let mut r = Rig::new(5);
        assert_eq!(
            r.cmd_ss(VoiceCommand::Like, false, true),
            CommandOutcome::Done
        );
        assert_eq!(r.fx.voice_commands(), ["like"]);
        r.clear();
        assert_eq!(
            r.cmd_ss(VoiceCommand::Dislike, false, true),
            CommandOutcome::Done
        );
        assert_eq!(r.fx.voice_commands(), ["dislike"]);
        r.clear();
        assert_eq!(
            r.cmd_ss(VoiceCommand::Like, true, false),
            CommandOutcome::NotForThisStation,
            "own music is not a Sendspin stream"
        );
        assert!(r.fx.voice_commands().is_empty());
    }

    #[test]
    fn ratings_do_not_pass_after_the_wake_word_or_in_a_dialog() {
        let mut r = Rig::woken();
        r.clear();
        assert_eq!(
            r.cmd_ss(VoiceCommand::Like, false, true),
            CommandOutcome::ToAssist
        );
        assert!(r.fx.voice_commands().is_empty());

        let mut r = Rig::loud();
        r.run_started();
        r.timer(Timer::CommandWindow);
        r.clear();
        assert_eq!(
            r.cmd_ss(VoiceCommand::Dislike, false, true),
            CommandOutcome::PartOfRequest
        );
        assert!(r.fx.voice_commands().is_empty());
    }
}
