use std::cell::Cell;
use std::fmt::Write;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// The title numbers its phases up to 82.
const PHASES: usize = 96;

/// What a phase took on every thread that ran it.
struct Tally {
    runs: AtomicU64,
    draws: AtomicU64,
    ns: AtomicU64,
}

static TALLIES: [Tally; PHASES] =
    [const { Tally { runs: AtomicU64::new(0), draws: AtomicU64::new(0), ns: AtomicU64::new(0) } }; PHASES];

thread_local! {
    static CURRENT: Cell<Option<u32>> = const { Cell::new(None) };
    /// The draws this thread recorded.
    static DRAWS: Cell<u64> = const { Cell::new(0) };
}

/// The calling thread records a draw.
#[inline]
pub fn drew() {
    DRAWS.set(DRAWS.get() + 1);
}

/// Runs the title's phase `id` on the calling thread, its draws and its time counted.
pub fn counted<R>(id: u32, run: impl FnOnce() -> R) -> R {
    let Some(tally) = TALLIES.get(id as usize) else {
        return run();
    };
    let (began, drawn) = (Instant::now(), DRAWS.get());
    let result = run();
    tally.ns.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    tally.draws.fetch_add(DRAWS.get() - drawn, Relaxed);
    tally.runs.fetch_add(1, Relaxed);
    result
}

/// The phases since the last call that drew or took time, a frame of `frames`: `id:draws:ms:runs`.
pub fn take(frames: u64) -> String {
    let mut told = String::new();
    for (id, tally) in TALLIES.iter().enumerate() {
        let [draws, ns, runs] = [&tally.draws, &tally.ns, &tally.runs].map(|n| n.swap(0, Relaxed) as f64 / frames.max(1) as f64);
        if draws >= 0.5 || ns >= 10_000.0 {
            let space = if told.is_empty() { "" } else { " " };
            let _ = write!(told, "{space}{id}:{draws:.0}:{:.2}:{runs:.1}", ns / 1e6);
        }
    }
    told
}

/// Jobs of the title's that the worker running them shared out among those at rest, and the pieces those ran of them.
static SHARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub fn shared_out() {
    SHARED[0].fetch_add(1, Relaxed);
}

pub fn helped(pieces: u32) {
    SHARED[1].fetch_add(pieces.into(), Relaxed);
}

/// The jobs shared out since the last call and the pieces others ran of them, a frame of `frames`.
pub fn take_shared(frames: u64) -> [f64; 2] {
    SHARED.each_ref().map(|n| (n.swap(0, Relaxed) as f64 / frames.max(1) as f64 * 10.0).round() / 10.0)
}

/// The bytes the title asked to have written from the processor's cache to memory, as its threads told them.
static FLUSHED: AtomicU64 = AtomicU64::new(0);
/// A thread tells its own once they are this many: all of the title's workers ask, many times a frame, and a count they
/// all wrote to would cost about what it measures.
const TOLD_AT: u64 = 256 << 10;

thread_local! {
    static UNTOLD: Cell<u64> = const { Cell::new(0) };
}

pub fn flushed(bytes: u64) {
    let untold = UNTOLD.get() + bytes;
    if untold < TOLD_AT {
        UNTOLD.set(untold);
        return;
    }
    UNTOLD.set(0);
    FLUSHED.fetch_add(untold, Relaxed);
}

/// The MiB asked for since the last call, a frame of `frames`.
pub fn take_flushed(frames: u64) -> f64 {
    let mib = FLUSHED.swap(0, Relaxed) as f64 / f64::from(1 << 20) / frames.max(1) as f64;
    (mib * 100.0).round() / 100.0
}

/// Restores the thread's previous active render phase on drop.
#[must_use = "the active render phase is restored when this guard drops"]
pub struct Scope {
    previous: Option<u32>,
    _not_send: PhantomData<*const ()>,
}

impl Scope {
    pub fn enter(id: u32) -> Self {
        let previous = CURRENT.replace(Some(id));
        Self {
            previous,
            _not_send: PhantomData,
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.set(self.previous);
    }
}

pub fn current() -> Option<u32> {
    CURRENT.get()
}

pub fn lookup(names: &'static [(u32, &'static str)], id: u32) -> Option<&'static str> {
    names
        .binary_search_by_key(&id, |&(phase_id, _)| phase_id)
        .ok()
        .map(|idx| names[idx].1)
}
