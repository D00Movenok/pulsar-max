//! The map of Home Assistant's timers and the one the screen shows: the running timer that
//! ends first, else the paused one with the least time left (a port of upstream pulsar's
//! `controller/logic.rs`), with a grace for timers that ran out before `Finished` arrives —
//! the stock bell film follows `Finished`, so the screen must not jump to the clock first.

use crate::dialog::HaTimerEvent;
use std::collections::BTreeMap;

/// How long a timer that ran out keeps showing before it is dropped without `Finished`.
pub const GRACE_MS: i64 = 5_000;

/// An HA voice timer as the map keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaTimer {
    pub active: bool,
    /// While active.
    pub end_ms: i64,
    /// While paused.
    pub seconds_left: u32,
}

/// What the screen shows of a timer: the time left — negative past zero only within the
/// grace — and whether the timer is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Countdown {
    pub left_ms: i64,
    pub active: bool,
}

/// The map of HA's timers by id.
#[derive(Default)]
pub struct Timers {
    timers: BTreeMap<String, HaTimer>,
}

impl Timers {
    /// Puts the timer into the map or drops it from it.
    pub fn on(
        &mut self,
        event: HaTimerEvent,
        id: &str,
        active: bool,
        seconds_left: u32,
        now_ms: i64,
    ) {
        match event {
            HaTimerEvent::Started | HaTimerEvent::Updated => {
                self.timers.insert(
                    id.to_string(),
                    HaTimer {
                        active,
                        end_ms: now_ms + i64::from(seconds_left) * 1000,
                        seconds_left,
                    },
                );
            }
            HaTimerEvent::Cancelled | HaTimerEvent::Finished => {
                self.timers.remove(id);
            }
        }
    }

    /// HA does not resend its timers after a reconnect: the mirror drops them with the client.
    pub fn clear(&mut self) {
        self.timers.clear();
    }

    /// The timer the screen shows: the running one that ends first, else the paused one with
    /// the least time left; ties go to the smallest id, so the choice does not flicker. A timer
    /// that ran out keeps showing within the grace and is skipped once the grace is over; a
    /// paused one with no time left is not shown at all, until HA resumes or cancels it.
    pub fn pick(&self, now_ms: i64) -> Option<(&str, Countdown)> {
        let mut best: Option<(&str, HaTimer, i64)> = None;
        for (id, tm) in &self.timers {
            let left = if tm.active {
                tm.end_ms - now_ms
            } else {
                if tm.seconds_left == 0 {
                    continue;
                }
                i64::from(tm.seconds_left) * 1000
            };
            if left <= -GRACE_MS {
                continue;
            }
            let better = match &best {
                None => true,
                Some((_, b, bl)) => {
                    (tm.active && !b.active) || (tm.active == b.active && left < *bl)
                }
            };
            if better {
                best = Some((id, *tm, left));
            }
        }
        best.map(|(id, tm, left)| {
            (
                id,
                Countdown {
                    left_ms: left,
                    active: tm.active,
                },
            )
        })
    }
}

/// The countdown in whole seconds (a part of a second counts as a whole one, nothing below
/// zero): minutes and seconds under an hour, hours and minutes from an hour, the hours capped
/// at 99.
pub fn countdown(left_ms: i64) -> (u8, u8) {
    let left_s = ((left_ms + 999) / 1000).max(0);
    if left_s >= 3600 {
        ((left_s / 3600).min(99) as u8, (left_s / 60 % 60) as u8)
    } else {
        ((left_s / 60) as u8, (left_s % 60) as u8)
    }
}

/// How long until the picture changes: to the next whole second of the countdown while it
/// shows, never while it holds at zero.
pub fn step_ms(left_ms: i64) -> u64 {
    if left_ms >= 1 {
        ((left_ms - 1) % 1000 + 1) as u64
    } else {
        u64::MAX
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog::HaTimerEvent;

    const S: i64 = 1000;

    #[test]
    fn events_keep_a_map_of_timers() {
        let mut t = Timers::default();
        t.on(HaTimerEvent::Started, "a", true, 60, 10 * S);
        assert_eq!(
            t.pick(10 * S),
            Some((
                "a",
                Countdown {
                    left_ms: 60 * S,
                    active: true
                }
            ))
        );
        // Paused: the time left is what HA says, and the clock does not touch it.
        t.on(HaTimerEvent::Updated, "a", false, 30, 12 * S);
        assert_eq!(
            t.pick(99 * S),
            Some((
                "a",
                Countdown {
                    left_ms: 30 * S,
                    active: false
                }
            ))
        );
        // Resumed: counted from the event again.
        t.on(HaTimerEvent::Updated, "a", true, 30, 100 * S);
        assert_eq!(
            t.pick(101 * S),
            Some((
                "a",
                Countdown {
                    left_ms: 29 * S,
                    active: true
                }
            ))
        );
        t.on(HaTimerEvent::Cancelled, "a", true, 0, 102 * S);
        assert_eq!(t.pick(102 * S), None);
        t.on(HaTimerEvent::Started, "b", true, 5, 102 * S);
        t.on(HaTimerEvent::Finished, "b", true, 0, 107 * S);
        assert_eq!(t.pick(107 * S), None);
        // Paused at zero: nothing to count, not shown until HA resumes or cancels it.
        t.on(HaTimerEvent::Updated, "z", false, 0, 108 * S);
        assert_eq!(t.pick(108 * S), None);
        t.on(HaTimerEvent::Cancelled, "z", false, 0, 109 * S);
    }

    #[test]
    fn clear_drops_the_timers_with_the_lost_client() {
        let mut t = Timers::default();
        t.on(HaTimerEvent::Started, "a", true, 60, 10 * S);
        t.clear();
        assert_eq!(t.pick(10 * S), None);
    }

    #[test]
    fn the_running_timer_that_ends_first_wins_then_the_paused_one_with_the_least_left() {
        let mut t = Timers::default();
        t.on(HaTimerEvent::Started, "slow", true, 120, 0);
        t.on(HaTimerEvent::Started, "fast", true, 30, 0);
        assert_eq!(
            t.pick(5 * S),
            Some((
                "fast",
                Countdown {
                    left_ms: 25 * S,
                    active: true
                }
            ))
        );
        t.on(HaTimerEvent::Updated, "fast", false, 20, 5 * S);
        assert_eq!(
            t.pick(5 * S),
            Some((
                "slow",
                Countdown {
                    left_ms: 115 * S,
                    active: true
                }
            )),
            "a running timer beats a paused one"
        );
        t.on(HaTimerEvent::Cancelled, "slow", true, 0, 5 * S);
        t.on(HaTimerEvent::Started, "b", false, 20, 5 * S);
        assert_eq!(
            t.pick(5 * S),
            Some((
                "b",
                Countdown {
                    left_ms: 20 * S,
                    active: false
                }
            ))
        );
        // Equal leftovers: the smaller id, so the choice does not flicker.
        assert_eq!(t.pick(9 * S).map(|(id, _)| id), Some("b"));
    }

    #[test]
    fn a_timer_that_ran_out_shows_zero_for_a_grace_then_drops() {
        let mut t = Timers::default();
        t.on(HaTimerEvent::Started, "a", true, 10, 0);
        assert_eq!(
            t.pick(9 * S + 1),
            Some((
                "a",
                Countdown {
                    left_ms: 999,
                    active: true
                }
            ))
        );
        // Ran out: zero until Finished comes, or the grace is over.
        assert_eq!(
            t.pick(10 * S + 400),
            Some((
                "a",
                Countdown {
                    left_ms: -400,
                    active: true
                }
            ))
        );
        assert_eq!(t.pick(10 * S + GRACE_MS), None);
        assert_eq!(t.pick(60 * S), None, "not stuck on zero");
    }

    #[test]
    fn the_countdown_rounds_up_and_shows_minutes_and_seconds_then_hours_and_minutes() {
        assert_eq!(
            countdown(5 * S + 1),
            (0, 6),
            "a part of a second counts as a whole one"
        );
        assert_eq!(countdown(59 * S + 999), (1, 0));
        assert_eq!(countdown(12 * 60 * S + 34 * S), (12, 34));
        assert_eq!(countdown(3600 * S), (1, 0), "an hour: hours and minutes");
        assert_eq!(countdown(100 * 3600 * S), (99, 0), "hours are capped at 99");
        assert_eq!(countdown(0), (0, 0));
        assert_eq!(countdown(-400), (0, 0));
        assert_eq!(step_ms(5 * S + 1), 1);
        assert_eq!(step_ms(5 * S), 1000);
        assert_eq!(step_ms(5 * S + 999), 999);
        assert_eq!(step_ms(1), 1);
        assert_eq!(step_ms(0), u64::MAX);
        assert_eq!(step_ms(-400), u64::MAX);
    }
}
