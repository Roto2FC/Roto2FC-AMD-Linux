use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    None,
    Worker,
    Near,
    Driver,
    /// One of the title's two threads that make a frame, while [`stays_awake`].
    Main,
    /// One of the title's own workers where none has a core of its own, while [`stays_awake`].
    Crew,
}

const WORKER_TICKS: u32 = 36_864;
/// About 20 microseconds. The title's simulation workers rest some 770 times a frame, and a third of those rests are
/// shorter; a longer watch would hold a core another thread could use.
const CREW_TICKS: u32 = 73_728;
/// About 100 microseconds: near twice what a core gone to sleep takes to be back, so a wait that outlasts it loses
/// little, and a core is never held for long from the workers.
const MAIN_TICKS: u32 = 350_000;

static NEAR_WINDOW: AtomicU32 = AtomicU32::new(WORKER_TICKS);
static DRIVER_WINDOW: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static ROLE: Cell<Role> = const { Cell::new(Role::None) };
    static SKIPS: Cell<bool> = const { Cell::new(false) };
    static STALLS: Cell<bool> = const { Cell::new(false) };
}

/// How a processor waits for a write to memory without giving up its thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Watch {
    /// `monitorx` and `mwaitx`, of AMD's.
    Mwaitx,
    /// `umonitor` and `umwait`, of Intel's from Alder Lake on.
    Umwait,
}

fn watch_of_this_processor() -> Option<Watch> {
    static WATCH: OnceLock<Option<Watch>> = OnceLock::new();
    *WATCH.get_or_init(|| {
        use std::arch::x86_64::{__cpuid, __cpuid_count};
        if __cpuid(0x8000_0000).eax >= 0x8000_0001 && __cpuid(0x8000_0001).ecx & (1 << 29) != 0 {
            Some(Watch::Mwaitx)
        } else if __cpuid(0).eax >= 7 && __cpuid_count(7, 0).ecx & (1 << 5) != 0 {
            Some(Watch::Umwait)
        } else {
            None
        }
    })
}

static AWAKE: AtomicBool = AtomicBool::new(false);
/// Rests of the title's workers that ended while they still watched, and those that became a sleep.
static NAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) fn napped(role: Role, slept: bool) {
    if role == Role::Crew {
        NAPS[usize::from(slept)].fetch_add(1, Ordering::Relaxed);
    }
}

/// What the title's workers rested since the last call: how often without sleeping, and how often asleep.
pub fn take_naps() -> (u64, u64) {
    if RECENT.get() == Some(&true) {
        let [sim, rec] = &GROUPS;
        tracing::info!(
            sim_attempts = sim.started.load(Ordering::Relaxed),
            sim_hits = sim.hits.load(Ordering::Relaxed),
            rec_attempts = rec.started.load(Ordering::Relaxed),
            rec_hits = rec.hits.load(Ordering::Relaxed),
            "PENGVIN_ESPERA totals"
        );
    }
    let [watched, slept] = &NAPS;
    (watched.swap(0, Ordering::Relaxed), slept.swap(0, Ordering::Relaxed))
}

/// Keeps the threads that hand work to each other awake between two pieces of it (`display.quick_handoffs`), on Intel's
/// processors too. Without it those only sleep, and each piece waits for a core to wake.
pub fn stay_awake(on: bool) {
    AWAKE.store(on, Ordering::Relaxed);
    tracing::info!(on, watch = ?watch_of_this_processor(), "quick handoffs set");
}

pub fn stays_awake() -> bool {
    super::factors::enabled(super::factors::QUICK, AWAKE.load(Ordering::Relaxed))
}

fn supported() -> bool {
    match watch_of_this_processor() {
        Some(Watch::Mwaitx) => true,
        Some(Watch::Umwait) => stays_awake(),
        None => false,
    }
}

pub fn enable_worker_handoffs(near: bool) {
    if watch_of_this_processor().is_some() {
        ROLE.set(if near { Role::Near } else { Role::Worker });
    }
}

/// The calling thread is one of the two that make the title's frames.
pub fn enable_main_handoffs() {
    if ROLE.get() == Role::None && watch_of_this_processor().is_some() && (stays_awake() || std::env::var_os("PENGVIN_FACTORES").is_some()) {
        ROLE.set(Role::Main);
    }
}

/// The calling thread is one of the title's workers and shares its cores with others. It watches before it sleeps only
/// while [`stays_awake`].
pub fn enable_crew_handoffs() {
    if ROLE.get() == Role::None && watch_of_this_processor().is_some() {
        ROLE.set(Role::Crew);
    }
}

pub fn enable_driver_handoffs() {
    if matches!(ROLE.get(), Role::None | Role::Main) && watch_of_this_processor().is_some() {
        ROLE.set(Role::Driver);
    }
}

pub fn drives() -> bool {
    ROLE.get() == Role::Driver
}

pub fn set_handoff_windows(near: u32, driver: u32) {
    let set = |window: &AtomicU32, ticks| {
        if window.load(Ordering::Relaxed) != ticks {
            window.store(ticks, Ordering::Relaxed);
        }
    };
    set(&NEAR_WINDOW, near);
    set(&DRIVER_WINDOW, driver);
}

pub fn worker_window() -> u32 {
    if role() == Role::Near && super::factors::enabled(super::factors::WATCH, false) && !supported() && !super::factors::enabled(super::factors::LONG, false) {
        return WORKER_TICKS;
    }
    match role() {
        role @ (Role::Worker | Role::Near) => window(role),
        _ => 0,
    }
}

pub fn skip_handoff() {
    SKIPS.set(true);
}

static STALL: OnceLock<fn()> = OnceLock::new();

pub(super) const STALL_AFTER: std::time::Duration = std::time::Duration::from_millis(40);

pub fn on_driver_stall(rescue: fn()) {
    let _ = STALL.set(rescue);
}

pub fn watch_driver_stalls() {
    STALLS.set(true);
}

pub(super) fn stall() -> Option<fn()> {
    STALLS.get().then(|| STALL.get().copied()).flatten()
}

pub(super) fn role() -> Role {
    ROLE.get()
}

pub(super) enum Window {
    Fixed(u32),
    Recent(usize),
}

static RECENT: OnceLock<bool> = OnceLock::new();

fn recent_enabled() -> bool {
    *RECENT.get_or_init(|| {
        std::env::var_os("PENGVIN_ESPERA").as_deref() == Some(std::ffi::OsStr::new("1"))
            && watch_of_this_processor() == Some(Watch::Umwait)
    })
}

pub(super) fn left(role: Role) -> Option<Window> {
    if role != Role::None && SKIPS.replace(false) {
        return None;
    }
    let ticks = window(role);
    if ticks != 0 {
        return Some(Window::Fixed(ticks));
    }
    if matches!(role, Role::Near | Role::Worker) && recent_enabled() {
        return Some(Window::Recent(usize::from(role == Role::Worker)));
    }
    None
}

fn window(role: Role) -> u32 {
    let long = matches!(role, Role::Near | Role::Crew) && super::factors::enabled(super::factors::LONG, false);
    match role {
        Role::Near if long => NEAR_WINDOW.load(Ordering::Relaxed).max(350_000),
        Role::Crew if long => 350_000,
        Role::None => 0,
        Role::Worker | Role::Near | Role::Driver if !supported() => 0,
        Role::Worker => WORKER_TICKS,
        Role::Near => NEAR_WINDOW.load(Ordering::Relaxed),
        Role::Driver => DRIVER_WINDOW.load(Ordering::Relaxed),
        Role::Main if stays_awake() => MAIN_TICKS,
        Role::Crew if stays_awake() => CREW_TICKS,
        Role::Main | Role::Crew => 0,
    }
}

/// Linux can shorten each UMWAIT. Re-arm until the word changes or the deadline passes.
fn changed_umwait_until<const HINT: u32>(word: &AtomicU32, seen: u32, end: u64) -> bool {
    loop {
        // SAFETY: only for a processor that has it ([`watch_of_this_processor`]); it reads no memory.
        unsafe {
            std::arch::asm!("umonitor {}", in(reg) word.as_ptr(), options(nostack, preserves_flags));
        }
        if word.load(Ordering::Acquire) != seen {
            return true;
        }
        if ticks_now() >= end {
            return false;
        }
        // SAFETY: as above. 1 requests C0.1, 0 allows C0.2 when enabled by Linux.
        unsafe {
            std::arch::asm!("umwait {:e}", in(reg) HINT, in("eax") end as u32, in("edx") (end >> 32) as u32, options(nostack));
        }
    }
}

fn ticks_now() -> u64 {
    // SAFETY: reads the time-stamp counter.
    unsafe { std::arch::x86_64::_rdtsc() }
}

// raise_rested calls the most recently idle workers first. Recheck every ~10 us
// on a 3.5 GHz TSC. After three newer arrivals, let the old waiter sleep.
// These counters are hints only. The event and its registration protocol still
// decide whether a wait ends, including a set racing the last UMWAIT.
#[derive(Default)]
#[repr(align(64))]
struct Group {
    started: AtomicU64,
    hits: AtomicU64,
}

static GROUPS: [Group; 2] = [const {
    Group {
        started: AtomicU64::new(0),
        hits: AtomicU64::new(0),
    }
}; 2];

impl Group {
    fn recent(&self, ticket: u64) -> bool {
        self.started.load(Ordering::Relaxed).wrapping_sub(ticket) < 3
    }

    fn watch(&self, word: &AtomicU32, seen: u32) -> bool {
        let ticket = self.started.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let start = ticks_now();
        for part in 1..=10 {
            let end = start.saturating_add(part * 35_000);
            if changed_umwait_until::<0>(word, seen, end) {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return true;
            }
            if !self.recent(ticket) || ticks_now().wrapping_sub(start) >= 350_000 {
                break;
            }
        }
        false
    }
}

impl Window {
    pub(super) fn changed(self, word: &AtomicU32, seen: u32) -> bool {
        match self {
            Self::Fixed(ticks) => changed(word, seen, ticks),
            Self::Recent(group) => GROUPS[group].watch(word, seen),
        }
    }
}

pub fn changed(word: &AtomicU32, seen: u32, ticks: u32) -> bool {
    if watch_of_this_processor() == Some(Watch::Umwait) {
        return changed_umwait_until::<1>(word, seen, ticks_now().wrapping_add(u64::from(ticks)));
    }
    let now = || unsafe { std::arch::x86_64::_rdtsc() };
    let start = now();
    loop {
        unsafe {
            std::arch::asm!("monitorx", in("rax") word.as_ptr(), in("ecx") 0, in("edx") 0, options(nostack));
        }
        if word.load(Ordering::Acquire) != seen {
            return true;
        }
        let left = u64::from(ticks).saturating_sub(now().wrapping_sub(start));
        if left == 0 {
            return false;
        }
        unsafe {
            std::arch::asm!(
                "xchg rbx, rdx",
                "mwaitx",
                "xchg rbx, rdx",
                inout("rdx") left => _,
                in("eax") 0,
                in("ecx") 2,
                options(nostack),
            );
        }
    }
}

pub(super) fn watch_once(word: &AtomicU32, seen: u32, ticks: u32) {
    if window(role()) == 0 && watch_of_this_processor().is_some() {
        changed(word, seen, ticks);
    }
}

pub fn watch(word: &AtomicU32, seen: u32, ticks: u32) -> bool {
    word.load(Ordering::Acquire) != seen || (supported() && changed(word, seen, ticks))
}

/// Before a sleep on `word`, of one of the title's two frame threads: whether it changed from `seen` in the moment they
/// stay awake for. At once `false` on any other thread.
pub fn linger(word: &AtomicU32, seen: u32) -> bool {
    let ticks = if role() == Role::Main { window(Role::Main) } else { 0 };
    ticks != 0 && changed(word, seen, ticks)
}

pub(super) struct Registered<'a>(&'a AtomicU32);

impl<'a> Registered<'a> {
    pub(super) fn new(count: &'a AtomicU32) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::{
        Event, Waitable,
        tests::{asleep, waiter},
    };
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn recent_expires_after_three_later_waits_even_across_wrap() {
        let group = Group::default();
        for n in 0..=3 {
            group
                .started
                .store(u64::MAX.wrapping_add(n), Ordering::Relaxed);
            assert_eq!(group.recent(u64::MAX), n < 3);
        }
    }

    #[test]
    fn recent_only_for_workers_without_an_existing_watch() {
        if watch_of_this_processor() != Some(Watch::Umwait) {
            assert!(!recent_enabled());
            return;
        }
        let on = std::env::var("PENGVIN_ESPERA").as_deref() == Ok("1");
        assert_eq!(matches!(left(Role::Near), Some(Window::Recent(0))), on);
        assert_eq!(matches!(left(Role::Worker), Some(Window::Recent(1))), on);
        for role in [Role::None, Role::Main, Role::Driver, Role::Crew] {
            assert!(left(role).is_none());
        }
        skip_handoff();
        assert!(left(Role::Near).is_none());
    }

    #[test]
    fn recent_detects_change_and_falls_back_to_futex() {
        if watch_of_this_processor() == Some(Watch::Umwait) {
            let group = Group::default();
            let word = AtomicU32::new(1);
            assert!(group.watch(&word, 0));
            assert!(!group.watch(&word, 1));
            assert_eq!(group.started.load(Ordering::Relaxed), 2);
            assert_eq!(group.hits.load(Ordering::Relaxed), 1);
        }

        let event = Arc::new(Event::new(false, false));
        let other = event.clone();
        let before = GROUPS[0].started.load(Ordering::Relaxed);
        let (tid, handle) = waiter(move || {
            enable_worker_handoffs(true);
            assert!(!other.wait(Some(Duration::ZERO)));
            assert!(Event::new(true, true).wait(None));
            other.wait(None)
        });
        asleep(tid, event.word());
        event.set();
        assert!(handle.join().unwrap());
        assert!(!event.is_set());
        let after = GROUPS[0].started.load(Ordering::Relaxed);
        assert_eq!(after - before, u64::from(recent_enabled()));
    }

    #[test]
    fn recent_does_not_drop_or_duplicate_signals() {
        let work = Arc::new(Event::new(false, false));
        let done = Arc::new(Event::new(false, false));
        let (job, ack) = (work.clone(), done.clone());
        let (_, handle) = waiter(move || {
            enable_worker_handoffs(false);
            for _ in 0..4096 {
                assert!(job.wait(None));
                assert!(!job.is_set());
                ack.set();
            }
        });
        for _ in 0..4096 {
            work.set();
            assert!(done.wait(Some(Duration::from_secs(2))));
        }
        handle.join().unwrap();
        assert!(!work.is_set() && !done.is_set());
    }
}
