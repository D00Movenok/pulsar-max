use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use log::{info, warn};
use max_core::clock::{Clock, Face, Fonts, blank, colon_on, picture_step_ms, rest, temporary_ms};
use max_core::clockfont::{Font, Size, render_time};
use max_core::dialog::{HaTimerEvent, Ui};
use max_core::gifanim::{Animation, Reel, SMILE_ROUNDS};
use max_core::pixelfont::{Text, TextSize, layout_runs, temporary_text_ms};
use max_core::roll::{Roll, merge};
use max_core::screen::{FRAME_BYTES, Film, Frame, ScreenOwner, Source, Voice};
use max_core::spectrogram::{Analyzer, Spectrogram, Spectrum, Style};
use max_core::spectrum_sync::{MusicChunk, MusicSource, TapFormat};
use max_core::timers::{GRACE_MS, Timers, countdown, step_ms};

use crate::aaudio::monotonic_ns;
use crate::ring::RingTx;
use crate::sys::{self, FbMap};

const FB_NAME: &str = "YNDX LED screen";
const SETTLE_NS: i64 = 200_000;
/// Two holder pans: they push our frame while the guard goes on watching.
const PUSH_NS: i64 = 3_500_000;
/// ~0.6 s of the capture's 20 ms chunks.
const QUEUE_CHUNKS: usize = 32;
/// The speaker reference rate; the ring thread's music feed uses the same.
pub(crate) const SPEAKER_RATE: u32 = 48_000;
const POLL: Duration = Duration::from_millis(100);
/// A clock hunt lasts seconds; between its slices the run loop serves the audio feeds.
const GUARD_SLICE_NS: i64 = 10_000_000;
/// The lock is taken this long before io.sdk's clock is due: one of our own pans may have begun
/// just before and holds the lock up to 1.9 ms — past the tick — unless the holders are queued
/// first; the grid is known to a millisecond, the clock to a tenth of one.
const HOLD_BEFORE_NS: i64 = 2_500_000;
/// …and given up this long after the due moment: the tick lies in its first millisecond, and
/// io.sdk's pan, waiting for the lock, then runs.
const HOLD_AFTER_NS: i64 = 2_000_000;

/// Whether the holders may flood: a hunt with them is a second of hitches for anything that
/// moves — a voice film or a stock smile — so there the spin works alone and a lost race costs
/// one brief foreign frame.
#[derive(Clone, Copy)]
enum Hold {
    Always,
    /// Around io.sdk's due clock tick, in nanoseconds.
    Around(i64),
    Never,
}

const FONT_DIR: &str = "/data/data/com.yandex.io.sdk/files/system/frontal_animation/fonts";
const ANIM_DIR: &str = "/data/data/com.yandex.io.sdk/files/system/frontal_animation/25x16";

/// The idle picture's settings: the clock face HA picked.
pub type Rest = Clock;

fn load_font(size: Size) -> Option<Font> {
    let path = std::path::Path::new(FONT_DIR).join(size.file());
    let gif = match std::fs::read(&path) {
        Ok(gif) => gif,
        Err(e) => {
            warn!("screen: {}: {e}", path.display());
            return None;
        }
    };
    match Font::parse(&gif) {
        Ok(font) => Some(font),
        Err(e) => {
            warn!("screen: {}: {e}", path.display());
            None
        }
    }
}

fn load_anim(rel: &str) -> Result<Animation, String> {
    let gif = std::fs::read(std::path::Path::new(ANIM_DIR).join(rel))
        .map_err(|e| format!("{rel}: {e}"))?;
    Animation::parse(&gif).map_err(|e| format!("{rel}: {e}"))
}

/// The stock smiles as reels: the smile appears once, shimmers in rounds and winks after every
/// `SMILE_ROUNDS`-th; joy and surprise are single films.
fn face_reel(face: Face) -> Result<Reel, String> {
    match face {
        Face::Smile => Reel::new(
            Some(load_anim(
                "scenario_emotion/25x16_Smile_AnimateIn_Output.gif",
            )?),
            load_anim("scenario_emotion/25x16_Smile_Neutral_Output.gif")?,
            SMILE_ROUNDS,
            Some(load_anim("scenario_emotion/25x16_Smile_Wink_Output.gif")?),
        ),
        Face::Joy => Reel::new(None, load_anim("emotion/joy.gif")?.seamless_run(), 1, None),
        Face::Surprise => Reel::new(
            None,
            load_anim("emotion/surprise.gif")?.seamless_run(),
            1,
            None,
        ),
        // Only a stock face has a slot; the caller comes through `stock_index`.
        _ => Err("not a stock face".into()),
    }
}

/// A stock film of the voice assistant's states, loaded the first time it is asked for.
enum Loaded {
    /// Runs until the state changes.
    Loop(Reel),
    /// Runs once; the voice layer ends with it.
    Once(Animation),
}

/// The voice films. Listening opens with the stock's activation and its transition into the
/// listening loop (without the transition the orb jumps); the stock's other transition,
/// `04-listening-to-answer`, is left out: our dialogs pass through thinking before an answer.
fn load_film(film: Film) -> Result<Loaded, String> {
    Ok(match film {
        Film::Listening => Loaded::Loop(Reel::new(
            Some(
                load_anim("oknix/01-activation.gif")?
                    .then(load_anim("oknix/02-activation-to-listening.gif")?),
            ),
            load_anim("oknix/03-listening-loop.gif")?,
            1,
            None,
        )?),
        Film::Thinking => Loaded::Loop(Reel::new(
            None,
            load_anim("oknix/05-thinking-loop.gif")?,
            1,
            None,
        )?),
        Film::Speaking => Loaded::Loop(Reel::new(
            None,
            load_anim("oknix/06-answer-loop.gif")?,
            1,
            None,
        )?),
        Film::TimerBell => Loaded::Loop(Reel::new(
            None,
            load_anim("timer/25x16_timer_bell.gif")?,
            1,
            None,
        )?),
        Film::Error => Loaded::Once(load_anim("25x16_Error.gif")?),
        Film::Out => Loaded::Once(load_anim("oknix/00-out.gif")?),
    })
}

/// The station's clock fonts; a missing or broken size stays `None` and its face goes dark.
fn load_fonts() -> Fonts {
    Fonts {
        large: load_font(Size::Large),
        middle: load_font(Size::Middle),
        small: load_font(Size::Small),
    }
}

/// `clock_show_face` and `clock_show_text`: a face or the owner's text on screen for a while,
/// above the rest content.
enum Shown {
    Face(Face),
    Text { raw: String, laid: Box<Text> },
}

struct Overlay {
    shown: Shown,
    since_ms: i64,
    until_ms: i64,
    /// What the action asked for; a text layer's one pass is recounted when the speed or the
    /// size changes.
    seconds: i32,
}

/// The own text above the time, under the temporary layer.
struct OwnText {
    raw: String,
    laid: Text,
    since_ms: i64,
}

/// A still layer the daemon owns for a while: the pairing code.
struct Still {
    laid: Text,
    since_ms: i64,
}

/// The answer's number on screen: the stock's roll through its entry, rest and exit — or a
/// marquee, which shows as it is.
enum Number {
    Roll(Box<Roll>),
    Marquee { laid: Box<Text>, since_ms: i64 },
}

/// A laid number: the text and the columns of its characters' cells.
type LaidNumber = (Text, Vec<(usize, usize)>);

#[derive(Debug)]
enum Cmd {
    Show {
        style: Style,
        restart: bool,
        source: Source,
    },
    Hide,
    Rest(Rest),
    ShowFace {
        face: Option<Face>,
        seconds: i32,
    },
    Text(Option<String>),
    TextSpeed(u16),
    TextSize(TextSize),
    Timer {
        event: HaTimerEvent,
        id: String,
        active: bool,
        seconds_left: u32,
    },
    ClearTimers,
    ShowText {
        text: Option<String>,
        seconds: i32,
    },
    PairingCode(Option<String>),
    SpokenNumber(Option<String>),
    SpeechNumberGone,
    Ui(Ui),
    VoiceIndication(bool),
    ForeignDraw,
}

/// A chunk of audio for the spectrogram; the ring thread gets the same items, moved.
#[derive(Debug)]
pub(crate) enum Audio {
    Speaker(Vec<i16>),
    Music(MusicChunk),
}

pub struct ScreenHandle {
    tx: Option<Sender<Cmd>>,
    thread: Option<JoinHandle<()>>,
}

pub struct ReferenceFeed {
    tx: SyncSender<Audio>,
    active: Arc<AtomicBool>,
}

impl ReferenceFeed {
    pub fn wanted(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn send(&self, stereo: Vec<i16>) {
        let _ = self.tx.try_send(Audio::Speaker(stereo));
    }
}

/// Called on the audio thread: never waits.
pub struct MusicTap {
    tx: SyncSender<Audio>,
    active: Arc<AtomicBool>,
    format: Mutex<TapFormat>,
}

impl MusicTap {
    pub fn configure(&self, rate: u32, channels: u8, bits: u8) {
        let mut f = self
            .format
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *f = f.next(rate, channels, bits);
    }

    pub fn format(&self) -> Option<TapFormat> {
        if !self.active.load(Ordering::Relaxed) {
            return None;
        }
        self.format.try_lock().ok().map(|f| *f)
    }

    pub fn send(&self, before: TapFormat, taken: &[u8], finish_in_us: i64) {
        // A configure during the write: the bytes may belong to either stream.
        if self.format() != Some(before) {
            return;
        }
        if let Some(chunk) = before.chunk(taken, finish_in_us, monotonic_ns()) {
            let _ = self.tx.try_send(Audio::Music(chunk));
        }
    }
}

pub struct Inputs {
    rx: Receiver<Audio>,
    speaker: Arc<AtomicBool>,
    music: Arc<AtomicBool>,
}

pub fn feeds() -> (ReferenceFeed, MusicTap, Inputs) {
    let (tx, rx) = mpsc::sync_channel(QUEUE_CHUNKS);
    let speaker = Arc::new(AtomicBool::new(false));
    let music = Arc::new(AtomicBool::new(false));
    let reference = ReferenceFeed {
        tx: tx.clone(),
        active: speaker.clone(),
    };
    let tap = MusicTap {
        tx,
        active: music.clone(),
        format: Mutex::new(TapFormat::default()),
    };
    (reference, tap, Inputs { rx, speaker, music })
}

pub fn spawn(inputs: Inputs, ring: Option<RingTx>) -> Option<ScreenHandle> {
    let path = crate::ring::find_framebuffer(FB_NAME)?;
    let fb = match FbMap::open(&path, FRAME_BYTES) {
        Ok(f) => f,
        Err(e) => {
            warn!("screen: {}: {e}", path.display());
            return None;
        }
    };
    let holder = LockHolder::spawn(&path);
    let fonts = load_fonts();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("screen".into())
        .spawn(move || run(fb, holder, &rx, &inputs, fonts, ring))
        .map_err(|e| warn!("screen: thread: {e}"))
        .ok()?;
    info!("screen: {}", path.display());
    Some(ScreenHandle {
        tx: Some(tx),
        thread: Some(thread),
    })
}

impl ScreenHandle {
    pub fn show(&self, style: Style, restart: bool, source: Source) {
        self.send(Cmd::Show {
            style,
            restart,
            source,
        });
    }

    pub fn hide(&self) {
        self.send(Cmd::Hide);
    }

    pub fn rest(&self, rest: Rest) {
        self.send(Cmd::Rest(rest));
    }

    pub fn show_face(&self, face: Option<Face>, seconds: i32) {
        self.send(Cmd::ShowFace { face, seconds });
    }

    pub fn set_text(&self, text: Option<String>) {
        self.send(Cmd::Text(text));
    }

    pub fn set_text_speed(&self, ms: u16) {
        self.send(Cmd::TextSpeed(ms));
    }

    pub fn set_text_size(&self, size: TextSize) {
        self.send(Cmd::TextSize(size));
    }

    pub fn timer(&self, event: HaTimerEvent, id: &str, active: bool, seconds_left: u32) {
        self.send(Cmd::Timer {
            event,
            id: id.to_owned(),
            active,
            seconds_left,
        });
    }

    pub fn clear_timers(&self) {
        self.send(Cmd::ClearTimers);
    }

    pub fn show_text(&self, text: Option<String>, seconds: i32) {
        self.send(Cmd::ShowText { text, seconds });
    }

    pub fn pairing_code(&self, code: Option<String>) {
        self.send(Cmd::PairingCode(code));
    }

    pub fn speech_number(&self, text: &str) {
        self.send(Cmd::SpokenNumber(
            (!text.is_empty()).then(|| text.to_owned()),
        ));
    }

    /// Takes the number off at once (a cancel): the layer drops without an exit, and what is
    /// under it — the answer's film or the rest picture — shows the same frame.
    pub fn speech_number_gone(&self) {
        self.send(Cmd::SpeechNumberGone);
    }

    pub fn show_ui(&self, ui: Ui) {
        self.send(Cmd::Ui(ui));
    }

    pub fn set_voice_indication(&self, on: bool) {
        self.send(Cmd::VoiceIndication(on));
    }

    pub fn foreign_draw(&self) {
        self.send(Cmd::ForeignDraw);
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }
}

impl Drop for ScreenHandle {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Pans back to back while io.sdk's clock is due, so its pan waits until our frame is back in memory.
/// Two threads: the pan takes console_lock, a semaphore handed straight to a queued waiter.
struct LockHolder {
    until_ns: Arc<AtomicI64>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl LockHolder {
    fn spawn(path: &std::path::Path) -> Option<Self> {
        let until_ns = Arc::new(AtomicI64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for i in 0..2 {
            let fb = FbMap::open(path, FRAME_BYTES)
                .map_err(|e| warn!("screen: lock holder: {e}"))
                .ok()?;
            let (until, stopped) = (until_ns.clone(), stop.clone());
            let t = std::thread::Builder::new()
                .name(format!("screen-lock{i}"))
                .spawn(move || {
                    if let Err(e) = crate::sys::realtime_lowest() {
                        warn!("screen: lock holder priority: {e}");
                    }
                    while !stopped.load(Ordering::Relaxed) {
                        if monotonic_ns() < until.load(Ordering::Relaxed) {
                            let _ = fb.pan();
                        } else {
                            std::thread::park_timeout(POLL);
                        }
                    }
                })
                .map_err(|e| warn!("screen: lock holder: {e}"))
                .ok()?;
            threads.push(t);
        }
        Some(Self {
            until_ns,
            stop,
            threads,
        })
    }

    fn hold_until(&self, ns: i64) {
        self.until_ns.store(ns, Ordering::Relaxed);
        for t in &self.threads {
            t.thread().unpark();
        }
    }

    fn release(&self) {
        self.until_ns.store(0, Ordering::Relaxed);
    }

    fn holding(&self) -> bool {
        monotonic_ns() < self.until_ns.load(Ordering::Relaxed)
    }
}

impl Drop for LockHolder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

fn now_ms(ns: i64) -> i64 {
    ns / 1_000_000
}

struct Screen<'a> {
    fb: FbMap,
    inputs: &'a Inputs,
    owner: ScreenOwner,
    /// Kept over a hide: a resume continues the picture.
    spectrogram: Option<Spectrogram>,
    source: Option<Source>,
    speaker: Analyzer,
    music: MusicSource,
    spectra: Vec<(u64, Spectrum)>,
    error_logged: bool,
    in_memory: Frame,
    last_drawn: Frame,
    holder: Option<LockHolder>,
    overflow_logged: bool,
    fonts: Fonts,
    rest: Rest,
    /// Any select option or the owner's text on screen for a while, above the rest content.
    overlay: Option<Overlay>,
    /// The own text above the time, under the temporary layer.
    text: Option<OwnText>,
    /// The Sendspin pairing code: the top layer, over the voice films and music too.
    code: Option<Still>,
    /// The answer's number now on screen, above the voice films except the timer bell.
    number: Option<Number>,
    /// What the screen shows once the current roll's exit is over (`Some(None)`: nothing).
    pending: Option<Option<LaidNumber>>,
    /// The scroll step of the own text and the temporary layer's text.
    text_speed_ms: u16,
    /// The size of the own text and the temporary layer's text.
    text_size: TextSize,
    /// HA's timers: the map and the pick of the one to count down.
    timers: Timers,
    /// The stock smile reels: the outer `None` — not loaded yet, the inner — load failed.
    faces: [Option<Option<Reel>>; 3],
    /// When the current face was chosen; a stock face takes its frame from this clock, so a
    /// yield to io.sdk or music pauses the film without shifting it.
    rest_since_ms: i64,
    /// The voice films: the outer `None` — not loaded yet, the inner — load failed.
    films: Vec<Option<Option<Loaded>>>,
    /// Which voice film is showing and since when.
    voice: Voice,
    /// The computed idle picture; `None` — Stock, io.sdk draws its own clock.
    idle: Option<Frame>,
    /// The audio the ring thread also wants, forwarded after our own use.
    ring_tx: Option<RingTx>,
}

impl Screen<'_> {
    fn read(&mut self) -> Frame {
        let mut f = [0; FRAME_BYTES];
        self.fb.snapshot(&mut f);
        self.in_memory = f;
        f
    }

    fn write(&mut self, frame: &Frame) {
        self.in_memory = *frame;
        // Our own pan would queue behind the holders and leave io.sdk's memmove unwatched; theirs push it.
        if self.holder.as_ref().is_some_and(LockHolder::holding) {
            self.fb.store(frame);
            return;
        }
        match self.fb.show(frame) {
            Ok(()) => self.error_logged = false,
            Err(e) => {
                if !self.error_logged {
                    warn!("screen: pan: {e}");
                    self.error_logged = true;
                }
            }
        }
    }

    fn set_source(&mut self, source: Option<Source>) {
        if self.source == source {
            return;
        }
        self.source = source;
        self.inputs
            .speaker
            .store(source == Some(Source::Speaker), Ordering::Relaxed);
        self.inputs
            .music
            .store(source == Some(Source::Sendspin), Ordering::Relaxed);
        self.speaker.reset();
        self.music.stop();
        if source == Some(Source::Sendspin) {
            self.music.start(monotonic_ns());
        }
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Show {
                style,
                restart,
                source,
            } => {
                if !self.owner.showing() {
                    let current = self.read();
                    self.owner.start(&current);
                }
                let s = self
                    .spectrogram
                    .get_or_insert_with(|| Spectrogram::new(style));
                s.set_style(style);
                if restart {
                    s.reset();
                    self.speaker.reset();
                }
                self.set_source(Some(source));
            }
            Cmd::Hide => {
                self.release_lock();
                self.set_source(None);
                let (frame, _) = self.rest_now(now_ms(monotonic_ns()));
                if frame != self.idle {
                    self.idle = frame;
                    self.owner.set_idle(frame);
                }
                // A voice film or one of our layers keeps the screen: the rest picture comes
                // when it is gone.
                if !self.taken() {
                    self.stop_into_idle();
                }
            }
            Cmd::Rest(rest) => {
                if rest.face != self.rest.face {
                    self.rest_since_ms = now_ms(monotonic_ns());
                }
                // Before anything moves: a film loaded at its first showing stalls the whole
                // screen on the film's first frame.
                self.preload_films();
                self.rest = rest;
                self.picture_changed();
            }
            Cmd::ShowFace { face, seconds } => {
                let now = now_ms(monotonic_ns());
                self.overlay = face.map(|face| Overlay {
                    shown: Shown::Face(face),
                    since_ms: now,
                    until_ms: now + temporary_ms(seconds),
                    seconds,
                });
                self.picture_changed();
            }
            Cmd::Text(text) => {
                let now = now_ms(monotonic_ns());
                let laid = text.as_ref().and_then(|raw| self.lay(raw));
                self.text = laid.map(|laid| OwnText {
                    raw: text.unwrap_or_default(),
                    laid,
                    since_ms: now,
                });
                self.picture_changed();
            }
            Cmd::TextSpeed(ms) => {
                self.text_speed_ms = ms;
                self.lay_anew();
            }
            Cmd::TextSize(size) => {
                self.text_size = size;
                self.lay_anew();
            }
            Cmd::Timer {
                event,
                id,
                active,
                seconds_left,
            } => {
                // The screen thread stamps the event on its own monotonic clock.
                self.timers
                    .on(event, &id, active, seconds_left, now_ms(monotonic_ns()));
                self.picture_changed();
            }
            Cmd::ClearTimers => {
                // HA does not resend running timers after a reconnect: without the drop the
                // frozen countdown would sit over the clock until the daemon restarts.
                self.timers.clear();
                self.picture_changed();
            }
            Cmd::ShowText { text, seconds } => {
                let now = now_ms(monotonic_ns());
                let laid = text.as_ref().and_then(|raw| self.lay(raw));
                // The deadline is irrelevant when there is nothing to show.
                let until_ms = laid
                    .as_ref()
                    .map_or(now, |laid| now + temporary_text_ms(laid, seconds));
                self.overlay = laid.map(|laid| Overlay {
                    shown: Shown::Text {
                        raw: text.unwrap_or_default(),
                        laid: Box::new(laid),
                    },
                    since_ms: now,
                    until_ms,
                    seconds,
                });
                self.picture_changed();
            }
            Cmd::PairingCode(code) => {
                let laid = code.as_ref().and_then(|code| self.lay_code(code));
                self.code = laid.map(|laid| Still {
                    laid,
                    since_ms: now_ms(monotonic_ns()),
                });
                self.picture_changed();
            }
            Cmd::SpokenNumber(text) => {
                let now = now_ms(monotonic_ns());
                let laid = text.as_ref().and_then(|raw| self.lay_number_runs(raw));
                match laid {
                    // A marquee shows as it is: it replaces whatever is on screen at once, a
                    // roll too.
                    Some((laid, _)) if laid.moves() => {
                        self.number = Some(Number::Marquee {
                            laid: Box::new(laid),
                            since_ms: now,
                        });
                        self.pending = None;
                    }
                    other => {
                        let over = matches!(&self.number, Some(Number::Roll(r)) if r.over(now));
                        // A roll a command already sent away (`pending` is set then) is
                        // leaving: only the pending decision changes.
                        let leaving = matches!(&self.number, Some(Number::Roll(r)) if !over && self.pending.is_some());
                        if let Some(Number::Roll(roll)) = self.number.as_mut()
                            && !over
                        {
                            if !leaving {
                                roll.leaves(now);
                            }
                            self.pending = Some(other);
                        } else {
                            // Nothing on screen (a marquee is dropped at once, and a finished
                            // exit is as good as nothing): the number enters now.
                            self.number = other.map(|(still, runs)| {
                                Number::Roll(Box::new(Roll::enters(
                                    still.at(0).0,
                                    merge(runs),
                                    now,
                                )))
                            });
                            self.pending = None;
                        }
                    }
                }
                self.picture_changed();
            }
            Cmd::SpeechNumberGone => {
                // A cancel takes the layer off without the exit.
                self.number = None;
                self.pending = None;
                self.picture_changed();
            }
            Cmd::Ui(ui) => {
                self.voice.show(ui, now_ms(monotonic_ns()));
                // A number holds the screen past the dialog: the out film's tail would show
                // after the number, so the dialog ends without it.
                if ui == Ui::Idle && self.number_on_screen() && self.voice.film() == Some(Film::Out)
                {
                    self.voice.clear();
                }
                self.picture_changed();
            }
            Cmd::VoiceIndication(on) => {
                self.voice.set_voice_indication(on);
                self.picture_changed();
            }
            Cmd::ForeignDraw => self.owner.foreign_draw(now_ms(monotonic_ns())),
        }
    }

    fn release_lock(&self) {
        if let Some(h) = &self.holder {
            h.release();
        }
    }

    /// `stop`'s frame goes back on screen and stays the last drawn frame: the idle picture
    /// after music, io.sdk's saved clock when `Stock` is chosen.
    fn stop_into_idle(&mut self) {
        if let Some(f) = self.owner.stop(now_ms(monotonic_ns())) {
            self.write(&f);
            self.last_drawn = f;
        }
    }

    fn hide_idle(&mut self) {
        self.release_lock();
        self.stop_into_idle();
    }

    /// A stock face, loaded from the stock's files the first time it is asked for; `None` when they
    /// are missing or broken (one warning per face, then dark).
    fn face_reel_of(&mut self, face: Face) -> Option<&Reel> {
        let i = face.stock_index()?;
        let slot = &mut self.faces[i];
        slot.get_or_insert_with(|| match face_reel(face) {
            Ok(reel) => Some(reel),
            Err(e) => {
                warn!("screen: {}: {e}", face.label());
                None
            }
        })
        .as_ref()
    }

    /// The clock raster of the selected size: the digits and colon come from it, the letters are
    /// thin cells of the digits' height.
    fn digits(&self) -> Option<&Font> {
        match self.text_size {
            TextSize::Middle => self.fonts.middle.as_ref(),
            TextSize::Large => self.fonts.large.as_ref(),
        }
    }

    /// Lay the text with the current speed and size.
    fn lay(&self, raw: &str) -> Option<Text> {
        Text::layout(raw, self.text_speed_ms, self.text_size, self.digits())
    }

    /// The pairing code in the Middle raster: six characters always stand as two lines of
    /// three, «123» over «456», even when narrow ones would fit one line.
    fn lay_code(&self, code: &str) -> Option<Text> {
        let text: String = if code.chars().count() == 6 {
            code.chars()
                .take(3)
                .chain(std::iter::once(' '))
                .chain(code.chars().skip(3))
                .collect()
        } else {
            code.to_owned()
        };
        Text::layout(
            &text,
            self.text_speed_ms,
            TextSize::Middle,
            self.fonts.middle.as_ref(),
        )
    }

    /// The number laid out with the runs of its characters' cells. Large digits are tall: a
    /// number too wide for one Large line is laid out again in the Middle raster (it may still
    /// end a marquee). Small's raster is of another height, so its digits come out X11, as
    /// with the own text.
    fn lay_number_runs(&self, text: &str) -> Option<LaidNumber> {
        if self.rest.size == Size::Large {
            let laid = layout_runs(
                text,
                self.text_speed_ms,
                TextSize::Large,
                self.fonts.large.as_ref(),
            );
            match laid {
                Some((t, _)) if t.moves() => {
                    return layout_runs(
                        text,
                        self.text_speed_ms,
                        TextSize::Middle,
                        self.fonts.middle.as_ref(),
                    );
                }
                other => return other,
            }
        }
        layout_runs(
            text,
            self.text_speed_ms,
            TextSize::Middle,
            self.fonts.get(self.rest.size),
        )
    }

    /// Lay both texts anew by their raw strings after a speed or size change, keeping when each
    /// began — except the own text's pass, which starts over when the text becomes a marquee;
    /// a text layer's one pass is recounted at the new layout. An expired layer is left as it
    /// is: re-laying it would recount its deadline into the future and bring it back.
    fn lay_anew(&mut self) {
        if let Some(mut text) = self.text.take() {
            if let Some(laid) = self.lay(&text.raw) {
                // A text that begins to move has no phase to keep: start its pass now, or a text
                // set long ago opens anywhere in the period — in the blank gap too.
                if laid.moves() && !text.laid.moves() {
                    text.since_ms = now_ms(monotonic_ns());
                }
                text.laid = laid;
            }
            self.text = Some(text);
        }
        if let Some(mut o) = self.overlay.take() {
            // Re-lay only a layer still showing: the overlay is never cleared by time, and a
            // recounted deadline on an ended layer would bring the text back.
            if now_ms(monotonic_ns()) < o.until_ms
                && let Shown::Text { raw, laid } = &mut o.shown
                && let Some(new) = self.lay(raw)
            {
                **laid = new;
                // One pass is recounted at the new layout, from when the layer began.
                o.until_ms = o.since_ms + temporary_text_ms(laid, o.seconds);
            }
            self.overlay = Some(o);
        }
    }

    /// Whether the temporary layer shows a face right now: it covers the own text.
    fn face_layer_active(&self, now: i64) -> bool {
        matches!(
            &self.overlay,
            Some(o) if now < o.until_ms && matches!(o.shown, Shown::Face(_))
        )
    }

    /// The answer's number layer is up — a roll through its phases, or a marquee — with every
    /// face but `Off`, where numbers are not shown, as upstream's.
    fn number_on_screen(&self) -> bool {
        self.number.is_some() && self.rest.face != Face::Off
    }

    /// The screen is taken by our own layer: the pairing code, a number on screen, or a voice
    /// film.
    fn taken(&self) -> bool {
        self.code.is_some() || self.number_on_screen() || self.voice.film().is_some()
    }

    /// The rest picture right now and when it changes next: a timer's countdown, then the
    /// temporary layer, then the own text, then the select's face.
    fn rest_now(&mut self, now: i64) -> (Option<Frame>, Option<Duration>) {
        // An HA timer's countdown sits above everything of the rest. `keep()` draws the voice
        // films and the timer bell before it reaches this, and returns earlier under music. In
        // `Stock` the daemon takes the screen for the countdown as it does for a voice film —
        // the stock shows its timers over its clock too — and hands it back when the last
        // timer is gone.
        if let Some((_, shown)) = self.timers.pick(now) {
            let (hi, lo) = countdown(shown.left_ms);
            let frame = match self.fonts.get(self.rest.size) {
                Some(font) => render_time(font, hi, lo, true, false),
                None => blank(),
            };
            let until = if shown.left_ms > 0 {
                step_ms(shown.left_ms)
            } else {
                // Holding at zero: the rest of the grace is the deadline.
                u64::try_from(GRACE_MS + shown.left_ms).unwrap_or(0)
            };
            return (Some(frame), Some(Duration::from_millis(until)));
        }
        if let Some(o) = &self.overlay
            && now < o.until_ms
            && let Shown::Text { laid, .. } = &o.shown
        {
            let (frame, until) = laid.at((now - o.since_ms).max(0) as u64);
            let until = until.min(u64::try_from(o.until_ms - now).unwrap_or(u64::MAX));
            return (Some(frame), Some(Duration::from_millis(until)));
        }
        // A face in the temporary layer covers the own text.
        if let Some(text) = self.text.as_ref().filter(|_| !self.face_layer_active(now)) {
            let (frame, until) = text.laid.at((now - text.since_ms).max(0) as u64);
            return (Some(frame), Some(Duration::from_millis(until)));
        }
        let (clock, since_ms, over_ms) = match &self.overlay {
            Some(o) if now < o.until_ms => (
                Clock {
                    face: match &o.shown {
                        Shown::Face(face) => *face,
                        Shown::Text { .. } => self.rest.face,
                    },
                    ..self.rest
                },
                o.since_ms,
                Some(o.until_ms - now),
            ),
            _ => (self.rest, self.rest_since_ms, None),
        };
        if clock.face.stock_index().is_some() {
            // A stock face is a film: its frame comes from the clock, its deadline from the frames.
            return match self.face_reel_of(clock.face) {
                Some(reel) => {
                    let (frame, until) = reel.at((now - since_ms).max(0) as u64);
                    (Some(*frame), Some(Duration::from_millis(until)))
                }
                // The stock's files are missing: dark until the film is over or the next poll.
                None => (
                    Some(blank()),
                    Some(over_ms.map_or(POLL, |ms| Duration::from_millis(ms as u64))),
                ),
            };
        }
        let (h, m, ms) = sys::local_time();
        let frame = rest(&clock, &self.fonts, h, m, colon_on(clock.colon_blink, ms));
        let until = [
            picture_step_ms(&clock, ms),
            over_ms.map(u64::try_from).and_then(Result::ok),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(Duration::from_millis);
        (frame, until)
    }

    /// The picture's source changed: show it now — the voice layer's frame, the code's or number's
    /// frame, or the rest picture without music.
    fn picture_changed(&mut self) {
        if self.taken() || self.source.is_none() {
            self.keep();
        }
    }

    /// The voice films, loaded from the stock's files at the first `Cmd::Rest`, in `Stock` too:
    /// no film begins with a load.
    fn preload_films(&mut self) {
        for film in Film::ALL {
            let _ = self.film_of(film);
        }
    }

    /// A voice film, loaded from the stock's files the first time it is asked for; `None` when
    /// they are missing or broken (one warning per film).
    fn film_of(&mut self, film: Film) -> Option<&Loaded> {
        self.films[film.index()]
            .get_or_insert_with(|| match load_film(film) {
                Ok(loaded) => Some(loaded),
                Err(e) => {
                    warn!("screen: voice film {e}");
                    None
                }
            })
            .as_ref()
    }

    /// The voice layer's frame by the clock and how long until it changes; `None` when the film's
    /// files are missing or broken (one warning per film) or the film is over.
    fn voice_frame(&mut self, now: i64) -> Option<(Frame, Duration)> {
        let film = self.voice.film()?;
        let t = (now - self.voice.since_ms()).max(0) as u64;
        let loaded = self.film_of(film)?;
        Some(match loaded {
            Loaded::Loop(reel) => {
                let (frame, until) = reel.at(t);
                (*frame, Duration::from_millis(until))
            }
            Loaded::Once(film) => {
                let (i, until) = film.at_once(t)?;
                (film.frames()[i], Duration::from_millis(until))
            }
        })
    }

    /// Takes the screen if needed, feeds the owner a picture and puts it back when io.sdk has
    /// drawn over it; nothing is written while io.sdk's overlay has the screen.
    fn push_frame(&mut self, now: i64, f: &Frame) {
        let current = self.read();
        if !self.owner.showing() {
            self.owner.start(&current);
        }
        if let Some(drawn) = self.owner.frame(now, &current, f) {
            self.last_drawn = drawn;
            if self.in_memory != drawn {
                self.write(&drawn);
            }
        }
    }

    /// The picture other than the spectrogram — the voice layer's frame, the code's or number's
    /// frame, or the rest picture — and how long until it changes. `None`: music without a voice
    /// film, the code or a number on screen, `Stock`, or no deadline.
    fn keep(&mut self) -> Option<Duration> {
        let now = now_ms(monotonic_ns());
        if self.voice.ended(now) {
            self.voice.clear();
        }
        // The roll's exit is over: the layer empties, or a pending number enters at once — before
        // any layer decides, else the frame the exit ends on would show the rest picture for a
        // term and `Stock` would be handed to io.sdk and taken back.
        if let Some(Number::Roll(roll)) = &self.number
            && roll.over(now)
        {
            match self.pending.take() {
                Some(Some((laid, runs))) => {
                    self.number = Some(Number::Roll(Box::new(Roll::enters(
                        laid.at(0).0,
                        merge(runs),
                        now,
                    ))));
                }
                _ => self.number = None,
            }
        }
        // The pairing code is the top layer: over the bell, the number, the films, music too.
        if let Some(code) = self.code.as_ref() {
            let (f, until) = code.laid.at((now - code.since_ms).max(0) as u64);
            self.push_frame(now, &f);
            return Some(Duration::from_millis(until).min(POLL));
        }
        let layer = self.voice_frame(now);
        // The film's files are missing or broken: the layer stays empty, and music or the rest
        // picture go on as without a film.
        if self.voice.film().is_some() && layer.is_none() {
            self.voice.clear();
        }
        // The timer bell stands over the number; the other films only when no number covers
        // them.
        let bell = self.voice.film() == Some(Film::TimerBell);
        if let Some((f, until)) = layer.filter(|_| bell || !self.number_on_screen()) {
            self.push_frame(now, &f);
            return Some(until);
        }
        if let Some(number) = self.number.as_ref().filter(|_| self.number_on_screen()) {
            let (f, until) = match number {
                Number::Roll(roll) => {
                    let (f, until) = roll.at(now);
                    // At rest the frame is fed again every poll, like any still picture.
                    (f, until.unwrap_or(POLL))
                }
                Number::Marquee { laid, since_ms } => {
                    let (f, until) = laid.at((now - since_ms).max(0) as u64);
                    (f, Duration::from_millis(until).min(POLL))
                }
            };
            self.push_frame(now, &f);
            return Some(until);
        }
        if self.source.is_some() {
            return None;
        }
        let (next, until) = self.rest_now(now);
        let Some(f) = next else {
            // A shown face is over and the choice is Stock: the screen goes back to io.sdk.
            if self.owner.showing() {
                self.idle = None;
                self.owner.set_idle(None);
                self.hide_idle();
            }
            return until;
        };
        if next != self.idle {
            self.idle = next;
            self.owner.set_idle(next);
        }
        self.push_frame(now, &f);
        // A still picture is fed again after a poll at most: the owner guards only a picture
        // fed within its fresh limit, and without the feed io.sdk's clock takes a temporary
        // face or text for its whole time.
        until.map(|d| d.min(POLL))
    }

    fn watching(&self, ms: i64) -> bool {
        self.owner.watch(ms).is_some_and(|w| w.contains(&ms))
    }

    /// io.sdk's memmove may still be landing when we see its first bytes.
    fn settle(&mut self, ours: &Frame) {
        let end = monotonic_ns() + SETTLE_NS;
        while monotonic_ns() < end {
            if self.fb.differs(ours) {
                self.fb.store(ours);
            }
            std::hint::spin_loop();
        }
    }

    /// A voice film, a stock smile or the owner's text is running: the picture moves. A shown
    /// face counts while it is on screen, the chosen one the rest of the time. The countdown is
    /// a static picture for the holders, like the blinking colon — a tick over it would flash.
    /// The pairing code stands still unless its layout ended a marquee.
    fn moving(&self, now_ms: i64) -> bool {
        // The code is the top layer: whatever keep() draws, it is the code.
        if let Some(code) = self.code.as_ref() {
            return code.laid.moves();
        }
        // The bell is drawn over the number, so the picture moves with the film.
        if self.voice.film() == Some(Film::TimerBell) {
            return true;
        }
        if self.number_on_screen() {
            return match self.number.as_ref() {
                Some(Number::Roll(roll)) => roll.moving(now_ms),
                Some(Number::Marquee { laid, .. }) => laid.moves(),
                None => false,
            };
        }
        // Past the layers above, `taken` here is only the other voice films.
        if self.taken() {
            return true;
        }
        if self.source.is_none() && self.timers.pick(now_ms).is_some() {
            return false;
        }
        if let Some(o) = self.overlay.as_ref().filter(|o| now_ms < o.until_ms) {
            match &o.shown {
                Shown::Face(face) => return face.stock_index().is_some(),
                Shown::Text { laid, .. } => return laid.moves(),
            }
        }
        if let Some(text) = &self.text {
            return text.laid.moves();
        }
        self.rest.face.stock_index().is_some()
    }

    fn hold_lock(&self, until_ns: i64) {
        if let Some(h) = &self.holder {
            h.hold_until(until_ns);
        }
    }

    /// Spins: our frame back in memory before io.sdk's pan copies it means the clock never shows.
    /// Hunting, the lock is held for the whole spin. On a known grid (`Hold::Around` — io.sdk's
    /// due tick) only around the due moment: every holder pan is a frame to the LED
    /// controller, which shows each one, so a long run of them plays back as a hitch in whatever
    /// moves on the screen.
    fn guard_until(&mut self, end_ns: i64, tick_ns: Option<i64>, hold: Hold) {
        let (hold_from_ns, hold_until_ns, catch_hold) = match hold {
            Hold::Always => {
                self.hold_lock(end_ns);
                (None, end_ns, true)
            }
            Hold::Around(due) => (Some(due - HOLD_BEFORE_NS), due + HOLD_AFTER_NS, false),
            // The holders are not touched at all: not to take the lock, not to release one.
            Hold::Never => (None, end_ns, false),
        };
        let mut held = hold_from_ns.is_none();
        loop {
            if !held && hold_from_ns.is_some_and(|from| monotonic_ns() >= from) {
                self.hold_lock(hold_until_ns);
                held = true;
            }
            if self.fb.differs(&self.in_memory) {
                let mut current = [0; FRAME_BYTES];
                let took = self.in_memory == self.last_drawn;
                if took {
                    let ours = self.last_drawn;
                    self.fb.take_over(&mut current, &ours);
                } else {
                    self.fb.snapshot(&mut current);
                }
                let ms = now_ms(monotonic_ns());
                match self.owner.guard(ms, &current) {
                    Some(f) => {
                        self.settle(&f);
                        // On a known grid the holders run on to their due bound without this.
                        if catch_hold {
                            self.hold_lock(monotonic_ns() + PUSH_NS);
                        }
                        self.write(&f);
                        return;
                    }
                    None if took => self.write(&current),
                    None => self.in_memory = current,
                }
                if !self.watching(ms) {
                    // `Hold::Never` does not touch the holders at all.
                    if !matches!(hold, Hold::Never) {
                        self.release_lock();
                    }
                    return;
                }
            }
            let ns = monotonic_ns();
            if ns >= end_ns || tick_ns.is_some_and(|t| ns >= t) {
                return;
            }
            std::hint::spin_loop();
        }
    }

    fn draw(&mut self, spectrum: Option<&Spectrum>) {
        // One of our layers has the screen: the spectrogram goes on when it is gone.
        if self.taken() {
            return;
        }
        let Some(s) = self.spectrogram.as_mut() else {
            return;
        };
        let next = s.render(spectrum);
        let current = self.read();
        if let Some(f) = self.owner.frame(now_ms(monotonic_ns()), &current, &next) {
            self.write(&f);
            self.last_drawn = f;
        }
    }

    fn audio(&mut self, audio: Audio) {
        match (&audio, self.source) {
            (Audio::Speaker(chunk), Some(Source::Speaker)) => {
                let mut spectra = std::mem::take(&mut self.spectra);
                spectra.clear();
                self.speaker.push(chunk, &mut spectra);
                for (_, s) in &spectra {
                    self.draw(Some(s));
                }
                self.spectra = spectra;
            }
            (Audio::Music(chunk), Some(Source::Sendspin)) => {
                let kept = self.music.push(chunk);
                if !kept && !self.overflow_logged {
                    warn!("screen: spectrum queue overflow");
                }
                self.overflow_logged = !kept;
            }
            _ => {}
        }
        // The ring draws the same sound; the unbounded channel never blocks this thread.
        if let Some(tx) = &self.ring_tx {
            tx.audio(audio);
        }
    }

    fn tick(&mut self, now_ns: i64) {
        let spectrum = self.music.tick(now_ns);
        self.draw(spectrum.as_ref());
    }
}

fn run(
    fb: FbMap,
    holder: Option<LockHolder>,
    cmds: &Receiver<Cmd>,
    inputs: &Inputs,
    fonts: Fonts,
    ring_tx: Option<RingTx>,
) {
    // A preempted guard lets the lock holder's next pan push io.sdk's clock itself.
    if let Err(e) = crate::sys::realtime_lowest() {
        warn!("screen: priority: {e}");
    }
    let mut screen = Screen {
        fb,
        inputs,
        owner: ScreenOwner::default(),
        spectrogram: None,
        source: None,
        speaker: Analyzer::new(SPEAKER_RATE),
        music: MusicSource::default(),
        spectra: Vec::new(),
        error_logged: false,
        in_memory: [0; FRAME_BYTES],
        last_drawn: [0; FRAME_BYTES],
        holder,
        overflow_logged: false,
        fonts,
        rest: Rest::default(),
        overlay: None,
        text: None,
        code: None,
        number: None,
        pending: None,
        text_speed_ms: Rest::default().text_speed_ms,
        text_size: Rest::default().text_size,
        timers: Timers::default(),
        faces: [None, None, None],
        rest_since_ms: 0,
        // `vec![None; Film::COUNT]` needs `Clone`, which `Loaded` is not.
        films: (0..Film::COUNT).map(|_| None).collect(),
        voice: Voice::default(),
        idle: None,
        ring_tx,
    };
    let mut audio_open = true;
    // 0 — recalculate now.
    let mut rest_due_ns: i64 = 0;
    loop {
        loop {
            match cmds.try_recv() {
                Ok(cmd) => {
                    screen.command(cmd);
                    rest_due_ns = 0;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    screen.command(Cmd::Hide);
                    return;
                }
            }
        }
        let ns = monotonic_ns();
        let tick = screen.music.next_tick_ns();
        if tick.is_some_and(|t| t <= ns) {
            screen.tick(ns);
            continue;
        }
        if ns >= rest_due_ns {
            // keep() feeds the rest picture; None — music, Stock or no deadline — means: look again after a poll.
            let wait = screen.keep().unwrap_or(POLL).max(Duration::from_millis(1));
            rest_due_ns = ns + i64::try_from(wait.as_nanos()).unwrap_or(100_000_000);
        }
        let ms = now_ms(ns);
        let watch = screen.owner.watch(ms);
        // The next rest frame ends a guard slice: a stock face runs at its own pace under a hunt.
        let slice_end = Some(tick.unwrap_or(rest_due_ns).min(rest_due_ns));
        if let Some(w) = watch.as_ref().filter(|w| w.contains(&ms)) {
            let end_ns = w.end * 1_000_000;
            // A moving picture must not be flooded: see `Hold`.
            let hold = match screen.owner.clock_tick_ms(ms) {
                Some(due) => Hold::Around(due * 1_000_000),
                None if screen.moving(ms) => Hold::Never,
                None => Hold::Always,
            };
            // Audio waits out a known window: a draw there could meet the tick unguarded.
            if !screen.owner.hunting(ms) {
                screen.guard_until(end_ns, slice_end, hold);
                continue;
            }
            if audio_open {
                match inputs.rx.try_recv() {
                    Ok(audio) => {
                        screen.audio(audio);
                        continue;
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => audio_open = false,
                }
            }
            screen.guard_until(end_ns.min(ns + GUARD_SLICE_NS), slice_end, hold);
            continue;
        }
        let until_watch = watch
            .filter(|w| w.start > ms)
            .map(|w| Duration::from_millis(u64::try_from(w.start - ms).unwrap_or(0)));
        let until_tick = tick.map(|t| Duration::from_nanos(u64::try_from(t - ns).unwrap_or(0)));
        let until_rest = Some(Duration::from_nanos(
            u64::try_from((rest_due_ns - ns).max(0)).unwrap_or(0),
        ));
        let wait = [until_watch, until_tick, until_rest]
            .into_iter()
            .flatten()
            .fold(POLL, Duration::min);
        if audio_open {
            match inputs.rx.recv_timeout(wait) {
                Ok(audio) => screen.audio(audio),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => audio_open = false,
            }
            continue;
        }
        match cmds.recv_timeout(wait) {
            Ok(cmd) => {
                screen.command(cmd);
                rest_due_ns = 0;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                screen.command(Cmd::Hide);
                return;
            }
        }
    }
}
