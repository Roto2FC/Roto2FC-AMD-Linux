// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::{Duration, Instant};

use super::Turn;


const WITH_RAYS_S: f64 = 1.0 / 30.0;
const WITHOUT_RAYS_S: f64 = 1.0 / 60.0;
const ALLOWED: f64 = 1.01;
const LATE: f64 = 1.2;
const SLOW: f64 = 0.75;
const UNEVEN: f64 = 1.125;
const CALM: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_millis(100);
const SMOOTHED_OVER_S: f64 = 0.25;
const A_HITCH: f64 = 1.5;
const LONGEST_TURN: f64 = 8.0;
const HALF_FROM: f64 = 28.0 / 30.0;
const HALF_DOWN_TO: f64 = 27.0 / 30.0;
const HALF_OVER_S: f64 = 1.0;
const LEAST_HALVED_S: f64 = 1.0 / 10.0;
const MOST_RUNS_IN_ONE: f64 = 2.0;

#[derive(Clone, Copy, Default)]
pub(super) struct Seen {
    pub(super) on: bool,
    pub(super) unsettled: bool,
    pub(super) wanted_now: bool,
    pub(super) turns: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Rest,
    Run(Why),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Due,
    Off,
    Calm,
    Wanted,
    Slow,
    Late,
    Turns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pace {
    Consoles,
    Halved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Share {
    runs: u32,
    of: u32,
}

impl Share {
    const ALL: Share = Share { runs: 1, of: 1 };
    const HALF: Share = Share { runs: 1, of: 2 };
    const THREE_IN_FIVE: Share = Share { runs: 3, of: 5 };
    const FINER: [Share; 8] = [
        Share::HALF,
        Share::THREE_IN_FIVE,
        Share { runs: 2, of: 3 },
        Share { runs: 3, of: 4 },
        Share { runs: 4, of: 5 },
        Share { runs: 5, of: 6 },
        Share { runs: 6, of: 7 },
        Share { runs: 7, of: 8 },
    ];

    fn of_pictures(in_the_consoles_one: f64) -> Share {
        let one_rests_in = (in_the_consoles_one / (in_the_consoles_one - 1.0)).ceil();
        match in_the_consoles_one {
            pictures if pictures >= 2.0 => Share { runs: 1, of: pictures as u32 },
            pictures if pictures > 1.0 && one_rests_in <= LONGEST_TURN => Share { runs: one_rests_in as u32 - 1, of: one_rests_in as u32 },
            _ => Share::ALL,
        }
    }

    fn rests(self) -> bool {
        self.runs < self.of
    }

    fn with_every_quarter(self) -> Share {
        match self {
            Share { runs: 1, of: 2 } => Share { runs: 2, of: 3 },
            Share { runs: 3, of: 4 } => Share { runs: 4, of: 5 },
            Share { runs: 1, of } if of % 2 == 0 => Share { runs: 1, of: of - 1 },
            share => share,
        }
    }

    fn rests_less_than(self, other: Share) -> bool {
        self.runs * other.of > other.runs * self.of
    }

    fn place(self, picture: u32) -> u32 {
        picture % self.of
    }

    fn runs_at(self, picture: u32, ranks: Ranks) -> bool {
        let after = |rank: u32| (self.place(picture) + self.of - rank % self.of) % self.of;
        match self {
            Share::THREE_IN_FIVE => after(ranks.of_five) * self.runs % self.of < self.runs,
            _ => after(ranks.usual) < self.runs,
        }
    }

    fn longest_rest(self) -> u32 {
        (self.of - self.runs).div_ceil(self.runs)
    }

    fn part(self) -> f64 {
        f64::from(self.runs) / f64::from(self.of)
    }

    fn longest_pause_s(self, pace_s: f64) -> f64 {
        LATE * pace_s * if self.runs > 1 { 2.0 * self.part() } else { 1.0 }
    }

    fn longest_picture_s(self, pace_s: f64) -> f64 {
        pace_s * SLOW.max(UNEVEN * self.part())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ranks {
    usual: u32,
    of_five: u32,
}

#[derive(Clone, Copy)]
struct Kept {
    share: Share,
    no_more_until: Option<Instant>,
}

impl Kept {
    fn moves_to(&mut self, now: Instant, asked: Share) {
        if !self.share.rests_less_than(asked) {
            *self = Kept { share: asked, no_more_until: Some(now + CALM) };
        } else if !calm(self.no_more_until, now) {
            self.share = asked;
        }
    }
}

#[derive(Default)]
struct Told {
    since: Option<Instant>,
    pictures: u32,
    halves: u32,
    moves: u32,
}

pub(super) struct Beat {
    before: Option<Instant>,
    calm_until: Option<Instant>,
    kept: [Kept; 3],
    half_sooner: bool,
    finer: bool,
    told: Told,
    picture_s: f64,
    of_a_second_s: f64,
    last_s: f64,
    picture: u32,
    rays: bool,
    pace: Pace,
}

fn calm(until: Option<Instant>, now: Instant) -> bool {
    until.is_some_and(|until| now < until)
}

impl Beat {
    pub(super) const fn new() -> Beat {
        Beat {
            before: None,
            calm_until: None,
            kept: [Kept { share: Share::ALL, no_more_until: None }; 3],
            half_sooner: false,
            finer: false,
            told: Told { since: None, pictures: 0, halves: 0, moves: 0 },
            picture_s: 0.0,
            of_a_second_s: 0.0,
            last_s: 0.0,
            picture: 0,
            rays: true,
            pace: Pace::Consoles,
        }
    }

    pub(super) fn begins(&mut self, now: Instant) {
        let took = self.before.replace(now).map(|before| now.saturating_duration_since(before));
        match took.filter(|&took| took < PAUSE) {
            Some(took) => self.pictures_take(now, took.as_secs_f64()),
            None => (self.picture_s, self.calm_until) = (0.0, Some(now + CALM)),
        }
        self.picture = self.picture.wrapping_add(1);
    }

    pub(super) fn keeps_to(&mut self, pace: Pace) {
        self.pace = pace;
    }

    pub(super) fn halves_sooner(&mut self, sooner: bool) {
        self.half_sooner = sooner;
    }

    pub(super) fn rests_finer(&mut self, finer: bool) {
        self.finer = finer;
    }

    pub(super) fn settles(&mut self, now: Instant, cut: bool, rays: bool) {
        if cut || rays != self.rays {
            (self.rays, self.calm_until) = (rays, Some(now + CALM));
        }
    }

    pub(super) fn calm(&self, now: Instant) -> bool {
        calm(self.calm_until, now)
    }

    pub(super) fn may_rest(&self, now: Instant) -> bool {
        self.share().rests() && !self.calm(now)
    }

    fn pictures_take(&mut self, now: Instant, took_s: f64) {
        self.last_s = took_s;
        let first = self.picture_s <= 0.0;
        let took_s = if first { took_s } else { took_s.min(A_HITCH * self.picture_s) };
        for (known, over_s) in [(&mut self.picture_s, SMOOTHED_OVER_S), (&mut self.of_a_second_s, HALF_OVER_S)] {
            *known = if first { took_s } else { *known + (took_s - *known) * (1.0 - (-took_s / over_s).exp()) };
        }
        let before = self.kept_share();
        let asked = Share::of_pictures(ALLOWED * self.pace_s() / self.picture_s);
        let enough = if self.kept[1].share == Share::HALF { HALF_DOWN_TO } else { HALF_FROM };
        let half = asked.rests_less_than(Share::HALF) && self.consoles_s() / self.of_a_second_s >= 2.0 * enough;
        self.kept[0].moves_to(now, asked);
        self.kept[1].moves_to(now, if half { Share::HALF } else { asked });
        self.kept[2].moves_to(now, self.finer_than(asked).unwrap_or(asked));
        self.told.pictures += 1;
        self.told.halves += u32::from(self.kept_share() == Share::HALF);
        self.told.moves += u32::from(self.kept_share() != before);
    }

    pub(super) fn tells(&mut self, now: Instant, every: Duration) -> Option<String> {
        let since = *self.told.since.get_or_insert(now);
        (now.saturating_duration_since(since) >= every).then(|| {
            let told = std::mem::replace(&mut self.told, Told { since: Some(now), ..Told::default() });
            format!(
                "console pace: one picture in two could rest during {} of {} pictures; the share that rests changed {} times",
                told.halves, told.pictures, told.moves
            )
        })
    }

    fn finer_than(&self, asked: Share) -> Option<Share> {
        let (kept, pictures) = (self.kept[2].share, self.consoles_s() / self.of_a_second_s);
        let enough = |share: &Share| if kept.rests_less_than(*share) { HALF_FROM } else { HALF_DOWN_TO };
        let finer = Share::FINER.into_iter().find(|share| pictures * share.part() >= enough(share))?;
        (asked.rests() && asked.rests_less_than(finer)).then_some(finer)
    }

    fn consoles_s(&self) -> f64 {
        if self.rays { WITH_RAYS_S } else { WITHOUT_RAYS_S }
    }

    fn pace_s(&self) -> f64 {
        match self.pace {
            Pace::Consoles => self.consoles_s(),
            Pace::Halved => self.consoles_s().max((2.0 * self.picture_s).min(LEAST_HALVED_S)),
        }
    }

    fn kept_share(&self) -> Share {
        self.kept[if self.finer { 2 } else { usize::from(self.half_sooner) }].share
    }

    fn slowest_pace_s(&self, share: Share) -> f64 {
        self.pace_s() / if self.finer && share.runs > 1 { HALF_DOWN_TO } else { 1.0 }
    }

    fn share(&self) -> Share {
        let share = self.kept_share();
        let slow = self.picture_s <= 0.0 || self.last_s > share.longest_picture_s(self.slowest_pace_s(share));
        if slow { Share::ALL } else { share }
    }

    pub(super) fn turn(&self, steps: &[Option<Step>]) -> Option<Turn> {
        let mut steps = steps.iter().flatten().filter(|step| **step != Step::Run(Why::Off)).peekable();
        let share = self.share();
        let in_turn = steps.peek().is_some() && steps.all(|step| matches!(step, Step::Rest | Step::Run(Why::Due)));
        in_turn.then(|| Turn::new(share.place(self.picture), share.of)).flatten()
    }
}

pub(super) struct Rule {
    ranks: Ranks,
    in_quarters: bool,
    ran: Option<Instant>,
    rested: u32,
    calm_until: Option<Instant>,
}

impl Rule {
    pub(super) const fn of_rank(rank: u32) -> Rule {
        let ranks = Ranks { usual: rank, of_five: rank };
        Rule { ranks, in_quarters: false, ran: None, rested: 0, calm_until: None }
    }

    pub(super) const fn of_five(self, of_five: u32) -> Rule {
        Rule { ranks: Ranks { of_five, ..self.ranks }, ..self }
    }

    pub(super) const fn in_quarters(self) -> Rule {
        Rule { in_quarters: true, ..self }
    }

    fn share(&self, beat: &Beat) -> Share {
        let share = beat.share();
        if self.in_quarters { share.with_every_quarter() } else { share }
    }

    pub(super) fn takes_the_turn_of(&self, beat: &Beat) -> bool {
        self.share(beat) == beat.share()
    }

    pub(super) fn choose(&mut self, now: Instant, beat: &Beat, seen: Seen) -> Step {
        if seen.unsettled {
            self.calm_until = Some(now + CALM);
        }
        let share = self.share(beat);
        let since_s = self.ran.map_or(f64::INFINITY, |ran| now.saturating_duration_since(ran).as_secs_f64());
        if !seen.on {
            Step::Run(Why::Off)
        } else if beat.calm(now) || calm(self.calm_until, now) {
            Step::Run(Why::Calm)
        } else if seen.wanted_now {
            Step::Run(Why::Wanted)
        } else if seen.turns {
            Step::Run(Why::Turns)
        } else if !share.rests() {
            Step::Run(Why::Slow)
        } else if share.runs_at(beat.picture, self.ranks) {
            Step::Run(Why::Due)
        } else if self.rested >= share.longest_rest() || since_s + beat.picture_s > share.longest_pause_s(beat.slowest_pace_s(share)) {
            Step::Run(Why::Late)
        } else {
            Step::Rest
        }
    }

    pub(super) fn rests_next(&self, now: Instant, beat: &Beat) -> bool {
        let next = beat.picture.wrapping_add(1);
        beat.may_rest(now) && !calm(self.calm_until, now) && !self.share(beat).runs_at(next, self.ranks)
    }

    pub(super) fn stands_for(&self, now: Instant, beat: &Beat, step: Step) -> f64 {
        match (step, self.ran) {
            (Step::Rest, _) => 0.0,
            (Step::Run(why), Some(ran)) if why != Why::Off && self.rested > 0 && beat.pace == Pace::Halved => {
                (now.saturating_duration_since(ran).as_secs_f64() / beat.consoles_s()).clamp(1.0, MOST_RUNS_IN_ONE)
            }
            _ => 1.0,
        }
    }

    pub(super) fn did(&mut self, now: Instant, step: Step) {
        match step {
            Step::Rest => self.rested += 1,
            Step::Run(_) => (self.ran, self.rested) = (Some(now), 0),
        }
    }
}
