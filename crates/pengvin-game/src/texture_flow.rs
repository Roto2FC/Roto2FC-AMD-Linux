//! `title.aim_texture_loads`: how many texture levels the title may ask for in one frame while the player aims.
//!
//! The title's streamer keeps to a few hundred new levels a job (128, 512 and 1024: the three limits at
//! [`LIMITS`]). Some 220 ms into an aim it lifts them to a loading screen's (2^20) for about 1.6 s, and every
//! level the zoom asked for, 2400 to 4100 of them, enters in one tick; the submission after it then creates,
//! copies and publishes the lot. Measured in the retail image on another runtime with the same work on its
//! submitting thread: a 47 ms frame at +300 ms of each aim, 28 ms with 150 to 400 a frame, the same mean rate.
//!
//! `+0xfcf00` (class, slot, job, target, force) answers whether a level may enter now; 0 leaves it on the title's
//! own list for a later tick. Only loads wait: a drop frees memory, and a forced one is waited for. The brake
//! outlasts the aim while some still wait: let go by the clock, the rest entered in one frame.
//!
//! As an aim begins the storage workers also unpack fewer reads at a time ([`decoders`]): the ones it asked for
//! otherwise take eight threads at once, in the frame the title's own jobs need them. They come back one by one,
//! whether or not the brake still holds.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::time::{Duration, Instant};

use pengvin_loader::detour::{DetourError, detour};

/// push rsi; push rdi; and ecx, 0fffh
const ELIGIBLE: (usize, &[u8]) = (0xf_cf00, &[0x56, 0x57, 0x81, 0xe1, 0xff, 0x0f, 0x00, 0x00]);
/// cmp byte [rip+7700ff6h], 1; jne: whether the player aims.
const AIMING: (usize, &[u8]) = (0x49_6aaf, &[0x80, 0x3d, 0xf6, 0x0f, 0x70, 0x07, 0x01, 0x75, 0x27]);
/// A pointer to the 16-byte slots: +13 the level last asked for.
const SLOTS: usize = 0x9c3_e108;
const LIMITS: usize = 0x9c3_e1c0;
const UNBOUNDED: u32 = 1 << 16;
/// How long after the aim is let go the brake holds: the zoom out asks too.
const TAIL: Duration = Duration::from_secs(1);
/// An aim held longer than this counts as let go: the title's byte may stay set behind a loading screen.
const LONGEST: Duration = Duration::from_secs(30);
/// Past [`TAIL`] the allowance doubles in each of these, so that nothing waits for ever.
const GROWS: Duration = Duration::from_secs(2);
/// No load left for later for this long, and the aim's queue is over: the title does not ask in every frame.
const DRAINED: Duration = Duration::from_millis(300);
/// Reads unpacked at a time as an aim begins, for how long, and how often one more is let in after that.
const DECODERS: usize = 2;
const DECODERS_HELD: Duration = Duration::from_millis(1500);
const DECODERS_STEP: Duration = Duration::from_millis(250);
/// As many as the storage workers: no limit.
const DECODERS_ALL: usize = 8;
/// Refusals in one frame after which the rest enter: a caller that asks until it is answered must get through.
const REFUSED_MAX: u32 = 32_768;
/// Default texture level loads per frame while aiming when `dev.smooth_aim_streaming` is on.
const SMOOTH_ALLOWANCE: u32 = 64;
/// The share of `PENGVIN_SMOOTH="KIB,LEVELS,OPS"` at `at`, for measuring; `usual` without it.
fn smooth_share(at: usize, usual: u64) -> u64 {
    std::env::var("PENGVIN_SMOOTH").ok().and_then(|v| v.split(',').nth(at)?.trim().parse().ok()).unwrap_or(usual)
}
fn smooth_allowance() -> u32 {
    static ALLOWANCE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ALLOWANCE.get_or_init(|| smooth_share(1, u64::from(SMOOTH_ALLOWANCE)) as u32)
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ALLOWANCE: AtomicU32 = AtomicU32::new(0);
static SMOOTH_AIM: AtomicBool = AtomicBool::new(false);
static BRAKING: AtomicBool = AtomicBool::new(false);
/// How often the allowance has doubled.
static DOUBLED: AtomicU32 = AtomicU32::new(0);
/// Reads the storage workers may unpack at a time; 0 leaves them their own limit.
static UNPACK: AtomicUsize = AtomicUsize::new(0);
static RESTS: AtomicBool = AtomicBool::new(false);
static LOADS: AtomicU32 = AtomicU32::new(0);
static REFUSED: AtomicU32 = AtomicU32::new(0);
static BRAKED: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);

/// New levels a frame while aiming; 0 leaves the title as it is.
pub fn set(loads: u32) {
    ALLOWANCE.store(loads, Relaxed);
}

/// Enables smooth aim streaming (`dev.smooth_aim_streaming`): defaults to [`SMOOTH_ALLOWANCE`] loads per frame and one decoder.
pub fn set_smooth_aim(on: bool) {
    SMOOTH_AIM.store(on, Relaxed);
}

fn effective_allowance() -> u32 {
    match ALLOWANCE.load(Relaxed) {
        0 if SMOOTH_AIM.load(Relaxed) => smooth_allowance(),
        n => n,
    }
}

/// Leaves the title as it is for now, whatever [`set`] said: a drill compares its aims with and without the brake.
pub fn rest(on: bool) {
    RESTS.store(on, Relaxed);
}

/// What the brake has done since the start: the frames it was on, and the loads it left for a later one.
pub fn done() -> (u64, u64) {
    (BRAKED.load(Relaxed), LEFT.load(Relaxed))
}

/// Whether the player aims, or did a moment ago, or what the aim asked for still waits, and the brake is on.
pub fn braking() -> bool {
    BRAKING.load(Relaxed)
}

/// How many reads the storage workers may unpack at a time, while an aim limits them.
pub fn decoders() -> Option<usize> {
    Some(UNPACK.load(Relaxed)).filter(|&n| n != 0)
}

static AIMS: AtomicU32 = AtomicU32::new(0);

/// With `PENGVIN_DECODERS` set ("2,1"), what an aim starts with, the next of the list every second aim: a test's.
fn first() -> usize {
    static LIST: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
    let list = LIST.get_or_init(|| std::env::var("PENGVIN_DECODERS").map_or(Vec::new(), |v| v.split(',').filter_map(|n| n.parse().ok()).collect()));
    let turn = AIMS.load(Relaxed).saturating_sub(1) as usize / 2;
    if list.is_empty() { DECODERS } else { list[turn % list.len()] }
}

/// [`decoders`] this long after an aim began.
fn unpacks(since: Duration) -> Option<usize> {
    let first = first();
    if first != DECODERS {
        return (since < DECODERS_HELD).then_some(first);
    }
    let more = since.checked_sub(DECODERS_HELD).map_or(0, |late| 1 + (late.as_millis() / DECODERS_STEP.as_millis()) as usize);
    Some(DECODERS + more).filter(|&n| n < DECODERS_ALL)
}

/// Whether an aim that began then still counts as one.
fn held_yet(began: Option<Instant>, now: Instant) -> bool {
    began.is_some_and(|at| now.saturating_duration_since(at) < LONGEST)
}

fn flag() -> usize {
    let disp = i32::from_le_bytes([AIMING.1[2], AIMING.1[3], AIMING.1[4], AIMING.1[5]]);
    (AIMING.0 + 7).wrapping_add_signed(disp as isize)
}

#[derive(Clone, Copy, Default)]
struct Aim {
    last: Option<Instant>,
    waited: Option<Instant>,
}

impl Aim {
    /// Whether to brake at `now`, given whether the player aims and whether the last frame left loads for later:
    /// how often the allowance has doubled.
    fn holds(&mut self, now: Instant, aiming: bool, left: bool) -> Option<u32> {
        if aiming {
            self.last = Some(now);
        }
        if left {
            self.waited = Some(now);
        }
        let late = now.saturating_duration_since(self.last?).checked_sub(TAIL);
        let doubled = match late {
            None => Some(0),
            Some(late) => (now.saturating_duration_since(self.waited?) < DRAINED).then(|| (late.as_secs() / GROWS.as_secs()).min(16) as u32),
        };
        if doubled.is_none() {
            *self = Self::default();
        }
        doubled
    }
}

/// Once as each frame of the title begins, always from the same thread.
pub fn frame() {
    thread_local!(static AIM: std::cell::Cell<Aim> = const { std::cell::Cell::new(Aim { last: None, waited: None }) });
    // Whether the last frame aimed, and when the newest aim began.
    thread_local!(static BEGAN: std::cell::Cell<(bool, Option<Instant>)> = const { std::cell::Cell::new((false, None)) });
    let base = BASE.load(Acquire);
    if base == 0 {
        return;
    }
    let left = REFUSED.swap(0, Relaxed);
    let mut aim = AIM.get();
    let smooth = SMOOTH_AIM.load(Relaxed);
    let on_foot = matches!(crate::armed::player(base), Some(crate::armed::Player::OnFoot { .. }));
    let held = if effective_allowance() != 0 && !RESTS.load(Relaxed) && on_foot {
        let aiming = pengvin_linux::title::read::<u8>(base + flag()) == Some(1)
            || (smooth && crate::mips::zoomed());
        let now = Instant::now();
        let (aimed, began) = BEGAN.get();
        if aiming && !aimed {
            AIMS.fetch_add(1, Relaxed);
        }
        let began = if aiming && !aimed { Some(now) } else { began };
        BEGAN.set((aiming, began));
        let held = aim.holds(now, aiming && held_yet(began, now), left != 0);
        let unpack = if smooth {
            usize::from(held.is_some())
        } else {
            began.and_then(|at| unpacks(now.saturating_duration_since(at))).unwrap_or(0)
        };
        UNPACK.store(unpack, Relaxed);
        held
    } else {
        BEGAN.set((false, None));
        UNPACK.store(0, Relaxed);
        aim = Aim::default();
        None
    };
    AIM.set(aim);
    DOUBLED.store(held.unwrap_or(0), Relaxed);
    BRAKING.store(held.is_some(), Relaxed);
    BRAKED.fetch_add(u64::from(held.is_some()), Relaxed);
    LOADS.store(0, Relaxed);
    LEFT.fetch_add(u64::from(left), Relaxed);
}

/// Whether a load the title would take now is left for a later frame.
fn waits(allowance: u32, loads: &AtomicU32, refused: &AtomicU32) -> bool {
    if allowance == 0 {
        return false;
    }
    if loads.load(Relaxed) >= allowance && refused.load(Relaxed) < REFUSED_MAX {
        refused.fetch_add(1, Relaxed);
        return true;
    }
    loads.fetch_add(1, Relaxed);
    false
}

extern "win64" fn eligible(class: u32, slot: u16, job: *const u32, target: u8, force: u8) -> u8 {
    // SAFETY: `install` stored the way to the title's function, of this signature, before the detour was in place.
    let original = unsafe { std::mem::transmute::<usize, extern "win64" fn(u32, u16, *const u32, u8, u8) -> u8>(ORIGINAL.load(Acquire)) };
    let answer = original(class, slot, job, target, force);
    if answer == 0 || force != 0 || !BRAKING.load(Relaxed) {
        return answer;
    }
    let base = BASE.load(Relaxed);
    // SAFETY: the title's own globals; it holds its slots' lock through this call, and the table outlives it.
    let load = unsafe {
        let slots = ((base + SLOTS) as *const usize).read_volatile();
        slots != 0 && target > ((slots + usize::from(slot) * 16 + 13) as *const u8).read()
    };
    let allowance = effective_allowance().saturating_mul(1 << DOUBLED.load(Relaxed));
    if load && waits(allowance, &LOADS, &REFUSED) { 0 } else { answer }
}

/// Hooks the title's answer. An image that is not as expected is left alone, with a warning.
///
/// # Safety
/// `base` is the mapped image, `size` bytes, and no title thread has run yet.
pub unsafe fn install(base: usize, size: usize) {
    let inside = [ELIGIBLE.0 + ELIGIBLE.1.len(), AIMING.0 + AIMING.1.len(), flag() + 1, LIMITS + 12].iter().all(|&end| end <= size);
    // SAFETY: inside the mapped image, checked first.
    let known = inside && unsafe { std::slice::from_raw_parts((base + AIMING.0) as *const u8, AIMING.1.len()) } == AIMING.1;
    let placed = if known {
        // SAFETY: `detour` checks the entry: whole instructions no branch enters.
        unsafe { detour(base + ELIGIBLE.0, ELIGIBLE.1, &[], eligible as *const () as usize, &ORIGINAL) }
    } else {
        Err(DetourError::OtherCode(base + AIMING.0))
    };
    match placed {
        Ok(()) => BASE.store(base, Release),
        Err(error) => tracing::warn!(%error, "title.aim_texture_loads: the title's texture streaming stays its own"),
    }
}

/// Whether the title has lifted its limits now (a loading screen, or an aim).
pub fn lifted() -> bool {
    let base = BASE.load(Acquire);
    base != 0 && pengvin_linux::title::read::<u32>(base + LIMITS + 4).is_some_and(|n| n >= UNBOUNDED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_past_the_allowance_wait_but_a_caller_that_insists_gets_through() {
        let (loads, refused) = (AtomicU32::new(0), AtomicU32::new(0));
        assert_eq!((0..4000).filter(|_| !waits(400, &loads, &refused)).count(), 400);
        assert_eq!((0..REFUSED_MAX).filter(|_| waits(400, &loads, &refused)).count() as u32, REFUSED_MAX - 3600);
        assert!(!waits(400, &loads, &refused));
        assert!(!waits(0, &loads, &refused), "off");
    }

    #[test]
    fn an_aim_that_never_ends_stops_counting() {
        let at = Instant::now();
        assert!(held_yet(Some(at), at) && held_yet(Some(at), at + LONGEST / 2));
        assert!(!held_yet(Some(at), at + LONGEST) && !held_yet(None, at));
    }

    #[test]
    fn unpacking_comes_back_one_read_at_a_time() {
        let at = |ms| unpacks(Duration::from_millis(ms));
        assert_eq!([at(0), at(1499), at(1500), at(1750), at(2500), at(2749)], [2, 2, 3, 4, 7, 7].map(Some));
        assert_eq!([at(2750), at(60_000)], [None, None]);
    }

    #[test]
    fn the_brake_holds_a_second_past_the_aim_and_until_its_queue_is_over() {
        let (at, mut aim) = (Instant::now(), Aim::default());
        assert_eq!(aim.holds(at, false, true), None, "no aim");
        assert_eq!(aim.holds(at, true, false), Some(0));
        assert_eq!(aim.holds(at + TAIL / 2, false, false), Some(0));
        assert_eq!(aim.holds(at + TAIL, false, false), None);
        assert_eq!(aim.holds(at + TAIL, false, true), None, "over");
        assert_eq!(aim.holds(at, true, true), Some(0));
        assert_eq!(aim.holds(at + TAIL, false, true), Some(0), "some still wait");
        assert_eq!(aim.holds(at + TAIL + DRAINED / 2, false, false), Some(0), "the title did not ask in this frame");
        assert_eq!(aim.holds(at + TAIL + 2 * GROWS, false, true), Some(2));
        assert_eq!(aim.holds(at + TAIL + 2 * GROWS + DRAINED, false, false), None);
        assert_eq!(flag(), 0x7b9_7aac);
    }
}
