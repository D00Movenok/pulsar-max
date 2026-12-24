//! Owner-output adapter for the Sendspin player: the same req / generation protocol as the
//! upstream ALSA sink (start-order tokens, revocation, readiness only after the first played
//! frames), with `configure` / `release` applied to the `AudioOutput` right away — the output
//! serializes its own streams, so there is no separate output lock here.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::AudioOutput;
#[cfg(test)]
use crate::Written;

#[derive(Clone, Copy)]
enum Req {
    None,
    Configure { rate: u32, channels: u8, bits: u8 },
    Release,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Closed,
    Ready,
    Reported,
}

struct Request {
    pending: Req,
    // The start order survives the request being applied to the output.
    start: Option<u64>,
    output: Output,
}

pub(crate) struct Sink {
    output: Arc<dyn AudioOutput>,
    req: Mutex<Request>,
    req_gen: AtomicU32,
    applied_gen: AtomicU32,
    active: Mutex<bool>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(sendspin_ffi)]
fn now_us() -> i64 {
    crate::ffi::now_us()
}

/// Tests pass the clock explicitly to `write_at`; this std clock only backs `write`.
#[cfg(not(sendspin_ffi))]
fn now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}

impl Sink {
    pub(crate) fn new(output: Arc<dyn AudioOutput>) -> Self {
        Self {
            output,
            req: Mutex::new(Request {
                pending: Req::None,
                start: None,
                output: Output::Closed,
            }),
            req_gen: AtomicU32::new(0),
            applied_gen: AtomicU32::new(0),
            active: Mutex::new(false),
        }
    }

    pub(crate) fn configure(&self, rate: u32, channels: u8, bits: u8) -> u64 {
        let order = {
            let mut req = lock(&self.req);
            let order = pulsar_core::audio_start_order();
            self.record(
                &mut req,
                Req::Configure {
                    rate,
                    channels,
                    bits,
                },
                Some(order),
            );
            order
        };
        self.apply_pending();
        order
    }

    pub(crate) fn owns_start(&self, order: u64) -> bool {
        lock(&self.req).start == Some(order)
    }

    pub(crate) fn take_ready_start(&self) -> Option<u64> {
        let mut req = lock(&self.req);
        if req.output != Output::Ready {
            return None;
        }
        req.output = Output::Reported;
        req.start
    }

    pub(crate) fn output_is_current(&self, order: u64) -> bool {
        let req = lock(&self.req);
        req.start == Some(order) && req.output != Output::Closed
    }

    /// Stream ended: drop what is queued and release the output so it is not held while idle.
    pub(crate) fn release(&self) {
        self.record(&mut lock(&self.req), Req::Release, None);
        self.apply_pending();
    }

    /// Closes the admission synchronously; the output itself is closed by the sync task or
    /// `finish_request`.
    pub(crate) fn revoke_before(&self, order: u64) -> bool {
        let mut req = lock(&self.req);
        if !req.start.is_some_and(|start| start < order) {
            return false;
        }
        self.record(&mut req, Req::Release, None);
        true
    }

    /// Вызывается вне LocalSet, если новых записей может не быть.
    pub(crate) fn finish_request(&self) {
        if self.pending() {
            self.apply_pending();
        }
    }

    pub(crate) fn set_gain(&self, g: f32) {
        self.output.set_gain(g.clamp(0.0, 1.0));
    }

    /// Sync task: (bytes consumed, frames played to report, their finish time in µs).
    pub(crate) fn write(&self, data: &[u8], timeout_ms: u32) -> (usize, u32, i64) {
        let generation = self.req_gen.load(SeqCst);
        let once = self.write_once(data, timeout_ms, generation);
        self.report(once, now_us())
    }

    /// `write` with an explicit clock, so the tests stay deterministic.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn write_at(&self, data: &[u8], timeout_ms: u32, now_us: i64) -> (usize, u32, i64) {
        let generation = self.req_gen.load(SeqCst);
        let once = self.write_once(data, timeout_ms, generation);
        self.report(once, now_us)
    }

    fn pending(&self) -> bool {
        self.req_gen.load(SeqCst) != self.applied_gen.load(SeqCst)
    }

    fn record(&self, req: &mut Request, pending: Req, start: Option<u64>) {
        *req = Request {
            pending,
            start,
            output: Output::Closed,
        };
        self.req_gen.fetch_add(1, SeqCst);
    }

    /// Holds the `req` guard across the call so two threads cannot interleave applies at the
    /// output, like the upstream sink applies under its `io` lock; the output does not block
    /// per its contract.
    fn apply_pending(&self) {
        let mut req = lock(&self.req);
        self.applied_gen.store(self.req_gen.load(SeqCst), SeqCst);
        match std::mem::replace(&mut req.pending, Req::None) {
            Req::None => {}
            Req::Configure {
                rate,
                channels,
                bits,
            } => {
                *lock(&self.active) = true;
                self.output.configure(rate, channels, bits);
            }
            Req::Release => {
                *lock(&self.active) = false;
                self.output.release();
            }
        }
    }

    /// Performs the write; the finish time it returns is relative and must be added to a clock
    /// read only after the write returns.
    fn write_once(&self, data: &[u8], timeout_ms: u32, generation: u32) -> (usize, u32, i64) {
        let length = data.len();
        if self.pending() {
            self.apply_pending();
            return (length, 0, 0);
        }
        if self.applied_gen.load(SeqCst) != generation || !*lock(&self.active) {
            return (length, 0, 0); // stale audio after stream end: discard
        }
        let w = self.output.write(data, timeout_ms);
        if self.req_gen.load(SeqCst) != generation {
            // A configure or release landed while the output was held: the frames belong to the
            // dropped stream, so they are discarded without a report.
            self.apply_pending();
            return (length, 0, 0);
        }
        if w.played > 0 {
            // shortcut: Written has no loss signal, so output_is_current stays true while the device is down; upgrade when it bites.
            let mut req = lock(&self.req);
            if self.req_gen.load(SeqCst) == generation
                && req.start.is_some()
                && req.output == Output::Closed
            {
                req.output = Output::Ready;
            }
        }
        // A request that arrived while the output was held must not wait for the next write: a
        // release may be the last event, and the output would stay configured.
        self.finish_request();
        (w.bytes, w.played, w.finish_in_us)
    }

    /// Frames are reported only together with their finish time; without one the library could
    /// not place them in time.
    fn report(&self, once: (usize, u32, i64), now_us: i64) -> (usize, u32, i64) {
        let (bytes, played, finish_in_us) = once;
        let finish_us = if played > 0 && finish_in_us > 0 {
            now_us + finish_in_us
        } else {
            0
        };
        (bytes, if finish_us != 0 { played } else { 0 }, finish_us)
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // Like the upstream sink, which closes only the PCM it opened: without a configured
        // stream there is nothing to release, and set_gain alone must not release the output.
        if *lock(&self.active) {
            self.output.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        calls: Mutex<Vec<String>>,
        results: Mutex<std::collections::VecDeque<Written>>,
    }

    impl Fake {
        fn new(results: Vec<Written>) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(results.into()),
            })
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl AudioOutput for Fake {
        fn configure(&self, rate: u32, channels: u8, bits: u8) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("configure {rate}/{channels}/{bits}"));
        }

        fn release(&self) {
            self.calls.lock().unwrap().push("release".into());
        }

        fn set_gain(&self, g: f32) {
            self.calls.lock().unwrap().push(format!("set_gain {g}"));
        }

        fn write(&self, data: &[u8], _timeout_ms: u32) -> Written {
            self.results.lock().unwrap().pop_front().unwrap_or(Written {
                bytes: data.len(),
                played: 0,
                finish_in_us: 0,
            })
        }
    }

    fn written(bytes: usize, played: u32, finish_in_us: i64) -> Written {
        Written {
            bytes,
            played,
            finish_in_us,
        }
    }

    #[test]
    fn configure_returns_a_fresh_order_and_reconfigures_the_output() {
        let out = Fake::new(vec![]);
        let sink = Sink::new(out.clone());
        let a = sink.configure(48_000, 2, 16);
        let b = sink.configure(44_100, 2, 16);
        assert!(b > a, "orders grow");
        assert!(sink.owns_start(b) && !sink.owns_start(a));
        assert_eq!(
            out.calls(),
            ["configure 48000/2/16", "configure 44100/2/16"]
        );
    }

    #[test]
    fn the_output_is_ready_after_the_first_played_frames() {
        let sink = Sink::new(Fake::new(vec![
            written(4096, 0, 0),
            written(4096, 1024, 130_000),
        ]));
        let order = sink.configure(48_000, 2, 16);
        assert_eq!(sink.take_ready_start(), None, "nothing played yet");
        assert_eq!(sink.write_at(&[0; 4096], 100, 1_000_000), (4096, 0, 0));
        assert_eq!(sink.take_ready_start(), None, "still nothing played");
        assert_eq!(
            sink.write_at(&[0; 4096], 100, 2_000_000),
            (4096, 1024, 2_130_000)
        );
        assert_eq!(sink.take_ready_start(), Some(order));
        assert_eq!(sink.take_ready_start(), None, "reported once");
        assert!(sink.output_is_current(order));
    }

    #[test]
    fn readiness_is_reported_once_per_start() {
        let sink = Sink::new(Fake::new(vec![
            written(4096, 512, 130_000),
            written(4096, 512, 130_000),
            written(4096, 512, 130_000),
        ]));
        let order = sink.configure(48_000, 2, 16);
        assert_eq!(
            sink.write_at(&[0; 4096], 100, 1_000_000),
            (4096, 512, 1_130_000)
        );
        assert_eq!(sink.take_ready_start(), Some(order));
        assert_eq!(
            sink.write_at(&[0; 4096], 100, 2_000_000),
            (4096, 512, 2_130_000)
        );
        assert_eq!(sink.take_ready_start(), None, "ready is reported once");
        let next = sink.configure(48_000, 2, 16);
        assert!(next > order);
        assert_eq!(
            sink.write_at(&[0; 4096], 100, 3_000_000),
            (4096, 512, 3_130_000)
        );
        assert_eq!(sink.take_ready_start(), Some(next));
    }

    #[test]
    fn revoked_start_discards_queued_audio() {
        let out = Fake::new(vec![]);
        let sink = Sink::new(out.clone());
        let stale = sink.configure(48_000, 2, 16);
        assert!(sink.revoke_before(pulsar_core::audio_start_order()));
        assert!(!sink.output_is_current(stale));
        sink.finish_request();
        assert_eq!(sink.write_at(&[0; 4096], 100, 3_000_000), (4096, 0, 0));
        assert_eq!(out.calls(), ["configure 48000/2/16", "release"]);
    }

    #[test]
    fn finish_time_is_zero_without_played_frames() {
        let sink = Sink::new(Fake::new(vec![written(4096, 0, 130_000)]));
        sink.configure(48_000, 2, 16);
        assert_eq!(sink.write_at(&[0; 4096], 100, 5_000_000), (4096, 0, 0));
    }

    #[test]
    fn played_frames_without_a_finish_time_are_not_reported() {
        let sink = Sink::new(Fake::new(vec![written(4096, 512, 0)]));
        sink.configure(48_000, 2, 16);
        assert_eq!(sink.write_at(&[0; 4096], 100, 5_000_000), (4096, 0, 0));
    }

    #[test]
    fn gain_goes_to_the_output() {
        let out = Fake::new(vec![]);
        Sink::new(out.clone()).set_gain(0.5);
        assert_eq!(out.calls(), ["set_gain 0.5"]);
    }
}
