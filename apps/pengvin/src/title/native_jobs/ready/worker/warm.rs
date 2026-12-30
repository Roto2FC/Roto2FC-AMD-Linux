//! Keeps what the title's jobs read over and over near the cores that run them.
//!
//! A job lasts some tens of microseconds and each kind of job runs a few hundred lines of code of its own. By the time a
//! kind comes round again, what the jobs in between read has pushed that code out of the core's second-level cache, often
//! out of the shared one too, and the core brings it back a line at a time. Three ways round it, each with its own bit:
//! - [`AT_START`]: a job asks for all the code its kind is known to miss before it runs.
//! - [`HELD`]: a thread on the slow cores keeps going over a list of lines, so that they stay in the shared cache.
//! - [`HELD_LIGHTLY`]: the same without keeping a copy in the slow cores' own cache.
//!
//! What the jobs read from the title's own state is learned while the title runs, see [`learn`]: [`LEARN`] samples it and
//! [`DATA`] asks for it when a job starts. Jobs that take one thing after another from a list say so at each of them,
//! see [`pieces`], and each thing has lines of its own.
//!
//! They only prefetch: nothing is read into a register or written, and an address that is gone is ignored.

mod learn;
mod pieces;

use super::super::Job;
use super::{BATCH_LINK, BATCH_RUN, family};
use std::arch::x86_64::{_MM_HINT_NTA, _MM_HINT_T1, _mm_prefetch, _rdtsc};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const AT_START: u32 = 8;
const HELD: u32 = 16;
const HELD_LIGHTLY: u32 = 32;
const DATA: u32 = 64;
const LEARN: u32 = 128;
/// Writes down what every job was given, in the folder of `PENGVIN_APRENDE_VUELCA`.
const WRITE_DOWN: u32 = 256;
const SLOTS: usize = 8192;
const MOST_KINDS: usize = 2048;
const MOST_LINES: usize = 1 << 20;
const KEEPERS: usize = 3;
/// How long the code of a kind is taken to stay in the core's cache, in ticks of the time stamp counter.
const STAYS: u64 = 250_000;

static MODE: AtomicU32 = AtomicU32::new(0);
static PIECE_MODE: AtomicU64 = AtomicU64::new(0);

fn set_mode(value: u32) -> u32 {
    let was = MODE.swap(value, Relaxed);
    PIECE_MODE.store(u64::from(value & (DATA | LEARN)), Relaxed);
    was
}

static STARTS: OnceLock<Starts> = OnceLock::new();
static FOLDER: OnceLock<PathBuf> = OnceLock::new();
static KEPT: Mutex<Option<Arc<Kept>>> = Mutex::new(None);
static CHANGED: AtomicU64 = AtomicU64::new(0);
static ROUNDS: AtomicU64 = AtomicU64::new(0);
static ASKED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static RAN: [Cell<u64>; 64] = const { [const { Cell::new(0) }; 64] };
    /// The kind of the job this thread is in, and what its misses are counted for: the kind, or the piece it is at.
    static KIND: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

struct Starts {
    /// Kind and its place in `lines`, by [`slot`] and then the next free one.
    kinds: Box<[(u32, u32, u32)]>,
    lines: Box<[u32]>,
}

struct Kept {
    period: Duration,
    /// How many threads go over the list, each over its part.
    shares: usize,
    lines: Box<[u64]>,
}

#[inline(always)]
fn slot(kind: u32) -> usize {
    (kind.wrapping_mul(0x9e37_79b1) >> 19) as usize % SLOTS
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl Starts {
    /// `COD1`, how many kinds and lines, each kind with its first line and its count, and the lines as offsets over 64.
    fn read(bytes: &[u8], text: usize) -> Option<Self> {
        let mut all = words(bytes);
        let (mark, count, total) = (all.next()?, all.next()? as usize, all.next()? as usize);
        if mark != u32::from_le_bytes(*b"COD1") || count > MOST_KINDS || total > MOST_LINES || bytes.len() != 12 + count * 12 + total * 4 {
            return None;
        }
        let mut kinds = vec![(0, 0, 0); SLOTS].into_boxed_slice();
        for _ in 0..count {
            let (kind, from, len) = (all.next()?, all.next()?, all.next()?);
            if kind == 0 || (from as usize).checked_add(len as usize)? > total {
                return None;
            }
            let mut at = slot(kind);
            while kinds[at].0 != 0 {
                at = (at + 1) % SLOTS;
            }
            kinds[at] = (kind, from, len);
        }
        let lines: Box<[u32]> = all.collect();
        (lines.iter().all(|&line| (line as usize) << 6 < text)).then_some(Self { kinds, lines })
    }

    #[inline(always)]
    fn of(&self, kind: u32) -> &[u32] {
        let mut at = slot(kind);
        loop {
            let (found, from, len) = self.kinds[at];
            if found == kind {
                return &self.lines[from as usize..(from + len) as usize];
            }
            if found == 0 {
                return &[];
            }
            at = (at + 1) % SLOTS;
        }
    }
}

impl Kept {
    /// `CAL1`, how many lines, the time between rounds in microseconds, how many threads, and the addresses.
    fn read(bytes: &[u8]) -> Option<Self> {
        let mut head = words(bytes.get(..16)?);
        let (mark, count, period, shares) = (head.next()?, head.next()? as usize, head.next()?, head.next()? as usize);
        if mark != u32::from_le_bytes(*b"CAL1") || count > MOST_LINES || bytes.len() != 16 + count * 8 {
            return None;
        }
        let lines = bytes[16..].chunks_exact(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
        Some(Self { period: Duration::from_micros(period.clamp(50, 100_000).into()), shares: shares.clamp(1, KEEPERS), lines })
    }
}

/// Asks for what `job` is about to need, just before it runs. What it returns is for [`after`].
#[inline(always)]
pub(super) unsafe fn before(job: *mut Job, base: usize) -> (u32, u32) {
    let mode = MODE.load(Relaxed);
    if mode & (AT_START | DATA | LEARN) == 0 { (0, 0) } else { unsafe { ask(job, base, mode) } }
}

/// A job of `kind` is about to work on what `key` stands for.
pub(in crate::title::native_jobs) extern "win64" fn piece(kind: u32, key: u64) {
    let mode = MODE.load(Relaxed);
    // Some of the functions also run for jobs of other kinds.
    if mode & (DATA | LEARN) == 0 || KIND.get().0 != kind {
        return;
    }
    let id = piece_id(kind, key);
    let held = if mode & DATA != 0 { learn::LISTS.snapshot(id) } else { None };
    let data = held.as_ref().and_then(|lists| lists.lines(id));
    if mode & LEARN != 0 {
        KIND.set((kind, id));
        learn::note(id, true, data.map(|(_, _, turn)| turn));
    }
    ask_for(data);
}

/// A number for the piece that is not the place of any function.
fn piece_id(kind: u32, key: u64) -> u32 {
    let x = key ^ (u64::from(kind) << 32);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (x ^ (x >> 31)) as u32 | 0x8000_0000
}

#[inline(always)]
fn ask_for(data: Option<(&[u32], &[u32], u32)>) {
    if let Some((first, rest, _)) = data {
        for &line in first.iter().chain(rest) {
            unsafe { _mm_prefetch::<_MM_HINT_T1>(((line as usize) << 6) as *const i8) };
        }
    }
}

/// The job is over and the one it was in, if any, goes on.
#[inline(always)]
pub(super) fn after(outer: (u32, u32)) {
    let mode = MODE.load(Relaxed);
    if mode & (AT_START | DATA | LEARN) != 0 {
        KIND.set(outer);
    }
    if mode & LEARN != 0 {
        learn::note(outer.1, false, Some(learn::RESUME));
    }
}

/// What a job of the title's own launchers was launched with: the words its function gets a pointer to.
unsafe fn given(job: *mut Job, base: usize) -> *const u64 {
    unsafe {
        let (field, skips) = match (*job).run.wrapping_sub(base) {
            0x256_fa70 => (0x18, 0x20),
            0x257_0310 | 0x257_05c0 => (0x18, 0),
            0x489_6390 => (0x58, 0),
            _ => return std::ptr::null(),
        };
        let group = job.cast::<u8>().add(field).cast::<*const u8>().read();
        if field == 0x58 { group.cast() } else { group.add(skips + group.add(skips).align_offset(16)).cast() }
    }
}

#[inline(never)]
unsafe fn ask(job: *mut Job, base: usize, mode: u32) -> (u32, u32) {
    let mut kind = unsafe { family(job, base) };
    if kind == BATCH_RUN {
        // The job calls the function at the head of the batch it belongs to.
        kind = unsafe { job.byte_add(BATCH_LINK).cast::<*const usize>().read().read() }.wrapping_sub(base);
    }
    let kind = u32::try_from(kind).unwrap_or(0);
    let outer = KIND.replace((kind, kind));
    // What the last job of the kind read is still here if it was a moment ago.
    let now = unsafe { _rdtsc() };
    let cold = now.wrapping_sub(RAN.with(|ran| ran[slot(kind) % 64].replace(now))) >= STAYS;
    let held = if mode & DATA != 0 { learn::LISTS.snapshot(kind) } else { None };
    let data = held.as_ref().and_then(|lists| lists.lines(kind));
    if mode & LEARN != 0 {
        learn::note(kind, cold, data.map(|(_, _, turn)| turn));
        if mode & WRITE_DOWN != 0
            && let Some(folder) = FOLDER.get()
        {
            unsafe { learn::write_down(folder, kind, job.cast(), given(job, base)) };
        }
    }
    if !cold {
        return outer;
    }
    if mode & AT_START != 0
        && let Some(starts) = STARTS.get()
    {
        for &line in starts.of(kind) {
            unsafe { _mm_prefetch::<_MM_HINT_T1>((base + ((line as usize) << 6)) as *const i8) };
        }
    }
    ask_for(data);
    outer
}

impl Kept {
    fn share(&self, which: usize) -> &[u64] {
        let at = |i: usize| self.lines.len() * i.min(self.shares) / self.shares;
        &self.lines[at(which)..at(which + 1)]
    }
}

fn hold(lines: &[u64], lightly: bool) {
    if lightly {
        for &line in lines {
            unsafe { _mm_prefetch::<_MM_HINT_NTA>(line as *const i8) };
        }
    } else {
        for &line in lines {
            unsafe { _mm_prefetch::<_MM_HINT_T1>(line as *const i8) };
        }
    }
    ROUNDS.fetch_add(1, Relaxed);
    ASKED.fetch_add(lines.len() as u64, Relaxed);
}

fn keeper(which: usize) {
    pengvin_gpu::topology::pin_background_worker();
    let (_, nice) = pengvin_linux::thread::raise_current(-5);
    let slack = pengvin_linux::thread::set_timer_slack_ns(1_000);
    tracing::info!(nice, ?slack, "warm lines: the keeper is on the slow cores");
    let (mut seen, mut kept) = (0, None);
    loop {
        let mode = MODE.load(Relaxed);
        let changed = CHANGED.load(Relaxed);
        if changed != seen {
            seen = changed;
            kept = KEPT.lock().unwrap_or_else(|e| e.into_inner()).clone();
        }
        let Some(kept) = kept.as_deref().filter(|kept| mode & (HELD | HELD_LIGHTLY) != 0 && which < kept.shares) else {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        let began = Instant::now();
        hold(kept.share(which), mode & HELD == 0);
        if let Some(rest) = kept.period.checked_sub(began.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}

/// Reads the mode and the list of lines whenever their files change.
fn read_factors(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn watch(mode: Option<PathBuf>, list: Option<PathBuf>, factors: Option<PathBuf>) {
    use pengvin_linux::wait::factors;
    pengvin_gpu::topology::pin_background_worker();
    let mut read_at: Option<SystemTime> = None;
    let mut last = (ROUNDS.load(Relaxed), ASKED.load(Relaxed), Instant::now());
    loop {
        if let Some(value) = factors.as_deref().and_then(read_factors)
            && factors::mask() != Some(value)
        {
            let previous = factors::mask();
            factors::publish(value);
            let slices = factors::SHORT | factors::QUARTER;
            if previous.map(|old| old & slices) != Some(value & slices) {
                pengvin_gpu::topology::refresh_sim_slice();
            }
            crate::stream_pager::factor_flush(value & factors::FLUSH != 0);
            tracing::info!(value, "simulation factors");
        }
        if let Some(value) = mode.as_ref().and_then(|path| std::fs::read_to_string(path).ok())
            && let Ok(value) = value.trim().parse::<u32>()
        {
            let was = set_mode(value);
            if was != value {
                let now = (ROUNDS.load(Relaxed), ASKED.load(Relaxed), Instant::now());
                let ms = (now.2 - last.2).as_millis().max(1) as u64;
                tracing::info!(was, value, rounds = now.0 - last.0, lines_ms = (now.1 - last.1) / ms, "warm lines: mode");
                last = now;
            }
        }
        if let Some(path) = &list
            && let Ok(at) = std::fs::metadata(path).and_then(|m| m.modified())
            && read_at != Some(at)
        {
            read_at = Some(at);
            let new = std::fs::read(path).ok().and_then(|bytes| Kept::read(&bytes));
            tracing::info!(lines = new.as_ref().map(|k| k.lines.len()), period = ?new.as_ref().map(|k| k.period), "warm lines: list");
            *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = new.map(Arc::new);
            CHANGED.fetch_add(1, Relaxed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(in crate::title::native_jobs) fn pieces_enabled() -> bool {
    std::env::var("PENGVIN_PIEZAS").is_ok_and(|value| value.trim() == "1") && is_x86_feature_detected!("avx")
}

pub(super) fn init(base: usize, text: usize) {
    let pieces = pieces_enabled();
    if pieces {
        pieces::install(base);
        set_mode(DATA | LEARN);
    }
    let path = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let (starts, list) = (path("PENGVIN_CODIGO"), path("PENGVIN_CALIENTE"));
    let learns = pieces || std::env::var("PENGVIN_APRENDE").is_ok_and(|value| value.trim() == "1");
    let factors = path("PENGVIN_FACTORES");
    if starts.is_none() && list.is_none() && !learns && factors.is_none() {
        return;
    }
    if let Some(value) = std::env::var("PENGVIN_COPIAS").ok().and_then(|value| value.trim().parse().ok()) {
        set_mode(value);
    }
    if let Some(path) = &starts {
        match std::fs::read(path).ok().and_then(|bytes| Starts::read(&bytes, text)) {
            Some(read) => {
                tracing::info!(kinds = read.kinds.iter().filter(|k| k.0 != 0).count(), lines = read.lines.len(), "warm lines: code by kind of job");
                let _ = STARTS.set(read);
            }
            None => tracing::warn!(?path, "warm lines: the code by kind of job could not be read"),
        }
    }
    let live = path("PENGVIN_COPIAS_VIVO");
    let keeps = list.is_some();
    let spawn = |name: &str, body: Box<dyn FnOnce() + Send>| {
        if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(body) {
            tracing::warn!(%error, name, "warm lines: no thread");
        }
    };
    spawn("title warm mode", Box::new(move || watch(live, list, factors)));
    if learns {
        let folder = path("PENGVIN_APRENDE_VUELCA");
        if let Some(folder) = &folder {
            let _ = FOLDER.set(folder.clone());
        }
        spawn("title warm learn", Box::new(move || learn::run(|| MODE.load(Relaxed) & LEARN != 0, folder)));
    }
    if keeps {
        for which in 0..KEEPERS {
            spawn(&format!("title warm {which}"), Box::new(move || keeper(which)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(kinds: &[(u32, &[u32])]) -> Vec<u8> {
        let total: usize = kinds.iter().map(|(_, lines)| lines.len()).sum();
        let mut out = Vec::from(*b"COD1");
        out.extend((kinds.len() as u32).to_le_bytes());
        out.extend((total as u32).to_le_bytes());
        let mut from = 0u32;
        for (kind, lines) in kinds {
            for word in [*kind, from, lines.len() as u32] {
                out.extend(word.to_le_bytes());
            }
            from += lines.len() as u32;
        }
        for (_, lines) in kinds {
            for line in *lines {
                out.extend(line.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn finds_each_kind_and_nothing_else() {
        let many: Vec<(u32, Vec<u32>)> = (1..1500u32).map(|i| (i * 16, vec![i, i + 1])).collect();
        let kinds: Vec<(u32, &[u32])> = many.iter().map(|(kind, lines)| (*kind, &lines[..])).collect();
        let starts = Starts::read(&file(&kinds), 1 << 20).unwrap();
        for (kind, lines) in &many {
            assert_eq!(starts.of(*kind), &lines[..]);
        }
        assert!(starts.of(8).is_empty());
    }

    #[test]
    fn refuses_what_does_not_fit() {
        let good = file(&[(16, &[1, 2, 3])]);
        assert!(Starts::read(&good, 4 << 6).is_some());
        assert!(Starts::read(&good, 3 << 6).is_none());
        assert!(Starts::read(&good[..good.len() - 1], 4 << 6).is_none());
        assert!(Starts::read(b"COD2", 1 << 20).is_none());
        assert!(Kept::read(b"CAL1").is_none());
    }

    #[test]
    fn shares_cover_every_line_once() {
        for (count, shares) in [(0usize, 1u32), (1, 3), (7, 2), (10, 3), (9, 9)] {
            let mut bytes = Vec::from(*b"CAL1");
            for word in [count as u32, 400, shares, ] {
                bytes.extend(word.to_le_bytes());
            }
            for line in 0..count as u64 {
                bytes.extend((line * 64).to_le_bytes());
            }
            let kept = Kept::read(&bytes).unwrap();
            let all: Vec<u64> = (0..KEEPERS).filter(|&i| i < kept.shares).flat_map(|i| kept.share(i).to_vec()).collect();
            assert_eq!(all, kept.lines.to_vec());
        }
    }
}

#[test]
fn decimal_factors() {
    let path = std::env::temp_dir().join(format!("factors-{}", std::process::id()));
    for (input, expected) in [(" 0\n", Some(0)), ("18446744073709551615", Some(u64::MAX)), ("", None), ("0x10", None), ("-1", None)] {
        std::fs::write(&path, input).unwrap();
        assert_eq!(read_factors(&path), expected);
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(read_factors(&path), None);
}
