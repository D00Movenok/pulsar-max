use std::collections::HashMap;

use log::{debug, info, warn};
use max_core::ambient::AmbientDimmer;
use max_core::audio::{SentAudio, apply_gain, gain_from_db};
use max_core::clock::{Face, Format};
use max_core::commands::{
    COMMAND_AFTER_WAKE_MS, MusicAction, MusicOp, MusicOwnership, MusicState, TransportCmd,
    command_of, music_ops,
};
use max_core::dialog::{
    Channel, Dialog, Effects, HaTimerEvent, PlayId, Sounds, Timer, Ui, Va, WakeArbitration,
};
use max_core::input::{InputAction, Keypad, Press, knob_turn};
use max_core::leds::parse_led_color;
use max_core::lux::should_publish;
use max_core::media::{self, HaVolumeEcho, MediaAction, MediaCmd, MediaRequest, Shown, VolumeSync};
use max_core::mic::Mics;
use max_core::pixelfont::{TextSize, scroll_ms};
use max_core::player_proto::{PlayState, PlayerEvent};
use max_core::preroll::{self, Preroll};
use max_core::screen::{ScreenChoice, ScreenCmd, Viz, playback_started, screen_source};
use max_core::settings::{self, Light, Settings};
use max_core::thinking::Sound;
use pulsar_core::Timers;
use pulsar_esphome::{
    ActionId, AnnounceRequest, ApiEvent, ApiHandle, BinarySensorId, EventId, LightState,
    MediaCommand, MediaCommandRequest, MediaState, NumberId, SelectId, SensorId, SwitchId, TextId,
    TimerEvent, UpdateState, VaEvent,
};
use pulsar_lan::arbiter::{ArbiterEvent, ArbiterHandle};
use pulsar_lan::mdns::MdnsHandle;
use pulsar_sendspin::{SendspinEvent, SendspinHandle, Transport};

use crate::capture::AudioChunk;
use crate::input::InputEvent;
use crate::player::PlayerHandle;
use crate::ring::RingHandle;
use crate::screen::ScreenHandle;
use crate::settings_file::SettingsFile;
use crate::wake::WakeHandle;
use crate::{ESPHOME_SERVICE, VERSION, WAKE_PHRASE, WAKE_WORD_ID};

/// Two seconds of 16 kHz audio: longer than the wake thread's queue, so the pre-roll is complete.
const PREROLL_SAMPLES: usize = 32_000;
/// pulsar's pre-roll chunking.
const PREROLL_CHUNK: usize = 512;

pub enum Flow {
    Continue,
    Exit,
}

/// A wake claim waiting for the arbiter's window to close: the pre-roll stays in the ring and
/// is read only after the decision.
struct PendingWake {
    claim_id: u64,
    end: u64,
    level_db: f32,
    /// A command phrase heard inside the window; the last one wins, as upstream's arb_command.
    command: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    Dialog(Timer),
    Keypad,
    SaveSettings,
}

pub struct Controller {
    dialog: Dialog,
    fx: Fx,
    mdns: Option<MdnsHandle>,
    settings: Settings,
    settings_file: SettingsFile,
    mics: Mics,
    keypad: Keypad,
    preroll: Preroll,
    wake: Option<WakeHandle>,
    pairing_prompt: bool,
    /// The pairing code on the screen; the dashes stand in only while it is `None`.
    pairing_code: Option<String>,
    ownership: MusicOwnership,
    screen_choice: ScreenChoice,
    /// Order of the last accepted Sendspin stream start (as in pulsar).
    audio_start: u64,
    /// Last reading of the ambient light sensor, published to HA as Illuminance.
    lux: Option<f32>,
    /// The level and time of the last lux value published to HA.
    lux_published: Option<(f32, i64)>,
    /// The original start-earcon URL: the «Wake sound» switch needs it back when re-enabled.
    start_earcon: Option<String>,
    /// The current «Clock text»: not persisted, republished when HA reconnects.
    clock_text: String,
    /// The ambient-light dimmer of the ring's pulsar layers.
    dimmer: AmbientDimmer,
    /// The wake arbiter's handle; `None` until `set_arbiter`. `!Send`: `run` stays local.
    arbiter: Option<ArbiterHandle>,
    /// The claim of a wake word awaiting the arbiter's decision.
    pending_wake: Option<PendingWake>,
}

pub struct Fx {
    api: ApiHandle,
    player: PlayerHandle,
    ring: Option<RingHandle>,
    timers: Timers<Tick>,
    streaming: bool,
    sent: SentAudio,
    ducked: bool,
    announcing: bool,
    muted: bool,
    volume: VolumeSync,
    ha_echo: HaVolumeEcho,
    music: PlayState,
    sendspin: Option<SendspinHandle>,
    volume_click: Option<String>,
    screen: Option<ScreenHandle>,
}

impl Controller {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        api: ApiHandle,
        player: PlayerHandle,
        mdns: Option<MdnsHandle>,
        sounds: Sounds,
        wake: Option<WakeHandle>,
        ring: Option<RingHandle>,
        sendspin: Option<SendspinHandle>,
        settings_file: SettingsFile,
    ) -> Self {
        let settings = settings_file.stored();
        if let Some(r) = &ring {
            r.set_voice_indication(settings.voice_indication);
        }
        let start_earcon = sounds.start.clone();
        let mut dialog = Dialog::new(settings.followup_s, sounds.clone());
        // The saved «Wake sound» choice survives the restart.
        if !settings.wake_sound {
            dialog.set_start_earcon(None);
        }
        let mut me = Self {
            dialog,
            fx: Fx {
                api,
                player,
                ring,
                timers: Timers::new(),
                streaming: false,
                sent: SentAudio::default(),
                ducked: false,
                announcing: false,
                muted: false,
                volume: VolumeSync::default(),
                ha_echo: HaVolumeEcho::default(),
                music: PlayState::Idle,
                sendspin,
                volume_click: sounds.volume,
                screen: None,
            },
            mdns,
            settings,
            settings_file,
            mics: Mics::default(),
            keypad: Keypad::new(),
            preroll: Preroll::new(PREROLL_SAMPLES),
            wake,
            pairing_prompt: false,
            pairing_code: None,
            ownership: MusicOwnership::default(),
            screen_choice: ScreenChoice::default(),
            audio_start: 0,
            lux: None,
            lux_published: None,
            start_earcon,
            clock_text: String::new(),
            dimmer: AmbientDimmer::default(),
            arbiter: None,
            pending_wake: None,
        };
        // The saved voice entity values drive the dialog at start; the thinking sound without
        // a preview.
        me.dialog
            .set_assist_gain(me.settings.assist_gain_db, &mut me.fx);
        me.sync_mute();
        me.dialog.restore_thinking_sound(me.settings.thinking_sound);
        me.apply_ring();
        me
    }

    pub fn set_screen(&mut self, screen: Option<ScreenHandle>) {
        self.fx.screen = screen;
        self.apply_clock();
    }

    pub fn set_arbiter(&mut self, arbiter: Option<ArbiterHandle>) {
        self.arbiter = arbiter;
    }

    /// The cue wav per «Thinking sound» option, written into the data dir at startup.
    pub fn set_thinking_cues(&mut self, cues: Vec<(Sound, String)>) {
        self.dialog.set_thinking_cues(cues);
    }

    /// The media mute drives the dialog too: the thinking cue ticks hold back while muted.
    fn set_muted(&mut self, muted: bool) {
        self.fx.set_muted(muted);
        self.dialog.set_muted(muted);
    }

    /// A volume command unmutes inside `Effects::music`, where `Fx` cannot reach the dialog:
    /// after such a call the dialog's flag follows the station's.
    fn sync_mute(&mut self) {
        let muted = self.fx.muted;
        self.dialog.set_muted(muted);
    }

    /// The saved lamp, speed and select drive the ring thread at start; the dimmer is at full
    /// light until the first lux.
    fn apply_ring(&mut self) {
        let Some(r) = &self.fx.ring else {
            return;
        };
        let l = &self.settings.light;
        r.set_light(
            l.on,
            [l.r, l.g, l.b],
            f32::from(l.brightness) / 100.0,
            &l.effect,
            0,
        );
        r.set_speed(f32::from(self.settings.led_speed) / 100.0);
        r.set_viz(self.settings.viz);
        r.set_ambient(self.dimmer.factor());
    }

    /// The persisted clock settings drive the screen thread's idle picture.
    fn apply_clock(&mut self) {
        if let Some(s) = &self.fx.screen {
            s.rest(self.settings.clock);
            s.set_voice_indication(self.settings.voice_indication);
            s.set_text_speed(self.settings.clock.text_speed_ms);
            s.set_text_size(self.settings.clock.text_size);
        }
        self.dialog.set_spoken_numbers(
            self.settings.clock.spoken_numbers,
            self.settings.clock.format == Format::H12,
            &mut self.fx,
        );
    }

    /// `restart`: a new playback began (io.sdk's spectrum start).
    fn update_screen(&mut self, restart: bool) {
        let source = screen_source(self.fx.music, self.fx.sendspin_streaming());
        // The ring and the screen take the same sound: the ring stops with the source too.
        if let Some(r) = &self.fx.ring {
            r.set_playing(source.is_some());
        }
        let Some(screen) = &self.fx.screen else {
            return;
        };
        match self
            .screen_choice
            .update(self.settings.viz, source, restart, random())
        {
            Some(ScreenCmd::Show {
                style,
                restart,
                source,
            }) => screen.show(style, restart, source),
            Some(ScreenCmd::Hide) => screen.hide(),
            None => {}
        }
    }

    pub fn timers(&mut self) -> &mut Timers<Tick> {
        &mut self.fx.timers
    }

    pub fn on_input(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::Opened => {
                self.keypad.reset();
                self.on_input_action(None);
            }
            InputEvent::Key { ev, at_ms } => {
                let action = self.keypad.on_event(ev, at_ms);
                self.on_input_action(action);
            }
            InputEvent::MicMutedState(muted) => self.set_hw_muted(muted),
            InputEvent::Knob(ev) => {
                self.fx.foreign_draw();
                if let Some(up) = knob_turn(ev) {
                    let event = if up { "volume_up" } else { "volume_down" };
                    self.fx.api.fire_event(EventId::Button, event);
                }
            }
        }
    }

    fn on_input_action(&mut self, action: Option<InputAction>) {
        match action {
            Some(InputAction::Action(Press::Short))
                if self.pairing_prompt
                    && let Some(ss) = &self.fx.sendspin =>
            {
                self.fx.api.fire_event(EventId::Button, "action");
                ss.confirm_pairing_window();
            }
            Some(InputAction::Action(Press::Short)) => {
                self.fx.api.fire_event(EventId::Button, "action");
                // The button is another way into a dialog: the pending claim cannot win it.
                self.cancel_arbitration();
                self.dialog.button(&mut self.fx);
            }
            Some(InputAction::Action(Press::Long)) => {
                self.fx.api.fire_event(EventId::Button, "action_long");
            }
            Some(InputAction::MicMuted(muted)) => self.set_hw_muted(muted),
            None => {}
        }
        match self.keypad.deadline() {
            Some(at) => {
                let delay = u64::try_from(at - pulsar_core::now_ms()).unwrap_or(0);
                self.fx.timers.set(Tick::Keypad, delay);
            }
            None => self.fx.timers.cancel(Tick::Keypad),
        }
    }

    fn set_hw_muted(&mut self, muted: bool) {
        if self.mics.hw_muted() != muted {
            info!("microphone switch: {}", if muted { "off" } else { "on" });
        }
        self.mics.set_hw(muted);
        self.fx
            .api
            .publish_binary_sensor(BinarySensorId::HwMicMute, muted);
        self.apply_mics();
    }

    /// HA sees the actual state, not its own command: "on" under the hardware mute stays off.
    fn apply_mics(&mut self) {
        let on = !self.mics.muted();
        self.fx.api.publish_switch(SwitchId::Microphones, on);
        if let Some(r) = &self.fx.ring {
            r.set_muted(!on);
        }
        self.dialog.set_mic_enabled(on, &mut self.fx);
        if let Some(w) = &self.wake {
            w.set_enabled(on);
        }
        if !on {
            // Upstream drops the claim when the microphones go off mid-window.
            self.cancel_arbitration();
        }
    }

    pub fn publish_all(&self) {
        let api = &self.fx.api;
        self.fx.publish_media();
        api.publish_switch(SwitchId::Microphones, !self.mics.muted());
        api.publish_binary_sensor(BinarySensorId::HwMicMute, self.mics.hw_muted());
        api.publish_switch(SwitchId::AutoUpdate, false);
        api.publish_switch(SwitchId::WakeSound, self.settings.wake_sound);
        let s = &self.settings;
        api.publish_select(SelectId::ThinkingSound, s.thinking_sound.label());
        api.publish_number(NumberId::AssistGain, s.assist_gain_db as f32);
        api.publish_switch(SwitchId::NearestAnswers, s.nearest_station_answers);
        api.publish_switch(SwitchId::VoiceIndication, s.voice_indication);
        api.publish_number(NumberId::MicGain, s.mic_gain_db as f32);
        api.publish_number(NumberId::FollowupDuration, s.followup_s as f32);
        api.publish_number(NumberId::CommandOffset, s.command_offset_ms as f32);
        let l = &s.light;
        api.publish_light(&LightState {
            on: l.on,
            brightness: f32::from(l.brightness) / 100.0,
            r: f32::from(l.r) / 255.0,
            g: f32::from(l.g) / 255.0,
            b: f32::from(l.b) / 255.0,
            effect: l.effect.clone(),
        });
        api.publish_number(NumberId::LedSpeed, f32::from(s.led_speed) / 100.0);
        api.publish_select(SelectId::MusicViz, s.viz.label());
        api.publish_select(SelectId::ClockFace, s.clock.face.label());
        api.publish_select(SelectId::ClockFormat, s.clock.format.label());
        api.publish_select(SelectId::ClockTextSize, s.clock.text_size.label());
        api.publish_switch(SwitchId::ClockColonBlink, s.clock.colon_blink);
        api.publish_switch(SwitchId::ClockSpokenNumbers, s.clock.spoken_numbers);
        api.publish_number(NumberId::ClockScroll, f32::from(s.clock.text_speed_ms));
        api.publish_text(TextId::ClockText, &self.clock_text);
        if let Some(lux) = self.lux {
            api.publish_sensor(SensorId::Illuminance, round_lux(lux));
        }
        api.publish_update(&UpdateState {
            in_progress: false,
            has_progress: false,
            progress: 0.0,
            current_version: VERSION.into(),
            latest_version: VERSION.into(),
            title: "pulsar-max".into(),
            release_summary: "".into(),
            release_url: String::new(),
        });
    }

    pub fn on_timer(&mut self, t: Tick) {
        match t {
            Tick::Dialog(t) => self.dialog.on_timer(t, &mut self.fx),
            Tick::Keypad => {
                let action = self.keypad.on_tick(pulsar_core::now_ms());
                self.on_input_action(action);
            }
            Tick::SaveSettings => self.flush_settings(),
        }
    }

    pub fn on_audio(&mut self, chunk: AudioChunk) {
        self.preroll.push(chunk.pos, &chunk.samples);
        if self.fx.streaming {
            self.send_audio(Some(chunk.pos), chunk.samples);
        }
    }

    pub fn on_wake(&mut self, end: u64) {
        // A second word inside the window belongs to the claim already waiting: taking the
        // normal path here would start the dialog during the hold.
        if self.pending_wake.is_some() {
            return;
        }
        if self.settings.nearest_station_answers
            && let Some(arbiter) = self.arbiter.as_ref().filter(|a| a.ok())
        {
            let tail = self
                .preroll
                .tail(end, preroll::LEVEL_FRAMES * preroll::LEVEL_FRAME);
            // `tail` ends at `end` itself, so its first sample sits one past `end - len`.
            let level = preroll::wake_level_db(&tail, end + 1 - tail.len() as u64);
            match self.dialog.wake_arbitration(&self.fx) {
                WakeArbitration::StopRing => {
                    // Busy, no decision: the ring stops here and keeps the peers quiet.
                    arbiter.claim(WAKE_WORD_ID, level, true, false);
                }
                WakeArbitration::Dialog { busy } => {
                    let claim_id = arbiter.claim(WAKE_WORD_ID, level, busy, true);
                    self.pending_wake = Some(PendingWake {
                        claim_id,
                        end,
                        level_db: level,
                        command: None,
                    });
                    self.dialog.set_arbitrating(true);
                    // The earcon and the stream wait for the decision; the pre-roll ring
                    // keeps the audio across the window.
                    return;
                }
                WakeArbitration::NoClaim => {}
            }
        }
        self.wake_now(end);
    }

    pub fn on_arbitration(&mut self, ev: ArbiterEvent) {
        // The only event kind today; a `Decided` may still arrive after a `cancel`, matched
        // by id below.
        let ArbiterEvent::Decided {
            claim_id,
            won,
            best,
            peers,
        } = ev;
        let Some(pending) = self.pending_wake.as_ref() else {
            return;
        };
        if pending.claim_id != claim_id {
            return;
        }
        let pending = self.pending_wake.take().expect("claim id matched");
        self.dialog.set_arbitrating(false);
        if won {
            info!(
                "voice: wake answers here ({peers} peer(s), {} dB)",
                pending.level_db
            );
            self.wake_now(pending.end);
            if let Some(phrase) = pending.command {
                self.on_command(&phrase);
            }
        } else {
            info!(
                "voice: wake lost to {} ({} dB against {} dB{})",
                best.station,
                best.level_db,
                pending.level_db,
                if best.busy { ": busy" } else { "" }
            );
            self.dialog
                .block_commands(COMMAND_AFTER_WAKE_MS, &mut self.fx);
        }
    }

    /// Today's path: the dialog decides and the pre-roll goes out at once.
    fn wake_now(&mut self, end: u64) {
        if !self.dialog.wake(WAKE_PHRASE, &mut self.fx) {
            return;
        }
        let start = preroll::command_start(end, self.settings.command_offset_ms);
        let preroll = self.preroll.since(start);
        for chunk in preroll.chunks(PREROLL_CHUNK) {
            self.send_audio(None, chunk.to_vec());
        }
    }

    /// Upstream's cancel sites: any way into a dialog that is not the decided wake, and the
    /// microphones going off. A stale `Decided` may still arrive and is dropped by id.
    fn cancel_arbitration(&mut self) {
        if self.pending_wake.take().is_none() {
            return;
        }
        if let Some(a) = &self.arbiter {
            a.cancel();
        }
        self.dialog.set_arbitrating(false);
    }

    pub fn on_command(&mut self, phrase: &str) {
        // Inside the arbitration window the phrase belongs to the pending wake: «Алиса, стоп»
        // must not be judged as a standalone command.
        if let Some(pending) = self.pending_wake.as_mut() {
            pending.command = Some(phrase.to_owned());
            return;
        }
        let Some(c) = command_of(phrase) else {
            debug!("command '{phrase}': no action on this station");
            return;
        };
        let owns = self.ownership.owns(
            pulsar_core::now_ms(),
            self.fx.music,
            self.fx.sendspin_streaming(),
            self.fx
                .sendspin
                .as_ref()
                .is_some_and(SendspinHandle::connected),
        );
        let outcome = self
            .dialog
            .command(c, owns, self.fx.sendspin_streaming(), &mut self.fx);
        self.sync_mute();
        info!("command '{phrase}': {outcome:?}");
    }

    fn send_audio(&mut self, pos: Option<u64>, mut samples: Vec<i16>) {
        apply_gain(&mut samples, gain_from_db(self.settings.mic_gain_db));
        self.fx.sent.push(pos, &samples);
        self.fx.api.voice_send_audio(samples);
    }

    pub fn on_player(&mut self, ev: PlayerEvent) {
        match ev {
            PlayerEvent::Done { id, ok } => self.dialog.on_play_done(id, ok, &mut self.fx),
            PlayerEvent::State(Channel::Music, st) => {
                let started = playback_started(self.fx.music, st);
                self.fx.music = st;
                self.ownership.on_music_state(st, pulsar_core::now_ms());
                self.fx.publish_media();
                self.update_screen(started);
            }
            PlayerEvent::State(Channel::Announce, PlayState::Playing) => {
                self.dialog.on_speech_playing(&mut self.fx);
            }
            PlayerEvent::State(Channel::Announce, _) | PlayerEvent::Ready => {}
            PlayerEvent::Volume { index, max } => {
                let v = media::volume_from_index(index, max);
                let c = self.fx.volume.on_report(v, pulsar_core::now_ms());
                if c.unmute && self.fx.muted {
                    self.set_muted(false);
                }
                if c.settled
                    && let Some(ss) = &self.fx.sendspin
                {
                    ss.report_volume(c.volume, self.fx.muted);
                }
                self.fx.publish_media();
            }
            PlayerEvent::Duration { id, ms } => {
                self.dialog.on_speech_duration(id, ms, &mut self.fx)
            }
            PlayerEvent::Position { id, ms } => {
                self.dialog.on_speech_position(id, ms, &mut self.fx)
            }
        }
    }

    pub fn on_api(&mut self, ev: ApiEvent) -> Flow {
        match ev {
            ApiEvent::ClientConnected { client_info } => {
                info!("api: client {client_info}");
                self.publish_all();
            }
            ApiEvent::ClientDisconnected => {
                self.dialog.on_link_lost(&mut self.fx);
                // HA does not resend its timers after a reconnect: the mirror drops them.
                if let Some(s) = &self.fx.screen {
                    s.clear_timers();
                }
            }
            ApiEvent::VoiceSubscribed(false) => {
                self.dialog.on_link_lost(&mut self.fx);
            }
            ApiEvent::VoiceSubscribed(true) => {}
            ApiEvent::VoiceEvent { event, data } => {
                let ev = va(event);
                log_voice_event(ev, &data);
                self.dialog.on_va(ev, &data, &mut self.fx);
                self.sync_mute();
            }
            ApiEvent::VoiceStartFailed { run } => self.dialog.on_start_failed(run, &mut self.fx),
            ApiEvent::VoiceAudioOverflow { run } => {
                self.dialog.on_audio_overflow(run, &mut self.fx);
            }
            ApiEvent::Announce(req) => self.on_announce(req),
            ApiEvent::MediaCommand(req) => self.on_media_command(req),
            ApiEvent::Select(SelectId::ClockFace, v) => {
                if let Some(face) = Face::parse(&v) {
                    self.settings.clock.face = face;
                    // The countdown and the time render in the size of the chosen face.
                    if let Some(size) = face.size() {
                        self.settings.clock.size = size;
                    }
                    self.store_settings();
                    self.apply_clock();
                }
                self.fx
                    .api
                    .publish_select(SelectId::ClockFace, self.settings.clock.face.label());
            }
            ApiEvent::Select(SelectId::ClockFormat, v) => {
                if let Some(format) = Format::parse(&v) {
                    self.settings.clock.format = format;
                    self.store_settings();
                    self.apply_clock();
                }
                self.fx
                    .api
                    .publish_select(SelectId::ClockFormat, self.settings.clock.format.label());
            }
            ApiEvent::Select(SelectId::ClockTextSize, v) => {
                if let Some(size) = TextSize::parse(&v) {
                    info!("screen: text size {v}");
                    self.settings.clock.text_size = size;
                    self.store_settings();
                    self.apply_clock();
                } else {
                    warn!("screen: text size {v:?} is unknown");
                }
                self.fx.api.publish_select(
                    SelectId::ClockTextSize,
                    self.settings.clock.text_size.label(),
                );
            }
            ApiEvent::Switch(SwitchId::ClockColonBlink, on) => {
                self.settings.clock.colon_blink = on;
                self.store_settings();
                self.apply_clock();
                self.fx.api.publish_switch(SwitchId::ClockColonBlink, on);
            }
            ApiEvent::Text(TextId::ClockText, v) => {
                info!("screen: text {v:?}");
                self.clock_text = v.clone();
                if let Some(s) = &self.fx.screen {
                    s.set_text((!v.is_empty()).then_some(v.clone()));
                }
                self.fx.api.publish_text(TextId::ClockText, &v);
            }
            ApiEvent::Action {
                id: ActionId::ClockShowFace,
                value,
                seconds,
            } => {
                let face = if value.is_empty() {
                    None
                } else {
                    Face::parse(&value)
                };
                if value.is_empty() || face.is_some() {
                    info!(
                        "screen: face {} for {seconds} s",
                        if value.is_empty() { "none" } else { &value }
                    );
                    if let Some(s) = &self.fx.screen {
                        s.show_face(face, seconds);
                    }
                }
            }
            ApiEvent::Action {
                id: ActionId::ClockShowText,
                value,
                seconds,
            } => {
                info!("screen: text {value:?} for {seconds} s");
                if let Some(s) = &self.fx.screen {
                    s.show_text((!value.is_empty()).then_some(value), seconds);
                }
            }
            ApiEvent::Light {
                state,
                transition_ms,
            } => {
                // The colour bytes as upstream's C++ `uint8_t(x * 255)`; the server echoes the
                // state itself.
                let rgb = [
                    (state.r * 255.0) as u8,
                    (state.g * 255.0) as u8,
                    (state.b * 255.0) as u8,
                ];
                // The server names no limits for a light effect, and the file takes whole lines:
                // a name it does not know is stored as none (the ring draws the solid colour).
                let known = max_core::led_fx::effect_names().contains(&state.effect.as_str());
                self.settings.light = Light {
                    on: state.on,
                    // HA's brightness is 0..1; the settings key is percent 0–100.
                    brightness: settings::light_brightness(state.brightness * 100.0).unwrap_or(100),
                    r: rgb[0],
                    g: rgb[1],
                    b: rgb[2],
                    effect: if known {
                        state.effect.clone()
                    } else {
                        String::new()
                    },
                };
                self.store_settings();
                if let Some(ring) = &self.fx.ring {
                    ring.set_light(
                        state.on,
                        rgb,
                        state.brightness,
                        &state.effect,
                        transition_ms,
                    );
                }
            }
            ApiEvent::LedShow {
                effect,
                color,
                seconds,
            } => {
                // An empty effect with an empty colour takes the running show off.
                if effect.is_empty() && color.is_empty() {
                    if let Some(ring) = &self.fx.ring {
                        ring.clear_temporary();
                    }
                } else if let Some(rgb) = parse_led_color(&color) {
                    if let Some(ring) = &self.fx.ring {
                        ring.show_temporary(&effect, [rgb.r, rgb.g, rgb.b], seconds);
                    }
                } else {
                    warn!("api: led_show: bad colour {color:?}");
                }
            }
            ApiEvent::Time { posix_tz, .. } => {
                // set_tz writes the environment: only when HA's zone really changes. A line break would
                // inject keys into settings.conf on the next load.
                if !posix_tz.is_empty()
                    && posix_tz != self.settings.tz
                    && !posix_tz.contains(['\n', '\r', '\0'])
                {
                    pulsar_core::tz::set_tz(&posix_tz);
                    self.settings.tz = posix_tz;
                    self.store_settings();
                }
            }
            ApiEvent::Switch(id, on) => self.on_switch(id, on),
            ApiEvent::Number(id, v) => self.on_number(id, v),
            ApiEvent::Select(SelectId::MusicViz, v) => {
                if let Some(viz) = Viz::parse(&v) {
                    self.settings.viz = viz;
                    self.store_settings();
                    if let Some(ring) = &self.fx.ring {
                        ring.set_viz(viz);
                    }
                    self.update_screen(false);
                }
                self.fx
                    .api
                    .publish_select(SelectId::MusicViz, self.settings.viz.label());
            }
            ApiEvent::Select(SelectId::ThinkingSound, v) => {
                if let Some(sound) = Sound::parse(&v) {
                    self.settings.thinking_sound = sound;
                    self.store_settings();
                    self.dialog.set_thinking_sound(sound, &mut self.fx);
                }
                self.fx.api.publish_select(
                    SelectId::ThinkingSound,
                    self.settings.thinking_sound.label(),
                );
            }
            ApiEvent::Select(id, v) => self.fx.api.publish_select(id, &v),
            ApiEvent::MdnsTxtChanged(txt) => {
                if let Some(m) = &self.mdns {
                    m.set_txt(ESPHOME_SERVICE, txt);
                }
            }
            ApiEvent::Timer(t) => {
                if t.event == TimerEvent::Finished {
                    info!("timer '{}' finished", t.name);
                }
                let ev = match t.event {
                    TimerEvent::Started => HaTimerEvent::Started,
                    TimerEvent::Updated => HaTimerEvent::Updated,
                    TimerEvent::Cancelled => HaTimerEvent::Cancelled,
                    TimerEvent::Finished => HaTimerEvent::Finished,
                };
                self.dialog.on_ha_timer(ev, &mut self.fx);
                if let Some(s) = &self.fx.screen {
                    s.timer(ev, &t.id, t.is_active, t.seconds_left);
                }
            }
            ApiEvent::Restart => return Flow::Exit,
            // v0.9.0 holds HA's wake-word read until it is answered; the station has one model, always active.
            ApiEvent::ActiveWakeWords { request, .. } => self.fx.api.set_active_wake_words(
                Some(request),
                vec![WAKE_WORD_ID.to_owned()],
                None,
            ),
            other => debug!("api: {other:?}"),
        }
        Flow::Continue
    }

    fn on_announce(&mut self, req: AnnounceRequest) {
        let urls = media::announce_urls(req.preannounce_media_id, req.media_id);
        if req.start_conversation {
            // The announcement continues into a dialog: the claim cannot win it.
            self.cancel_arbitration();
        }
        self.dialog
            .on_announce(urls, req.start_conversation, &mut self.fx);
    }

    fn on_media_command(&mut self, req: MediaCommandRequest) {
        let volume = req.volume.filter(|&v| {
            let echo = self.fx.ha_echo.swallow(v, pulsar_core::now_ms());
            if echo {
                info!("media: HA volume {v} after a spoken level ignored");
            }
            !echo
        });
        let req = MediaRequest {
            command: req.command.map(media_cmd),
            volume,
            url: req.media_url,
            announcement: req.announcement == Some(true),
        };
        let sendspin = self.fx.sendspin_streaming();
        for action in media::media_actions(req, self.fx.music, self.fx.volume.shown(), sendspin) {
            match action {
                MediaAction::PlayMusic(url) => {
                    self.fx.player.play(Channel::Music, vec![url]);
                }
                MediaAction::Announce(url) => self.dialog.on_media_announce(url, &mut self.fx),
                MediaAction::SetVolume(v) => self.fx.set_volume(v),
                MediaAction::Resume => self.fx.player.resume(Channel::Music),
                MediaAction::Pause => self.fx.player.pause(Channel::Music),
                MediaAction::Stop => self.fx.player.stop(Channel::Music),
                MediaAction::SetMuted(m) => self.set_muted(m),
                MediaAction::LeaveSendspin => {
                    if let Some(ss) = &self.fx.sendspin {
                        ss.yield_to_local();
                    }
                }
            }
        }
        self.fx.publish_media();
    }

    /// Illuminance from the sensor task, published by pulsar's rule.
    pub fn on_lux(&mut self, v: f32) {
        self.lux = Some(v);
        // The ring's pulsar layers dim with the room (the floor is the compositor's); the
        // native templates keep their own brightness.
        if self.dimmer.update(v)
            && let Some(ring) = &self.fx.ring
        {
            ring.set_ambient(self.dimmer.factor());
        }
        let now = pulsar_core::now_ms();
        let (last, last_ms) = match self.lux_published {
            Some((l, ms)) => (Some(l), ms),
            None => (None, now),
        };
        if should_publish(v, last, now - last_ms) {
            self.fx
                .api
                .publish_sensor(SensorId::Illuminance, round_lux(v));
            self.lux_published = Some((v, now));
        }
    }

    /// The pairing code is a screen layer; `None` takes it off.
    fn show_pairing_code(&mut self, code: Option<String>) {
        if let Some(s) = &self.fx.screen {
            s.pairing_code(code);
        }
    }

    pub fn on_sendspin(&mut self, ev: SendspinEvent) {
        match ev {
            SendspinEvent::Stream(order) => {
                let active = order.is_some();
                if let Some(order) = order {
                    // As in pulsar: a start that was superseded or revoked must not touch the screen.
                    if order <= self.audio_start
                        || !self
                            .fx
                            .sendspin
                            .as_ref()
                            .is_some_and(|ss| ss.stream_is_current(order))
                    {
                        return;
                    }
                    self.audio_start = order;
                }
                self.ownership
                    .on_sendspin_stream(active, self.fx.music, pulsar_core::now_ms());
                if media::sendspin_stops_music(active, self.fx.music) {
                    self.fx.player.stop(Channel::Music);
                }
                self.update_screen(active);
            }
            SendspinEvent::Volume(v) => self.fx.set_volume(v),
            SendspinEvent::Mute(m) => self.set_muted(m),
            SendspinEvent::PairingWindow(open) => {
                self.pairing_prompt = open;
                // The owner reads the code off the screen to type it into the server: a code
                // shown stays until the library withdraws it; the window moves the dashes only.
                if self.pairing_code.is_none() {
                    self.show_pairing_code(open.then(|| "----".to_owned()));
                }
            }
            SendspinEvent::PairingCode(code) => {
                self.pairing_code = (!code.is_empty()).then_some(code);
                let code = self.pairing_code.clone();
                self.show_pairing_code(code);
            }
            SendspinEvent::Music(_) => return,
        }
        self.fx.publish_media();
    }

    fn on_switch(&mut self, id: SwitchId, on: bool) {
        match id {
            SwitchId::Microphones => {
                self.mics.set_switch(on);
                self.apply_mics();
                return;
            }
            SwitchId::VoiceIndication => {
                self.settings.voice_indication = on;
                self.store_settings();
                if let Some(r) = &self.fx.ring {
                    r.set_voice_indication(on);
                }
                if let Some(s) = &self.fx.screen {
                    s.set_voice_indication(on);
                }
            }
            SwitchId::WakeSound => {
                self.settings.wake_sound = on;
                self.store_settings();
                let url = if on { self.start_earcon.clone() } else { None };
                self.dialog.set_start_earcon(url);
                self.fx.api.publish_switch(id, on);
                return;
            }
            SwitchId::ClockSpokenNumbers => {
                self.settings.clock.spoken_numbers = on;
                self.store_settings();
                self.apply_clock();
            }
            SwitchId::NearestAnswers => {
                self.settings.nearest_station_answers = on;
                self.store_settings();
            }
            _ => {}
        }
        self.fx.api.publish_switch(id, on);
    }

    fn on_number(&mut self, id: NumberId, v: f32) {
        match id {
            NumberId::MicGain => {
                let Some(db) = settings::mic_gain_db(v) else {
                    return;
                };
                self.settings.mic_gain_db = db;
                self.fx.api.publish_number(id, db as f32);
            }
            NumberId::CommandOffset => {
                let Some(ms) = settings::command_offset_ms(v) else {
                    return;
                };
                self.settings.command_offset_ms = ms;
                self.fx.api.publish_number(id, ms as f32);
            }
            NumberId::FollowupDuration => {
                let Some(s) = settings::followup_s(v) else {
                    return;
                };
                self.settings.followup_s = s;
                self.dialog.set_followup_duration(s, &mut self.fx);
                self.fx.api.publish_number(id, s as f32);
            }
            NumberId::ClockScroll => {
                let Some(ms) = scroll_ms(v) else {
                    return;
                };
                self.settings.clock.text_speed_ms = ms;
                self.apply_clock();
                self.fx.api.publish_number(id, f32::from(ms));
            }
            NumberId::LedSpeed => {
                let v = v.clamp(0.25, 4.0);
                self.settings.led_speed = (v * 100.0).round() as u16;
                if let Some(ring) = &self.fx.ring {
                    ring.set_speed(v);
                }
                self.fx.api.publish_number(id, v);
            }
            NumberId::AssistGain => {
                let db = (v.round() as i32).clamp(-12, 12);
                self.settings.assist_gain_db = db;
                self.dialog.set_assist_gain(db, &mut self.fx);
                self.fx.api.publish_number(id, db as f32);
            }
            _ => {
                self.fx.api.publish_number(id, v);
                return;
            }
        }
        self.store_settings();
    }

    fn store_settings(&mut self) {
        self.fx
            .timers
            .set(Tick::SaveSettings, settings::SAVE_DELAY_MS);
    }

    pub fn flush_settings(&mut self) {
        self.fx.timers.cancel(Tick::SaveSettings);
        self.settings_file.flush(&self.settings);
    }
}

impl Fx {
    /// io.sdk shows the volume on the ring by itself.
    fn foreign_draw(&self) {
        if let Some(r) = &self.ring {
            r.foreign_draw();
        }
        if let Some(s) = &self.screen {
            s.foreign_draw();
        }
    }

    fn sendspin_streaming(&self) -> bool {
        self.sendspin
            .as_ref()
            .is_some_and(SendspinHandle::streaming)
    }

    fn publish_media(&self) {
        let st = match media::shown_state(self.announcing, self.music, self.sendspin_streaming()) {
            Shown::Idle => MediaState::Idle,
            Shown::Playing => MediaState::Playing,
            Shown::Paused => MediaState::Paused,
            // HA's ESPHome media player lacks ANNOUNCING (KeyError); ESPHome firmware sends PLAYING.
            Shown::Announcing => MediaState::Playing,
        };
        self.api
            .publish_media(st, self.volume.shown().unwrap_or(0.0), self.muted);
    }

    fn apply_gains(&self) {
        let g = media::channel_gains(self.muted, self.ducked);
        self.player.set_gain(Channel::Music, g.music);
        self.player.set_gain(Channel::Announce, g.announce);
        if let Some(ss) = &self.sendspin {
            ss.set_duck_gain(g.music);
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.apply_gains();
        if let (Some(ss), Some(v)) = (&self.sendspin, self.volume.shown()) {
            ss.report_volume(v, muted);
        }
    }

    fn transport(&self, t: TransportCmd) {
        let t = match t {
            TransportCmd::Play => Transport::Play,
            TransportCmd::Pause => Transport::Pause,
            TransportCmd::Next => Transport::Next,
            TransportCmd::Previous => Transport::Previous,
        };
        if !self.sendspin.as_ref().is_some_and(|ss| ss.transport(t)) {
            info!("{t:?}: no Sendspin queue to act on");
        }
    }

    /// Shown once the helper reports STREAM_MUSIC back.
    fn set_volume(&mut self, v: f32) {
        self.player.set_volume(v);
        self.volume.request(v, pulsar_core::now_ms());
        self.foreign_draw();
    }
}

impl Effects for Fx {
    fn music(&mut self, action: MusicAction) {
        let state = MusicState {
            music: self.music,
            sendspin_streaming: self.sendspin_streaming(),
            volume: self.volume.shown(),
            muted: self.muted,
        };
        if state.volume.is_none() && matches!(action, MusicAction::Volume { .. }) {
            warn!("volume step: STREAM_MUSIC volume unknown");
        }
        if let MusicAction::Level { volume, .. } = action {
            self.ha_echo.expect(volume, pulsar_core::now_ms());
        }
        for op in music_ops(action, &state) {
            match op {
                MusicOp::PausePlayer => self.player.pause(Channel::Music),
                MusicOp::ResumePlayer => self.player.resume(Channel::Music),
                MusicOp::Transport(t) => self.transport(t),
                MusicOp::Unmute => self.set_muted(false),
                MusicOp::SetVolume { volume, click } => {
                    self.set_volume(volume);
                    if click && let Some(sound) = &self.volume_click {
                        self.player.play(Channel::Announce, vec![sound.clone()]);
                    }
                }
            }
        }
        self.publish_media();
    }

    fn voice_subscribed(&self) -> bool {
        self.api.voice_subscribed()
    }

    fn start_run(&mut self, phrase: &str) -> u64 {
        self.api.voice_request_start(phrase)
    }

    fn stop_run(&mut self) {
        self.api.voice_request_stop();
    }

    fn answer_finished(&mut self, ok: bool) {
        self.api.voice_answer_finished(ok);
    }

    fn announce_finished(&mut self, ok: bool) {
        self.api.voice_announce_finished(ok);
    }

    fn set_streaming(&mut self, on: bool) {
        if on && !self.streaming {
            self.sent = SentAudio::default();
        } else if !on && self.streaming {
            info!("voice: sent {}", self.sent);
        }
        self.streaming = on;
    }

    fn play(&mut self, ch: Channel, urls: Vec<String>) -> PlayId {
        self.player.play(ch, urls)
    }

    fn play_pcm(&mut self, ch: Channel, urls: Vec<String>) -> PlayId {
        self.player.pcm(ch, urls)
    }

    fn stop_play(&mut self, ch: Channel) {
        self.player.stop(ch);
    }

    fn arm(&mut self, timer: Timer, ms: u64) {
        self.timers.set(Tick::Dialog(timer), ms);
    }

    fn cancel(&mut self, timer: Timer) {
        self.timers.cancel(Tick::Dialog(timer));
    }

    fn set_duck(&mut self, on: bool) {
        if self.ducked != on {
            self.ducked = on;
            self.apply_gains();
        }
    }

    fn set_announcing(&mut self, on: bool) {
        self.announcing = on;
        self.publish_media();
    }

    fn show(&mut self, ui: Ui) {
        if let Some(r) = &self.ring {
            r.show(ui);
        }
        if let Some(s) = &self.screen {
            s.show_ui(ui);
        }
    }

    fn speech_number(&mut self, text: &str) {
        if let Some(s) = &self.screen {
            s.speech_number(text);
        }
    }

    fn speech_number_gone(&mut self) {
        if let Some(s) = &self.screen {
            s.speech_number_gone();
        }
    }

    fn speech_boost(&mut self, id: PlayId, mb: i32) {
        self.player.boost(id, Channel::Announce, mb);
    }

    fn play_cue(&mut self, urls: Vec<String>) -> PlayId {
        self.player.cue(Channel::Announce, urls)
    }

    fn voice_command(&mut self, name: &str) {
        self.api.fire_event(EventId::VoiceCommand, name);
    }
}

fn media_cmd(cmd: MediaCommand) -> MediaCmd {
    match cmd {
        MediaCommand::Play => MediaCmd::Play,
        MediaCommand::Pause => MediaCmd::Pause,
        MediaCommand::Stop => MediaCmd::Stop,
        MediaCommand::Mute => MediaCmd::Mute,
        MediaCommand::Unmute => MediaCmd::Unmute,
        MediaCommand::Toggle => MediaCmd::Toggle,
        MediaCommand::VolumeUp => MediaCmd::VolumeUp,
        MediaCommand::VolumeDown => MediaCmd::VolumeDown,
        _ => MediaCmd::Other,
    }
}

fn log_voice_event(ev: Va, data: &HashMap<String, String>) {
    let get = |k: &str| data.get(k).map_or("", String::as_str);
    match ev {
        Va::SttEnd | Va::TtsStart => info!("voice: {ev:?} '{}'", get("text")),
        Va::IntentEnd => info!(
            "voice: {ev:?} continue={} speech={:?}",
            get("continue_conversation"),
            get("speech")
        ),
        Va::Error => warn!("voice: {ev:?} {}: {}", get("code"), get("message")),
        _ => info!("voice: {ev:?}"),
    }
}

fn va(ev: VaEvent) -> Va {
    match ev {
        VaEvent::Error => Va::Error,
        VaEvent::RunStart => Va::RunStart,
        VaEvent::RunEnd => Va::RunEnd,
        VaEvent::SttStart => Va::SttStart,
        VaEvent::SttEnd => Va::SttEnd,
        VaEvent::IntentStart => Va::IntentStart,
        VaEvent::IntentEnd => Va::IntentEnd,
        VaEvent::TtsStart => Va::TtsStart,
        VaEvent::TtsEnd => Va::TtsEnd,
        VaEvent::WakeWordStart => Va::WakeWordStart,
        VaEvent::WakeWordEnd => Va::WakeWordEnd,
        VaEvent::SttVadStart => Va::SttVadStart,
        VaEvent::SttVadEnd => Va::SttVadEnd,
        VaEvent::TtsStreamStart => Va::TtsStreamStart,
        VaEvent::TtsStreamEnd => Va::TtsStreamEnd,
        VaEvent::IntentProgress => Va::IntentProgress,
        VaEvent::Unknown(code) => {
            warn!("voice: unknown pipeline event {code}");
            Va::Other
        }
    }
}

fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_i64(pulsar_core::now_ms());
    h.finish()
}

/// Two decimals out: HA shows the f32 artefacts otherwise (1.60000002384186), while the sensor
/// resolves 0.2 lx.
fn round_lux(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}
