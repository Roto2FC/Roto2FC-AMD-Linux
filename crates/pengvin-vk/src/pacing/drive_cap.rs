//! `display.drive_cap`: at the wheel, a title that cannot keep well above 30 (or `drive_cap_fps`) is held there until
//! it can.
//!
//! A rate that wanders between 30 and 40 is felt as a stutter where a steady 30 is not. Whether there is room again
//! cannot be read off a held title, whose threads all wait for each other, so it is tried: the cap is eased up, and
//! comes back down if the title does not follow. Each try that fails doubles the wait before the next.
//!
//! No lock and no clock: the policy ([`super::Policy`]) owns one. Times are CLOCK_MONOTONIC nanoseconds.

const SECOND: u64 = 1_000_000_000;
/// Under this much over the rate to hold for [`SLOW_FOR`], the title is held.
const SLOW_OVER: f64 = 6.0;
const SLOW_FOR: u64 = SECOND;
/// A try has to be allowed this much over it before being slow tells anything.
const TRIED_OVER: f64 = 12.0;
const FREE_FPS: f64 = 60.0;
const DOWN_FPS_PER_S: f64 = 20.0;
const UP_FPS_PER_S: f64 = 5.0;
const FIRST_WAIT: u64 = 10 * SECOND;
const LONGEST_WAIT: u64 = 80 * SECOND;
/// This long free, and the next hold starts with the first wait again.
const FORGIVEN: u64 = 60 * SECOND;
const STEP_MOST: u64 = SECOND / 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Free,
    Held {
        until: u64,
    },
    Trying,
}

#[derive(Debug)]
pub(super) struct DriveCap {
    enabled: bool,
    /// The rate to hold.
    held: f64,
    driving: bool,
    phase: Phase,
    /// The rate allowed now; `None` while the cap is off.
    fps: Option<f64>,
    slow_since: Option<u64>,
    wait: u64,
    freed: u64,
    last_step: u64,
}

impl Default for DriveCap {
    fn default() -> Self {
        DriveCap {
            enabled: false,
            held: 30.0,
            driving: false,
            phase: Phase::Free,
            fps: None,
            slow_since: None,
            wait: 0,
            freed: 0,
            last_step: 0,
        }
    }
}

impl DriveCap {
    /// The rate to hold; `None` turns it off.
    pub(super) fn configure(&mut self, fps: Option<f64>) {
        self.enabled = fps.is_some();
        self.held = fps.unwrap_or(self.held);
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn driving(&mut self, driving: bool) {
        self.driving = driving;
    }

    /// Whether the title has been within [`SLOW_OVER`] of the rate to hold for [`SLOW_FOR`].
    fn slow(&mut self, now: u64, pace: u64) -> bool {
        if (pace as f64) < 1e9 / (self.held + SLOW_OVER) {
            self.slow_since = None;
            return false;
        }
        now - *self.slow_since.get_or_insert(now) >= SLOW_FOR
    }

    fn hold(&mut self, now: u64) {
        self.phase = Phase::Held { until: now + self.wait };
        self.slow_since = None;
    }

    /// The cap for the present being authorised at `now`, as an interval. `pace` is how far apart the title's presents
    /// lately were (0: not known yet). `rescued`: it is held lower still, and no try would tell anything.
    pub(super) fn step(&mut self, now: u64, pace: u64, rescued: bool) -> Option<u64> {
        let dt = now.saturating_sub(std::mem::replace(&mut self.last_step, now)).min(STEP_MOST) as f64 / 1e9;
        if !(self.enabled && self.driving) {
            // Out of the car: no more tries, only the way up.
            (self.phase, self.slow_since) = (Phase::Free, None);
            self.fps = self.fps.map(|fps| fps + 2.0 * UP_FPS_PER_S * dt).filter(|&fps| fps < FREE_FPS);
            return self.interval();
        }
        match self.phase {
            Phase::Free => {
                if self.slow(now, pace) {
                    let again = self.wait != 0 && now.saturating_sub(self.freed) < FORGIVEN;
                    self.wait = if again { (self.wait * 2).min(LONGEST_WAIT) } else { FIRST_WAIT };
                    self.fps.get_or_insert((1e9 / pace as f64).max(self.held));
                    self.hold(now);
                }
            }
            Phase::Held { until } => {
                self.fps = self.fps.map(|fps| (fps - DOWN_FPS_PER_S * dt).max(self.held));
                if rescued {
                    self.phase = Phase::Held { until: until.max(now + FIRST_WAIT) };
                } else if now >= until {
                    self.phase = Phase::Trying;
                }
            }
            Phase::Trying => {
                let fps = self.fps.unwrap_or(self.held) + UP_FPS_PER_S * dt;
                self.fps = Some(fps);
                if fps < self.held + TRIED_OVER {
                    self.slow_since = None;
                } else if self.slow(now, pace) {
                    self.wait = (self.wait * 2).min(LONGEST_WAIT);
                    self.hold(now);
                } else if fps >= FREE_FPS {
                    (self.fps, self.phase, self.freed) = (None, Phase::Free, now);
                }
            }
        }
        self.interval()
    }

    fn interval(&self) -> Option<u64> {
        self.fps.map(|fps| (1e9 / fps).round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELD: Option<u64> = Some(33_333_333);

    /// Drives until `end` a title that takes `work` a frame; the caps given, one for each present.
    fn drive(cap: &mut DriveCap, now: &mut u64, work: u64, end: u64) -> Vec<Option<u64>> {
        let mut given = Vec::new();
        let mut pace = work;
        while *now < end {
            let held = cap.step(*now, pace, false);
            pace = held.unwrap_or(0).max(work);
            *now += pace;
            given.push(held);
        }
        given
    }

    fn at_the_wheel() -> DriveCap {
        let mut cap = DriveCap::default();
        cap.configure(Some(30.0));
        cap.driving(true);
        cap
    }

    #[test]
    fn a_title_well_above_30_is_left_alone() {
        let (mut cap, mut now) = (at_the_wheel(), SECOND);
        assert!(drive(&mut cap, &mut now, SECOND / 45, 60 * SECOND).iter().all(Option::is_none));
    }

    #[test]
    fn one_near_30_is_held_and_tried_ever_less_often_while_it_does_not_follow() {
        let (mut cap, mut now) = (at_the_wheel(), SECOND);
        let given = drive(&mut cap, &mut now, SECOND / 33, 200 * SECOND);
        assert!(given[..30].iter().all(Option::is_none), "a second of it first");
        assert_eq!(given[60], HELD);
        assert!(given.windows(2).all(|w| w[0].is_none() || w[1].is_some()), "never let go");
        let tries = given.windows(2).filter(|w| w[0] == HELD && w[1] != HELD).count();
        assert!((3..=4).contains(&tries), "after 10, 20, 40 and 80 s: {tries}");
        let steady = given.iter().filter(|&&g| g == HELD).count() * 10 / given.len();
        assert!(steady >= 7, "at 30 most of the time: {steady} of 10");
    }

    #[test]
    fn one_with_room_again_is_let_go_with_no_step_felt() {
        let (mut cap, mut now) = (at_the_wheel(), SECOND);
        drive(&mut cap, &mut now, SECOND / 33, 6 * SECOND);
        assert_eq!(cap.interval(), HELD);
        let given = drive(&mut cap, &mut now, SECOND / 70, 30 * SECOND);
        assert_eq!(given.last(), Some(&None));
        let caps: Vec<u64> = given.into_iter().flatten().collect();
        assert!(caps.windows(2).all(|w| w[0].abs_diff(w[1]) < 1_000_000), "each frame within 1 ms of the one before");
    }

    #[test]
    fn leaving_the_car_or_switching_it_off_lets_go() {
        for off in [true, false] {
            let (mut cap, mut now) = (at_the_wheel(), SECOND);
            drive(&mut cap, &mut now, SECOND / 32, 6 * SECOND);
            if off { cap.configure(None) } else { cap.driving(false) }
            let end = now + 4 * SECOND;
            let given = drive(&mut cap, &mut now, SECOND / 32, end);
            assert!(given[0].is_some() && given.last() == Some(&None));
        }
    }
}
