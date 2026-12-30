//! What the card waited for between sends, said in the log every few seconds while the title plays.
//!
//! The benchmark's rounds already read [`idle`]; this reads the same trace in a plain run, over a window of
//! [`FRAMES`] frames, as milliseconds per frame.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use pengvin_probe::Mutex;

use crate::vk::sent::idle;

pengvin_core::switch!(IDLE_LOG = "dev.gpu.idle_log", Never, Live, "Says in the log, every few seconds, what the card waited for each time it had nothing to do. Needs dev.gpu.idle_causes.", tool);

const EVERY: Duration = Duration::from_secs(2);
const FRAMES: u64 = 60;
/// How many frames after the window its last sends have left the card by.
const DRAIN: u64 = 6;

enum Step {
    Resting(Instant),
    Watching(u64),
    Draining { frames: u64, until: u64 },
}

/// What a sending thread does before the driver is called, in order.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum Part {
    Before,
    Pending,
    Tables,
    Beside,
    Lock,
    Images,
    Compactions,
    Begin,
    Blocks,
    Zeros,
    Streamed,
    Retiles,
    Compacts,
    Commits,
    Urgent,
    Promoted,
    End,
    Hold,
    Rest,
    Driver,
}

const PARTS: [&str; 20] = [
    "before", "pending", "tables", "beside", "lock", "images", "compactions", "begin", "blocks", "zeros", "streamed", "retiles",
    "compacts", "commits", "urgent", "promoted", "end", "hold", "rest", "driver",
];

static SPENT: [AtomicU64; PARTS.len()] = [const { AtomicU64::new(0) }; PARTS.len()];
static MOST: [AtomicU64; PARTS.len()] = [const { AtomicU64::new(0) }; PARTS.len()];

thread_local! {
    static SINCE: Cell<u64> = const { Cell::new(0) };
}

/// A send begins on this thread.
#[inline]
pub(super) fn begin() {
    SINCE.set(if idle::on() { crate::frame::monotonic_ns() } else { 0 });
}

/// The time since the last lap on this thread was `part`'s.
#[inline]
pub(super) fn lap(part: Part) {
    if !idle::on() {
        SINCE.set(0);
        return;
    }
    let now = crate::frame::monotonic_ns();
    let was = SINCE.replace(now);
    if was != 0 {
        SPENT[part as usize].fetch_add(now - was, Relaxed);
        MOST[part as usize].fetch_max(now - was, Relaxed);
        idle::stepped(part as usize, was, now);
    }
}

/// Called once per frame the title presents.
pub fn tick() {
    static STEP: Mutex<Option<Step>> = Mutex::new(None);
    if !IDLE_LOG.on() {
        return;
    }
    let Ok(mut step) = STEP.try_lock() else { return };
    let now = crate::frame::current();
    let next = match step.take() {
        None => Step::Resting(Instant::now()),
        Some(Step::Resting(since)) if since.elapsed() >= EVERY => {
            if idle::start() { Step::Watching(now) } else { Step::Resting(Instant::now()) }
        }
        Some(Step::Watching(from)) if now >= from + FRAMES => {
            idle::stop();
            Step::Draining { frames: now - from, until: now + DRAIN }
        }
        Some(Step::Draining { frames, until }) if now >= until => {
            if let Some(taken) = idle::take() {
                say(frames, &taken);
            }
            Step::Resting(Instant::now())
        }
        Some(same) => same,
    };
    *step = Some(next);
}

fn say(frames: u64, taken: &idle::Taken) {
    let mut parts: Vec<(&str, u64, u64)> =
        PARTS.iter().enumerate().map(|(at, &name)| (name, SPENT[at].swap(0, Relaxed), MOST[at].swap(0, Relaxed))).collect();
    parts.sort_unstable_by_key(|&(_, ns, _)| std::cmp::Reverse(ns));
    let parts = parts
        .into_iter()
        .filter(|&(_, ns, _)| ns != 0)
        .map(|(name, ns, most)| format!("{name}={:.3}^{:.2}", ns as f64 / 1e6 / frames as f64, most as f64 / 1e6))
        .collect::<Vec<_>>()
        .join(" ");
    let per = |ns: u64| format!("{:.3}", ns as f64 / 1e6 / frames as f64);
    let each = |all: &[u64]| all.iter().map(|&ns| per(ns)).collect::<Vec<_>>().join("/");
    let named = |all: &[u64]| {
        let mut all: Vec<_> = PARTS.iter().zip(all).filter(|&(_, &ns)| ns != 0).collect();
        all.sort_unstable_by_key(|&(_, &ns)| std::cmp::Reverse(ns));
        all.into_iter().map(|(name, &ns)| format!("{name}={}", per(ns))).collect::<Vec<_>>().join(" ")
    };
    let mut before: Vec<_> = taken.before.iter().collect();
    before.sort_unstable_by_key(|(_, (_, ns))| std::cmp::Reverse(*ns));
    let before = before
        .into_iter()
        .take(8)
        .map(|(kind, (count, ns))| format!("{}={}x{:.1}", kind.replace(' ', "_"), per(*ns), f64::from(*count) / frames as f64))
        .collect::<Vec<_>>()
        .join(" ");
    let worst = taken
        .worst
        .iter()
        .take(3)
        .map(|gap| {
            let most = gap.causes.iter().enumerate().max_by_key(|&(_, ns)| ns).map_or(0, |(at, _)| at);
            format!("{:.2}ms:{}:{}", gap.ns as f64 / 1e6, gap.next.replace(' ', "_"), most)
        })
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(
        frames,
        sends = taken.sends,
        missed = taken.missed,
        gaps = taken.gaps,
        span = per(taken.span_ns),
        busy = per(taken.busy_ns),
        compute = per(taken.compute_ns),
        both = per(taken.both_ns),
        causes = each(&taken.causes),
        held = each(&taken.held),
        during = each(&taken.during),
        last = format!("{}:{}", taken.last.0, each(&taken.last.1)),
        last_parts = named(&taken.last.2),
        gap_parts = named(&taken.steps),
        gated = per(taken.gated_ns),
        after_wait = per(taken.after_wait_ns),
        before,
        worst,
        parts,
        "idle log: ms a frame the card had nothing to do, by cause (title/our queue/preparing/driver/card), what was being done, and the send it waited for"
    );
}
