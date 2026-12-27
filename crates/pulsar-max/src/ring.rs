use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use log::{debug, info, warn};
use max_core::dialog::Ui;
use max_core::ledpattern::{LEDS, Pattern};
use max_core::music_spectrum::{MUSIC_STALE_MS, MusicFeed, MusicFrame};
use max_core::ring::{FILES, Output, Patterns, REASSERT_MS, Ring};
use max_core::screen::Viz;

use crate::screen::{Audio as RingAudio, SPEAKER_RATE};

const STOCK_PATTERNS: &str = "/data/data/com.yandex.io.sdk/files/system/ledpatterns";
const FB_NAME: &str = "YNDX LED ring";
const IDLE_WAIT: Duration = Duration::from_secs(1);
/// One `MusicFeed` frame per 512 resampled samples at 16 kHz: the gap between the play times
/// of consecutive Sendspin frames of one chunk.
const MUSIC_FRAME_NS: i64 = 32_000_000;

#[derive(Debug)]
enum Cmd {
    Show(Ui),
    Muted(bool),
    VoiceIndication(bool),
    ForeignDraw,
    Light {
        on: bool,
        color: [u8; 3],
        brightness: f32,
        effect: String,
        transition_ms: u32,
    },
    LedShow {
        effect: String,
        color: [u8; 3],
        seconds: i32,
    },
    ClearShow,
    Speed(f32),
    Viz(Viz),
    Ambient(f32),
    Playing(bool),
    Audio(RingAudio),
    Quit,
}

/// A clone of the ring's sender for the screen thread, which forwards its audio chunks. Not
/// `RingHandle`: that one joins the thread on drop and stays unique.
#[derive(Clone)]
pub(crate) struct RingTx(Sender<Cmd>);

impl RingTx {
    /// The channel is unbounded, so the screen never blocks on this.
    pub(crate) fn audio(&self, audio: RingAudio) {
        let _ = self.0.send(Cmd::Audio(audio));
    }
}

pub struct RingHandle {
    tx: Option<Sender<Cmd>>,
    thread: Option<JoinHandle<()>>,
}

pub fn spawn() -> Option<RingHandle> {
    let path = find_framebuffer(FB_NAME)?;
    let fb = match OpenOptions::new().write(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            warn!("ring: {}: {e}", path.display());
            return None;
        }
    };
    let ring = Ring::new(load_patterns(Path::new(STOCK_PATTERNS)));
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("ring".into())
        .spawn(move || run(ring, &fb, &rx))
        .map_err(|e| warn!("ring: thread: {e}"))
        .ok()?;
    info!("ring: {}", path.display());
    Some(RingHandle {
        tx: Some(tx),
        thread: Some(thread),
    })
}

impl RingHandle {
    pub fn show(&self, ui: Ui) {
        self.send(Cmd::Show(ui));
    }

    pub fn set_muted(&self, muted: bool) {
        self.send(Cmd::Muted(muted));
    }

    pub fn set_voice_indication(&self, on: bool) {
        self.send(Cmd::VoiceIndication(on));
    }

    pub fn foreign_draw(&self) {
        self.send(Cmd::ForeignDraw);
    }

    pub fn set_light(
        &self,
        on: bool,
        color: [u8; 3],
        brightness: f32,
        effect: &str,
        transition_ms: u32,
    ) {
        self.send(Cmd::Light {
            on,
            color,
            brightness,
            effect: effect.to_owned(),
            transition_ms,
        });
    }

    pub fn show_temporary(&self, effect: &str, color: [u8; 3], seconds: i32) {
        self.send(Cmd::LedShow {
            effect: effect.to_owned(),
            color,
            seconds,
        });
    }

    pub fn clear_temporary(&self) {
        self.send(Cmd::ClearShow);
    }

    pub fn set_speed(&self, k: f32) {
        self.send(Cmd::Speed(k));
    }

    pub fn set_viz(&self, viz: Viz) {
        self.send(Cmd::Viz(viz));
    }

    pub fn set_ambient(&self, factor: f32) {
        self.send(Cmd::Ambient(factor));
    }

    pub fn set_playing(&self, playing: bool) {
        self.send(Cmd::Playing(playing));
    }

    /// A clone of the sender for the screen thread.
    pub(crate) fn tx(&self) -> Option<RingTx> {
        self.tx.as_ref().map(|tx| RingTx(tx.clone()))
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }
}

impl Drop for RingHandle {
    fn drop(&mut self) {
        // The screen thread holds a clone: without the explicit quit the channel would stay
        // connected and the join would never end.
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Cmd::Quit);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(crate) fn find_framebuffer(name: &str) -> Option<PathBuf> {
    let dir = std::fs::read_dir("/sys/class/graphics").ok()?;
    let found = dir
        .filter_map(Result::ok)
        .find(|e| std::fs::read_to_string(e.path().join("name")).is_ok_and(|n| n.trim() == name));
    match found {
        Some(e) => Some(Path::new("/dev/graphics").join(e.file_name())),
        None => {
            warn!("no '{name}' framebuffer");
            None
        }
    }
}

fn load_patterns(dir: &Path) -> Patterns {
    let mut patterns = Patterns::default();
    for (role, file) in FILES {
        let path = dir.join(file);
        let parsed = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| Pattern::parse(&text));
        match parsed {
            Ok(p) => patterns.set(role, p),
            Err(e) => warn!("ring: {}: {e}", path.display()),
        }
    }
    patterns
}

/// A Sendspin frame waiting for the moment its sound plays.
struct Queued {
    at_ns: i64,
    frame: MusicFrame,
}

/// Applies the queued frames whose sound has begun; a frame more than `MUSIC_STALE_MS` behind
/// its play time is dropped, as if there was no music.
fn apply_due(queue: &mut VecDeque<Queued>, ring: &mut Ring, now_ms: u64) {
    let now = now_ms as i64;
    while queue.front().is_some_and(|q| q.at_ns / 1_000_000 <= now) {
        let Some(q) = queue.pop_front() else {
            break;
        };
        if now - q.at_ns / 1_000_000 <= MUSIC_STALE_MS {
            ring.music(q.frame, true, now_ms);
        }
    }
}

fn run(mut ring: Ring, fb: &File, rx: &Receiver<Cmd>) {
    // CLOCK_MONOTONIC, like the play times of the Sendspin chunks.
    let now = || u64::try_from(pulsar_core::now_ms()).unwrap_or(u64::MAX);
    let mut output = Output::default();
    // Two feeds: the speaker reference and the Sendspin stream arrive interleaved and at
    // different rates — one feed would restart its stream on every other chunk.
    let mut feed_music = MusicFeed::new();
    let mut feed_speaker = MusicFeed::new();
    let mut frames = Vec::new();
    let mut queue: VecDeque<Queued> = VecDeque::new();
    let mut stream: Option<u32> = None;
    // The play time of the last Sendspin chunk: a jump backwards is a seek inside the stream.
    let mut last_play_at_ns: Option<i64> = None;
    let mut error_logged = false;
    // The last frame written was lit: only a transition to black repeats the dark series on exit.
    let mut last_lit = false;
    loop {
        apply_due(&mut queue, &mut ring, now());
        let step = output.step(&mut ring, now());
        if let Some(frame) = step.write {
            match fb.write_at(&frame, 0) {
                Ok(n) if n == frame.len() => {
                    error_logged = false;
                    last_lit = frame.iter().any(|&b| b != 0);
                }
                result => {
                    output.forget();
                    if !error_logged {
                        warn!("ring: write: {result:?}");
                        error_logged = true;
                    }
                }
            }
        }
        let t = now();
        let mut wait = step
            .wake
            .map_or(IDLE_WAIT, |w| Duration::from_millis(w.saturating_sub(t)));
        if let Some(q) = queue.front() {
            let due = u64::try_from(q.at_ns / 1_000_000).unwrap_or(u64::MAX);
            wait = wait.min(Duration::from_millis(due.saturating_sub(t)));
        }
        let cmd = match rx.recv_timeout(wait) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let t = now();
        // The audio items are thousands of samples each and come fifty times a second.
        if !matches!(cmd, Cmd::Audio(_)) {
            debug!("ring: {cmd:?} at {t}");
        }
        match cmd {
            Cmd::Show(ui) => ring.show(ui, t),
            Cmd::Muted(m) => ring.set_muted(m, t),
            Cmd::VoiceIndication(on) => ring.set_voice_indication(on, t),
            Cmd::ForeignDraw => ring.foreign_draw(t),
            Cmd::Light {
                on,
                color,
                brightness,
                effect,
                transition_ms,
            } => ring.set_light(on, color, brightness, &effect, transition_ms, t),
            Cmd::LedShow {
                effect,
                color,
                seconds,
            } => ring.show_temporary(&effect, color, seconds, t),
            Cmd::ClearShow => ring.clear_temporary(),
            Cmd::Speed(k) => ring.set_speed(k),
            Cmd::Viz(viz) => ring.set_viz(viz, t),
            Cmd::Ambient(factor) => ring.set_ambient(factor),
            Cmd::Playing(playing) => {
                // The queued frames belong to the track that stopped.
                if !playing {
                    queue.clear();
                    feed_speaker.reset();
                }
                ring.set_playing(playing, t);
            }
            Cmd::Audio(audio) => match audio {
                RingAudio::Speaker(chunk) => {
                    // The reference is heard as it is captured: its frames apply at once.
                    feed_speaker.push(&chunk, SPEAKER_RATE, &mut frames);
                    for f in frames.drain(..) {
                        ring.music(f, false, t);
                    }
                }
                RingAudio::Music(chunk) => {
                    // A new stream is a new track, and so is a jump backwards in time (a seek
                    // without a new stream): the queued frames of the old place are void.
                    let seeked =
                        last_play_at_ns.is_some_and(|at| chunk.play_at_ns + MUSIC_FRAME_NS < at);
                    last_play_at_ns = Some(chunk.play_at_ns);
                    if stream.replace(chunk.stream) != Some(chunk.stream) || seeked {
                        queue.clear();
                        feed_music.reset();
                    }
                    feed_music.push(&chunk.stereo, chunk.rate, &mut frames);
                    for (i, f) in frames.drain(..).enumerate() {
                        queue.push_back(Queued {
                            at_ns: chunk.play_at_ns
                                + i64::try_from(i).unwrap_or(0) * MUSIC_FRAME_NS,
                            frame: f,
                        });
                    }
                }
            },
            Cmd::Quit => break,
        }
    }
    let dark = [0; 3 * LEDS];
    let _ = fb.write_at(&dark, 0);
    // The exit dark series of `Output`: the driver loses the first write at times.
    if last_lit {
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(REASSERT_MS));
            let _ = fb.write_at(&dark, 0);
        }
    }
}
