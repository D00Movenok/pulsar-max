# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

pulsar-max is a Home Assistant voice satellite for the Yandex Station Max (`yandexstation_2`), an
Android 9 (YaOS) device. It reuses protocol crates of [pulsar](https://github.com/Morvex885/pulsar)
(Buildroot stations) and adds its own Android hardware layer and daemon. Station facts measured on
the device live in `docs/max.md`; target design and stages in `docs/architecture.md`.

## Commands

Homebrew `rustup` is keg-only; the Makefile puts `/opt/homebrew/opt/rustup/bin` on PATH, plain
`cargo` calls in a shell need it too. The NDK is auto-detected (`ANDROID_NDK_HOME`, Homebrew cask,
SDK); override with `make NDK=<path>`. The first `make` also needs `cmake` and network: it fetches
the pinned sendspin-cpp sources into `third_party/sendspin-cpp/src/` and builds them with the NDK's
CMake toolchain into `build/sendspin-cpp/` (`make distclean` forgets the sources).

```sh
make                      # build/pulsar-max (+ .debug, aarch64-linux-android API 28) and build/helper.dex
                          # (helpers need JDK 17 and the Android SDK: platforms/android-33, build-tools/36.0.0)
make check                # cargo fmt --check, clippy -D warnings (Android target + host crates), tests
make test                 # cargo test -p max-core -p max-wake -p pulsar-sendspin -p pulsar-esphome (host; Sendspin as a stub;
                          # on macOS without pulsar-esphome: it needs Linux-only socket and libc calls)
make test-deploy          # deploy/test.sh: supervise.sh and ctl.sh against a fake daemon (host)
tools/install.sh <station>               # install/update from build/ (writes /odm/etc/init/pulsar-max.rc once)
tools/install.sh --uninstall <station>   # back to stock, keeps api.key, sendspin/, settings.conf (--purge removes them)
cargo --locked test -p max-core identity::tests::name_from_sysfs_line   # single test
sh third_party/sendspin-cpp/fetch.sh && cmake -S third_party/sendspin-cpp -B build/sendspin-cpp-host \
  && cmake --build build/sendspin-cpp-host --parallel 4   # sendspin-cpp for the host (Linux; sources land in the
                                                          # ignored src/), then the FFI path of the Sendspin copy:
PULSAR_SS_SRC="$PWD/third_party/sendspin-cpp/src" PULSAR_SS_BUILD="$PWD/build/sendspin-cpp-host" \
  cargo --locked clippy -p pulsar-sendspin --all-targets -- -D warnings
                                                          # (host tests of that path cannot link: -lc++)
probes/java/build.sh      # Java probe -> probes/java/build/classes.dex (JDK 17, SDK android-33, d8)
probes/c/build.sh         # C probes (NDK clang) -> probes/c/build/; evgrab <dev> <sec> tests EVIOCGRAB,
                          # tflite_check <lib> <model> loads a model the way io.sdk does and times it,
                          # aaudio_check [sec] [low] plays silence and prints AAudio timestamps/latency
python3 -I probes/analyze_capture.py <file.raw> 16 [rate] [tone_hz] ["a-b,c-d"]   # per-channel levels
```

Spotter references (`probes/spotter/`) need a venv with `numpy` and `ai-edge-litert`:
`python3 -m venv /tmp/litert-venv && /tmp/litert-venv/bin/pip install numpy ai-edge-litert`.
`golden_signal.py` regenerates `crates/max-wake/tests/fixtures/`, `chen14_ref.py` prints the
golden chen14 cases; `proto.py <capture.raw> <model.tflite>` runs the whole spotter on a recording
with a local copy of the station's model (kept in `dump/`, never in the repo). For the command
spotter, `golden_command.py` regenerates its synthetic fixtures (a tiny random nnet3 in the stock
format) and `cmd_ref.py <model_dir> <vqe16k.raw>` (or `--capture <48k 16ch.raw>`) is the reference;
`MAX_CMD_MODEL=<dir> MAX_CMD_RAW=<16k.raw> cargo --locked test --release -p max-wake --test
command_model -- --ignored --nocapture` runs the Rust one on a recording.
`probes/ledpattern/golden_led.py` regenerates `crates/max-core/tests/fixtures/ledpattern.txt` from
`ledref.py` (synthetic patterns only; stock `.led` files stay out of the repo).

`cargo --locked` is used everywhere: commit `Cargo.lock` changes deliberately.

Running a test build on the station (root ssh on port 2222; absshd has no scp/sftp, so files go
through `cat`). If pulsar-max is installed, `sh /data/pulsar-max/ctl.sh disable` first and
`enable` afterwards: only one daemon may hold the mic and the API port. Everything stays in
`/data/local/tmp/pulsar-max/` and is removed afterwards. The daemon takes the mic from io.sdk at
start and gives it back on SIGTERM/SIGINT/SIGHUP/SIGQUIT or HA Restart; run it with `ssh -t` so
Ctrl-C arrives, and always end with the restore line, which is harmless when nothing was taken:

```sh
st() { ssh -p 2222 root@<station> "$@"; }; T=/data/local/tmp/pulsar-max
st "mkdir -p $T"
st "cat > $T/pulsar-max && chmod 755 $T/pulsar-max" < build/pulsar-max
st "cat > $T/helper.dex" < build/helper.dex     # found next to the binary
ssh -t -p 2222 root@<station> "$T/pulsar-max $T/data"   # Ctrl-C to stop
st "cat > $T/rec.raw" < rec.raw; st "$T/pulsar-max --spot $T/rec.raw"   # wake word on a recording
st "cat > $T/probe.dex" < probes/java/build/classes.dex
st "CLASSPATH=$T/probe.dex app_process /system/bin MaxProbe record 8 $T/out.raw ffff 1 0.05"
st "cat $T/out.raw" > out.raw                    # binary only on this stream
st 'pm grant com.yandex.io.sdk android.permission.RECORD_AUDIO; cmd appops set com.yandex.io.sdk RECORD_AUDIO allow; kill $(pidof com.yandex.io.sdk)'
st "rm -rf $T"
```

The capture probe fails while io.sdk records; take the mic first (`RECORD_AUDIO ignore` + kill)
and restore it as above.

## Architecture

- **Workspace split.** `crates/max-core` (dialog, audio, helper protocol, media) and
  `crates/max-wake` (spotter) hold all logic without IO and without pulsar crates, so they build
  and are tested on the macOS host. `crates/pulsar-max` is the Android-only daemon (glue, IO,
  `sys.rs`/`tflite.rs`/`aaudio.rs` FFI); it depends on `pulsar-lan`, which uses netlink and does
  not build off Linux. New logic goes into the host crates with tests; the daemon stays thin.
- **pulsar as a dependency.** `pulsar-core` comes from the pulsar git tag in `Cargo.toml`
  (`[workspace.dependencies]`); `pulsar-esphome`, `pulsar-lan` and `pulsar-sendspin` are copies of
  the same tag under `third_party/`, overridden by `[patch]`. External deps are pinned exactly to
  the versions of `satellite/Cargo.toml` of that tag; when bumping the tag, re-sync the pins and
  rebase the three copies. The copies carry Android build fixes and four additions to
  `pulsar-esphome` (the «Clock face» select without `has_clock`, the `clock_core_only` patch flag,
  `SensorId::WifiSignal`, the «Clock text size» select; diffs listed in
  `third_party/README.md`); keep their diffs minimal and drop them once upstream has the changes.
  `pulsar-esphome` and `pulsar-sendspin` are workspace members so their host tests run (Sendspin as
  a stub, without sendspin-cpp); `make test` and the host part of `make clippy` cover
  `pulsar-esphome` only on Linux and in CI (it uses socket and libc calls absent on macOS).
  `pulsar-lan` is left out of the members: it uses netlink and does not build off Linux, and only
  its Android build is checked (`make clippy`, `cargo check -p pulsar-max`).
- **Sendspin.** `max-core/src/music_out.rs` is the player's output logic (pulsar's sink contract, finish time from AAudio timestamps, gain ramp) over a `Device` trait, host-tested with a fake;
  `crates/pulsar-max/src/{aaudio,sendspin}.rs` are the AAudio FFI and the glue. Between them and
  `service.rs` sits `third_party/pulsar-sendspin/src/sink.rs`: an adapter that gives the service the
  sink surface of pulsar v0.9.0 (start-order tokens, revocation, readiness after the first played
  frames) over `Arc<dyn AudioOutput>`.
- **Wi-Fi signal.** `/proc/net/wireless` has no `wlan0` line on Android, so the copy of
  `pulsar-esphome` leaves the sensor to the daemon: `main.rs` runs `/system/bin/iw dev wlan0 link`
  every 60 s, `max-core/src/wifi.rs` parses the `signal:` line, the level goes out through
  `publish_sensor(SensorId::WifiSignal, ..)`.
- **Light sensor.** The station's iio `ltr308als01` is read through `max_core::lux`; `main.rs`
  polls it every 2 s in a local task and publishes to HA (`SensorId::Illuminance`) by pulsar's
  rule: the first reading, a change of more than max(1 lx, 10 %), or once a minute. Brightness
  of the screen's frames stays with io.sdk's backlight, driven from its own sensor.
- **Execution model** follows pulsar's `docs/architecture.md`, "Модель исполнения": one tokio
  `current_thread` runtime with a `LocalSet`, services are actors spawned through
  `pulsar_core::actors` returning non-blocking `Clone` handles plus event receivers; blocking or
  realtime loops run on named `std::thread`s; `unsafe` and libc only in `sys.rs`/`tflite.rs`/
  `aaudio.rs` with `// SAFETY:` (enforced by `#![deny(clippy::undocumented_unsafe_blocks)]`).
- **Helpers.** The HAL is owned by `audioserver`; Yandex VQE runs there as a preprocessing
  effect for source `MIC`. `android/helper/MaxHelper.java` runs as root under `app_process` in two
  processes: `capture` (`AudioRecord` with `setChannelIndexMask(0xffff)`, needs a fake
  `ActivityThread`/`opPackageName`; streams channels 1,2,3,13,14 = `vqe_0`, `vqe_bnr`, raw mic, speaker reference L/R) and
  `player` (`MediaPlayer` per channel plus its own PCM output for boosted answers, `STREAM_MUSIC`
  through reflected `IAudioService`). The line protocol is in
  docs/architecture.md, "Протокол помощников"; its Rust side is `max-core/src/player_proto.rs`.
  `crates/pulsar-max/src/{capture,player}.rs` spawn and restart them; `max-core` decimates
  48 -> 16 kHz and keeps the exactly-one-`done`-per-play bookkeeping (`inflight.rs`). The `player`
  protocol also has `pcm <id> <канал> <urls…>` — like `play`, but the tracks go through the
  helper's own PCM path (`PcmBackend`; the daemon picks it for an Assist answer whose gain is
  above 0 dB) — `boost <канал> <id> <мБ>` — the multiplier belongs to the play id (minus scales
  the player's volume, plus scales the PCM multiplier), applied at prepare and live — and
  `cue <id> <канал> <urls…>`, which plays only on an idle channel (`done <id> 1` at once
  otherwise). This firmware's `MediaPlayer` reports completion as soon as the decoder reaches the
  end of the data, before a track shorter than the output buffer has rendered: `PlayerCore`'s
  `CompletionHold` keeps the player for the track's length plus 300 ms — 0.8 s when the player
  has no length, as with HA's streamed answer — or a short cue is dropped. The plus needs the
  helper's own output because Android audio effects crash this firmware (`docs/max.md`,
  "Звук"): `Limiter.java` is the port of upstream `pulsar-media/src/pcm_out.rs` (a 5 ms
  block, one block of lookahead while the gain is above unity, a gain ≤ 1 passes the samples
  raw, the ceiling 29204 keeps peaks 1 dB under full scale; rate and channels come from the
  track), and `PcmBackend` runs one worker thread per answer: fetch the MP3 whole (connect
  2 s, read 15 s, at most 8 MiB — more is an error), decode it over a `MediaDataSource` with
  `MediaCodec`, limit it and play it on an `AudioTrack` (`USAGE_MEDIA`/`CONTENT_TYPE_SPEECH`,
  a 200 ms buffer). Before the completion it appends 200 ms of silence and waits until the
  mixer has taken every frame — the mixer's head leads the speaker by ~136 ms, so an early
  release would cut the tail; `positionMs` is capped at the length; `release` unblocks a
  blocked write with `pause()` + `flush()`; a failure of this path loses the answer, and the
  dialog goes on. The helper's compile
  against `android.jar` runs on the dev host (SDK in `~/android-sdk`).
- **Dialog.** `max-core/src/dialog.rs` is pulsar's voice logic as a pure state machine over the
  `Effects` trait; `crates/pulsar-max/src/controller.rs` implements `Effects` over pulsar-esphome
  and the player. Runs start from HA (`assist_satellite.start_conversation`, announcements);
  pulsar-esphome hardcodes flags=0, so HA-side wake word is not available. The action button
  starts runs too. Earcons and the HA timer ring play io.sdk's own sound files in place
  (`Sounds`, built in main.rs), the timer falling back to a generated `timer_alert.wav`.
  `max-core/src/thinking.rs` ports upstream's thinking-cue rules (armed at `IntentStart`, first
  cue 3 s later, every 3 s; the cue goes out through `Effects::play_cue` — helper `cue`); the
  answer's track gets `Effects::speech_boost` at every `play_tts` and on slider moves
  (`Dialog::set_assist_gain`); `play_tts` sends a gain above 0 as `Effects::play_pcm` and zero
  or below as `Effects::play`, and the daemon publishes −12…+12 without the old −12…0 clamp
  (`Controller::on_number`). `WakeArbitration` / `Dialog::wake_arbitration(&self, fx)` mirror
  `wake`'s conditions for the controller — plus `NoClaim` without the voice pipeline or while a
  claim pends. `Controller::sync_mute` re-syncs the dialog's mute flag after `dialog.command` and
  `dialog.on_va`: `MusicOp::Unmute` unmutes inside `Fx`, where the `Dialog` is unreachable.
- **Wake word.** `crates/max-wake` is io.sdk's own "Алиса" spotter reimplemented (fbank,
  chen14 decision, anti-ad frequency filter; docs/max.md, "Ключевое слово"), host-tested against
  the Python references in `probes/spotter/`. On the station the model and `flags.txt` are read in
  place from io.sdk's `spotter.json` catalog and run by io.sdk's `libtflite.so`, dlopened straight
  from its APK (`crates/pulsar-max/src/tflite.rs`). The capture thread tees positioned 16 kHz
  `vqe_0`/`vqe_bnr`/raw-mic chunks to the wake thread (`wake.rs`, bounded `try_send`); a hit
  carries the stream position, and the controller sends the `Preroll` after it, then live audio.
  With «Nearest station answers» on, the controller claims each hit (`pulsar_lan::arbiter`, UDP
  port 6054; the handle is `!Send` — `Rc` inside — and stays on `run()`'s local task) and holds
  the dialog start until `Decided` (≤ 250 ms): `PendingWake` keeps the wake `end`, the pre-roll
  ring keeps the audio across the window and is read after the decision, a command heard inside
  the window is queued for the win, and the button, mics off and an announce that starts a
  conversation cancel the claim (a second word in the window is ignored). The claim level is
  `preroll::wake_level_db` — a port of upstream's frontend — over the last 47×512 `vqe_0`
  samples; the loser does not start a dialog and blocks its local commands for 2.5 s.
- **Voice commands.** The same thread runs io.sdk's command spotter (`max-wake` `nnet.rs`,
  `chen14_multi.rs`, `command.rs`: a Kaldi nnet3 Q16 model run like io.sdk, int16 dynamically
  quantized matmul in 6-frame batches with an overflow-free lane bound, f32 conv; multi-word chen14;
  docs/max.md, "Команды стока") on `vqe_0`, model read in place (`command` in `spotter.json`).
  pulsar's command rules are `max-core/src/commands.rs` and `Dialog::command`; `music_ops` turns
  a `MusicAction` (`Effects::music`) into player, Sendspin and volume operations that the controller
  only executes. `command_of` gained «лайк»/«дизлайк» (`VoiceCommand::{Like, Dislike}` → HA
  `VoiceCommand` events, only without «Алиса», outside a dialog and while the Sendspin stream
  plays). After the wake word only the words that cancel the wake act here — pulsar v0.9.0's rule,
  adopted on 27 December 2026: «играй», «продолжи», «лайк» and «дизлайк» stay part of Assist's
  request (`CommandOutcome::ToAssist`). `stt_stop` understands the upstream addresses (алиса|яндекс|alisa|alice|yandex|yasmina|
  ясмина) followed by only стоп|хватит|stop as a whole phrase.
- **Voice entities.** The «Assist response gain» number, the «Thinking sound» select and the
  «Nearest station answers» switch persist under `assist_gain_db`, `thinking_sound`,
  `nearest_station_answers` in `settings.conf`. The six upstream wavs
  `crates/pulsar-max/assets/thinking-*.wav` are embedded with `include_bytes!` and written into
  `<data dir>/thinking/` at start. The six wavs are **not in git yet** — GitHub refuses LFS
  uploads to a public fork, so by the owner's decision they stay untracked (the `*.wav`
  negation in `.gitignore` lets a later `git add` take them) and a clean clone does not build
  until they are copied from `dump/pulsar-0.9.0/satellite/crates/pulsar/assets/` into
  `crates/pulsar-max/assets/`; their
  urls go to the dialog through `set_thinking_cues`.
- **Ring.** `max-core/src/led_fx.rs`, `ambient.rs` and `music_spectrum.rs` are ported from
  upstream pulsar v0.9.0 with the rule: code as upstream, golden frames bit-exact, `mul_add` kept —
  `led_fx.rs` the ring and panel effects and the music styles, `ambient.rs` the `AmbientDimmer`
  (light sensor reading every 2 s; dims only the pulsar layers, never the stock templates),
  `music_spectrum.rs` the `SpectrumAnalyzer`, `MusicFrame` and `MusicFeed`. `max-core/src/leds.rs`
  holds the layers pulsar renders — the temporary show, the lamp, the music — with upstream's
  arithmetic (band peaks hold/release 250 ms, beat flash 150 ms, the Random cycle 30 s per style by
  the wall clock with a 1 s crossfade, `to_px`: gamma 2, the dim factor with the ring's floor 0.3,
  the 80 % cap). `max-core/src/ledpattern.rs` plays io.sdk's own `.led` patterns (format and player
  reverse-engineered, references in `probes/ledpattern/`), read in place from io.sdk's
  `ledpatterns/` dir; `max-core/src/ring.rs` maps the dialog's `Ui` states to them as stock does
  and schedules output (`Output::step`) — the pulsar layers composed under the stock's voice
  templates and over the idle black: stock patterns stay byte-exact and instant (entering one is
  instant too), entering a pulsar layer and changing between pulsar layers fades 250 ms smoothstep
  in the output bytes, the lamp changes over its command's `transition_ms` (0 — at once), after an
  io.sdk pause the frame returns at once and the compositor clock advanced by at most 100 ms,
  frames go out every 33 ms while something animates, and the black frame is written up to three
  times 200 ms apart (the driver loses a single write at times — the red stripe after unmuting the
  microphones and the violet one after an answer stayed lit for that reason); the microphone
  overlay of either toggle (960 ms: the stock's red stripe on mute, black on unmute) hides the lamp
  too. `crates/pulsar-max/src/ring.rs` writes fb5
  (bytes B, G, R) and runs the two `MusicFeed`s (speaker reference, Sendspin PCM) on a play-time
  queue fed by the screen thread's forwarded audio items: Sendspin frames apply when their sound
  plays (the chunk's play time plus 32 ms per frame) and drop when more than 600 ms late, the
  speaker reference applies at once, and Sendspin wins while it keeps coming (500 ms); `MusicFeed`
  brings any stream to the analyzer's 16 kHz — multiples of 16 kHz through upstream's own path
  bit-identically, other rates such as Music Assistant's 44.1 kHz by linear interpolation with an
  integer phase (sounds above 8 kHz of a 44.1 kHz stream fold into the upper bands). The lamp
  writes overwrite io.sdk's own ring animations except the knob's volume (the 1.2 s pause), and a
  lamp switched off while a stock pattern shows goes dark at once when the pattern ends. The
  light/speed settings persist under upstream's names in `settings.conf` (`light_on`,
  `light_brightness` in percent, `light_r`, `light_g`, `light_b`, `light_effect`, `led_speed` in
  hundredths). io.sdk still draws the knob volume on the ring: the daemon reads the knob ungrabbed
  and leaves the ring to io.sdk for 1.2 s.
- **Buttons.** `crates/pulsar-max/src/input.rs` EVIOCGRABs `gpio_keypad` (io.sdk would answer the
  action button too); `max-core/src/input.rs` decodes events and classifies presses (pulsar-hw
  timing; presses are timed in the reader thread). The knob stays with io.sdk, which drives
  `STREAM_MUSIC` itself. evgrab fails with EBUSY while the daemon holds the grab.
- **Coexistence with the Yandex stack.** `com.yandex.io.sdk` cannot be disabled (protected
  package) or force-stopped (bound by system apps). The daemon takes the mic with
  `cmd appops set com.yandex.io.sdk RECORD_AUDIO ignore` + `pm revoke ... RECORD_AUDIO` + `kill`
  of its process (the revoke stops io.sdk's AudioRecord retry crash loop, docs/max.md); every path
  that gives the mic back also runs `pm grant`. Android 9 allows only one capture at a time.
  io.sdk keeps drawing the clock into `fb4` and holds `fb5`, evdev devices and `/dev/lp_uart`.
- **Screen.** During music the daemon draws io.sdk's own spectrogram styles on `fb4`
  (`max-core/src/spectrogram.rs`) from Sendspin frames at their playback time (Music Assistant) or
  the speaker reference (capture channels 13-14, HA media), both forwarded to the ring thread after
  the screen's own use, sharing the screen with io.sdk's clock and animations through a `mmap` of
  `fb4` (`max-core/src/screen.rs`); io.sdk rewrites the clock
  every second, so the daemon holds the fb lock with back-to-back pans while a rewrite is due and
  puts its frame back before io.sdk's pan runs (docs/architecture.md, "Экран"). On a known grid
   the holders hold the lock only around io.sdk's due tick (`ScreenOwner::clock_tick_ms`: from
   2.5 ms before the predicted tick to 2 ms after it), and for the whole spin only in a hunt —
   every pan is a frame to the LED
   controller, which shows each one, so a long run of pans plays back as a hitch. A still
   face — feeds that change nothing or change no sooner than `STILL_MS` (400 ms) after the
   previous change: the minute step, the colon's blink — cannot show a tick and does not age
   the grid, while a foreign frame seen over it — other than the picture being fed — still
   does, and a film's change wins over a foreign frame in memory; when our picture then changes
   twice within `STILL_MS` (a film), the remembered grid is trusted or the clock hunted at
   once. A film's repeated frame (≤ 200 ms) is not a still face. Never read() or
  write() `fb4`: the driver pushes the current memory on both. When music is off, the same
  thread holds the rest picture — the time in io.sdk's own clock fonts (`max-core/src/clock.rs`):
  fonts load at start, the thread reads the wall-clock time itself, and the controller only
  sends the settings (`Rest`). The thread keeps one temporary layer (`ShowFace`) over the chosen
  face (HA's `clock_show_face`) and computes the rest picture's change deadline — the colon
  blink or the layer's end — and wakes to it. The rest picture is also the stock's own smiles (Clock face options `Smile`,
   `Joy`, `Surprise`): `max-core/src/gifanim.rs` decodes the stock's composited GIFs —
   `Animation::seamless_run` cuts Alice's dot from the stock's emotions (the face loops where
   its ends match) — and takes each frame by the time since the face was chosen, so a yield to
   io.sdk, the temporary layer
   and music pause a smile without shifting it. The run loop keeps a rest deadline and wakes for
   every frame of it — the deadline also ends a guard slice; the reels load lazily from io.sdk's
   `ANIM_DIR` the first time a smile is asked for, and missing or broken files leave the face
   dark after one warning. The voice layer (`max_core::screen::Voice`: its films load from
   `ANIM_DIR` at the daemon's first `Cmd::Rest`, whatever the face, never at a film's first frame;
   frames by the clock
   like the smiles') comes before the spectrogram and the rest
   picture; the controller forwards `Ui` and «Voice indication», and `Animation::then` joins the
   stock's activation and its transition for the listening intro. The films show in `Stock` too —
   the thread takes the screen for a film (as `clock_show_face` does) and hands it back after the
   out film; `ScreenOwner` keeps io.sdk's tick grid across shows, and a hunt never floods while
   the picture moves (`Hold`). The own-text layer (`max_core::pixelfont`: an X11 5×7 table
    generated by `probes/pixelfont/bdf2rust.py` — И, Й and й are the generator's `OVERRIDES`, the
    font's being illegible; a character is as wide as its ink, a space is 3 px, one blank column
    between characters). The digits and the colon come from the stock clock raster of the selected size
    — without a raster of that height the X11 digits, stretched like the letters; the letters are thin
    cells as tall as the digits (Middle 4×7, Large 5×9); the layer sits above the time and under the
    temporary layer, whose content is `Shown::{Face, Text}`. The select «Clock text size» (`Middle` by
    default; `Large` is always one line, a text wider than 25 px scrolls) sizes the own text and the
    temporary layer's text alike, re-laying both at once. In Middle the two lines fill the screen (rows
    0–7 and 8–15), the one line sits in rows 4–11, Large's line in rows 3–12. While an HA timer runs,
    the rest picture is its countdown: the clock raster of the last chosen size, under the spectrogram,
    the voice films and the timer bell, above the temporary layer, the own text and the face; in
    `Stock` the daemon takes the screen for it as for a voice film and hands it back after, `Off`
    counts in the dark. The timers mirror HA's connection: a client disconnect drops them, and HA does
    not resend running timers — after a restart of either side the countdown is missing until the next
    timer event (the bell still rings at the end). Two layers of its own the daemon takes the screen for
    stand above the voice films (the timer bell over the number): the Sendspin pairing code — a still
    top layer, shown whatever the face, `Stock` and `Off` included (six digits always as «123» over «456»
    in the Middle raster, `----` while no code; a shown code stays until the library withdraws it — the
    pairing window moves the dashes only) — and the answer's numbers while «Clock spoken numbers» is on
    (each for 3 s, the raster of the last chosen clock size; none in `Off`; each number carries the
    unit the text gives it — «3.6°C», «88%», «9.25 км/ч»). The numbers follow the speech: the
    helper's `duration`/`position` lines carry the play id (`PlayerEvent::{Duration, Position}` →
    `Dialog::{on_speech_playing, on_speech_duration, on_speech_position}`), a number's moment is
     its share of the text's weight (`speech_numbers::from_text_at`). Home Assistant streams
     `tts_proxy` without `Content-Length` and its MP3 has no Xing header, so `MediaPlayer` tells
     no length: the helper then downloads the track and counts MP3 frames (`Mp3Length`); a
     measured length still counts after the fallback engaged while it showed nothing, and a text
     that reaches the fallback clock waits one more second for it (`waits_for_length`) — a
     streamed answer's text comes after its audio began. Without a length `Timer::SpeechClock`
     falls back to three seconds each; the number rolls
    (`max_core::roll`): its strips enter from the right by the stock's easing and leave to the
    left on a change (`speech_number("")` rolls out, `speech_number_gone()` drops at once), and
    the screen thread sequences entry, rest and exit, resolving a finished exit at the top of
    `keep()` before any layer picks the frame. The API copy announces the
    clock with `has_clock: true` and the patch flag `clock_core_only: true`; the «Clock spoken
    numbers» switch is announced under the flag too, and the daemon publishes its state and stores
    the key `clock_spoken_numbers` in `settings.conf`.
- **Identity.** ESPHome name `yandex-max-` + last 6 hex digits of the `wlan0` MAC (same scheme
  as pulsar); the platform is checked via `ro.yndx.quasar.platform`, since the devicetree has no
  `yandex,*` compatible.

## Rules

- Code comments are English and explain only why (gotchas, device facts, links); docs (`README.md`,
  `docs/`) are Russian. Do not translate upstream text inside `third_party/`.
- Proprietary Yandex files (APK, `.so`, configs, recordings) never enter the repo; analysis copies
  live in the gitignored `dump/` of the sibling pulsar checkout or `/tmp`.
- No personal data in the repo: real IPs, MACs, device names with MAC suffix, serials, logs.
- Station safety: never touch the root method in `/odm` (`rootd`, `absshd`, `adbguard.sh`, its
  `/odm/etc/init/*.rc`) or `/data/local/tmp` files that are not ours; `/system` and `/vendor` are
  dm-verity. Our only file in `/odm` is `/odm/etc/init/pulsar-max.rc`, written and removed only by
  `tools/install.sh`. Tests that take the mic from io.sdk must restore it
  (`pm grant com.yandex.io.sdk android.permission.RECORD_AUDIO`, then `RECORD_AUDIO allow` + `kill`),
  and test files go to `/data/local/tmp/pulsar-max/` and are removed afterwards. Sound tests stay at
  volume <= 0.2 unless the owner allows more.
- Live tests with the owner: one step at a time, every prompt in Russian, say exactly what to
  watch or say before running it.
