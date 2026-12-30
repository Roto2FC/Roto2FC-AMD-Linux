use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::takes::{Take, offer};

pub mod lap;

static IDLE: AtomicU64 = AtomicU64::new(0);
const WAITING: [u32; 15] = [33, 35, 36, 37, 40, 41, 46, 47, 50, 51, 52, 65, 66, 67, 68];
const READY: u128 = {
    let mut ready = u128::MAX;
    let mut at = 0;
    while at < WAITING.len() {
        ready &= !(1 << WAITING[at]);
        at += 1;
    }
    ready
};
static LIVE: [AtomicU64; 2] = [AtomicU64::new(READY as u64), AtomicU64::new((READY >> 64) as u64)];
pub static ROUTE: AtomicBool = AtomicBool::new(false);
static HELD: Mutex<Held> = Mutex::new(Held { bits: 0, on: 0 });
static FRONTS: AtomicBool = AtomicBool::new(false);
pub static STOOD: std::sync::OnceLock<fn() -> Vec<String>> = std::sync::OnceLock::new();
pub static PHOTO: std::sync::OnceLock<fn(String)> = std::sync::OnceLock::new();
static NAMES: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());
static LATE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SELECTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static BLOCK: Mutex<Option<Block>> = Mutex::new(None);
static WALK: Mutex<Option<Walk>> = Mutex::new(None);
static WALKING: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU64 = AtomicU64::new(36);
static CYCLED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static RETURNED: Cell<u64> = const { Cell::new(0) };
}

pub fn returned(now_ns: u64) {
    RETURNED.set(now_ns);
}

pub struct Cut(u32);

#[derive(Clone, Copy)]
struct Held {
    bits: u128,
    on: u128,
}

fn live() -> u128 {
    u128::from(LIVE[0].load(Ordering::Relaxed)) | u128::from(LIVE[1].load(Ordering::Relaxed)) << 64
}

fn set_live(mask: u128) {
    LIVE[0].store(mask as u64, Ordering::Relaxed);
    LIVE[1].store((mask >> 64) as u64, Ordering::Relaxed);
}

fn wanted(asked: &str) -> (&str, bool) {
    asked.strip_prefix('+').map_or((asked, false), |name| (name, true))
}

fn hold(bit: u32, on: bool) {
    let mut held = HELD.lock().unwrap();
    held.bits |= 1 << bit;
    held.on = (held.on & !(1 << bit)) | (u128::from(on) << bit);
    let word = &LIVE[bit as usize >> 6];
    match on {
        true => word.fetch_or(1 << (bit & 63), Ordering::Relaxed),
        false => word.fetch_and(!(1 << (bit & 63)), Ordering::Relaxed),
    };
}

struct Block {
    frames: u32,
    index: u32,
    seen: u32,
    busy: Vec<u64>,
    periods: Vec<u64>,
    last: u64,
}

const SETTLE: u32 = 6;

const LOOK_AFTER: u32 = 30;

struct Step {
    label: String,
    live: u128,
    flip: Option<(&'static crate::switch::Switch, bool)>,
}

struct Walk {
    steps: Vec<Step>,
    frames: u32,
    align: u64,
    pictures: u32,
    at: Option<usize>,
    seen: u32,
    first: (u64, u64),
    rest: u128,
}

impl Cut {
    pub const fn new(bit: u32) -> Self {
        assert!(bit < 128);
        Self(bit)
    }

    pub const fn never() -> Self {
        Self(u32::MAX)
    }

    #[inline(always)]
    pub fn on(&self) -> bool {
        self.0 != u32::MAX && LIVE[self.0 as usize >> 6].load(Ordering::Relaxed) >> (self.0 & 63) & 1 != 0
    }

    pub fn place(&self) -> (usize, u32) {
        if self.0 == u32::MAX {
            return (IDLE.as_ptr() as usize, 0);
        }
        (LIVE[self.0 as usize >> 6].as_ptr() as usize, self.0 & 63)
    }

    pub fn register(&self, name: &'static str) {
        if self.0 == u32::MAX {
            return;
        }
        let mut names = NAMES.lock().unwrap();
        if !names.iter().any(|(_, bit)| *bit == self.0) {
            if SELECTED.lock().unwrap().iter().any(|asked| asked == name) {
                LIVE[self.0 as usize >> 6].fetch_or(1 << (self.0 & 63), Ordering::Relaxed);
            }
            if let Some(asked) = LATE.lock().unwrap().iter().rev().find(|asked| names_it(wanted(asked).0, name)) {
                hold(self.0, wanted(asked).1);
            }
            names.push((name, self.0));
            names.sort_by_key(|(_, bit)| *bit);
            tracing::info!("cuts name={name} bit={}", self.0);
        }
    }
}

fn front(name: &str) -> &str {
    name.split('-').next().unwrap_or(name)
}

fn names_it(asked: &str, name: &str) -> bool {
    asked == name || asked == front(name)
}

fn free() -> Vec<(&'static str, u32)> {
    let held = HELD.lock().unwrap().bits;
    NAMES.lock().unwrap().iter().copied().filter(|&(_, bit)| held >> bit & 1 == 0).collect()
}

fn everything() -> u128 {
    free().iter().fold(HELD.lock().unwrap().on, |mask, &(_, bit)| mask | 1 << bit)
}

fn fronts() -> Vec<(&'static str, u128)> {
    let mut fronts: Vec<(&str, u128)> = Vec::new();
    for (name, bit) in free() {
        match fronts.iter_mut().find(|(one, _)| *one == front(name)) {
            Some((_, mask)) => *mask |= 1 << bit,
            None => fronts.push((front(name), 1 << bit)),
        }
    }
    fronts
}

fn climb() -> Vec<Step> {
    let mut live = HELD.lock().unwrap().on;
    let mut steps = vec![Step { label: "none".into(), live, flip: None }];
    for (one, mask) in fronts() {
        live |= mask;
        steps.push(Step { label: one.into(), live, flip: None });
    }
    steps
}

fn solo(rounds: u32) -> Vec<Step> {
    let off = HELD.lock().unwrap().on;
    let fronts = fronts();
    (0..rounds)
        .flat_map(|_| &fronts)
        .flat_map(|&(one, mask)| {
            [false, true, true, false].map(|on| Step {
                label: format!("{}{one}", if on { '+' } else { '-' }),
                live: if on { off | mask } else { off },
                flip: None,
            })
        })
        .collect()
}

/// Each cut and live switch named in `PV_LAB` (split by commas), changed from what this run has and back, `rounds` times.
/// `waiting` stands for all the cuts that have not run in the title yet.
fn lab(rounds: u32) -> Vec<Step> {
    let was = live();
    let names = NAMES.lock().unwrap().clone();
    let waiting = names.iter().fold(0, |mask, &(_, bit)| mask | 1u128 << bit) & FIRST_RUNS;
    let asked = std::env::var("PV_LAB").unwrap_or_default();
    let tried: Vec<(&str, u128, Option<(&'static crate::switch::Switch, bool)>)> = asked
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter_map(|name| {
            if name == "waiting" {
                return Some((name, was | waiting, None));
            }
            if let Some(&(_, bit)) = names.iter().find(|(one, _)| *one == name) {
                return Some((name, was ^ 1 << bit, None));
            }
            let switch = crate::switch::find(name).filter(|switch| switch.applies() == crate::switch::Applies::Live);
            if switch.is_none() {
                tracing::warn!(name, "cuts lab knows no such cut or live switch");
            }
            switch.map(|switch| (name, was, Some((switch, switch.on()))))
        })
        .collect();
    (0..rounds)
        .flat_map(|_| &tried)
        .flat_map(|&(name, mask, flip)| {
            [false, true, true, false].map(|other| Step {
                label: format!("{}{name}", if other { '+' } else { '-' }),
                live: if other { mask } else { was },
                flip: flip.map(|(switch, on)| (switch, on != other)),
            })
        })
        .collect()
}

fn gallery() -> Vec<Step> {
    let off = HELD.lock().unwrap().on;
    fronts()
        .into_iter()
        .flat_map(|(one, mask)| [Step { label: format!("-{one}"), live: off, flip: None }, Step { label: format!("+{one}"), live: off | mask, flip: None }])
        .collect()
}

fn cycle(blocks: u32) -> Vec<Step> {
    let free = free();
    let on = HELD.lock().unwrap().on;
    let rows = (free.len().max(2) as u32).next_power_of_two();
    let first = CYCLED.fetch_add(u64::from(blocks), Ordering::Relaxed) as u32;
    (first..first + blocks)
        .map(|block| {
            let pair = block / 2;
            let (turn, at) = (pair / rows, pair % rows);
            let code = at.wrapping_mul(27) & (rows - 1);
            let second = (block ^ (code & code >> 1).count_ones()) & 1;
            let live = free.iter().enumerate().fold(on, |mask, (row, &(_, bit))| {
                let row = (row as u32).wrapping_mul(10 * turn + 5).wrapping_add(7 * turn) & (rows - 1);
                if (code & row).count_ones() & 1 == second { mask | 1 << bit } else { mask }
            });
            Step { label: format!("{pair}"), live, flip: None }
        })
        .collect()
}

fn duel(rounds: u32) -> Vec<Step> {
    let off = HELD.lock().unwrap().on;
    let all = everything();
    (0..2 * rounds)
        .map(|at| {
            let on = (at ^ at / 2) & 1 != 0;
            Step { label: if on { "all" } else { "none" }.into(), live: if on { all } else { off }, flip: None }
        })
        .collect()
}

fn walk(steps: Vec<Step>, frames: u32, align: u64, rest: u128) -> Result<(), String> {
    walk_and_look(steps, frames, align, rest, 0)
}

fn walk_and_look(steps: Vec<Step>, frames: u32, align: u64, rest: u128, pictures: u32) -> Result<(), String> {
    let mut slot = WALK.lock().unwrap();
    if slot.is_some() {
        return Err("the cuts are already being walked".into());
    }
    *slot = Some(Walk { steps, frames, align, pictures, at: None, seen: 0, first: (0, 0), rest });
    WALKING.store(true, Ordering::Release);
    Ok(())
}

fn walking() -> bool {
    WALKING.load(Ordering::Acquire)
}

pub fn offer_takes() {
    offer(Take { name: "climb", start: |frames| walk(climb(), frames.max(1), 1, everything()), busy: walking });
    offer(Take {
        name: "cycle",
        start: |blocks| {
            let frames = FRAMES.load(Ordering::Relaxed) as u32;
            walk(cycle(blocks.next_multiple_of(2)), frames, 2 * u64::from(frames), live())
        },
        busy: walking,
    });
    offer(Take {
        name: "duel",
        start: |rounds| {
            let frames = 2 * FRAMES.load(Ordering::Relaxed);
            walk(duel(rounds), frames as u32, frames, live())
        },
        busy: walking,
    });
    offer(Take {
        name: "solo",
        start: |rounds| {
            let frames = FRAMES.load(Ordering::Relaxed);
            walk(solo(rounds.max(1)), frames as u32, 2 * frames, live())
        },
        busy: walking,
    });
    offer(Take {
        name: "gallery",
        start: |pictures| walk_and_look(gallery(), LOOK_AFTER + pictures.max(1) + 2, 1, live(), pictures.max(1)),
        busy: || walking() || crate::takes::busy("pictures"),
    });
    offer(Take {
        name: "lab",
        start: |rounds| {
            let frames = std::env::var("PV_LAB_FRAMES").ok().and_then(|n| n.parse().ok()).unwrap_or(48);
            walk(lab(rounds.max(1)), frames, 1, live())
        },
        busy: walking,
    });
    // For pictures of one cut or switch: `only N` changes the Nth of `PV_LAB` (from 1) from what the run has, 0 puts it back.
    offer(Take {
        name: "only",
        start: |at| {
            static CHANGED: Mutex<Option<(u128, Option<(&'static crate::switch::Switch, bool)>)>> = Mutex::new(None);
            let mut changed = CHANGED.lock().unwrap();
            if let Some((was, flip)) = changed.take() {
                set_live(was);
                flip.map(|(switch, on)| switch.flip(on));
            }
            if at > 0 {
                let mut steps = lab(1);
                let step = (4 * at as usize - 3 < steps.len()).then(|| steps.swap_remove(4 * at as usize - 3)).ok_or("PV_LAB is not that long")?;
                *changed = Some((live(), step.flip.map(|(switch, on)| (switch, !on))));
                tracing::info!("cuts only label={}", step.label);
                set_live(step.live);
                step.flip.map(|(switch, on)| switch.flip(on));
            }
            Ok(())
        },
        busy: || false,
    });
    offer(Take { name: "cuts", start: |on| { set_live(if on == 0 { HELD.lock().unwrap().on } else { everything() }); tell_live("asked"); Ok(()) }, busy: || false });
}

fn tell_live(why: &str) {
    tracing::info!("cuts {why} live={:#x}", live());
}

fn raw_ns() -> u64 {
    let mut at = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut at) };
    at.tv_sec as u64 * 1_000_000_000 + at.tv_nsec as u64
}

fn step(frame: u64) {
    let mut slot = WALK.lock().unwrap();
    let Some(walk) = slot.as_mut() else { return };
    let raw = raw_ns();
    if let Some(at) = walk.at {
        walk.seen += 1;
        if walk.pictures != 0 && walk.seen == LOOK_AFTER {
            let _ = crate::takes::start("pictures", walk.pictures);
        }
        if walk.seen == SETTLE && walk.frames > 2 * SETTLE {
            walk.first = (frame, raw);
        }
        if walk.seen < walk.frames {
            return;
        }
        let Step { label, live, .. } = &walk.steps[at];
        let period = raw.saturating_sub(walk.first.1) as f64 * 1e-6 / (frame.saturating_sub(walk.first.0).max(1)) as f64;
        tracing::info!("cuts walked={at} label={label} mask={live:#x} from={} to={frame} raw={}..{raw} period={period:.4}", walk.first.0, walk.first.1);
    } else if !frame.is_multiple_of(walk.align) {
        return;
    }
    let next = walk.at.map_or(0, |at| at + 1);
    let Some(Step { label, live, flip }) = walk.steps.get(next) else {
        set_live(walk.rest);
        *slot = None;
        drop(slot);
        tell_live("walk done");
        WALKING.store(false, Ordering::Release);
        return;
    };
    tracing::info!("cuts step={next}/{} label={label} mask={live:#x} frame={frame}", walk.steps.len());
    set_live(*live);
    if let Some((switch, on)) = flip {
        switch.flip(*on);
    }
    (walk.at, walk.seen, walk.first) = (Some(next), 0, (frame, raw));
}

fn mask(index: u32) -> u128 {
    let names = NAMES.lock().unwrap();
    let Held { bits: held, on } = *HELD.lock().unwrap();
    let mut fronts = Vec::new();
    if FRONTS.load(Ordering::Relaxed) {
        fronts.extend(names.iter().map(|(name, _)| front(name)));
        fronts.sort_unstable();
        fronts.dedup();
    }
    let free = names.iter().filter(|(_, bit)| held >> bit & 1 == 0).count();
    let index = match fronts.len() {
        0 => index.wrapping_mul(27) & if free > 64 { 255 } else if free > 32 { 127 } else { 63 },
        _ => index.wrapping_mul(11) & 31,
    };
    let mut mask = on;
    for (row, (name, bit)) in names.iter().filter(|(_, bit)| held >> bit & 1 == 0).enumerate() {
        let row = fronts.binary_search(&front(name)).unwrap_or(row);
        let code = (row as u32) << 1 | 1;
        if (index & code).count_ones() & 1 == 0 {
            mask |= 1 << bit;
        }
    }
    mask
}

pub fn leave_off(names: &[&str]) {
    LATE.lock().unwrap().extend(names.iter().map(|&name| name.to_owned()));
}

pub fn arrange(plan: &str) -> Result<(), String> {
    let plan = plan.trim();
    let fronts = plan.strip_prefix("fronts:");
    let cycle = fronts.or(plan.strip_prefix("cycle:")).map(|args| args.split_once('/').unwrap_or((args, "")));
    let mut slot = BLOCK.lock().unwrap();
    let names = NAMES.lock().unwrap();
    let mut late = LATE.lock().unwrap();
    let mut selected = SELECTED.lock().unwrap();
    late.clear();
    selected.clear();
    *slot = None;
    *HELD.lock().unwrap() = Held { bits: 0, on: 0 };
    FRONTS.store(fronts.is_some(), Ordering::Relaxed);
    set_live(0);
    if let Some((frames, held)) = cycle {
        let frames = frames
            .parse()
            .ok()
            .filter(|n| (SETTLE + 1..=2000).contains(n))
            .ok_or("cycle takes 7 to 2000 frames")?;
        for asked in held.split(',').map(str::trim).filter(|name| !name.is_empty()) {
            let (cut, on) = wanted(asked);
            for (_, bit) in names.iter().filter(|(name, _)| names_it(cut, name)) {
                hold(*bit, on);
            }
            late.push(asked.to_string());
        }
        FRAMES.store(u64::from(frames), Ordering::Relaxed);
        *slot = Some(Block {
            frames,
            index: 0,
            seen: 0,
            busy: Vec::new(),
            periods: Vec::new(),
            last: 0,
        });
        return Ok(());
    }
    if plan == "all" {
        set_live(u128::MAX);
    } else if plan != "none" {
        let mut live = 0;
        for asked in plan.split(',').map(str::trim).filter(|name| !name.is_empty()) {
            if let Some((_, bit)) = names.iter().find(|(name, _)| *name == asked) {
                live |= 1 << bit;
            } else {
                selected.push(asked.to_string());
            }
        }
        set_live(live);
    }
    Ok(())
}

/// The cuts that wait for their first run in the title.
const FIRST_RUNS: u128 = !READY;
/// What was live before [`turn`] first changed it, for [`turn_back`].
static BEFORE: Mutex<Option<u128>> = Mutex::new(None);

/// For a live comparison: `waiting` turns the cuts that have not run in the title yet, else those that are on by default.
/// One that is held on or off stays so.
pub fn turn(waiting: bool, on: bool) {
    let was = *BEFORE.lock().unwrap().get_or_insert_with(live);
    let named = NAMES.lock().unwrap().iter().fold(0, |mask, &(_, bit)| mask | 1u128 << bit);
    set_live(turned(was, named & !HELD.lock().unwrap().bits, waiting, on));
}

fn turned(was: u128, free: u128, waiting: bool, on: bool) -> u128 {
    // Of the default ones only those this run began with: some cards leave one off, and it is not to be tried on them.
    let these = free & if waiting { FIRST_RUNS } else { was & READY };
    if on { was | these } else { was & !these }
}

/// Undoes [`turn`].
pub fn turn_back() {
    if let Some(was) = BEFORE.lock().unwrap().take() {
        set_live(was);
    }
}

fn check_names() {
    let names = NAMES.lock().unwrap();
    for asked in SELECTED.lock().unwrap().iter() {
        if !names.iter().any(|(name, _)| *name == asked) {
            tracing::warn!(cut = asked, "cut unavailable at first frame");
        }
    }
    for asked in LATE.lock().unwrap().iter() {
        if !names.iter().any(|(name, _)| names_it(wanted(asked).0, name)) {
            tracing::warn!(cut = asked, "cut unavailable at first frame");
        }
    }
}

pub fn present(now_ns: u64, frame: u64) {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(check_names);
    if lap::present(frame) {
        return;
    }
    if WALKING.load(Ordering::Relaxed) {
        step(frame);
        return;
    }
    if !ROUTE.load(Ordering::Relaxed) {
        return;
    }
    let busy_ns = Some(RETURNED.get()).filter(|at| *at != 0).map(|at| now_ns - at);
    let mut slot = BLOCK.lock().unwrap();
    let Some(block) = slot.as_mut() else { return };
    let period = now_ns.saturating_sub(std::mem::replace(&mut block.last, now_ns));
    if block.index == 0 && block.seen == 0 {
        set_live(mask(0));
    }
    block.seen += 1;
    let pair = match block.index % 10 {
        0 => block.seen == block.frames - 1,
        1 => block.seen == 2 * SETTLE + 2,
        _ => false,
    };
    if pair && let Some(photo) = PHOTO.get() {
        photo(format!("{:03}-{:x}", block.index, live()));
    }
    if block.seen > SETTLE {
        block.busy.extend(busy_ns);
        block.periods.push(period);
    }
    if block.seen < block.frames {
        return;
    }
    let sum = |v: &[u64]| v.iter().sum::<u64>() as f64 / v.len().max(1) as f64 * 1e-6;
    let mut sorted = block.busy.clone();
    sorted.sort_unstable();
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0) as f64 * 1e-6;
    let live = live();
    tracing::info!(
        "cuts block={} at_ns={now_ns} mask={live:#x} n={} busy={:.4} median={median:.4} period={:.4}",
        block.index,
        block.busy.len(),
        sum(&block.busy),
        sum(&block.periods),
    );
    block.index += 1;
    block.seen = 0;
    block.busy.clear();
    block.periods.clear();
    let next = mask(block.index);
    drop(slot);
    set_live(next);
    tracing::info!("cuts live={next:#x}");
}

pub fn live_word() -> *const u64 {
    LIVE[0].as_ptr()
}

pub fn announce() {
    let names = NAMES.lock().unwrap();
    for (row, (name, bit)) in names.iter().enumerate() {
        tracing::info!("cuts name={name} bit={bit} code={}", row + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_comparison_turns_its_own_cuts_and_none_that_is_held_or_left_off() {
        let waiting = 1u128 << 33;
        let (one, left_off, held) = (1u128, 1u128 << 74, 1u128 << 1);
        assert_eq!((READY & waiting, READY & left_off), (0, left_off));
        let free = one | left_off | waiting;
        let was = one | held;
        assert_eq!(turned(was, free, true, true), was | waiting);
        assert_eq!(turned(was, free, true, false), was);
        assert_eq!(turned(was, free, false, false), held);
        assert_eq!(turned(was, free, false, true), was);
    }
}
