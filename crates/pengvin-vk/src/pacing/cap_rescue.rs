//! `display.cap_rescue`: a title that misses the 31 to 45 the armed or the drive cap holds it at is held a while at the
//! next step it can keep: 40, 35 or 30.
//!
//! Missing the rate it is held at, a title stutters like one that is not held. Every change is eased, and each return
//! that fails doubles the wait before the next.
//!
//! No lock and no clock: the policy ([`super::Policy`]) owns one. Times are CLOCK_MONOTONIC nanoseconds, rates frames a
//! second.

const SECOND: u64 = 1_000_000_000;
const FLOOR: f64 = 30.0;
/// The rates a title that misses its own can be held at.
const STEPS: [f64; 4] = [45.0, 40.0, 35.0, FLOOR];
/// The caps that can be rescued: over the lowest step.
const RESCUED: std::ops::RangeInclusive<f64> = 31.0..=45.5;
/// This much under the rate allowed for [`SHORT_FOR`] is missing it.
const SHORT_BY: f64 = 1.5;
const SHORT_FOR: u64 = SECOND / 2;
/// Down to what the title gives: it misses those rates anyway, so nothing of it is felt.
const MISSED_PER_S: f64 = 8.0;
const DOWN_PER_S: f64 = 2.5;
const UP_PER_S: f64 = 1.0;
/// With no cap left to rescue.
const OUT_PER_S: f64 = 8.0;
const FREE: f64 = 60.0;
const FIRST_WAIT: u64 = 10 * SECOND;
const LONGEST_WAIT: u64 = 80 * SECOND;
/// This long without one, and the next rescue starts with the first wait again.
const FORGIVEN: u64 = 60 * SECOND;
const STEP_MOST: u64 = SECOND / 10;
/// The pace is that of about this many presents: one long frame is not missing the rate.
const PRESENTS: u64 = 16;

#[derive(Debug, Default)]
pub(super) struct Rescue {
    pub(super) enabled: bool,
    /// The rate allowed now; `None` with nothing to rescue.
    fps: Option<f64>,
    /// The step it goes down to.
    floor: f64,
    until: u64,
    short_since: Option<u64>,
    wait: u64,
    ended: u64,
    last_step: u64,
    pace: u64,
    cap: Option<f64>,
}

impl Rescue {
    /// Two presents were `apart`, stalls left out.
    pub(super) fn presented(&mut self, apart: u64) {
        self.pace = if self.pace == 0 { apart } else { self.pace - self.pace / PRESENTS + apart / PRESENTS };
    }

    pub(super) fn active(&self) -> bool {
        self.fps.is_some()
    }

    /// What the title gives.
    fn given(&self) -> f64 {
        1e9 / self.pace as f64
    }

    fn short(&mut self, now: u64, allowed: f64) -> bool {
        if (self.pace as f64) < 1e9 / (allowed - SHORT_BY) {
            self.short_since = None;
            return false;
        }
        now - *self.short_since.get_or_insert(now) >= SHORT_FOR
    }

    /// Holds a title that misses `missed` at the highest step under it that it can keep.
    fn hold(&mut self, now: u64, wait: u64, missed: f64) {
        let given = self.given() + 0.5;
        self.floor = STEPS.into_iter().find(|&step| step < missed - 0.5 && step <= given).unwrap_or(FLOOR);
        (self.wait, self.until, self.short_since) = (wait, now + wait, None);
    }

    /// The rate for the present being authorised at `now`, under the caps' own.
    pub(super) fn step(&mut self, now: u64, cap: Option<f64>) -> Option<f64> {
        let dt = now.saturating_sub(std::mem::replace(&mut self.last_step, now)).min(STEP_MOST) as f64 / 1e9;
        // A cap on its way up or down is not one the title misses.
        let still = std::mem::replace(&mut self.cap, cap) == cap;
        let Some(cap) = cap.filter(|cap| self.enabled && still && RESCUED.contains(cap)) else {
            self.short_since = None;
            let fps = self.fps? + OUT_PER_S * dt;
            self.end(now, fps, cap.unwrap_or(FREE));
            return self.fps;
        };
        if self.fps.is_some_and(|fps| fps > cap) {
            self.end(now, cap, cap);
        }
        match self.fps {
            None => {
                if self.short(now, cap) {
                    let again = self.wait != 0 && now.saturating_sub(self.ended) < FORGIVEN;
                    self.hold(now, if again { (self.wait * 2).min(LONGEST_WAIT) } else { FIRST_WAIT }, cap);
                    self.fps = Some(cap);
                }
            }
            Some(fps) if now < self.until => {
                let down = if fps > self.given() { MISSED_PER_S } else { DOWN_PER_S };
                let fps = (fps - down * dt).max(self.floor);
                self.fps = Some(fps);
                if fps == self.floor && fps > FLOOR && self.short(now, fps) {
                    self.hold(now, self.wait, fps);
                }
            }
            Some(fps) => {
                self.end(now, fps + UP_PER_S * dt, cap);
                if self.short(now, fps) {
                    self.hold(now, (self.wait * 2).min(LONGEST_WAIT), fps);
                    self.fps = Some(fps);
                }
            }
        }
        self.fps
    }

    fn end(&mut self, now: u64, fps: f64, at: f64) {
        self.fps = (fps < at).then_some(fps);
        if self.fps.is_none() {
            self.ended = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays until `end` a title that takes `work(now)` a frame under `cap(now)`: when, and the rate allowed.
    fn play_under(
        r: &mut Rescue,
        now: &mut u64,
        cap: impl Fn(u64) -> Option<f64>,
        work: impl Fn(u64) -> u64,
        end: u64,
    ) -> Vec<(u64, Option<f64>)> {
        let mut given = Vec::new();
        while *now < end {
            let cap = cap(*now);
            let fps = r.step(*now, cap);
            given.push((*now, fps));
            let held = fps.into_iter().chain(cap).fold(f64::INFINITY, f64::min);
            let apart = work(*now).max((1e9 / held) as u64);
            r.presented(apart);
            *now += apart;
        }
        given
    }

    fn play(r: &mut Rescue, now: &mut u64, cap: Option<f64>, work: impl Fn(u64) -> u64, end: u64) -> Vec<(u64, Option<f64>)> {
        play_under(r, now, |_| cap, work, end)
    }

    fn on() -> Rescue {
        Rescue { enabled: true, ..Default::default() }
    }

    fn lasts(fps: f64) -> impl Fn(u64) -> u64 {
        move |_| (1e9 / fps) as u64
    }

    /// Never faster than the way out, however far apart the presents.
    fn eased(given: &[(u64, Option<f64>)], cap: f64) -> bool {
        given.windows(2).all(|w| {
            let apart = (w[1].0 - w[0].0) as f64 / 1e9;
            (w[0].1.unwrap_or(cap) - w[1].1.unwrap_or(cap)).abs() <= OUT_PER_S * apart + 0.01
        })
    }

    fn lowest(given: &[(u64, Option<f64>)]) -> f64 {
        given.iter().filter_map(|g| g.1).fold(f64::INFINITY, f64::min)
    }

    #[test]
    fn one_that_keeps_35_is_left_alone_through_a_long_frame() {
        let (mut r, mut now) = (on(), SECOND);
        let work = |now: u64| if now / SECOND % 4 == 0 && now % SECOND < 30_000_000 { 60_000_000 } else { 25_000_000 };
        assert!(play(&mut r, &mut now, Some(35.0), work, 60 * SECOND).iter().all(|g| g.1.is_none()));
    }

    #[test]
    fn one_that_keeps_45_is_left_alone_through_a_long_frame() {
        let (mut r, mut now) = (on(), SECOND);
        let work = |now: u64| if now / SECOND % 4 == 0 && now % SECOND < 30_000_000 { 60_000_000 } else { 20_000_000 };
        assert!(play(&mut r, &mut now, Some(45.0), work, 60 * SECOND).iter().all(|g| g.1.is_none()));
    }

    #[test]
    fn one_short_of_35_is_eased_to_30_and_tried_ever_less_often() {
        let (mut r, mut now) = (on(), SECOND);
        let given = play(&mut r, &mut now, Some(35.0), lasts(32.0), 200 * SECOND);
        let at = |s: u64| given.iter().find(|g| g.0 >= s * SECOND).unwrap().1;
        assert!(at(1).is_none() && at(2).is_some_and(|f| f > 30.0), "on its way");
        assert_eq!(at(6), Some(30.0));
        assert!(eased(&given, 35.0), "no step felt");
        let tries = given.windows(2).filter(|w| w[0].1 == Some(FLOOR) && w[1].1 != Some(FLOOR)).count();
        assert!((3..=4).contains(&tries), "after 10, 20, 40 and 80 s: {tries}");
    }

    #[test]
    fn one_short_of_45_is_held_at_the_highest_step_it_keeps() {
        for (gives, step) in [(42.0, 40.0), (37.0, 35.0), (32.0, 30.0), (26.0, 30.0)] {
            let (mut r, mut now) = (on(), SECOND);
            let given = play(&mut r, &mut now, Some(45.0), lasts(gives), 120 * SECOND);
            assert!(eased(&given, 45.0), "{gives}");
            assert_eq!(lowest(&given), step, "{gives}");
        }
    }

    #[test]
    fn a_step_that_becomes_too_much_is_left_for_the_next() {
        let (mut r, mut now) = (on(), SECOND);
        assert_eq!(lowest(&play(&mut r, &mut now, Some(45.0), lasts(42.0), 6 * SECOND)), 40.0);
        let given = play(&mut r, &mut now, Some(45.0), lasts(36.0), 10 * SECOND);
        assert!(eased(&given, 45.0));
        assert_eq!(given.last().unwrap().1, Some(35.0));
    }

    #[test]
    fn one_with_room_again_goes_back_to_its_cap_little_by_little() {
        for (cap, gives) in [(35.0, 45.0), (45.0, 60.0)] {
            let (mut r, mut now) = (on(), SECOND);
            play(&mut r, &mut now, Some(cap), lasts(32.0), 8 * SECOND);
            assert!(r.active());
            let given = play(&mut r, &mut now, Some(cap), lasts(gives), 40 * SECOND);
            assert!(eased(&given, cap) && !r.active(), "{cap}");
        }
    }

    #[test]
    fn only_a_cap_of_31_to_45_is_rescued() {
        for (cap, enabled) in [(Some(30.0), true), (Some(50.0), true), (None, true), (Some(35.0), false)] {
            let (mut r, mut now) = (Rescue { enabled, ..Default::default() }, SECOND);
            assert!(play(&mut r, &mut now, cap, lasts(28.0), 20 * SECOND).iter().all(|g| g.1.is_none()), "{cap:?}");
        }
    }

    #[test]
    fn a_cap_on_its_way_up_is_not_missed() {
        let (mut r, mut now) = (on(), SECOND);
        let rising = |now: u64| Some(30.0 + 10.0 * (now - SECOND) as f64 / 1e9);
        assert!(play_under(&mut r, &mut now, rising, lasts(34.0), 4 * SECOND).iter().all(|g| g.1.is_none()));
    }

    #[test]
    fn a_cap_lowered_under_the_step_held_is_rescued_from_its_own() {
        let (mut r, mut now) = (on(), SECOND);
        play(&mut r, &mut now, Some(45.0), lasts(42.0), 6 * SECOND);
        play(&mut r, &mut now, Some(35.0), lasts(42.0), 7 * SECOND);
        assert!(!r.active());
        play(&mut r, &mut now, Some(35.0), lasts(32.0), 12 * SECOND);
        assert_eq!(r.fps, Some(30.0));
    }

    #[test]
    fn with_the_cap_gone_it_lets_go_at_the_pace_of_the_others() {
        let (mut r, mut now) = (on(), SECOND);
        play(&mut r, &mut now, Some(35.0), lasts(32.0), 8 * SECOND);
        let given = play(&mut r, &mut now, None, lasts(55.0), 13 * SECOND);
        assert!(given[0].1.is_some() && given.last().unwrap().1.is_none());
    }
}
