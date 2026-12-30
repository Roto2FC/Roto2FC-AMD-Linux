//! `display.armed_cap`: a lower cap from the moment the player reaches for a weapon until it is put away.
//!
//! Aiming makes the title do a burst of work in one frame. At 50 fps nothing is left to absorb it; at 30 there is a
//! third of a frame. The cap has to be down before the aim, so it starts at the press of the left shoulder on foot (a
//! tap draws the weapon, a hold opens the wheel), about half a second before the weapon is in the hand, and glides: a
//! step down is felt as a hitch of its own.
//!
//! No lock and no clock: the policy ([`super::Policy`]) owns one. Times are CLOCK_MONOTONIC nanoseconds.

/// How long a press waits for a weapon after the shoulder is let go.
const GRACE_NS: u64 = 1_000_000_000;
/// How long the cap stays after the weapon is put away.
const HOLD_NS: u64 = 2_500_000_000;
/// The way back up, in frames a second gained each second.
const UP_FPS_PER_S: f64 = 10.0;
/// The way up ends here where nothing else says how fast the title ran.
const FREE_FPS: f64 = 60.0;
/// A step longer than this is a load or a stall, and moves the ramp no further than this.
const STEP_MOST_NS: u64 = 100_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmedCapSettings {
    pub enabled: bool,
    pub fps: f64,
    /// The way down, in milliseconds.
    pub ramp_ms: f64,
}

impl Default for ArmedCapSettings {
    fn default() -> Self {
        ArmedCapSettings { enabled: false, fps: 30.0, ramp_ms: 300.0 }
    }
}

#[derive(Debug, Default)]
pub(super) struct ArmedCap {
    settings: ArmedCapSettings,
    /// On foot in play, and whether a weapon is out; `None` anywhere else.
    armed: Option<bool>,
    shoulder: bool,
    /// The shoulder went down on foot and the wheel's items were not asked for since.
    reaching: bool,
    grace_until: u64,
    hold_until: u64,
    /// The rate allowed now; `None` while the cap is off.
    fps: Option<f64>,
    down_per_s: f64,
    ceiling: f64,
    last_step: u64,
}

impl ArmedCap {
    pub(super) fn configure(&mut self, settings: ArmedCapSettings) {
        self.settings = settings;
        if !settings.enabled {
            self.forget();
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.settings.enabled
    }

    fn forget(&mut self) {
        (self.armed, self.reaching, self.grace_until, self.hold_until) = (None, false, 0, 0);
    }

    /// The pad's shoulders at `now`. The right one, with the left held, turns the wheel to its items: no weapon is
    /// being reached for.
    pub(super) fn shoulders(&mut self, left: bool, right: bool, now: u64) {
        let was = std::mem::replace(&mut self.shoulder, left);
        if !self.settings.enabled || self.armed.is_none() {
            self.reaching = false;
            return;
        }
        if left && !was {
            self.reaching = true;
        }
        if left && right {
            (self.reaching, self.grace_until) = (false, 0);
        }
        if self.reaching {
            // Renewed while held, so the grace counts from the release.
            self.grace_until = now + GRACE_NS;
            self.reaching = left;
        }
    }

    pub(super) fn player(&mut self, armed: Option<bool>, now: u64) {
        if !self.settings.enabled {
            return;
        }
        if armed.is_none() {
            self.forget();
            return;
        }
        if self.armed == Some(true) && armed == Some(false) {
            // The press that puts it away reaches for nothing.
            (self.reaching, self.grace_until, self.hold_until) = (false, 0, now + HOLD_NS);
        }
        self.armed = armed;
    }

    fn wanted(&self, now: u64) -> bool {
        self.armed == Some(true) || self.reaching || now < self.grace_until || now < self.hold_until
    }

    /// The cap for the present being authorised at `now`, as an interval. `pace` is how far apart the title's presents
    /// lately were and `asked` the interval it is held to without this (0 for none).
    pub(super) fn step(&mut self, now: u64, pace: u64, asked: u64) -> Option<u64> {
        let dt = now.saturating_sub(std::mem::replace(&mut self.last_step, now)).min(STEP_MOST_NS) as f64 / 1e9;
        let target = self.settings.fps;
        if self.settings.enabled && self.armed.is_none() {
            // A vehicle, a menu, a load: nothing to hide a ramp behind, and none is wanted.
            self.fps = None;
        } else if self.wanted(now) {
            match &mut self.fps {
                None => {
                    let from = if pace == 0 { FREE_FPS } else { 1e9 / pace as f64 };
                    let from = if asked == 0 { from } else { from.min(1e9 / asked as f64) }.max(target);
                    self.ceiling = from.max(FREE_FPS);
                    self.down_per_s = (from - target) * 1e3 / self.settings.ramp_ms.max(1.0);
                    self.fps = Some(from);
                }
                Some(fps) => {
                    // A ramp caught on its way up goes down at the pace of a full one.
                    let least = (self.ceiling - target) * 1e3 / self.settings.ramp_ms.max(1.0);
                    let rate = if *fps > target && self.down_per_s <= 0.0 { least } else { self.down_per_s };
                    self.down_per_s = rate;
                    *fps = (*fps - rate * dt).max(target);
                }
            }
        } else if let Some(fps) = &mut self.fps {
            *fps += UP_FPS_PER_S * dt;
            self.down_per_s = 0.0;
            if *fps >= self.ceiling {
                self.fps = None;
            }
        }
        self.fps.map(|fps| (1e9 / fps).round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const FIFTY: u64 = 20 * MS;

    fn on_foot() -> ArmedCap {
        let mut cap = ArmedCap::default();
        cap.configure(ArmedCapSettings { enabled: true, ..ArmedCapSettings::default() });
        cap.player(Some(false), 0);
        cap
    }

    /// Steps a present every interval the cap gives, or every 20 ms, from `now` to `end`.
    fn run(cap: &mut ArmedCap, now: &mut u64, end: u64) -> Option<u64> {
        let mut got = None;
        while *now < end {
            got = cap.step(*now, FIFTY, 0);
            *now += got.unwrap_or(FIFTY).max(FIFTY);
        }
        got
    }

    #[test]
    fn a_tap_glides_down_within_the_ramp_and_stays_while_armed() {
        let mut cap = on_foot();
        let mut now = 0;
        assert_eq!(run(&mut cap, &mut now, 200 * MS), None);
        let press = now;
        cap.shoulders(true, false, now);
        let mut before = cap.step(now, FIFTY, 0).unwrap();
        assert_eq!(before, FIFTY, "it starts where the title is");
        while now < press + 340 * MS {
            now += before;
            let next = cap.step(now, FIFTY, 0).unwrap();
            assert!(next >= before && next - before < 5 * MS, "no step is felt: {before} to {next}");
            before = next;
        }
        assert_eq!(before, 33_333_333);
        cap.shoulders(false, false, now);
        cap.player(Some(true), now);
        assert_eq!(run(&mut cap, &mut now, press + 60_000 * MS), Some(33_333_333));
    }

    #[test]
    fn a_press_that_draws_nothing_is_let_go_a_second_after_the_shoulder() {
        let mut cap = on_foot();
        let mut now = MS;
        cap.shoulders(true, false, now);
        // Four seconds in the wheel.
        while now < 4_000 * MS {
            cap.shoulders(true, false, now);
            let end = now + 100 * MS;
            run(&mut cap, &mut now, end);
        }
        assert_eq!(cap.step(now, FIFTY, 0), Some(33_333_333));
        cap.shoulders(false, false, now);
        let released = now;
        assert_eq!(run(&mut cap, &mut now, released + 950 * MS), Some(33_333_333));
        assert!(run(&mut cap, &mut now, released + 1_500 * MS).unwrap() < 33_000_000);
        assert_eq!(run(&mut cap, &mut now, released + 4_500 * MS), None);
    }

    #[test]
    fn the_items_of_the_wheel_let_go_at_once_but_not_with_a_weapon_out() {
        let mut cap = on_foot();
        let mut now = MS;
        cap.shoulders(true, false, now);
        run(&mut cap, &mut now, 500 * MS);
        cap.shoulders(true, true, now);
        cap.shoulders(true, false, now + MS);
        assert!(!cap.wanted(now + MS), "the held shoulder asks nothing more");
        cap.player(Some(true), now);
        assert!(cap.wanted(now));
        cap.shoulders(true, true, now);
        assert!(cap.wanted(now));
    }

    #[test]
    fn putting_it_away_holds_then_glides_up() {
        let mut cap = on_foot();
        let mut now = MS;
        cap.player(Some(true), now);
        run(&mut cap, &mut now, 1_000 * MS);
        cap.shoulders(true, false, now);
        cap.shoulders(false, false, now + 50 * MS);
        cap.player(Some(false), now);
        let away = now;
        assert_eq!(run(&mut cap, &mut now, away + 2_450 * MS), Some(33_333_333));
        let up = run(&mut cap, &mut now, away + 3_500 * MS).unwrap();
        assert!((24 * MS..27 * MS).contains(&up), "{up}");
        // Drawn again on the way up: down again, from there.
        cap.player(Some(true), now);
        let end = now + 400 * MS;
        assert_eq!(run(&mut cap, &mut now, end), Some(33_333_333));
    }

    #[test]
    fn a_vehicle_a_menu_and_the_switch_end_it() {
        let mut cap = on_foot();
        cap.player(Some(true), MS);
        assert!(cap.step(MS, FIFTY, 0).is_some());
        cap.player(None, 2 * MS);
        assert_eq!(cap.step(2 * MS, FIFTY, 0), None);
        cap.shoulders(true, false, 3 * MS);
        assert_eq!(cap.step(3 * MS, FIFTY, 0), None, "a shoulder in a vehicle is nothing");
        cap.shoulders(false, false, 4 * MS);
        cap.player(Some(true), 5 * MS);
        let mut now = 5 * MS;
        run(&mut cap, &mut now, 1_000 * MS);
        cap.configure(ArmedCapSettings::default());
        assert!(cap.step(now, FIFTY, 0).is_some(), "off glides up too");
        assert_eq!(run(&mut cap, &mut now, 5_000 * MS), None);
    }

    #[test]
    fn a_title_already_slower_or_capped_lower_starts_there() {
        let mut cap = on_foot();
        cap.shoulders(true, false, MS);
        assert_eq!(cap.step(MS, 40 * MS, 0), Some(33_333_333));
        let mut cap = on_foot();
        cap.shoulders(true, false, MS);
        assert_eq!(cap.step(MS, 10 * MS, 25 * MS), Some(25 * MS));
    }
}
