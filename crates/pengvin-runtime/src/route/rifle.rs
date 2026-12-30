//! The rifle drill of `pengvin run --bench rifle`: at one stop the player takes a rifle, then makes the same eighteen
//! turns and aims every run, without firing, and each frame of it is written down.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pengvin_probe::Mutex;

use super::rush_hour::gear::{Weapon, current, select};
use super::{Ped, World, downtown, flag};
use crate::script_hook::{Native, Natives};

/// The camera's turn before each aim, in degrees: always these, so that two runs load the same views.
const TURNS: [f32; 18] = [
    30., -52., 44., 60., -35., 70., -48., 25., -66., 40., 55., -30., 62., -45., 35., -58., 50., 28.,
];
const TURN_MS: u64 = 400;
const SETTLE_MS: u64 = 1300;
const AIM_MS: u64 = 1600;
/// A long aim: most of the aims of a played session outlast three seconds, and the camera moves in them.
const LONG_AIM_MS: u64 = 4500;
/// When the camera starts across and back in a long aim, for how long, and how far, in degrees.
const PAN_FROM_MS: u64 = 1200;
const PAN_MS: u64 = 2800;
const PAN: f32 = 25.;
/// The player stands with the rifle drawn this long before the first turn.
const LEAD_MS: u64 = 3000;
const ROUNDS: u64 = 60;
const DRAWN: Duration = Duration::from_secs(1);
const GIVE_AGAIN: Duration = Duration::from_secs(3);
const GIVE_MOST: Duration = Duration::from_secs(40);
const AROUND_US: u64 = 1_000_000;

/// The title's firearms in its catalog's order; the drill takes the first one the title itself calls a rifle.
const FIREARMS: [u32; 56] = [
    0x6370_1876, 0x29EB_8AE0, 0x362C_337E, 0xB46F_4EFE, 0x5875_B5DC, 0x58A6_DAA2, 0x9FCA_D864, 0xA0F6_D6A7,
    0x6390_0E61, 0xB094_2FB7, 0x796A_1F2A, 0xA96D_4140, 0x40C2_BFB8, 0x78F7_8BAD, 0x5EA6_E528, 0x3B20_9582,
    0x42A2_194A, 0x9B87_7501, 0xEDDA_1BF8, 0x241C_85A2, 0x817F_229B, 0xD20C_3144, 0x298D_4E30, 0x1CDD_313E,
    0x01B4_2DD9, 0x5DD5_E66D, 0xB371_B958, 0xE685_E32F, 0xACBF_3E81, 0xCF33_9C0D, 0x7708_0F3E, 0x5694_B416,
    0x73C0_E6BD, 0xF238_661C, 0x2E40_179C, 0xA4C5_1AAE, 0x218C_BD7D, 0x8A47_693C, 0x6231_5124, 0x6EE1_85AC,
    0xDD26_FA33, 0x3A7F_4DE1, 0xF6A4_9C8C, 0xF6F0_83A9, 0x2F82_4957, 0x13A8_DC79, 0x3DB0_3763, 0xC4E9_D4ED,
    0xD188_2243, 0xF2FB_85F4, 0x7115_D13A, 0x1FEF_3CBD, 0x9A60_5B86, 0x9C77_67FE, 0xCECD_88AB, 0xF591_E1D5,
];

/// Which drill is made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Plan {
    /// Twice over, every other aim without the texture brake.
    pub(super) compares: bool,
    /// Long aims, the camera moving in them.
    pub(super) long: bool,
}

impl Plan {
    fn aim_ms(self) -> u64 {
        if self.long { LONG_AIM_MS } else { AIM_MS }
    }

    fn cycle_ms(self) -> u64 {
        TURN_MS + SETTLE_MS + self.aim_ms()
    }

    /// How much of an aim is looked at: its first second, or all of a long one.
    fn window_us(self) -> u64 {
        if self.long { LONG_AIM_MS * 1000 } else { AROUND_US }
    }
}

/// What the drill does at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Step {
    /// The camera's heading from the stop's own, in degrees, while it turns.
    pub(super) turn: Option<f32>,
    pub(super) aims: bool,
    /// Whether this aim goes without the texture brake.
    pub(super) rests: bool,
}

/// The heading a cycle's turn ends at.
fn facing(cycle: usize) -> f32 {
    TURNS[..=cycle % TURNS.len()].iter().sum()
}

/// Which aims of a comparison go without the brake: every other one, and in the second round the others, so that
/// each view is aimed at both ways and neither way always sees it first.
fn without(cycle: usize) -> bool {
    (cycle % TURNS.len() + cycle / TURNS.len()) % 2 == 1
}

fn aims_in(compares: bool) -> usize {
    TURNS.len() * if compares { 2 } else { 1 }
}

/// The step `ms` after the rifle was drawn; `None` once the drill is over.
pub(super) fn step(ms: u64, plan: Plan) -> Option<Step> {
    let compares = plan.compares;
    let Some(ms) = ms.checked_sub(LEAD_MS) else {
        return Some(Step { turn: Some(0.), aims: false, rests: false });
    };
    let cycle = usize::try_from(ms / plan.cycle_ms()).ok().filter(|&n| n < aims_in(compares))?;
    let into = ms % plan.cycle_ms();
    let before = cycle.checked_sub(1).map_or(0., facing);
    // Held at its end for the first part of the settling, so that a frame that jumped over the end still reaches it.
    let turning = into < TURN_MS + SETTLE_MS / 2;
    let turn = turning.then(|| before + (facing(cycle) - before) * (into as f32 / TURN_MS as f32).min(1.));
    let turn = turn.or_else(|| {
        let across = into.checked_sub(TURN_MS + SETTLE_MS + PAN_FROM_MS).filter(|_| plan.long)?;
        Some(facing(cycle) + PAN * (std::f32::consts::PI * (across as f32 / PAN_MS as f32).min(1.)).sin())
    });
    // The brake outlasts an aim by a second, so an aim keeps its way until the view of the next one has settled.
    let whose = if turning { cycle.checked_sub(1) } else { Some(cycle) };
    let rests = compares && whose.is_some_and(without);
    Some(Step { turn, aims: into >= TURN_MS + SETTLE_MS, rests })
}

struct Taking {
    ped: Ped,
    original: u64,
    hash: u64,
    rifle: Weapon,
    checked: std::collections::HashSet<u64>,
    asked: Instant,
    given: Option<Instant>,
    drawn: Option<Instant>,
}

static WANTED: AtomicBool = AtomicBool::new(false);
static TAKING: Mutex<Option<Taking>> = Mutex::new(None);
static TAKEN: Mutex<Option<Result<u64, String>>> = Mutex::new(None);

/// Whether the drill still waits for its rifle: every script of the frame is then offered to [`offer`], because
/// only some carry the type the title's own give call needs.
pub(crate) fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Asks for the rifle the first time; then the rifle in hand, or why there is none.
pub(super) fn ask() -> Result<Option<u64>, String> {
    let taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match taken {
        None => {
            WANTED.store(true, Ordering::Relaxed);
            Ok(None)
        }
        Some(taken) => taken.map(Some),
    }
}

/// One script's turn at giving the rifle.
pub(crate) fn offer(n: &Natives<'_>) {
    let mut taking = TAKING.lock().unwrap_or_else(|e| e.into_inner());
    let outcome = match taking.as_mut() {
        Some(taking) => taking.tick(n),
        None => Taking::new(n).map(|new| {
            *taking = Some(new);
            None
        }),
    };
    if let Some(taken) = outcome.transpose() {
        WANTED.store(false, Ordering::Relaxed);
        *TAKEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(taken);
    }
}

/// Gives the player back the weapons and ammunition they had.
pub(super) fn put_away(n: &Natives<'_>) {
    WANTED.store(false, Ordering::Relaxed);
    if let Some(mut taking) = TAKING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        taking.rifle.restore(n, taking.ped);
        if taking.original != 0 {
            select(n, taking.ped, taking.original);
        }
    }
}

impl Taking {
    fn new(n: &Natives<'_>) -> Result<Self, String> {
        let ped = n.player();
        let hash = FIREARMS
            .into_iter()
            .map(u64::from)
            .find(|&hash| flag(n, Native::IsRifle, &[hash]))
            .ok_or("the title calls none of its firearms a rifle")?;
        Ok(Self {
            ped,
            original: current(n, ped),
            hash,
            rifle: Weapon::new(n, ped, hash),
            checked: Default::default(),
            asked: Instant::now(),
            given: None,
            drawn: None,
        })
    }

    fn tick(&mut self, n: &Natives<'_>) -> Result<Option<u64>, String> {
        if self.asked.elapsed() > GIVE_MOST {
            return Err(format!(
                "no rifle in hand after {} s ({:#010x}; asked for it: {})",
                GIVE_MOST.as_secs(),
                self.hash,
                self.given.is_some(),
            ));
        }
        if !self.rifle.carried(n, self.ped) {
            self.drawn = None;
            if self.given.is_some_and(|given| given.elapsed() > GIVE_AGAIN) {
                self.given = None;
                self.checked.clear();
            }
            if self.given.is_none()
                && let Ok(program) = downtown::current_program(n)
                && self.checked.insert(program)
                && let Ok(token) = downtown::vehicle_task_token(program)
            {
                self.rifle.equip(n, self.ped, token);
                self.given = Some(Instant::now());
            }
            return Ok(None);
        }
        if current(n, self.ped) != self.hash {
            self.drawn = None;
            select(n, self.ped, self.hash);
            return Ok(None);
        }
        let drawn = *self.drawn.get_or_insert_with(Instant::now);
        if drawn.elapsed() < DRAWN {
            return Ok(None);
        }
        self.rifle.remember(n, self.ped);
        // The drill never fires: the rounds only keep the title from changing an empty weapon.
        self.rifle.refill(n, self.ped, ROUNDS)?;
        Ok(Some(self.hash))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Row {
    at_us: u64,
    aims: bool,
    rests: bool,
}

/// The frames of a drill, by the title's script tick, one for each frame it simulates.
#[derive(Debug, Default)]
pub(super) struct Record {
    rows: Vec<Row>,
    /// How far the player got from the stop, in metres.
    strayed: f32,
    /// What the texture brake had done by the first frame and by the last: the frames it was on, the loads it put off.
    braked: Option<[(u64, u64); 2]>,
}

/// What the texture brake did over the drill: the frames it was on and the loads it put off.
fn braked([from, to]: [(u64, u64); 2]) -> (u64, u64) {
    (to.0.saturating_sub(from.0), to.1.saturating_sub(from.1))
}

#[derive(Debug, Clone, PartialEq)]
struct Summary {
    aims: usize,
    fps: f64,
    /// Frames a second over the slowest hundredth of the frames.
    low: f64,
    calm_ms: f64,
    aim_ms: f64,
    worst_ms: f64,
    /// The second after each press, or all of a long aim.
    each: Vec<Press>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Press {
    rests: bool,
    longest_ms: f64,
    /// Frames longer than 30 ms and than 40 ms: a hitch is seen by how many follow each other, not only by its peak.
    over_30: usize,
    over_40: usize,
}

/// The aims of `presses`, their middle longest frame and how many slow ones each has.
fn told<'a>(presses: impl Iterator<Item = &'a Press> + Clone) -> String {
    let longest: Vec<f64> = presses.clone().map(|press| press.longest_ms).collect();
    let a_press = |slow: usize| slow as f64 / longest.len().max(1) as f64;
    format!(
        "aims={} aim_ms={:.1} slow30={:.2} slow40={:.2}",
        longest.len(),
        middle(&longest),
        a_press(presses.clone().map(|press| press.over_30).sum()),
        a_press(presses.map(|press| press.over_40).sum()),
    )
}

fn middle(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    if n == 0 { f64::NAN } else { f64::midpoint(sorted[(n - 1) / 2], sorted[n / 2]) }
}

/// How far the trigger is pulled in the aim of this number: with `PENGVIN_PULLS` set, every other one only half.
pub(super) fn pull(press: u64) -> f32 {
    static HALVES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *HALVES.get_or_init(|| std::env::var_os("PENGVIN_PULLS").is_some()) && press % 2 == 0 { 0.5 } else { 1. }
}

/// With `PENGVIN_AIMS` set to a file, a line for each pull and release: the monotonic clock in nanoseconds and the pull.
pub(super) fn note_aim(pull: f32) {
    use std::io::Write as _;
    let Some(path) = std::env::var_os("PENGVIN_AIMS") else { return };
    let mut at = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid timespec to write to.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut at) };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{} {pull}", at.tv_sec as u64 * 1_000_000_000 + at.tv_nsec as u64);
    }
}

impl Record {
    pub(super) fn frame(&mut self, at_us: u64, step: Step, strayed: f32) {
        self.rows.push(Row { at_us, aims: step.aims, rests: step.rests });
        self.strayed = self.strayed.max(strayed);
        let now = pengvin_game::texture_flow::done();
        self.braked.get_or_insert([now, now])[1] = now;
    }

    /// The frames that end in `(from, to]`, in milliseconds.
    fn within(&self, from: u64, to: u64) -> impl Iterator<Item = f64> {
        self.rows
            .windows(2)
            .filter(move |pair| pair[1].at_us > from && pair[1].at_us <= to)
            .map(|pair| (pair[1].at_us - pair[0].at_us) as f64 / 1000.)
    }

    /// `window`: how much of each aim is looked at, in microseconds.
    fn summary(&self, window: u64) -> Option<Summary> {
        let presses: Vec<Row> = self
            .rows
            .windows(2)
            .filter(|pair| pair[1].aims && !pair[0].aims)
            .map(|pair| pair[1])
            .collect();
        let (first, last) = (presses.first()?.at_us, self.rows.last()?.at_us);
        let mut frames: Vec<f64> = self
            .rows
            .windows(2)
            .filter(|pair| pair[1].at_us > first.saturating_sub(AROUND_US))
            .map(|pair| (pair[1].at_us - pair[0].at_us) as f64 / 1000.)
            .collect();
        let whole: f64 = frames.iter().sum();
        let count = frames.len();
        frames.sort_by(|a, b| b.total_cmp(a));
        let slowest = &frames[..(count / 100).max(1).min(count)];
        let calm: Vec<f64> = presses
            .iter()
            .map(|press| self.within(press.at_us.saturating_sub(AROUND_US), press.at_us).fold(0., f64::max))
            .collect();
        let each: Vec<Press> = presses
            .iter()
            .map(|press| {
                let after: Vec<f64> = self.within(press.at_us, (press.at_us + window).min(last)).collect();
                let over = |ms: f64| after.iter().filter(|&&frame| frame > ms).count();
                Press {
                    rests: press.rests,
                    longest_ms: after.iter().copied().fold(0., f64::max),
                    over_30: over(30.),
                    over_40: over(40.),
                }
            })
            .collect();
        let longest: Vec<f64> = each.iter().map(|press| press.longest_ms).collect();
        Some(Summary {
            aims: presses.len(),
            fps: count as f64 * 1000. / whole,
            low: 1000. * slowest.len() as f64 / slowest.iter().sum::<f64>(),
            calm_ms: middle(&calm),
            aim_ms: middle(&longest),
            worst_ms: longest.iter().copied().fold(0., f64::max),
            each,
        })
    }

    /// Writes the frames to `folder` and says what they add up to.
    pub(super) fn write(&self, folder: &Path, weapon: u64, plan: Plan) {
        let compares = plan.compares;
        let Some(sum) = self.summary(plan.window_us()) else {
            tracing::warn!("rifle drill: no aim was recorded");
            return;
        };
        let (frames, left) = self.braked.map_or((0, 0), braked);
        // Two runs compare only when both did all of it, with one weapon, in one place; and one run compares its
        // aims only when the brake put loads off in some of them.
        let whole = sum.aims == aims_in(compares) && self.strayed <= super::tour::ARRIVE_M && (!compares || left != 0);
        let slow = |over: fn(&Press) -> usize| sum.each.iter().map(over).sum::<usize>() as f64 / sum.aims as f64;
        let mut line = format!(
            "weapon={weapon:#010x} aim_s={:.1} aims={} strayed_m={:.1} valid={whole} fps={:.1} low1={:.1} calm_ms={:.1} aim_ms={:.1} worst_ms={:.1} slow30={:.2} slow40={:.2}",
            plan.aim_ms() as f64 / 1000.,
            sum.aims,
            self.strayed,
            sum.fps,
            sum.low,
            sum.calm_ms,
            sum.aim_ms,
            sum.worst_ms,
            slow(|press| press.over_30),
            slow(|press| press.over_40),
        );
        if compares {
            let of = |rests: bool| told(sum.each.iter().filter(move |press| press.rests == rests));
            let _ = write!(line, " | braked: {} | unbraked: {}", of(false), of(true));
        }
        let _ = write!(line, " | brake: frames={frames} put_off={left}");
        if compares && left == 0 {
            tracing::warn!("rifle drill: the texture brake put nothing off, so there is nothing to compare; is title.aim_texture_loads set?");
        }
        let mut text = format!("# {line}\n# longest frame after each aim, ms:");
        for press in &sum.each {
            let _ = write!(text, " {:.1}{}", press.longest_ms, if press.rests { "u" } else { "" });
        }
        text.push_str("\nat_us;frame_ms;aiming;unbraked\n");
        let mut before = None;
        for row in &self.rows {
            let ms = before.map_or(0., |before| (row.at_us - before) as f64 / 1000.);
            let _ = writeln!(text, "{};{ms:.3};{};{}", row.at_us, u8::from(row.aims), u8::from(row.rests));
            before = Some(row.at_us);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let path = folder.join(format!("rifle-{now}.csv"));
        match std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&path, text)) {
            Ok(()) => tracing::info!("rifle drill: {line} file={}", path.display()),
            Err(why) => tracing::error!("rifle drill: {line}; {} was not written: {why}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Plan = Plan { compares: false, long: false };
    const COMPARED: Plan = Plan { compares: true, long: false };
    const LONG: Plan = Plan { compares: true, long: true };

    #[test]
    fn a_long_aim_moves_the_camera_across_and_back_without_a_jump() {
        let end = LEAD_MS + LONG.cycle_ms() * 2 * TURNS.len() as u64;
        let (mut held, mut longest, mut presses, mut most) = (0, 0, 0, 0f32);
        let mut heading = None::<f32>;
        for ms in 0..end {
            let now = step(ms, LONG).expect("both rounds run");
            presses += usize::from(now.aims && held == 0);
            held = if now.aims { held + 1 } else { 0 };
            longest = longest.max(held);
            if let Some(turn) = now.turn {
                // A millisecond of the fastest turn, of 135 degrees in 400 ms, back to the first view.
                assert!(heading.is_none_or(|before| (turn - before).abs() < 0.4), "it jumps at {ms}");
                heading = Some(turn);
                if now.aims {
                    most = most.max((turn - facing(((ms - LEAD_MS) / LONG.cycle_ms()) as usize)).abs());
                }
            }
        }
        assert_eq!((presses, longest), (2 * TURNS.len(), LONG_AIM_MS));
        assert!((most - PAN).abs() < 0.1, "{most}");
        assert_eq!(step(end, LONG), None);
    }

    #[test]
    fn the_drill_aims_once_after_each_turn_and_ends() {
        let end = LEAD_MS + SHORT.cycle_ms() * TURNS.len() as u64;
        let mut presses = 0;
        let mut aimed = false;
        for ms in 0..end {
            let now = step(ms, SHORT).expect("the drill runs until its end");
            assert!(!(now.aims && now.turn.is_some()), "it turns while aiming at {ms}");
            presses += usize::from(now.aims && !aimed);
            aimed = now.aims;
            assert!(!now.rests);
        }
        assert_eq!(presses, TURNS.len());
        assert_eq!(step(end, SHORT), None);
        let settled = LEAD_MS + SHORT.cycle_ms() + TURN_MS;
        assert_eq!(step(settled, SHORT).unwrap().turn, Some(TURNS[0] + TURNS[1]));
    }

    #[test]
    fn a_comparison_aims_at_every_view_both_ways_and_changes_only_between_aims() {
        let mut ways = vec![Vec::new(); TURNS.len()];
        let mut before = step(0, COMPARED).unwrap();
        for ms in 0..LEAD_MS + COMPARED.cycle_ms() * 2 * TURNS.len() as u64 {
            let now = step(ms, COMPARED).expect("both rounds run");
            if now.aims && !before.aims {
                let cycle = ((ms - LEAD_MS) / COMPARED.cycle_ms()) as usize;
                ways[cycle % TURNS.len()].push((now.rests, facing(cycle)));
            }
            assert!(now.rests == before.rests || !(now.aims || before.aims), "it changes during an aim at {ms}");
            before = now;
        }
        for way in ways {
            assert_eq!(way.len(), 2);
            assert_ne!(way[0].0, way[1].0);
            assert_eq!(way[0].1, way[1].1);
        }
    }

    #[test]
    fn a_long_frame_after_an_aim_is_that_aims_and_not_the_calm_before_it() {
        let mut record = Record::default();
        let mut at = 5_000_000;
        for n in 0..400u64 {
            // Two aims, at frames 100 and 300; the first one's fifth frame takes 60 ms.
            at += if n == 105 { 60_000 } else { 20_000 };
            let aims = (100..180).contains(&n) || (300..380).contains(&n);
            record.frame(at, Step { turn: None, aims, rests: n >= 300 }, 0.2);
        }
        let sum = record.summary(AROUND_US).unwrap();
        assert_eq!(sum.aims, 2);
        let press = |rests, longest_ms, slow| Press { rests, longest_ms, over_30: slow, over_40: slow };
        assert_eq!(sum.each, [press(false, 60., 1), press(true, 20., 0)]);
        assert_eq!(told(sum.each.iter()), "aims=2 aim_ms=40.0 slow30=0.50 slow40=0.50");
        assert_eq!(braked([(5, 100), (45, 2500)]), (40, 2400));
        assert_eq!((sum.calm_ms, sum.aim_ms, sum.worst_ms), (20., 40., 60.));
        assert!((49. ..50.).contains(&sum.fps), "{}", sum.fps);
        // The slowest three of some 330 frames: 60, 20 and 20 ms.
        assert!((sum.low - 30.).abs() < 1e-9, "{}", sum.low);
        assert_eq!(Record::default().summary(AROUND_US), None);
    }

    #[test]
    fn no_firearm_is_listed_twice() {
        let mut sorted = FIREARMS;
        sorted.sort_unstable();
        assert!(sorted.windows(2).all(|pair| pair[0] != pair[1]));
    }
}
