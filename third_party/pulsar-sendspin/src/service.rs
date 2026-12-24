//! The Sendspin player service: one sendspin-cpp client in server-initiated mode (the library
//! listens on ws://<ip>:<port>/sendspin; the controller advertises `_sendspin._tcp` over mDNS).
//!
//! Threads: the library's protocol task, the player's sync (decode) task and the visualizer's
//! drain thread are its own; its main loop (`SendspinClient::loop()`) runs on the runtime thread
//! from the actor's 10 ms tick, so every main loop callback is handled by the actor right after
//! the call that delivered it. Decoded PCM goes from the sync task straight to the ALSA sink;
//! visualizer frames go from the drain thread straight to the event channel.

use std::cell::Cell;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};

use log::{debug, error, info, warn};
use pulsar_core::i18n::language;
use pulsar_core::{MusicFrame, Timers, actors};

use crate::messages;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::event::{LibEvent, SinkRequest, sink_request};
use crate::ffi::{self, Client, Codec, Command, Config, Format, Listener, Scale, VisType};
use crate::hold::{Key, StreamHold};
use crate::sink::Sink;
use crate::{SendspinConfig, SendspinEvent, Transport, music, persist, volume_percent};

/// SendspinClient::loop() cadence (sendspin-cpp integration guide).
const TICK_MS: u64 = 10;

/// Player formats, preferred first.
const FORMATS: [Format; 5] = [
    Format {
        codec: Codec::Flac,
        channels: 2,
        rate: 48000,
        bits: 16,
    },
    Format {
        codec: Codec::Flac,
        channels: 2,
        rate: 44100,
        bits: 16,
    },
    Format {
        codec: Codec::Opus,
        channels: 2,
        rate: 48000,
        bits: 16,
    },
    Format {
        codec: Codec::Pcm,
        channels: 2,
        rate: 48000,
        bits: 16,
    },
    Format {
        codec: Codec::Pcm,
        channels: 2,
        rate: 44100,
        bits: 16,
    },
];

const VIS_TYPES: [VisType; 3] = [VisType::Spectrum, VisType::Loudness, VisType::Beat];

type SsClient = Client<Ctx>;

/// State the library's threads reach through the listener.
struct Ctx {
    /// Main loop events, delivered inside `Client::run_loop` (or start / drop) and handled by
    /// the actor right after it.
    events: Mutex<Vec<(LibEvent, Option<u64>)>>,
    sink: Sink,
    state_dir: PathBuf,
    tx: UnboundedSender<SendspinEvent>,
    /// false once the owner tears the service down.
    hooks: AtomicBool,
    // Visualizer drain thread only.
    vis_loudness: AtomicU32,
    vis_beat: AtomicBool,
}

impl Ctx {
    fn revoke_before(self: &Arc<Self>, streaming: &Cell<bool>, order: u64) -> bool {
        if !self.sink.revoke_before(order) {
            return false;
        }
        // Если sync task уже перестал писать, закрытие PCM всё равно должно выполниться.
        let ctx = self.clone();
        tokio::task::spawn_blocking(move || ctx.sink.finish_request());
        // Не ждём StreamEnd от сервера: допуск к выходу уже закрыт.
        self.stop_reporting(streaming);
        true
    }

    fn cancel_local(self: &Arc<Self>, streaming: &Cell<bool>) -> bool {
        // Явная остановка отменяет и старт без записанных кадров, и удержанный индикатор.
        self.revoke_before(streaming, pulsar_core::audio_start_order())
            || self.stop_reporting(streaming)
    }

    fn stop_reporting(&self, streaming: &Cell<bool>) -> bool {
        if !streaming.replace(false) {
            return false;
        }
        let _ = self.tx.send(SendspinEvent::Stream(None));
        true
    }
}

impl Listener for Ctx {
    fn event(&self, ev: LibEvent) {
        let order = match sink_request(&ev) {
            Some(SinkRequest::Configure {
                rate,
                channels,
                bits,
            }) => Some(self.sink.configure(rate, channels, bits)),
            Some(SinkRequest::Release) => {
                self.sink.release();
                None
            }
            None => None,
        };
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((ev, order));
    }

    fn load_blob(&self, key: &OsStr) -> Option<Vec<u8>> {
        persist::load_blob(&self.state_dir, key)
    }

    fn save_blob(&self, key: &OsStr, data: &[u8]) -> bool {
        persist::save_blob(&self.state_dir, key, data)
    }

    fn audio_write(&self, data: &[u8], timeout_ms: u32) -> (usize, u32, i64) {
        self.sink.write(data, timeout_ms)
    }

    fn loudness(&self, v: u16) {
        self.vis_loudness
            .store(music::loudness(v).to_bits(), Relaxed);
    }

    fn beat(&self) {
        self.vis_beat.store(true, Relaxed);
    }

    fn spectrum(&self, bins: &[u16]) {
        let Some(bands) = music::bands(bins) else {
            return;
        };
        let frame = MusicFrame {
            bands,
            loudness: f32::from_bits(self.vis_loudness.load(Relaxed)),
            beat: self.vis_beat.swap(false, Relaxed),
        };
        if self.hooks.load(Relaxed) {
            let _ = self.tx.send(SendspinEvent::Music(frame));
        }
    }
}

enum Cmd {
    ReportVolume { volume: f32, muted: bool },
    ConfirmPairingWindow,
}

/// Lives on the runtime thread (`!Send`). The actor stops (goodbye to the server, library
/// threads joined) once every handle is dropped.
#[derive(Clone)]
pub struct SendspinHandle {
    client: Rc<SsClient>,
    ctx: Arc<Ctx>,
    streaming: Rc<Cell<bool>>,
    cmd: UnboundedSender<Cmd>,
}

impl SendspinHandle {
    /// На этом динамике играет аудиопоток Sendspin (конец потока без «stopped» сообщается на 1 с
    /// позже; см. `hold`). Новый поток учитывается после первой успешной записи кадров в PCM.
    pub fn streaming(&self) -> bool {
        self.streaming.get()
    }

    /// Проверяет, что записавший кадры PCM ещё принадлежит этому запуску.
    pub fn stream_is_current(&self, order: u64) -> bool {
        self.streaming.get() && self.ctx.sink.output_is_current(order)
    }

    /// Sendspin-сервер (например, Music Assistant) подключён: атомарный флаг, который пишет поток
    /// библиотеки; чтение (acquire) не блокирует.
    pub fn connected(&self) -> bool {
        self.client.is_connected()
    }

    /// Software gain 0..1 applied to Sendspin audio (ramped), used for ducking.
    pub fn set_duck_gain(&self, g: f32) {
        self.ctx.sink.set_gain(g);
    }

    /// Local volume / mute change (buttons, HA): reported to the server when it differs.
    pub fn report_volume(&self, volume: f32, muted: bool) {
        let _ = self.cmd.send(Cmd::ReportVolume { volume, muted });
    }

    /// Group transport command to the server (controller role), for the whole Sendspin group.
    /// false when no server is connected or it does not offer the command now (e.g. NEXT with
    /// an empty queue).
    pub fn transport(&self, t: Transport) -> bool {
        if !self.client.is_connected() {
            return false;
        }
        let (c, name) = match t {
            Transport::Play => (Command::Play, "play"),
            Transport::Pause => (Command::Pause, "pause"),
            Transport::Stop => (Command::Stop, "stop"),
            Transport::Next => (Command::Next, "next"),
            Transport::Previous => (Command::Previous, "previous"),
        };
        let ok = self.client.send_command(c);
        let lang = language();
        info!(
            "{}",
            messages::transport(
                lang,
                name,
                if ok {
                    messages::transport_sent(lang)
                } else {
                    messages::transport_unavailable(lang)
                }
            )
        );
        ok
    }

    /// Явная команда HA освобождает локальный выход и выводит колонку из группы, не
    /// останавливая остальные колонки. Отменяет даже ещё не начавшуюся запись.
    pub fn yield_to_local(&self) -> bool {
        let cancelled = self.ctx.cancel_local(&self.streaming);
        if cancelled {
            self.leave_group();
        }
        cancelled
    }

    /// Передаёт выход более свежему запуску Music, не ставя остальные плееры группы на паузу.
    pub fn yield_to_music(&self, order: u64) {
        if self.ctx.revoke_before(&self.streaming, order) {
            self.leave_group();
        }
    }

    /// Bluetooth перехватил динамик. Pause касается всей группы, но не подтверждает
    /// остановку локального PCM: закрыть его независимо от ответа сервера.
    pub fn pause_for_bluetooth(&self, order: u64) {
        if self.ctx.revoke_before(&self.streaming, order) && !self.transport(Transport::Pause) {
            self.leave_group();
        }
    }

    fn leave_group(&self) {
        info!("{}", messages::took_over(language()));
        self.client.leave();
    }

    /// The operator performed the pairing-window gesture.
    pub fn confirm_pairing_window(&self) {
        let _ = self.cmd.send(Cmd::ConfirmPairingWindow);
    }
}

/// Starts the client (WebSocket server on `cfg.port`) with the current local volume / mute.
/// Must run inside the controller's `LocalSet`.
pub fn spawn(
    cfg: SendspinConfig,
    volume: f32,
    muted: bool,
    master_gain: f32,
) -> Result<(SendspinHandle, UnboundedReceiver<SendspinEvent>), String> {
    ffi::set_log_level_info();
    if !persist::ensure_dir(&cfg.state_dir) {
        warn!("{}", messages::identity_volatile(language()));
    }
    let unpaired = persist::unpaired_access(&cfg.state_dir);
    let (tx, rx) = unbounded_channel();
    let initial_gain = if muted { 0.0 } else { master_gain };
    let ctx = Arc::new(Ctx {
        events: Mutex::new(Vec::new()),
        sink: Sink::new(cfg.output.clone()),
        state_dir: cfg.state_dir.clone(),
        tx,
        hooks: AtomicBool::new(true),
        vis_loudness: AtomicU32::new(0),
        vis_beat: AtomicBool::new(false),
    });
    ctx.sink.set_gain(initial_gain);
    let config = Config {
        name: &cfg.name,
        product_name: &cfg.product_name,
        manufacturer: &cfg.manufacturer,
        software_version: &cfg.software_version,
        mac: &cfg.mac,
        port: cfg.port,
        formats: &FORMATS,
        // 8 log-spaced bands over the range the speaker-reference analyzer covers; ~30 frames/s
        // matches the LED frame period (33 ms). Only ~1/7 of buffer_capacity holds wire data and
        // the server sends frames as far ahead as audio (seconds): 64 KB keeps its flow control
        // from starving them.
        visualizer: ffi::Visualizer {
            buffer_capacity: 65536,
            types: &VIS_TYPES,
            rate_max: 30,
            bins: 8,
            scale: Scale::Log,
            f_min: 40,
            f_max: 7600,
            display_offset_ms: 0,
        },
        // Dynamic pairing code: six digits shown on the 4-digit clock (paged as 3-3 groups).
        pairing_code_display_digits: true,
        // The pairing token is printed to the daemon log.
        pairing_psk_location: "operator",
        unpaired_access: unpaired,
    };
    let started = Client::new(&config, ctx.clone()).filter(|c| match c.start() {
        Some(ok) => ok,
        None => {
            error!("{}", messages::start_exception(language()));
            false
        }
    });
    let Some(client) = started else {
        let message = messages::start_failed(language());
        error!("{message}");
        return Err(message.into());
    };
    client.set_output_delay_adjustable(true);
    client.update_volume(volume_percent(volume));
    client.update_muted(muted);
    let lang = language();
    info!(
        "{}",
        messages::listening(
            lang,
            cfg.port,
            &cfg.name,
            client.client_id(),
            if unpaired {
                messages::enabled(lang)
            } else {
                messages::disabled(lang)
            }
        )
    );
    if let Some(tok) = client.pairing_token() {
        info!("{}", messages::pairing_token(language(), tok));
    }

    let client = Rc::new(client);
    let streaming = Rc::new(Cell::new(false));
    let (cmd, cmds) = unbounded_channel();
    let actor = Actor {
        client: client.clone(),
        core: Core {
            ctx: ctx.clone(),
            hold: StreamHold::new(streaming.clone()),
            timers: Timers::new(),
            hooks: true,
        },
        connected: false,
        loop_failed_logged: false,
    };
    actors::spawn_actor("sendspin", actor.run(cmds));
    Ok((
        SendspinHandle {
            client,
            ctx,
            streaming,
            cmd,
        },
        rx,
    ))
}

/// Main loop event handling, also used after the client is gone (teardown).
struct Core {
    ctx: Arc<Ctx>,
    hold: StreamHold,
    timers: Timers<Key>,
    /// false while the owner tears the service down: no events, no held stream end.
    hooks: bool,
}

impl Core {
    fn send(&self, ev: SendspinEvent) {
        if self.hooks {
            let _ = self.ctx.tx.send(ev);
        }
    }

    fn stream_ended(&self, ended: bool) {
        if ended {
            self.send(SendspinEvent::Stream(None));
        }
    }

    fn output_ready(&mut self) {
        if let Some(order) = self.ctx.sink.take_ready_start() {
            self.hold.ready(&mut self.timers);
            self.send(SendspinEvent::Stream(Some(order)));
        }
    }

    fn dispatch_events(&mut self) {
        let events = std::mem::take(
            &mut *self
                .ctx
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for ev in events {
            self.event(ev);
        }
    }

    fn event(&mut self, (ev, order): (LibEvent, Option<u64>)) {
        match ev {
            LibEvent::Group { playing, name } => {
                let name = name.as_deref().unwrap_or("-");
                let lang = language();
                match playing {
                    Some(true) => info!("{}", messages::group_playing(lang, name)),
                    Some(false) => info!("{}", messages::group_stopped(lang, name)),
                    None => info!("{}", messages::group(lang, name)),
                }
                if let Some(playing) = playing {
                    let ended = self.hold.group(playing, &mut self.timers);
                    self.stream_ended(ended);
                }
            }
            LibEvent::TimeSync(error) => debug!("{}", messages::time_sync(language(), error)),
            LibEvent::PairingStarted(id) => info!("{}", messages::pairing_started(language(), id)),
            LibEvent::PairingSucceeded(id) => {
                info!("{}", messages::pairing_succeeded(language(), id))
            }
            LibEvent::PairingFailed { server_id, reason } => {
                let lang = language();
                warn!(
                    "{}",
                    messages::pairing_failed(lang, &server_id, abort_reason(lang, reason))
                );
            }
            LibEvent::Trust { paired } => {
                let lang = language();
                info!(
                    "{}",
                    if paired {
                        messages::trust_paired(lang)
                    } else {
                        messages::trust_unpaired(lang)
                    }
                );
            }
            LibEvent::PairingCode(code) => {
                info!(
                    "{}",
                    messages::pairing_code(
                        language(),
                        code.get(..3).unwrap_or(&code),
                        code.get(3..).unwrap_or("")
                    )
                );
                self.send(SendspinEvent::PairingCode(code));
            }
            LibEvent::PairingCodeCleared => {
                info!("{}", messages::pairing_withdrawn(language()));
                self.send(SendspinEvent::PairingCode(String::new()));
            }
            LibEvent::PairingWindow(open) => {
                if open {
                    info!("{}", messages::pairing_prompt(language()));
                }
                self.send(SendspinEvent::PairingWindow(open));
            }
            LibEvent::StreamStart(None) => {
                warn!("{}", messages::missing_stream_params(language()));
            }
            LibEvent::StreamStart(Some(p)) => {
                info!(
                    "{}",
                    messages::stream_start(
                        language(),
                        codec_name(p.codec),
                        p.rate,
                        p.channels,
                        p.bits
                    )
                );
                // Следующий колбэк мог уже остановить или заменить этот PCM.
                if order.is_some_and(|order| self.ctx.sink.owns_start(order)) {
                    self.hold.starting();
                }
            }
            LibEvent::StreamEnd => {
                // The sink was released inside the callback (Ctx::event).
                let ended = self.hold.end(&mut self.timers, self.hooks);
                self.stream_ended(ended);
            }
            LibEvent::Volume(v) => {
                info!("{}", messages::server_volume(language(), v));
                self.send(SendspinEvent::Volume(f32::from(v) / 100.0));
            }
            LibEvent::Mute(m) => {
                info!("{}", messages::server_mute(language(), u8::from(m)));
                self.send(SendspinEvent::Mute(m));
            }
            LibEvent::OutputDelay(ms) => info!("{}", messages::output_delay(language(), ms)),
            LibEvent::ControllerState {
                commands,
                volume,
                muted,
            } => debug!(
                "{}",
                messages::controller_state(language(), commands, volume, u8::from(muted))
            ),
            LibEvent::Metadata { artist, title } => {
                if artist.is_some() || title.is_some() {
                    info!(
                        "{}",
                        messages::now_playing(
                            language(),
                            artist.as_deref().unwrap_or("?"),
                            title.as_deref().unwrap_or("?")
                        )
                    );
                }
            }
            LibEvent::VisualizerStart { types, rate_max } => {
                info!(
                    "{}",
                    messages::visualizer_start(language(), types, rate_max)
                );
            }
            LibEvent::VisualizerEnd => info!("{}", messages::visualizer_end(language())),
        }
    }
}

struct Actor {
    client: Rc<SsClient>,
    core: Core,
    connected: bool,
    loop_failed_logged: bool,
}

impl Actor {
    async fn run(mut self, mut cmds: UnboundedReceiver<Cmd>) {
        self.core.timers.set_repeating(Key::Tick, TICK_MS, TICK_MS);
        loop {
            tokio::select! {
                biased;
                key = self.core.timers.next() => match key {
                    Key::Tick => self.poll(),
                    Key::StreamEnd => {
                        let ended = self.core.hold.finish(&mut self.core.timers);
                        self.core.stream_ended(ended);
                    }
                },
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => self.command(cmd),
                    None => break,
                },
            }
        }
        self.teardown();
    }

    fn poll(&mut self) {
        if !self.client.run_loop() && !self.loop_failed_logged {
            self.loop_failed_logged = true;
            error!("{}", messages::loop_exception(language()));
        }
        self.core.dispatch_events();
        let c = self.client.is_connected();
        if c {
            // Проверяем результат записи задачи синхронизации после колбэков этого тика.
            self.core.output_ready();
        }
        if c == self.connected {
            return;
        }
        self.connected = c;
        if c {
            let info = self.client.server_info();
            info!(
                "{}",
                messages::connected(
                    language(),
                    info.as_ref().map_or("?", |(name, _)| name.as_str()),
                    hex_tail(info.as_ref().map_or("?", |(_, id)| id.as_str()), 12)
                )
            );
        } else {
            info!("{}", messages::disconnected(language()));
            let ended = self.core.hold.finish(&mut self.core.timers);
            self.core.stream_ended(ended);
        }
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::ReportVolume { volume, muted } => {
                let v = volume_percent(volume);
                if v != self.client.volume() {
                    self.client.update_volume(v);
                }
                if muted != self.client.muted() {
                    self.client.update_muted(muted);
                }
            }
            Cmd::ConfirmPairingWindow => {
                info!("{}", messages::pairing_confirmed(language()));
                self.client.confirm_pairing_window();
            }
        }
    }

    /// The owner is gone: goodbye to the server and the library's threads joined (inside the
    /// client's drop); its last callbacks (stream end, withdrawn pairing prompts) still release
    /// the sink and log, without events.
    fn teardown(self) {
        let Actor {
            client, mut core, ..
        } = self;
        core.hooks = false;
        core.ctx.hooks.store(false, Relaxed);
        drop(client);
        core.dispatch_events();
    }
}

/// The first `n` characters of an id, "…" if cut.
fn hex_tail(s: &str, n: usize) -> impl std::fmt::Display {
    std::fmt::from_fn(move |f| match s.char_indices().nth(n) {
        Some((i, _)) => write!(f, "{}…", &s[..i]),
        None => f.write_str(s),
    })
}

fn codec_name(codec: u8) -> &'static str {
    ["flac", "opus", "pcm", "?"][usize::from(codec.min(3))]
}

/// sendspin::SendspinPairAbortReason.
fn abort_reason(lang: pulsar_core::i18n::Language, r: u8) -> &'static str {
    match r {
        0 => messages::abort_attempt_timeout(lang),
        1 => messages::abort_concurrent_attempt(lang),
        2 => messages::abort_method_not_supported(lang),
        3 => messages::abort_pairing_code_mismatch(lang),
        4 => messages::abort_user_cancelled(lang),
        _ => messages::abort_unknown(lang),
    }
}
