//! Finds out which lines of the title's memory each kind of job has to wait for, so that the next job of the kind can
//! ask for all of them when it starts instead of waiting for them one after another.
//!
//! The title goes over the same few tens of megabytes of its own state frame after frame, more than the caches hold next
//! to everything else, so the same kinds of job miss the same lines every time they run. The processor samples the
//! addresses of the loads that came from memory, each worker notes when it starts and ends a job, and this thread puts
//! both together: how often a line was missed for every time the kind ran. Only this process is sampled, and only its
//! own code, which needs no privilege.
//!
//! A line that was asked for in time is no longer missed. So that the lists do not forget what they are good for, the
//! lines take turns not to be asked for a moment, and what a listed line is worth is only judged by the runs then.

#[path = "ahead.rs"]
mod ahead;

use std::arch::x86_64::_rdtsc;
use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ptr;
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::{Duration, Instant};

const LANES: usize = 24;
const LOG: usize = 8192;
const SLOTS: usize = 1 << 19;
const MOST_KINDS: usize = 1 << 18;
/// Bits that tell most of the kinds without a list from the rest without a look at the large table.
const MARKS: usize = 1 << 20;
/// Pages of samples for each worker, besides the first one.
const PAGES: usize = 32;
const PAGE: usize = 4096;
/// One sample every so many loads from memory.
const EVERY: u64 = 13;
/// Fewer lines than this are not worth looking them up.
const LEAST: usize = 3;
/// Lines up to this many per kind, those missed most often.
const MOST: usize = 8000;
/// What it costs to ask for a line, as a part of what it costs to wait for it: under the load of the game 9 ns of
/// 100, and as much again for the room it takes. A line is worth asking for if the kind misses it more often.
const OFTEN: f32 = 0.18;
/// One that is asked for already stays until it is clear that it is not worth it.
const STILL: f32 = 0.1;
/// What is left of the earlier counts when a new round is added.
const KEEPS: f32 = 0.85;
/// How long a round is, and how long each of the turns in which one part of the lines is not asked for.
const ROUND: Duration = Duration::from_millis(1500);
const TURN: Duration = Duration::from_millis(250);
const TURNS: usize = 16;
const BEGINS: u64 = 1 << 32;
/// Where the turn in which the lines of the job were asked for is written, one more than it.
const TURN_AT: u32 = 33;

// A return resumes the outer job without a new notice or a sampled turn.
pub(super) const RESUME: u32 = 30;
const TIME_AT: u32 = TURN_AT + 5;
const MASK: u64 = (1 << (64 - TIME_AT)) - 1;

fn pack(kind: u32, begins: bool, turn: Option<u32>, ticks: u64) -> u64 {
    let turn = turn.map_or(0, |turn| u64::from(turn + 1));
    u64::from(kind) | (u64::from(begins) << 32) | (turn << TURN_AT) | ((ticks >> 8) << TIME_AT)
}

fn ticks(word: u64, now: u64) -> u64 {
    let now = now >> 8;
    now.wrapping_sub(now.wrapping_sub(word >> TIME_AT) & MASK) << 8
}

struct Lane {
    tid: AtomicI32,
    at: AtomicU64,
    log: [AtomicU64; LOG],
}

static LANE: [Lane; LANES] = [const {
    Lane { tid: AtomicI32::new(0), at: AtomicU64::new(0), log: [const { AtomicU64::new(0) }; LOG] }
}; LANES];
static TAKEN: AtomicUsize = AtomicUsize::new(0);
static NOW: AtomicU32 = AtomicU32::new(0);
// The assembly probe only reads the permanent bitmap. A stale bit can cost
// a lookup or miss a hint, but never gives it a pointer into a retired list.
#[repr(C)]
pub(super) struct Published {
    marks: [AtomicU64; MARKS / 64],
    current: RwLock<Option<Arc<Lists>>>,
}

pub(super) static LISTS: Published = Published::new();

impl Published {
    const fn new() -> Self {
        Self { marks: [const { AtomicU64::new(0) }; MARKS / 64], current: RwLock::new(None) }
    }

    pub(super) fn publish(&self, lists: Lists) {
        let lists = Arc::new(lists);
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&lists));
        for (word, &bits) in self.marks.iter().zip(lists.marks.iter()) {
            word.store(bits, Relaxed);
        }
    }

    #[inline(always)]
    pub(super) fn snapshot(&self, kind: u32) -> Option<Arc<Lists>> {
        let (word, bit) = mark(kind);
        if self.marks[word].load(Relaxed) & bit == 0 {
            return None;
        }
        self.current.try_read().ok()?.clone()
    }
}

thread_local! {
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The part a line belongs to. The lines of a page go together, because asking for neighbours in a row takes half as
/// long as asking for lines of different pages.
#[inline(always)]
fn part(line: u32) -> usize {
    (line >> 6).wrapping_mul(0x9e37_79b1) as usize >> 28
}

/// Notes that this thread is in a job of `kind` from now on, one that starts now if `begins`, and the turn in which its
/// lines were asked for.
#[inline]
pub(super) fn note(kind: u32, begins: bool, turn: Option<u32>) {
    let mut mine = MINE.get();
    if mine == usize::MAX {
        mine = TAKEN.fetch_add(1, AcqRel);
        MINE.set(mine);
        if let Some(lane) = LANE.get(mine) {
            lane.tid.store(unsafe { libc::syscall(libc::SYS_gettid) } as i32, Release);
        }
    }
    let Some(lane) = LANE.get(mine) else { return };
    let at = lane.at.load(Relaxed);
    let entry = &lane.log[at as usize % LOG];
    entry.store(pack(kind, begins, turn, unsafe { _rdtsc() }), Relaxed);
    lane.at.store(at + 1, Release);
}

/// Where a worker writes down what each job it starts was given, to work out what tells two jobs of a kind apart.
struct Sheet {
    words: *mut u64,
    at: usize,
}

const ENTRY: usize = 20;
const ENTRIES: usize = 400_000;

thread_local! {
    static SHEET: Cell<Sheet> = const { Cell::new(Sheet { words: ptr::null_mut(), at: 0 }) };
}

impl Default for Sheet {
    fn default() -> Self {
        Self { words: ptr::null_mut(), at: ENTRIES }
    }
}

impl Sheet {
    fn open(folder: &std::path::Path, lane: usize) -> Option<*mut u64> {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(folder.join(format!("jobs-{lane}.bin"))).ok()?;
        file.set_len((ENTRIES * ENTRY * 8) as u64).ok()?;
        let at = unsafe { libc::mmap(ptr::null_mut(), ENTRIES * ENTRY * 8, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        (at != libc::MAP_FAILED).then_some(at.cast())
    }
}

/// Writes down the job: when, its kind, ten words of the job and eight of what it was launched with, if it has any.
#[inline(never)]
pub(super) unsafe fn write_down(folder: &std::path::Path, kind: u32, job: *const u64, given: *const u64) {
    let mut sheet = SHEET.take();
    let mine = MINE.get();
    if sheet.words.is_null() && sheet.at == 0 && mine < LANES {
        sheet.words = Sheet::open(folder, mine).unwrap_or(ptr::null_mut());
    }
    if !sheet.words.is_null() && sheet.at < ENTRIES {
        unsafe {
            let entry = sheet.words.add(sheet.at * ENTRY);
            entry.write(_rdtsc());
            entry.add(1).write(kind.into());
            ptr::copy_nonoverlapping(job, entry.add(2), 10);
            if given.is_null() {
                ptr::write_bytes(entry.add(12), 0, 8);
            } else {
                ptr::copy_nonoverlapping(given, entry.add(12), 8);
            }
        }
        sheet.at += 1;
    }
    SHEET.set(sheet);
}

pub(super) struct Lists {
    marks: Box<[u64; MARKS / 64]>,
    kinds: Box<[(u32, u32)]>,
    /// For each kind, where each part ends and then the lines, part by part.
    lines: Vec<u32>,
}

#[inline(always)]
fn mixed(kind: u32, bits: u32) -> usize {
    (kind.wrapping_mul(0x9e37_79b1) >> (32 - bits)) as usize
}

#[inline(always)]
fn slot(kind: u32) -> usize {
    mixed(kind, SLOTS.ilog2())
}

#[inline(always)]
fn mark(kind: u32) -> (usize, u64) {
    let bit = mixed(kind, MARKS.ilog2());
    (bit / 64, 1 << (bit % 64))
}

/// The kinds are numbers without any pattern worth hiding.
#[derive(Default)]
struct Plain(u64);

impl Hasher for Plain {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("only u32 is hashed")
    }

    fn write_u32(&mut self, kind: u32) {
        self.0 = u64::from(kind).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl Lists {
    pub(super) fn new() -> Self {
        Self { marks: vec![0; MARKS / 64].into_boxed_slice().try_into().unwrap(), kinds: vec![(0, 0); SLOTS].into_boxed_slice(), lines: Vec::new() }
    }

    pub(super) fn add(&mut self, kind: u32, lines: &mut [u32]) {
        lines.sort_unstable_by_key(|&line| (part(line), line));
        let from = self.lines.len() as u32;
        self.lines.extend((0..TURNS).map(|one| lines.partition_point(|&line| part(line) <= one) as u32));
        self.lines.extend_from_slice(lines);
        let mut at = slot(kind);
        while self.kinds[at].0 != 0 {
            at = (at + 1) % SLOTS;
        }
        self.kinds[at] = (kind, from);
        let (word, bit) = mark(kind);
        self.marks[word] |= bit;
    }

    #[inline(always)]
    pub(super) fn lines(&self, kind: u32) -> Option<(&[u32], &[u32], u32)> {
        let turn = NOW.load(Relaxed);
        let (before, after) = self.but(kind, turn as usize)?;
        Some((before, after, turn))
    }

    /// The lines of `kind` but for those of one part.
    #[inline(always)]
    fn but(&self, kind: u32, one: usize) -> Option<(&[u32], &[u32])> {
        let (word, bit) = mark(kind);
        if self.marks[word] & bit == 0 {
            return None;
        }
        let mut at = slot(kind);
        loop {
            let (found, from) = self.kinds[at];
            if found == kind && kind != 0 {
                let (ends, lines) = self.lines[from as usize..].split_at(TURNS);
                let begin = if one == 0 { 0 } else { ends[one - 1] };
                return Some((&lines[..begin as usize], &lines[ends[one] as usize..ends[TURNS - 1] as usize]));
            }
            if found == 0 {
                return None;
            }
            at = (at + 1) % SLOTS;
        }
    }
}

/// What has been seen so far.
#[derive(Default)]
struct Table {
    /// Lists by job are off: only the reader that runs ahead of the frame learns.
    idle: bool,
    places: HashMap<u32, u32, BuildHasherDefault<Plain>>,
    kinds: Vec<Kind>,
    /// The samples of this round: place of the kind, line, and whether it would not have been missed if listed.
    round: Vec<(u64, f32)>,
    seen: Vec<Seen>,
    seconds: f32,
}

#[derive(Default)]
struct Kind {
    owner: u32,
    notices: u32,
    rate_count: f32,
    kind: u32,
    runs: f32,
    new_runs: u32,
    /// Of the new runs, those without any help and those in the turn of each part.
    bare: u32,
    turns: [u32; TURNS],
}

/// A line that a kind missed: how many samples there were of it in how many runs in which it was not asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    key: u64,
    count: f32,
    runs: f32,
    listed: bool,
}

impl Seen {
    /// How often the kind misses the line.
    fn often(&self) -> f32 {
        self.count * EVERY as f32 / self.runs.max(1.0)
    }
}

/// Which kind a job is, and the turn in which its lines were asked for.
type Place = Option<(u32, Option<u8>)>;

#[derive(Debug, Default, PartialEq)]
struct Told {
    samples: usize,
    kinds: usize,
    lines: usize,
    /// Of the misses there would be without help, how many are on lines that are asked for, in percent.
    covered: f32,
    /// Of the lines asked for, how many would have been missed, in percent.
    useful: f32,
}

impl Table {
    fn place(&mut self, kind: u32) -> Option<u32> {
        if self.idle {
            return None;
        }
        if let Some(&place) = self.places.get(&kind) {
            return Some(place);
        }
        if kind == 0 || self.kinds.len() == MOST_KINDS {
            return None;
        }
        let place = self.kinds.len() as u32;
        self.kinds.push(Kind { kind, owner: if kind < 0x8000_0000 { kind } else { 0 }, ..Kind::default() });
        self.places.insert(kind, place);
        Some(place)
    }

    fn ran(&mut self, place: Place) {
        if self.idle {
            return;
        }
        if let Some((place, turn)) = place {
            let kind = &mut self.kinds[place as usize];
            kind.new_runs += 1;
            *turn.map_or(&mut kind.bare, |turn| &mut kind.turns[usize::from(turn)]) += 1;
        }
    }

    #[cfg(test)]
    fn missed(&mut self, place: Place, address: u64) {
        self.weighted(place, address, 1.0);
    }

    fn weighted(&mut self, place: Place, address: u64, weight: f32) {
        if self.idle {
            return;
        }
        if let (Some((place, turn)), Ok(line)) = (place, u32::try_from(address >> 6))
            && address >= 0x1_0000
        {
            let asked = turn.is_some_and(|turn| usize::from(turn) != part(line));
            self.round.push((u64::from(place) << 33 | u64::from(line) << 1 | u64::from(asked), weight));
        }
    }

    /// Adds the round of samples to what was known and makes the lists.
    fn close(&mut self) -> (Lists, Told) {
        for kind in &mut self.kinds {
            kind.rate_count = kind.rate_count * KEEPS + std::mem::take(&mut kind.notices) as f32;
            kind.runs = kind.runs * KEEPS + kind.new_runs as f32;
        }
        self.round.sort_unstable_by_key(|s| s.0);
        let mut merged = Vec::with_capacity(self.seen.len() + self.round.len() / 2);
        let mut new = self
            .round
            .chunk_by(|a, b| a.0 >> 1 == b.0 >> 1)
            .map(|same| (same[0].0 >> 1, same.iter().filter(|s| s.0 & 1 == 0).map(|s| s.1).sum::<f32>(), same.iter().map(|s| s.1).sum::<f32>()))
            .peekable();
        let first = |key: u64, all: f32, kinds: &[Kind]| Seen { key, count: all, runs: kinds[(key >> 32) as usize].runs, listed: false };
        for old in &self.seen {
            while let Some((key, _, all)) = new.next_if(|new| new.0 < old.key) {
                merged.push(first(key, all, &self.kinds));
            }
            let (alone, all) = new.next_if(|new| new.0 == old.key).map_or((0.0, 0.0), |new| (new.1, new.2));
            let kind = &self.kinds[(old.key >> 32) as usize];
            // Of a line that was asked for, only the runs in its turn say something.
            let (count, runs) = if old.listed { (alone, kind.bare + kind.turns[part(old.key as u32)]) } else { (all, kind.new_runs) };
            let mut now = *old;
            if runs > 0 {
                now.count = old.count * KEEPS + count;
                now.runs = old.runs * KEEPS + runs as f32;
            }
            if now.count > 0.15 {
                merged.push(now);
            }
        }
        merged.extend(new.map(|(key, _, all)| first(key, all, &self.kinds)));
        let samples = self.round.len();
        self.round.clear();
        self.seen = merged;
        for kind in &mut self.kinds {
            (kind.new_runs, kind.bare, kind.turns) = (0, 0, [0; TURNS]);
        }
        let (mut lists, mut told) = (Lists::new(), Told { samples, ..Told::default() });
        let (mut all, mut covered, mut asked, mut useful) = (0.0, 0.0, 0.0, 0.0);
        let mut picked: Vec<(u32, f32)> = Vec::new();
        for one in self.seen.chunk_by_mut(|a, b| a.key >> 32 == b.key >> 32) {
            let kind = &self.kinds[(one[0].key >> 32) as usize];
            all += one.iter().map(|x| x.often() * kind.runs).sum::<f32>();
            picked.clear();
            if kind.runs >= 6.0 {
                picked.extend(one.iter().filter(|x| x.often() >= if x.listed { STILL } else { OFTEN }).map(|x| (x.key as u32, x.often())));
            }
            if picked.len() > MOST {
                picked.select_nth_unstable_by(MOST, |a, b| b.1.total_cmp(&a.1));
                picked.truncate(MOST);
                picked.sort_unstable_by_key(|x| x.0);
            }
            if picked.len() < LEAST {
                picked.clear();
            }
            let mut listed = picked.iter().map(|x| x.0).peekable();
            for x in one {
                x.listed = listed.next_if_eq(&(x.key as u32)).is_some();
            }
            if picked.is_empty() {
                continue;
            }
            covered += picked.iter().map(|x| x.1).sum::<f32>() * kind.runs;
            asked += picked.len() as f32 * kind.runs;
            useful += picked.iter().map(|x| x.1.min(1.0)).sum::<f32>() * kind.runs;
            told.kinds += 1;
            told.lines += picked.len();
            lists.add(kind.kind, &mut picked.iter().map(|x| x.0).collect::<Vec<_>>());
        }
        told.covered = 100.0 * covered / f32::max(all, 1.0);
        told.useful = 100.0 * useful / f32::max(asked, 1.0);
        (lists, told)
    }

    // Use the same decay for elapsed time as for runs, including the first few rounds.
    fn busiest(&self) -> String {
        #[derive(Default)]
        struct Totals {
            misses: f32,
            covered: f32,
            lines: usize,
            notices: f32,
        }
        let mut totals = HashMap::<u32, Totals>::new();
        for kind in &self.kinds {
            totals.entry(kind.owner).or_default().notices += kind.rate_count;
        }
        for group in self.seen.chunk_by(|a, b| a.key >> 32 == b.key >> 32) {
            let kind = &self.kinds[(group[0].key >> 32) as usize];
            let total = totals.entry(kind.owner).or_default();
            for line in group {
                let misses = line.often() * kind.runs;
                total.misses += misses;
                if line.listed {
                    total.covered += misses;
                    total.lines += 1;
                }
            }
        }
        let mut rows: Vec<_> = totals.into_iter().filter(|(owner, row)| *owner != 0 && row.misses > 0.0).collect();
        rows.sort_unstable_by(|a, b| b.1.misses.total_cmp(&a.1.misses).then(a.0.cmp(&b.0)));
        let t = self.seconds;
        rows.into_iter().take(12).map(|(owner, row)| {
            format!("{owner:x}={:.0}/{:.0}/{}/{:.0}", row.misses / t, row.covered / t, row.lines, row.notices / t)
        }).collect::<Vec<_>>().join(" ")
    }

    /// Makes room when there are too many kinds, by forgetting those that did not run lately. The places change then.
    fn make_room(&mut self) -> bool {
        if self.kinds.len() < MOST_KINDS / 4 * 3 {
            return false;
        }
        let mut places = vec![None; self.kinds.len()];
        let mut kept = 0u32;
        for (place, kind) in places.iter_mut().zip(&self.kinds) {
            if kind.runs >= 0.5 && (kept as usize) < MOST_KINDS / 2 {
                *place = Some(kept);
                kept += 1;
            }
        }
        let mut at = 0;
        self.kinds.retain(|_| {
            at += 1;
            places[at - 1].is_some()
        });
        self.places = self.kinds.iter().enumerate().map(|(place, kind)| (kind.kind, place as u32)).collect();
        self.seen.retain_mut(|x| {
            let place = places[(x.key >> 32) as usize];
            x.key = u64::from(place.unwrap_or(0)) << 32 | x.key & 0xffff_ffff;
            place.is_some()
        });
        true
    }
}

/// Turns the time stamp counter into the clock of the samples, as the page the kernel shares says.
#[derive(Clone, Copy, Default)]
struct Clock {
    zero: u64,
    mult: u64,
    shift: u32,
}

impl Clock {
    fn at(self, ticks: u64) -> u64 {
        let (whole, rest) = (ticks >> self.shift, ticks & ((1 << self.shift) - 1));
        self.zero.wrapping_add(whole.wrapping_mul(self.mult)).wrapping_add(rest.wrapping_mul(self.mult) >> self.shift)
    }
}

#[derive(Clone, Copy)]
enum Event {
    Miss,
    Code,
    Hit,
}

#[derive(Default, Clone, Copy)]
struct Times {
    enabled: u64,
    running: u64,
}

impl Times {
    fn percent(self) -> f64 {
        100.0 * self.running as f64 / self.enabled.max(1) as f64
    }

    fn weight(self) -> f32 {
        if self.running != 0 && self.percent() < 95.0 {
            self.enabled as f32 / self.running as f32
        } else {
            1.0
        }
    }
}

struct Counter {
    fd: i32,
    id: u64,
    event: Event,
    last: Times,
    window: Times,
}

impl Drop for Counter {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

impl Counter {
    fn open(tid: i32, event: Event, output: Option<i32>) -> std::io::Result<Self> {
        let code = matches!(event, Event::Code);
        let core = std::fs::read_to_string("/sys/bus/event_source/devices/cpu_core/type")
            .and_then(|t| t.trim().parse::<u64>().map_err(std::io::Error::other));
        let kind = if code { core? } else { core.unwrap_or(4) };
        const SIZE: u64 = 128;
        const IP: u64 = 1;
        const TIME: u64 = 4;
        const ADDR: u64 = 8;
        // Off until asked for, only the program's own code, precise_ip = 2.
        const FLAGS: u64 = 1 | 1 << 5 | 1 << 6 | 2 << 15;
        let mut attr = [0u64; SIZE as usize / 8];
        attr[0] = kind | SIZE << 32;
        // All four snoop responses, including lines forwarded from the helper's L2.
        attr[1] = match event { Event::Code => 0x01c6, Event::Hit => 0x0fd2, Event::Miss => 0x20d1 };
        attr[7] = if code { 0x610006 } else { 0 }; // FRONTEND_RETIRED.LATENCY_GE_256
        attr[2] = if matches!(event, Event::Hit) { ahead::HIT } else { EVERY };
        attr[4] = 7; // TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING | ID
        attr[3] = (1 << 16) | TIME | if code { IP } else { ADDR };
        attr[5] = FLAGS;
        let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), tid, -1, -1, 8u64) } as i32;
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut counter = Self { fd, id: 0, event, last: Times::default(), window: Times::default() };
        if let Some(target) = output
            && unsafe { libc::ioctl(fd, 0x2405, target) } < 0 // PERF_EVENT_IOC_SET_OUTPUT
        {
            return Err(std::io::Error::last_os_error());
        }
        counter.update()?;
        Ok(counter)
    }

    fn update(&mut self) -> std::io::Result<()> {
        let mut values = [0u64; 4];
        let n = unsafe { libc::read(self.fd, values.as_mut_ptr().cast(), 32) };
        if n != 32 {
            return Err(if n < 0 { std::io::Error::last_os_error() } else { std::io::ErrorKind::UnexpectedEof.into() });
        }
        let [_, enabled, running, id] = values;
        self.id = id;
        self.window.enabled += enabled.saturating_sub(self.last.enabled);
        self.window.running += running.saturating_sub(self.last.running);
        self.last = Times { enabled, running };
        Ok(())
    }

    fn enable(&self) -> std::io::Result<()> {
        if unsafe { libc::ioctl(self.fd, 0x2400, 0) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

const BYTES: usize = (1 + PAGES) * PAGE;
type Samples = Vec<(u64, u64, Event, f32)>;

struct Ring {
    counters: Vec<Counter>,
    page: *mut u8,
    measured: Option<Instant>,
}

impl Drop for Ring {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.page.cast(), BYTES) };
    }
}

fn refused(error: std::io::Error, rings: usize, event: &str) {
    static WARN: std::sync::Once = std::sync::Once::new();
    WARN.call_once(|| tracing::warn!(%error, event, rings, bytes = rings * BYTES, "warm lines: sample source refused"));
}

impl Ring {
    fn open(tid: i32, code: bool, rings: usize) -> std::io::Result<Self> {
        let data = Counter::open(tid, Event::Miss, None)?;
        let fd = data.fd;
        let page = unsafe { libc::mmap(ptr::null_mut(), BYTES, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if page == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let mut ring = Self { counters: vec![data], page: page.cast(), measured: None };
        for (event, name) in [(Event::Hit, "D2/0F"), (Event::Code, "01C6")] {
            if !code && matches!(event, Event::Code) { break; }
            match Counter::open(tid, event, Some(fd)) {
                Ok(counter) => ring.counters.push(counter),
                Err(error) => {
                    refused(error, rings + 1, name);
                    break;
                }
            }
        }
        Ok(ring)
    }

    fn start(&mut self, rings: usize) -> std::io::Result<()> {
        self.measured = None;
        self.word(1032).store(self.word(1024).load(Acquire), Release);
        for (i, counter) in self.counters.iter_mut().enumerate() {
            counter.window = Times::default();
            if let Err(error) = counter.enable() {
                if i == 0 { return Err(error); }
                refused(error, rings, if i == 1 { "D2/0F" } else { "01C6" });
                self.counters.truncate(i);
                break;
            }
        }
        Ok(())
    }

    fn stop(&self) {
        for counter in &self.counters {
            unsafe { libc::ioctl(counter.fd, 0x2401, 0) };
        }
    }

    fn word(&self, at: usize) -> &AtomicU64 {
        unsafe { AtomicU64::from_ptr(self.page.add(at).cast()) }
    }

    fn clock(&self) -> Clock {
        let word = self.word(48).load(Acquire);
        Clock { zero: self.word(64).load(Acquire), mult: word >> 32, shift: (word >> 16) as u32 & 0xffff }
    }

    fn read(&mut self, samples: &mut Samples, lost: &mut u64) {
        const HEAD: usize = 1024;
        const TAIL: usize = 1032;
        // Reading a running counter can interrupt its CPU. Amortize that
        // cost over many drains, while following changes within a window.
        if self.measured.is_none_or(|t| t.elapsed() >= Duration::from_millis(100)) {
            for counter in &mut self.counters {
                if counter.fd >= 0 {
                    let _ = counter.update();
                }
            }
            self.measured = Some(Instant::now());
        }
        let size = PAGES * PAGE;
        let read = |at: u64| unsafe { self.page.add(PAGE + at as usize % size).cast::<u64>().read_volatile() };
        let (mut at, head) = (self.word(TAIL).load(Relaxed), self.word(HEAD).load(Acquire));
        while at < head {
            let header = read(at);
            let len = header >> 48;
            if len < 8 || len % 8 != 0 || len > head - at {
                at = head;
                break;
            }
            match header as u32 {
                9 if len >= 32 => {
                    let id = read(at + 8);
                    if let Some(counter) = self.counters.iter().find(|c| c.id == id) {
                        let (a, b) = (read(at + 16), read(at + 24));
                        // IP precedes TIME, ADDR follows it.
                        let (time, address) = if matches!(counter.event, Event::Code) { (b, a) } else { (a, b) };
                        samples.push((time, address, counter.event, counter.window.weight()));
                    }
                }
                2 if len >= 24 => *lost += read(at + 16),
                _ => {}
            }
            at += len;
        }
        self.word(TAIL).store(at, Release);
    }
}

/// Code and data misses share one job cursor. Hits only feed the frame clock model.
struct Eye {
    data: Ring,
    lane: &'static Lane,
    next: u64,
    place: Place,
    owner: u32,
    lost: u64,
    samples: Samples,
}

impl Eye {
    fn open(lane: &'static Lane, enabled: bool, rings: usize) -> std::io::Result<Self> {
        let data = Ring::open(lane.tid.load(Acquire), enabled, rings)?;
        Ok(Self { data, lane, next: 0, place: None, owner: 0, lost: 0, samples: Vec::new() })
    }

    fn start(&mut self, rings: usize) -> std::io::Result<()> {
        self.next = self.lane.at.load(Acquire);
        self.place = None;
        self.owner = 0;
        self.data.start(rings)
    }

    fn follow(&mut self, time: u64, clock: Clock, head: u64, now: u64, table: &mut Table) {
        if head - self.next > LOG as u64 - 64 {
            self.next = head - LOG as u64 / 2;
            self.place = None;
            self.owner = 0;
        }
        while self.next < head {
            let word = self.lane.log[self.next as usize % LOG].load(Relaxed);
            if clock.at(ticks(word, now)) > time {
                break;
            }
            let id = word as u32;
            let tag = ((word >> TURN_AT) & 31) as u32;
            let turn = tag.checked_sub(1).filter(|&t| t < TURNS as u32).map(|t| t as u8);
            self.place = table.place(id).map(|place| (place, turn));
            // Only job RVAs have a clear high bit. After an overrun, leave
            // unknown objects out of the report until their job is seen again.
            if id < 0x8000_0000 {
                self.owner = id;
            }
            if let Some((place, _)) = self.place {
                let kind = &mut table.kinds[place as usize];
                if tag == RESUME + 1 {
                    self.owner = kind.owner;
                } else {
                    if self.owner != 0 {
                        kind.owner = self.owner;
                    }
                    kind.notices += 1;
                    if word & BEGINS != 0 {
                        table.ran(self.place);
                    }
                }
            }
            self.next += 1;
        }
    }

    fn drain(&mut self, table: &mut Table, ahead: &mut ahead::Learner, copy: &mut Option<std::io::BufWriter<std::fs::File>>) {
        let clock = self.data.clock();
        let until = clock.at(unsafe { _rdtsc() });
        let mut samples = std::mem::take(&mut self.samples);
        self.data.read(&mut samples, &mut self.lost);
        if !table.idle { samples.sort_unstable_by_key(|s| s.0); }
        let head = self.lane.at.load(Acquire);
        let now = unsafe { _rdtsc() };
        for (time, address, event, weight) in samples.drain(..) {
            if !table.idle && !matches!(event, Event::Hit) {
                self.follow(time, clock, head, now, table);
                table.weighted(self.place, address, weight);
            }
            ahead.weighted(time, address, event, weight);
            if matches!(event, Event::Miss) && let Some(file) = copy {
                use std::io::Write;
                for word in [time, self.lane.tid.load(Relaxed) as u64, address] {
                    let _ = file.write_all(&word.to_le_bytes());
                }
            }
        }
        self.samples = samples;
        if !table.idle { self.follow(until, clock, head, now, table); }
    }
}

/// `PENGVIN_APRENDE_RATOS="ON,OFF,FIRST"`: after FIRST seconds without a pause, samples are taken for ON
/// milliseconds and then not for OFF. What was learned stays in use meanwhile. Taking them slows every worker.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spells {
    on: Duration,
    off: Duration,
    first: Duration,
}

impl Spells {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split(',').map(|part| part.trim().parse::<u64>().ok());
        let (on, off, first) = (parts.next()??, parts.next()??, parts.next()??);
        // The end of a spell closes its round, so it can be shorter than the usual half a second.
        (on >= 100 && off > 0 && parts.next().is_none())
            .then(|| Self { on: Duration::from_millis(on), off: Duration::from_millis(off), first: Duration::from_secs(first) })
    }

    /// Whether to change between sampling and not, `spell` after the last change and `since` after the start.
    fn over(self, resting: bool, spell: Duration, since: Duration) -> bool {
        if resting { spell >= self.off } else { since >= self.first && spell >= self.on }
    }
}

/// Learns while `on` says so, and puts new lists in place after every round.
pub(super) fn run(on: impl Fn() -> bool, folder: Option<std::path::PathBuf>) {
    ahead::pin(false);
    let mut ahead = ahead::Learner::default();
    let code = !std::env::var("PENGVIN_APRENDE_CODIGO").is_ok_and(|v| v.trim() == "0");
    let mut eyes: Vec<Eye> = Vec::new();
    let mut table = Table { idle: std::env::var("PENGVIN_DELANTE").is_ok_and(|v| v.trim() == "1"), ..Table::default() };
    let mut copy = folder.as_ref().and_then(|folder| std::fs::File::create(folder.join("samples.bin")).ok()).map(std::io::BufWriter::new);
    let (mut sampling, mut round, mut turn, mut rounds) = (false, Instant::now(), Instant::now(), 0u32);
    let mut scanned = 0;
    let mut meter = Instant::now();
    let spells = std::env::var("PENGVIN_APRENDE_RATOS").ok().and_then(|text| {
        let spells = Spells::parse(&text);
        tracing::info!(?spells, text, "warm learner: samples in spells");
        spells
    });
    let (mut resting, mut closing, mut spell, mut began) = (false, false, Instant::now(), Instant::now());
    loop {
        let wanted = on();
        for lane in LANE.iter().take(TAKEN.load(Acquire)).skip(scanned) {
            if lane.tid.load(Acquire) == 0 {
                break;
            }
            scanned += 1;
            let rings = eyes.len() + ahead.extra.len();
            match Eye::open(lane, code, rings).and_then(|mut eye| {
                if sampling && !resting { eye.start(rings + 1)?; }
                Ok(eye)
            }) {
                Ok(eye) => eyes.push(eye),
                Err(error) => refused(error, rings, "D1/20"),
            }
        }
        if scanned != 0 && eyes.is_empty() { return; }
        if wanted != sampling {
            sampling = wanted;
            ahead.reset();
            meter = Instant::now();
            (resting, closing, spell, began) = (false, false, meter, meter);
            let rings = eyes.len();
            eyes.retain_mut(|eye| {
                if wanted {
                    if let Err(error) = eye.start(rings) {
                        refused(error, rings, "D1/20");
                        return false;
                    }
                } else {
                    eye.data.stop();
                }
                true
            });
            if wanted {
                round = Instant::now();
                if let Some(folder) = &folder {
                    let said: String = eyes
                        .iter()
                        .enumerate()
                        .map(|(i, eye)| (i, eye, eye.data.clock()))
                        .map(|(i, eye, clock)| format!("{i} {} {} {} {}\n", eye.lane.tid.load(Relaxed), clock.zero, clock.mult, clock.shift))
                        .collect();
                    let _ = std::fs::write(folder.join("clocks.txt"), said);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(3));
        if !sampling {
            continue;
        }
        if let Some(first) = eyes.first() {
            ahead.poll(first.data.clock(), code, eyes.len());
        }
        eyes.iter_mut().for_each(|eye| eye.drain(&mut table, &mut ahead, &mut copy));
        if let Some(spells) = spells {
            if spells.over(resting, spell.elapsed(), began.elapsed()) {
                resting = !resting;
                closing = resting;
                spell = Instant::now();
                let rings = eyes.len() + ahead.extra.len();
                if resting {
                    eyes.iter().for_each(|eye| eye.data.stop());
                    ahead.extra.values().for_each(Ring::stop);
                    ahead.pause();
                } else {
                    ahead.resume();
                    round = Instant::now();
                    eyes.retain_mut(|eye| eye.start(rings).map_err(|error| refused(error, rings, "D1/20")).is_ok());
                    ahead.extra.retain(|_, ring| ring.start(rings).map_err(|error| refused(error, rings, "D1/20")).is_ok());
                }
            }
            if resting {
                // The last samples wait for the reader to date their frame.
                if closing && spell.elapsed() >= Duration::from_millis(50) {
                    closing = false;
                    ahead.publish();
                }
                continue;
            }
        }
        if meter.elapsed().as_secs() >= 20 {
            let mut totals = [Times::default(); 3];
            let mut sources = [0usize; 3];
            let rings = eyes.len() + ahead.extra.len();
            for ring in eyes.iter_mut().map(|eye| &mut eye.data).chain(ahead.extra.values_mut()) {
                ring.measured = None;
                for counter in &mut ring.counters {
                    sources[counter.event as usize] += 1;
                    let total = &mut totals[counter.event as usize];
                    let window = std::mem::take(&mut counter.window);
                    total.enabled += window.enabled;
                    total.running += window.running;
                }
            }
            let [miss, code, hit] = totals.map(Times::percent);
            let [data_threads, code_threads, hit_threads] = sources;
            tracing::info!(
                rings, bytes = rings * BYTES, data_threads, hit_threads, code_threads,
                d1_20_pct = miss, d2_0f_pct = hit, code_pct = code, "warm counters"
            );
            meter = Instant::now();
        }
        ahead.publish();
        if turn.elapsed() >= TURN {
            turn = Instant::now();
            NOW.store((NOW.load(Relaxed) + 1) % TURNS as u32, Relaxed);
        }
        if table.idle || round.elapsed() < ROUND {
            continue;
        }
        let sampled = round.elapsed();
        round = Instant::now();
        table.seconds = table.seconds * KEEPS + sampled.as_secs_f32();
        let (lists, told) = table.close();
        if (rounds + 1) % 8 == 0 {
            tracing::info!(top = %table.busiest(), "warm lines: kind=unaided/s,covered/s,lines,notices/s");
        }
        if table.make_room() {
            eyes.iter_mut().for_each(|eye| eye.place = None);
        }
        let lost: u64 = eyes.iter_mut().map(|eye| std::mem::take(&mut eye.lost)).sum();
        LISTS.publish(lists);
        rounds += 1;
        if rounds.is_power_of_two() || rounds % 8 == 0 {
            tracing::info!(?told, lost, workers = eyes.len(), known = table.kinds.len(), seen = table.seen.len(), ?sampled, took = ?round.elapsed(), "warm lines: learned what the jobs miss");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNS: u64 = EVERY * 10;

    fn of(lists: &Lists, kind: u32) -> Vec<u32> {
        let mut all: Vec<u32> = lists.but(kind, 0).map_or(Vec::new(), |(_, rest)| rest.to_vec());
        all.extend(lists.but(kind, 1).map_or(Vec::new(), |(first, _)| first.to_vec()));
        all.sort_unstable();
        all
    }

    fn list(table: &mut Table, kind: u32) -> Vec<u32> {
        of(&table.close().0, kind)
    }

    #[test]
    fn asks_for_what_a_kind_misses_almost_every_time() {
        let mut table = Table::default();
        let (a, b) = (table.place(0x1000).map(|x| (x, None)), table.place(0x2000).map(|x| (x, None)));
        for _ in 0..RUNS {
            table.ran(a);
            table.ran(b);
        }
        for _ in 0..10 {
            table.missed(a, 0x1_0000_0000);
            table.missed(a, 0x1_0000_0040);
            table.missed(a, 0x1_0000_1000);
            table.missed(b, 0x1_0000_0040); // One line is not worth a list.
        }
        table.missed(a, 0x1_0000_0080); // Once in ten runs.
        table.missed(a, 0x7fff_0000_0000); // Not the title's.
        let (lists, told) = table.close();
        assert_eq!(of(&lists, 0x1000), [0x400_0000, 0x400_0001, 0x400_0040]);
        assert!(of(&lists, 0x2000).is_empty() && of(&lists, 0x3000).is_empty());
        assert_eq!((told.samples, told.kinds, told.lines), (41, 1, 3));
        assert!(told.useful > 99.0 && (72.0..75.0).contains(&told.covered), "{told:?}");
    }

    #[test]
    fn keeps_what_is_asked_for_until_it_is_seen_not_to_be_missed_without_help() {
        let mut table = Table::default();
        let place = table.place(0x1000).unwrap();
        let round = |table: &mut Table, turn: Option<u8>, lines: &[u64]| {
            (0..RUNS).for_each(|_| table.ran(Some((place, turn))));
            lines.iter().for_each(|line| (0..10).for_each(|_| table.missed(Some((place, turn)), line << 6)));
            list(table, 0x1000)
        };
        let all: Vec<u64> = (1..=8).map(|i| i << 20).collect();
        let same = |list: &[u32], lines: &[u64]| assert!(list.iter().copied().map(u64::from).eq(lines.iter().copied()), "{list:?}");
        same(&round(&mut table, None, &all[..7]), &all[..7]);
        let turn = part(1 << 20) as u8;
        let (gone, still): (Vec<u64>, Vec<u64>) = all.iter().partition(|&&line| part(line as u32) as u8 == turn);
        let other = (0..TURNS as u8).find(|&turn| all.iter().all(|&line| part(line as u32) as u8 != turn));
        // Asked for they are not missed any more, and one that is new is.
        for _ in 0..30 {
            same(&round(&mut table, other, &all[7..]), &all);
        }
        // In their turn, some of them are not missed either.
        for _ in 0..14 {
            round(&mut table, Some(turn), &[]);
        }
        assert!(!gone.is_empty() && still.len() >= LEAST);
        same(&round(&mut table, Some(turn), &[]), &still);
    }

    #[test]
    fn leaves_out_the_lines_whose_turn_it_is() {
        let mut lists = Lists::new();
        let mut all: Vec<u32> = (0..5000).map(|i| 7000 + i * 13).collect();
        lists.add(0x1000, &mut all.clone());
        lists.add(0x2000, &mut [5, 6, 7]);
        for turn in 0..TURNS {
            let (first, rest) = lists.but(0x1000, turn).unwrap();
            let mut asked = [first, rest].concat();
            asked.sort_unstable();
            assert_eq!(asked, all.iter().copied().filter(|&line| part(line) != turn).collect::<Vec<_>>());
            assert!((4400..4990).contains(&asked.len()), "{}", asked.len());
        }
        all.truncate(0);
        assert!(lists.but(0x3000, 0).is_none() && lists.but(0, 0).is_none());
    }

    #[test]
    fn keeps_the_ones_missed_most_when_there_are_too_many() {
        let mut table = Table::default();
        let place = table.place(0x1000).map(|x| (x, None));
        (0..EVERY * 2).for_each(|_| table.ran(place));
        for line in 0..MOST as u64 + 500 {
            (0..if line % 2 == 0 { 3 } else { 1 }).for_each(|_| table.missed(place, (line + 1024) << 6));
        }
        let lines = list(&mut table, 0x1000);
        assert_eq!(lines.len(), MOST);
        assert!(lines.is_sorted() && (0..MOST as u32 + 500).step_by(2).all(|line| lines.binary_search(&(line + 1024)).is_ok()));
    }

    #[test]
    fn makes_room_by_forgetting_the_kinds_that_do_not_run() {
        let mut table = Table::default();
        for kind in 1..=MOST_KINDS as u32 / 4 * 3 {
            let place = table.place(kind).map(|x| (x, None));
            if kind % 100 == 7 {
                (0..RUNS).for_each(|_| table.ran(place));
                (0..30).for_each(|i| table.missed(place, u64::from(kind + 1024 + i % 3) << 6));
            }
        }
        let before = list(&mut table, 1007);
        assert!(table.make_room() && !table.make_room());
        assert_eq!(table.kinds.len(), (1..=MOST_KINDS / 4 * 3).filter(|kind| kind % 100 == 7).count());
        let place = table.place(1007).map(|x| (x, None));
        assert_eq!(table.kinds[place.unwrap().0 as usize].kind, 1007);
        table.ran(place);
        assert_eq!((list(&mut table, 1007), &before[..]), (vec![2031, 2032, 2033], &[2031, 2032, 2033][..]));
    }

    #[test]
    fn arreglo27_reader_keeps_a_snapshot_across_publications() {
        static TEST: Published = Published::new();
        let mut first = Lists::new();
        first.add(77, &mut [1, 2, 3]);
        TEST.publish(first);
        let reader = TEST.snapshot(77).unwrap();
        let old = Arc::downgrade(&reader);
        for _ in 0..4 {
            TEST.publish(Lists::new());
        }
        assert!(TEST.snapshot(77).is_none());
        assert_eq!(of(&reader, 77), [1, 2, 3]);
        drop(reader);
        assert!(old.upgrade().is_none());
    }

    #[test]
    fn idle_table_ignores_jobs_and_misses() {
        let mut table = Table { idle: true, ..Table::default() };
        assert_eq!(table.place(1), None);
        table.ran(Some((0, None)));
        table.missed(Some((0, None)), 0x10000);
        assert!(table.kinds.is_empty() && table.round.is_empty());
    }

    #[test]
    fn spells_start_after_the_first_seconds() {
        let spells = Spells::parse("500, 1500,8").unwrap();
        let ms = Duration::from_millis;
        assert!(!spells.over(false, ms(7900), ms(7900)));
        assert!(spells.over(false, ms(8000), ms(8000)));
        assert!(!spells.over(true, ms(1499), ms(9499)));
        assert!(spells.over(true, ms(1500), ms(9500)));
        assert!(!spells.over(false, ms(499), ms(9999)));
        for text in ["", "500", "500,1500", "99,1500,8", "500,0,8", "500,1500,8,1", "a,b,c"] {
            assert_eq!(Spells::parse(text), None, "{text}");
        }
    }

    #[test]
    fn turns_ticks_into_the_clock_of_the_samples() {
        let clock = Clock { zero: 1000, mult: 3 << 10, shift: 12 };
        assert_eq!([0, 4, 4096, 4100].map(|ticks| clock.at(ticks)), [1000, 1003, 4072, 4075]);
    }

    #[test]
    #[ignore = "requires cpu_core with precise events"]
    fn shared_hardware_counters() {
        let mut ring = Ring::open(0, true, 0).unwrap();
        ring.start(1).unwrap();
        let data = vec![1u64; 1 << 20];
        for line in data.iter().step_by(8) {
            unsafe { std::arch::x86_64::_mm_clflush((line as *const u64).cast()) };
        }
        unsafe { std::arch::x86_64::_mm_mfence() };
        let mut samples = Vec::new();
        let mut lost = 0;
        for _ in 0..10 {
            for line in data.iter().step_by(8) {
                std::hint::black_box(*line);
            }
            ring.read(&mut samples, &mut lost);
        }
        ring.stop();
        let mut counts = [0usize; 3];
        for (_, _, event, _) in samples {
            counts[event as usize] += 1;
        }
        for counter in &mut ring.counters {
            counter.update().unwrap();
            println!("id {} running {:.2}% samples {}", counter.id, counter.window.percent(), counts[counter.event as usize]);
        }
        assert_eq!(ring.counters.len(), 3);
        assert!(counts[Event::Miss as usize] > 0);
    }

    #[test]
    fn scales_only_multiplexed_samples() {
        let scale = |running| Times { enabled: 100, running }.weight();
        assert_eq!(scale(95), 1.0);
        assert_eq!(scale(50), 2.0);
        assert_eq!(scale(0), 1.0);
        assert!(scale(94) > 1.0);
    }

    #[test]
    fn follows_shared_ring_once_after_a_gap() {
        fn ring(a: u64, b: u64) -> Ring {
            let page = unsafe { libc::mmap(ptr::null_mut(), (1 + PAGES) * PAGE, 3, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
            assert_ne!(page, libc::MAP_FAILED);
            let counters = [Event::Miss, Event::Code, Event::Hit].into_iter().enumerate()
                .map(|(i, event)| Counter { fd: -1, id: i as u64, event, last: Times::default(), window: Times::default() }).collect();
            let ring = Ring { counters, page: page.cast(), measured: None };
            ring.word(48).store(1 << 32, Relaxed);
            let records = [[0, a, b], [1, 0x1_4000_0004, a - 1536], [2, a, b]];
            for (i, [id, x, y]) in records.into_iter().enumerate() {
                for (j, value) in [9 | (32 << 48), id, x, y].into_iter().enumerate() {
                    ring.word(PAGE + i * 32 + j * 8).store(value, Relaxed);
                }
            }
            ring.word(1024).store(96, Release);
            ring
        }
        static WORKER: Lane = Lane { tid: AtomicI32::new(0), at: AtomicU64::new(0), log: [const { AtomicU64::new(0) }; LOG] };
        let time = unsafe { _rdtsc() } - 4096;
        let id = super::super::piece_id(37, 42);
        WORKER.log[0].store(pack(37, true, None, time), Relaxed);
        WORKER.log[1].store(pack(id, true, Some(15), time + 1024), Relaxed);
        WORKER.at.store(LOG as u64 + 2, Release);
        let mut eye = Eye {
            data: ring(time + 2048, 0x2_0000_0000),
            lane: &WORKER, next: 0, place: None, owner: 0, lost: 0, samples: Vec::new(),
        };
        let mut table = Table::default();
        eye.drain(&mut table, &mut ahead::Learner::default(), &mut None);
        assert_eq!(eye.data.word(1032).load(Relaxed), 96);
        eye.drain(&mut table, &mut ahead::Learner::default(), &mut None);
        assert_eq!(table.round, [(0x500_0000 << 1, 1.0), ((1 << 33) | (0x800_0000 << 1) | 1, 1.0)]);
        assert_eq!(table.kinds.len(), 2);
        for kind in table.kinds {
            assert_eq!((kind.owner, kind.new_runs), (37, 1));
        }
    }

    #[test]
    fn packed_notes_cross_the_clock_wrap() {
        let now = ((MASK + 1) << 8) * 5 + 77;
        for turn in [None, Some(0), Some(15)] {
            let word = pack(u32::MAX, true, turn, now - 256);
            assert_eq!(ticks(word, now), (now & !255) - 256);
            assert_eq!(word as u32, u32::MAX);
            assert_ne!(word & BEGINS, 0);
            assert_eq!(((word >> TURN_AT) & 31).checked_sub(1), turn.map(u64::from));
        }
    }

    #[test]
    fn combines_instruction_and_data_misses_by_owner() {
        let mut table = Table { seconds: 2.0, ..Table::default() };
        for key in [1, 2] {
            let id = super::super::piece_id(37, key);
            let at = table.place(id).unwrap();
            let kind = &mut table.kinds[at as usize];
            kind.owner = 37;
            kind.notices = 13;
            let place = Some((at, None));
            (0..13).for_each(|_| table.ran(place));
            for address in [0x1_4000_0004, 0x2_0000_0040, 0x2_0000_0080] {
                table.missed(place, address);
            }
        }
        let (lists, _) = table.close();
        assert_eq!(of(&lists, super::super::piece_id(37, 1))[0], 0x500_0000);
        assert_eq!(table.busiest(), "25=39/39/6/13");
    }

    /// Samples a thread that walks memory it cannot have in the caches, where the machine allows it.
    #[test]
    fn learns_from_a_real_walk() {
        const KIND: u32 = 0x1230;
        const LINES: usize = 4 << 20;
        static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let walker = std::thread::spawn(|| {
            let far = unsafe { libc::mmap(0x20_0000_0000 as *mut _, LINES * 64, 3, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE, -1, 0) };
            if far == libc::MAP_FAILED {
                return;
            }
            let far = far.cast::<u64>();
            (0..LINES).for_each(|i| unsafe { far.add(i * 8).write(i as u64) });
            let mut at = 1usize;
            while !STOP.load(Relaxed) {
                note(KIND, true, None);
                // The same thousand lines each time, and in between enough others to push them out.
                for i in 0..1000 {
                    at = at.wrapping_add(unsafe { far.add(i * 1021 % LINES * 8).read_volatile() } as usize);
                }
                note(0x4560, true, None);
                for i in 0..LINES / 8 {
                    at = at.wrapping_add(unsafe { far.add((i * 8 + 3) * 8).read_volatile() } as usize);
                }
            }
        });
        std::thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let watched = on.clone();
        std::thread::spawn(move || run(move || watched.load(Relaxed), None));
        std::thread::sleep(Duration::from_millis(3300));
        on.store(false, Relaxed);
        std::thread::sleep(Duration::from_millis(200));
        STOP.store(true, Relaxed);
        walker.join().unwrap();
        let held = LISTS.snapshot(KIND).unwrap();
        let (first, rest, _) = held.lines(KIND).unwrap();
        let found = [first, rest].concat();
        println!("{} lines after {:?}", found.len(), started.elapsed());
        assert!(found.iter().all(|line| (0x8000_0000..0x8000_0000 + LINES as u32).contains(line)), "{found:x?}");
    }
}
