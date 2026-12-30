//! Which option is turned when, and what the frames of each stretch took.

use std::time::{Duration, Instant};

/// A stretch's length, and its beginning that is not counted: what the change stirred up has to settle.
/// Short stretches differ less from their neighbours, and more of them fit in a sitting: over frame times recorded in
/// play, these tell a change 40 % smaller than stretches of 3 s do.
pub(super) const LENGTH: Duration = Duration::from_millis(1500);
const SETTLES: Duration = Duration::from_millis(500);
/// A frame longer than this is a load, not play.
const STALL: Duration = Duration::from_millis(250);

/// A stretch that was played through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stretch {
    /// Two whose numbers follow each other followed each other in play too.
    pub number: u64,
    pub turned: Option<usize>,
    pub frames: u32,
    pub spent: Duration,
    pub longest: Duration,
    /// The longest interval the frames were held to in it.
    pub cap_ns: u64,
}

/// Every other stretch is of the settings as they are; the ones between turn each option in its turn.
#[derive(Debug, Default)]
pub(super) struct Turns {
    number: u64,
    began: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    spent: Duration,
    longest: Duration,
    cap_ns: u64,
}

impl Turns {
    pub const fn new() -> Self {
        Self { number: 0, began: None, last: None, frames: 0, spent: Duration::ZERO, longest: Duration::ZERO, cap_ns: 0 }
    }

    /// The option of `options` turned now; none while nothing is being played.
    pub fn turned(&self, options: usize) -> Option<usize> {
        (self.began.is_some() && self.number % 2 == 1 && options != 0).then(|| (self.number / 2) as usize % options)
    }

    /// A frame began. Tells the stretch it ended, if it ended one.
    pub fn frame(&mut self, now: Instant, playing: bool, cap_ns: u64, options: usize) -> Option<Stretch> {
        let took = self.last.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        if !playing || took > STALL {
            // What comes next is another scene: it begins with the settings as they are, and follows no stretch.
            if self.began.take().is_some() {
                self.number = (self.number / 2 + 1) * 2;
            }
            return None;
        }
        let Some(began) = self.began else {
            self.begin(now);
            return None;
        };
        let into = now.saturating_duration_since(began);
        if into >= SETTLES + took {
            self.frames += 1;
            self.spent += took;
            self.longest = self.longest.max(took);
            self.cap_ns = self.cap_ns.max(cap_ns);
        }
        if into < LENGTH {
            return None;
        }
        let told = Stretch {
            number: self.number,
            turned: self.turned(options),
            frames: self.frames,
            spent: self.spent,
            longest: self.longest,
            cap_ns: self.cap_ns,
        };
        self.number += 1;
        self.begin(now);
        Some(told)
    }

    fn begin(&mut self, now: Instant) {
        self.began = Some(now);
        (self.frames, self.spent, self.longest, self.cap_ns) = (0, Duration::ZERO, Duration::ZERO, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `seconds` at `ms` a frame, slower by `cost` while an option is turned.
    fn play(turns: &mut Turns, now: &mut Instant, seconds: f64, ms: f64, cost: f64, options: usize) -> Vec<Stretch> {
        let mut told = Vec::new();
        let mut left = seconds * 1000.0;
        while left > 0.0 {
            let took = if turns.turned(options).is_some() { ms + cost } else { ms };
            *now += Duration::from_secs_f64(took / 1000.0);
            left -= took;
            told.extend(turns.frame(*now, true, 7_692_308, options));
        }
        told
    }

    #[test]
    fn each_option_has_its_turn_between_two_stretches_of_the_settings_as_they_are() {
        let (mut turns, mut now) = (Turns::new(), Instant::now());
        let told = play(&mut turns, &mut now, 40.0, 25.0, 5.0, 3);
        let order: Vec<_> = told.iter().map(|s| s.turned).collect();
        assert_eq!(order[..8], [None, Some(0), None, Some(1), None, Some(2), None, Some(0)]);
        assert!(told.windows(2).all(|w| w[1].number == w[0].number + 1));
        for s in &told {
            let ms = s.spent.as_secs_f64() * 1000.0 / f64::from(s.frames);
            let want = if s.turned.is_some() { 30.0 } else { 25.0 };
            assert!((ms - want).abs() < 0.01, "{s:?}");
            assert!((32..=41).contains(&s.frames), "{s:?}");
            assert_eq!(s.cap_ns, 7_692_308);
        }
    }

    #[test]
    fn a_pause_or_a_load_gives_the_settings_back_and_joins_no_stretches() {
        let (mut turns, mut now) = (Turns::new(), Instant::now());
        play(&mut turns, &mut now, 2.0, 25.0, 0.0, 2);
        assert_eq!(turns.turned(2), Some(0));
        // Paused: nothing is turned, and nothing told however long it lasts.
        for _ in 0..400 {
            now += Duration::from_millis(16);
            assert_eq!(turns.frame(now, false, 0, 2), None);
            assert_eq!(turns.turned(2), None);
        }
        let told = play(&mut turns, &mut now, 3.5, 25.0, 0.0, 2);
        assert_eq!((told[0].number, told[0].turned), (2, None));
        assert_eq!((told[1].number, told[1].turned), (3, Some(1)));
        // A load in the middle of a stretch as they are: the next one is not its neighbour's.
        let before = told.last().unwrap().number;
        now += Duration::from_millis(900);
        assert_eq!(turns.frame(now, true, 0, 2), None);
        let told = play(&mut turns, &mut now, 2.0, 25.0, 0.0, 2);
        assert!(told[0].number > before + 1 && told[0].turned.is_none(), "{told:?}");
    }

    #[test]
    fn with_one_option_every_other_stretch_is_its() {
        let (mut turns, mut now) = (Turns::new(), Instant::now());
        let told = play(&mut turns, &mut now, 20.0, 20.0, 0.0, 1);
        assert!(told.iter().all(|s| s.turned == (s.number % 2 == 1).then_some(0)));
        assert_eq!(Turns::new().turned(0), None);
    }
}
