//! Where a title frame's time goes, told every 5 s: the simulation and what its thread waits for the drawing thread,
//! the drawing, the lists played into the driver, and the waits for the card. The one as long as the frame is what
//! holds the rate. A handful of clock reads a frame, and three for each send to the card.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use pengvin_linux::cpu::{CpuSet, Kind};

use crate::frame::monotonic_ns;

const EVERY_NS: u64 = 5_000_000_000;
const LONGEST_NS: u64 = 1_000_000_000;

#[derive(Clone, Copy)]
pub enum Part {
    /// The simulation, from its beginning to its end, and the processor time of its thread in it.
    Simulation,
    SimulationWork,
    /// What the simulation's thread waited for the drawing thread, by the title's own counters.
    SimulationWaits,
    /// Frame beginnings held back (`display.frame_start`).
    Held,
    Drawing,
    DrawingWork,
    /// The flip wait: first for the present to be handed over, then for the card.
    Handover,
    Card,
    /// Lists played into the driver by our players and by who sends them, and what the sender waited for a player.
    Played,
    PlayedBySender,
    PlayerAwaited,
    /// Graphics work sent to the card, title memory fed to it first ([`sent`]).
    Sending,
    Feeding,
    /// From the title's giving a piece of graphics work to its having been sent.
    SentLate,
    /// The drawing thread in PresentX, until its present was handed over.
    Presenting,
}

const PARTS: usize = Part::Presenting as usize + 1;
/// How many of the last pieces of work given are remembered by when ([`handed`]).
const HANDED_KEPT: usize = 512;

/// The title's two threads a frame passes through.
#[derive(Clone, Copy)]
pub(crate) enum Side {
    Simulation,
    Drawing,
}

static SPENT: [AtomicU64; PARTS] = [const { AtomicU64::new(0) }; PARTS];
/// For each side, the marks met on any core and those met on a slow one.
static MET: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
static FRAMES: AtomicU64 = AtomicU64::new(0);
static SINCE: AtomicU64 = AtomicU64::new(0);
static DRAWN: AtomicU64 = AtomicU64::new(0);
static CARD_MS: AtomicU32 = AtomicU32::new(0);
static SENDS: AtomicU64 = AtomicU64::new(0);
static HANDED: [AtomicU64; HANDED_KEPT] = [const { AtomicU64::new(0) }; HANDED_KEPT];

thread_local! {
    static BEGAN: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

pub fn add(part: Part, ns: u64) {
    if ns < LONGEST_NS {
        SPENT[part as usize].fetch_add(ns, Relaxed);
    }
}

/// Runs `work` and counts what it took as `part`.
pub fn timed<T>(part: Part, work: impl FnOnce() -> T) -> T {
    let began = monotonic_ns();
    let done = work();
    add(part, monotonic_ns().saturating_sub(began));
    done
}

/// The title gave the pieces of work numbered `given` at `at`.
pub fn handed(given: std::ops::RangeInclusive<u64>, at: u64) {
    for given in given {
        HANDED[given as usize % HANDED_KEPT].store(at, Relaxed);
    }
}

/// The piece of graphics work numbered `given` was sent, in a send begun at `began`.
pub fn sent(given: u64, began: u64) {
    let now = monotonic_ns();
    add(Part::Sending, now.saturating_sub(began));
    let handed = HANDED[given as usize % HANDED_KEPT].swap(0, Relaxed);
    if handed != 0 {
        add(Part::SentLate, now.saturating_sub(handed));
        SENDS.fetch_add(1, Relaxed);
    }
}

/// The card's work a frame, where the performance HUD measures it.
pub(crate) fn card_works(ms: f32) {
    CARD_MS.store(ms.to_bits(), Relaxed);
}

fn thread_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid timespec to write to.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) } != 0 {
        return 0;
    }
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn slow_cores() -> Option<&'static CpuSet> {
    static SLOW: OnceLock<Option<CpuSet>> = OnceLock::new();
    let slow = SLOW.get_or_init(|| {
        let slow: CpuSet = pengvin_linux::cpu::host().0.cpus.iter().filter(|cpu| cpu.kind == Kind::Efficiency).map(|cpu| cpu.id).collect();
        (!slow.is_empty()).then_some(slow)
    });
    slow.as_ref()
}

fn meet(side: Side) {
    let Some(slow) = slow_cores() else { return };
    // SAFETY: takes nothing.
    let cpu = unsafe { libc::sched_getcpu() };
    let met = &MET[side as usize];
    met[0].fetch_add(1, Relaxed);
    if usize::try_from(cpu).is_ok_and(|cpu| slow.contains(cpu)) {
        met[1].fetch_add(1, Relaxed);
    }
}

thread_local! {
    static SHOWN: Cell<bool> = const { Cell::new(false) };
}

/// Names the calling thread after its side for what reads the kernel's names. The profiler finds the main one by its.
#[cold]
fn show(side: Side) {
    use pengvin_linux::thread;
    if thread::info(thread::tid()).is_some_and(|info| info.name() == "title main") {
        return;
    }
    thread::show_as(match side {
        Side::Simulation => "title frame sim",
        Side::Drawing => "title frame drw",
    });
}

/// The calling thread begins its part of a frame.
pub(crate) fn began(side: Side) {
    if !SHOWN.replace(true) {
        show(side);
    }
    crate::topology::main_thread();
    pengvin_linux::wait::enable_main_handoffs();
    meet(side);
    BEGAN.set(Some((monotonic_ns(), thread_ns())));
}

/// The calling thread's part of the frame is over.
pub(crate) fn ended(side: Side) {
    let Some((at, worked)) = BEGAN.take() else { return };
    meet(side);
    let (whole, work) = match side {
        Side::Simulation => (Part::Simulation, Part::SimulationWork),
        Side::Drawing => (Part::Drawing, Part::DrawingWork),
    };
    add(whole, monotonic_ns().saturating_sub(at));
    add(work, thread_ns().saturating_sub(worked));
}

fn ms(ns: u64, frames: u64) -> f64 {
    (ns as f64 / frames as f64 / 1e4).round() / 100.0
}

fn slow_share(side: Side) -> u64 {
    let [all, slow] = [0, 1].map(|at| MET[side as usize][at].swap(0, Relaxed));
    (slow * 100).checked_div(all).unwrap_or(0)
}

/// With `PENGVIN_FRAMES` set to a file, the monotonic clock at which each frame began, one a line, in nanoseconds.
fn note_frame(now: u64) {
    use std::io::Write as _;
    static FILE: OnceLock<Option<std::sync::Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("PENGVIN_FRAMES")?;
        std::fs::File::create(path).ok().map(|file| std::sync::Mutex::new(std::io::BufWriter::with_capacity(1 << 12, file)))
    });
    if let Some(file) = file
        && let Ok(mut file) = file.lock()
    {
        let _ = writeln!(file, "{now}");
    }
}

// 0 absent, 1 measuring the original path, 2 sending without lingering.
static HUECO: AtomicU32 = AtomicU32::new(0);
static LINGERS: AtomicU64 = AtomicU64::new(0);
static LINGER_NS: AtomicU64 = AtomicU64::new(0);

pub fn skip_linger() -> bool {
    match HUECO.load(Relaxed) {
        0 => false,
        mode => {
            LINGERS.fetch_add(1, Relaxed);
            mode == 2
        }
    }
}

pub fn linger_start() -> Option<u64> {
    (HUECO.load(Relaxed) == 1).then(monotonic_ns)
}

pub fn linger_end(start: u64) {
    LINGER_NS.fetch_add(monotonic_ns().saturating_sub(start), Relaxed);
}

fn hueco_frame() {
    static FILE: OnceLock<Option<Option<std::path::PathBuf>>> = OnceLock::new();
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let Some(path) = FILE.get_or_init(|| {
        (std::env::var_os("PENGVIN_HUECO").as_deref() == Some(std::ffi::OsStr::new("1")))
            .then(|| std::env::var_os("PENGVIN_HUECO_ARCHIVO").map(std::path::PathBuf::from))
    }) else { return };
    let old = HUECO.load(Relaxed);
    let mode = match path {
        None => 2,
        Some(path) => match std::fs::read_to_string(path).ok().as_deref().map(str::trim) {
            Some("0") => 1,
            Some("1") => 2,
            _ => old.max(1), // A writer may have just truncated the file.
        },
    };
    let frames = COUNT.fetch_add(1, Relaxed) + 1;
    if frames >= 60 || old != mode {
        COUNT.store(0, Relaxed);
        let calls = LINGERS.swap(0, Relaxed);
        let ns = LINGER_NS.swap(0, Relaxed);
        if old != 0 {
            tracing::info!(modo = old - 1, frames, intentos = calls, espera_ms = ms(ns, frames), "PENGVIN_HUECO");
        }
        if old != mode {
            HUECO.store(mode, Relaxed);
            tracing::info!(modo = mode - 1, "PENGVIN_HUECO cambio");
        }
    }
}

/// A frame begins: every 5 s, what the ones before took goes to the log.
pub(crate) fn frame() {
    hueco_frame();
    crate::rutas::frame();
    let now = monotonic_ns();
    note_frame(now);
    pengvin_core::dieta::frame(now, |frame_ns, modo, bytes_a, bytes_b| {
        tracing::info!(modo, bytes_a, bytes_b, frame_ns, "PENGVIN_DIETA");
    });
    let since = SINCE.load(Relaxed);
    if since == 0 {
        DRAWN.store(crate::frame::drawn(), Relaxed);
        SINCE.store(now, Relaxed);
        return;
    }
    let frames = FRAMES.fetch_add(1, Relaxed) + 1;
    let took = now.saturating_sub(since);
    if took < EVERY_NS || SINCE.compare_exchange(since, now, Relaxed, Relaxed).is_err() {
        return;
    }
    FRAMES.store(0, Relaxed);
    let spent: [f64; PARTS] = std::array::from_fn(|at| ms(SPENT[at].swap(0, Relaxed), frames));
    let of = |part: Part| spent[part as usize];
    let drawn = crate::frame::drawn();
    let draws = drawn.saturating_sub(DRAWN.swap(drawn, Relaxed)) / frames;
    let policy = crate::pacing::policy();
    let sends = SENDS.swap(0, Relaxed);
    let (watched, slept) = pengvin_linux::wait::take_naps();
    tracing::info!(
        frames,
        frame_ms = ms(took, frames),
        draws,
        sim_ms = of(Part::Simulation),
        sim_work_ms = of(Part::SimulationWork),
        sim_waits_drawing_ms = of(Part::SimulationWaits),
        held_ms = of(Part::Held),
        drawing_ms = of(Part::Drawing),
        drawing_work_ms = of(Part::DrawingWork),
        presenting_ms = of(Part::Presenting),
        handover_ms = of(Part::Handover),
        card_wait_ms = of(Part::Card),
        played_ms = of(Part::Played),
        sender_played_ms = of(Part::PlayedBySender),
        sender_waited_ms = of(Part::PlayerAwaited),
        sends = sends / frames,
        sending_ms = of(Part::Sending),
        feeding_ms = of(Part::Feeding),
        a_send_late_ms = if sends == 0 { 0.0 } else { (of(Part::SentLate) * frames as f64 / sends as f64 * 100.0).round() / 100.0 },
        card_ms = f32::from_bits(CARD_MS.load(Relaxed)),
        workers_slept = slept / frames,
        workers_watched = watched / frames,
        sim_slow_core = slow_share(Side::Simulation),
        drawing_slow_core = slow_share(Side::Drawing),
        ahead = ?policy.ahead(),
        on_card = policy.frames_on_card(),
        players = crate::vk::tape::players(),
        send_cores = ?crate::topology::send_cores(),
        main_on_fast = crate::topology::main_on_fast(),
        quick_handoffs = pengvin_linux::wait::stays_awake(),
        cpu_priority = pengvin_linux::priority::is_on(),
        menu = policy.menu_open(),
        "title frame time: the last 5 s, a frame"
    );
    let [jobs_shared, pieces_helped] = pengvin_core::gpu::phase::take_shared(frames);
    tracing::info!(
        frames,
        jobs_shared,
        pieces_helped,
        flushed_mib = pengvin_core::gpu::phase::take_flushed(frames),
        phases = pengvin_core::gpu::phase::take(frames),
        "title frame phases: the last 5 s, a frame, as phase:draws:ms:runs"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_a_frame_counts_its_wall_time_and_no_stall() {
        let spent = || SPENT[Part::Held as usize].load(Relaxed);
        let before = spent();
        add(Part::Held, 2_000_000);
        add(Part::Held, LONGEST_NS);
        assert_eq!(spent() - before, 2_000_000, "a stall of a second is no part of a frame");
        assert_eq!(ms(5_000_000, 2), 2.5);
    }

    #[test]
    fn a_send_is_late_from_when_its_work_was_given_and_once() {
        let late = || SPENT[Part::SentLate as usize].load(Relaxed);
        let now = monotonic_ns();
        handed(700..=701, now - 5_000_000);
        let before = late();
        sent(701, now);
        let once = late() - before;
        assert!((5_000_000..LONGEST_NS).contains(&once), "{once}");
        sent(701, now);
        assert_eq!(late() - before, once, "told once");
    }

    #[test]
    fn a_side_that_never_began_ends_nothing() {
        BEGAN.set(None);
        ended(Side::Drawing);
        assert_eq!(BEGAN.get(), None);
    }
}
