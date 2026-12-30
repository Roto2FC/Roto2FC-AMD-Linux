//! Follow the first jobs of a frame and ask for data by time, independently of job ownership.
//! Times below are microseconds in the sampling clock.
use super::super::{LEARN, MODE};
use super::{Clock, EVERY, Event, LANE, LANES, LOG, RESUME, Ring, TURN_AT, ticks};
use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch, _rdtsc};
use std::collections::{HashMap, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering::*},
};
use std::time::{Duration, Instant};

#[path = "sweep.rs"]
mod sweep;

const START: u32 = 0x3d972b0;
const ASK: u32 = 512;
const SLOT: usize = 125;
const LIMIT: usize = 60_000;
pub(super) const HIT: u64 = 61;

pub(super) fn pin(reader: bool) {
    pengvin_gpu::topology::pin_background_worker();
    // A child inherits the learner's narrowed affinity. Save both sets before narrowing it.
    static GROUPS: std::sync::OnceLock<Vec<libc::cpu_set_t>> = std::sync::OnceLock::new();
    let size = size_of::<libc::cpu_set_t>();
    let groups = GROUPS.get_or_init(|| unsafe {
        let mut allowed = std::mem::zeroed();
        if libc::sched_getaffinity(0, size, &mut allowed) != 0 {
            return Vec::new();
        }
        let mut sets = std::collections::BTreeMap::new();
        for cpu in 0..libc::CPU_SETSIZE as usize {
            if !libc::CPU_ISSET(cpu, &allowed) {
                continue;
            }
            let path = format!("/sys/devices/system/cpu/cpu{cpu}/cache/index2/shared_cpu_map");
            if let Ok(map) = std::fs::read_to_string(path)
                && map.chars().filter_map(|c| c.to_digit(16)).map(u32::count_ones).sum::<u32>() == 4
            {
                libc::CPU_SET(cpu, sets.entry(map).or_insert_with(|| std::mem::zeroed()));
            }
        }
        sets.into_values().collect()
    });
    if groups.len() >= 2 && unsafe { libc::sched_setaffinity(0, size, &groups[usize::from(reader)]) } != 0 {
        tracing::warn!(reader, "warm ahead: could not separate L2 groups");
    }
}

#[derive(Default)]
struct Mark {
    frames: u128,
    phase: f64,
}

#[derive(Clone, Copy, Default)]
struct Point {
    time: u64,
    phase: f64,
    frame: u64,
}

impl Point {
    fn at(self, time: u64) -> f64 {
        self.phase + time.saturating_sub(self.time) as f64
    }
}

#[derive(Default)]
struct Watch {
    last: Option<u64>,
    start: u64,
    period: f64,
    point: Point,
    marks: HashMap<u32, Mark>,
    count: usize,
    error: f64,
    corrections: u64,
    next: [u64; LANES],
    jobs: Vec<(u64, u32)>,
    changes: Vec<Point>,
}

impl Watch {
    fn job(&mut self, time: u64, kind: u32) {
        if time < self.point.time {
            return;
        }
        if kind == START {
            if self.last.replace(time).is_some_and(|last| time - last < 6000) {
                return;
            }
            let elapsed = (time - self.start) as f64;
            if self.point.frame != 0 && elapsed <= 200_000.0 {
                self.period = if self.period == 0.0 {
                    elapsed
                } else {
                    self.period + (elapsed - self.period) / 32.0
                };
            }
            self.start = time;
            self.point = Point {
                time,
                phase: 0.0,
                frame: self.point.frame + 1,
            };
            self.changes.push(self.point);
            self.count = 0;
            self.marks.retain(|_, mark| {
                mark.frames = (mark.frames & ((1 << 120) - 1)) << 1;
                self.count += usize::from(mark.frames.count_ones() >= 114);
                mark.frames != 0
            });
            return;
        }
        if self.point.frame == 0 || time - self.start > 200_000 {
            return;
        }
        let mark = self.marks.entry(kind).or_default();
        if mark.frames & 1 != 0 {
            return;
        }
        let phase = (time - self.start) as f64;
        if mark.frames.count_ones() >= 114 {
            let p = self.point.at(time);
            let error = mark.phase - p;
            self.error += error.abs();
            self.corrections += 1;
            self.point.time = time;
            self.point.phase = (p + (0.5 * error).clamp(-1000.0, 1000.0)).max(0.0);
            self.changes.push(self.point);
        }
        mark.phase = if mark.frames == 0 {
            phase
        } else {
            mark.phase + (phase - mark.phase) / 32.0
        };
        mark.frames |= 1;
    }

    fn poll(&mut self, clock: Clock) -> u64 {
        let mut jobs = std::mem::take(&mut self.jobs);
        for (next, lane) in self.next.iter_mut().zip(&LANE) {
            let end = lane.at.load(Acquire);
            if end == *next {
                continue;
            }
            let now = unsafe { _rdtsc() };
            for i in (*next).max(end.saturating_sub(LOG as u64))..end {
                let word = lane.log[i as usize % LOG].load(Relaxed);
                let kind = word as u32;
                // BEGINS only marks cold starts. Exclude returns and piece keys instead.
                if (1..0x8000_0000).contains(&kind) && (word >> TURN_AT) & 31 != u64::from(RESUME + 1) {
                    jobs.push((clock.at(ticks(word, now)) / 1000, kind));
                }
            }
            *next = end;
        }
        jobs.sort_unstable_by_key(|&(time, kind)| (time, kind != START));
        for (time, kind) in jobs.drain(..) {
            self.job(time, kind);
        }
        self.jobs = jobs;
        clock.at(unsafe { _rdtsc() }) / 1000
    }
}

#[derive(Default)]
struct Batch {
    lines: Vec<u64>,
    asked: AtomicU64,
}

#[derive(Default)]
struct List {
    variants: Vec<List>,
    slots: Vec<Batch>,
    total: usize,
    known: usize,
}

#[derive(Default)]
struct Cursor {
    frame: u64,
    slot: usize,
    offset: usize,
    wrapped: bool,
    wrapped_at: u64,
}

impl Cursor {
    fn issue(&mut self, list: &List, point: Point, now: u64, period: f64, lead: usize, mut ask: impl FnMut(u64)) -> usize {
        if period == 0.0 || list.slots.is_empty() {
            return 0;
        }
        if self.frame != point.frame {
            // Keep what was asked before the frame began, unless it began so late that the data is gone.
            let late = now.saturating_sub(self.wrapped_at) > lead as u64 + 2500;
            if !self.wrapped || late || self.frame + 1 != point.frame {
                self.slot = 0;
                self.offset = 0;
            }
            self.frame = point.frame;
            self.wrapped = false;
        }
        // A long frame must not run through the next one: wait at its usual start.
        let until = point.at(now).min(period) + lead as f64;
        let mut count = 0;
        loop {
            let base = if self.wrapped { period } else { 0.0 };
            let phase = (self.slot * SLOT) as f64;
            if phase >= period || self.slot >= list.slots.len() {
                if self.wrapped || until < period {
                    break;
                }
                self.wrapped = true;
                self.wrapped_at = now;
                self.slot = 0;
                self.offset = 0;
                continue;
            }
            if phase + base > until || count == LIMIT {
                break;
            }
            let batch = &list.slots[self.slot];
            let end = batch.lines.len().min(self.offset + LIMIT - count);
            for &line in &batch.lines[self.offset.min(end)..end] {
                ask(line);
            }
            count += end.saturating_sub(self.offset);
            if end < batch.lines.len() {
                self.offset = end;
                break;
            }
            batch.asked.store(now, Relaxed);
            self.slot += 1;
            self.offset = 0;
        }
        count
    }
}

fn waitpkg() -> bool {
    std::arch::x86_64::__cpuid_count(7, 0).ecx & (1 << 5) != 0
}

// The kernel may limit TPAUSE to less than one slot. Yield the long part
// of the gap first and use absolute TSC deadlines for the last few us.
fn rest(began: Instant, gap: u64, clock: Clock, supported: bool) {
    let elapsed = began.elapsed().as_micros() as u64;
    let left = gap.saturating_sub(elapsed);
    if left <= 60 || clock.mult == 0 {
        // After the early wake, poll the job log once and sleep to the slot.
        // Keep the original poll interval when there is no predicted batch.
        let poll = if gap == 0 { 30 } else { gap.min(60) };
        if let Some(delay) = Duration::from_micros(poll).checked_sub(began.elapsed()) {
            std::thread::sleep(delay);
        }
        return;
    }
    let delay = left - 40;
    if !supported {
        std::thread::sleep(Duration::from_micros(delay));
        return;
    }
    let ticks = ((u128::from(delay) * 1000 << clock.shift) / u128::from(clock.mult)) as u64;
    let deadline = unsafe { _rdtsc() } + ticks;
    std::thread::sleep(Duration::from_micros(delay - 2));
    // WAITPKG is checked once on the pinned reader. ECX=0 selects C0.2.
    unsafe {
        while _rdtsc() < deadline {
            std::arch::asm!("tpause ecx", in("ecx") 0u32, in("eax") deadline as u32,
                in("edx") (deadline >> 32) as u32, options(nomem, nostack));
        }
    }
}

impl Cursor {
    fn gap(&self, point: Point, now: u64, period: f64, lead: usize) -> u64 {
        let phase = (self.slot * SLOT) as f64;
        let next = if self.wrapped { phase + period } else { phase.min(period) };
        (next - point.at(now) - lead as f64).clamp(0.0, SLOT as f64) as u64
    }
}

fn lead(mode: u32) -> usize {
    if mode & 4096 != 0 {
        3000
    } else if mode & 2048 != 0 {
        2000
    } else if mode & 1024 != 0 {
        500
    } else {
        1000
    }
}

fn prefetch(line: u64) {
    unsafe { _mm_prefetch::<_MM_HINT_T0>((line << 6) as *const i8) }
}

const WAYS: usize = 8;
const SIZE: usize = 1 << 20;
const CODE: u64 = 1 << 55;
const KEY: u64 = CODE - 1;
const ASK_CODE: u32 = 8192;
const HOT: u16 = u16::MAX;
const STRIDE: usize = 1500 / SLOT;

#[derive(Clone, Copy, Default)]
struct Visit {
    phase: u16,  // units of four microseconds
    weight: u16, // units of 1/256 sample
    listed: u16, // slot plus one at publication
}

#[derive(Clone, Copy, Default)]
struct Line {
    key: u64, // bit 55 marks code, high byte counts rounds since last sample
    visits: [Visit; 4],
}
const _: () = assert!(size_of::<Line>() == 32);

#[derive(Default)]
struct Counts {
    misses: f64,
    near: f64,
    hits: f64,
    extra_lost: u64,
}

struct Model {
    lines: Vec<Line>,
    bits: Vec<u64>,
    frames: f32,
    counts: Counts,
    queue: VecDeque<Sample>,
    ask_code: bool,
    sweep_cuts: bool,
}

struct Sample {
    time: u64,
    phase: usize,
    key: u64,
    hit: bool,
    scale: f32,
    position: (usize, usize, u64),
}

impl List {
    fn add(&mut self, key: u64, code: bool, visits: &mut [Visit], threshold: f32) {
        if code && visits.iter().all(|v| v.weight as f32 > threshold) {
            for batch in self.slots.iter_mut().step_by(STRIDE) {
                batch.lines.push(key);
                self.total += 1;
            }
            for v in visits {
                v.listed = HOT;
            }
            return;
        }
        for v in visits {
            v.listed = 0;
            if v.weight as f32 > threshold {
                let slot = (v.phase as usize * 4 / SLOT).min(self.slots.len() - 1);
                self.slots[slot].lines.push(key);
                v.listed = slot as u16 + 1;
                self.total += 1;
            }
        }
    }
}

impl Model {
    fn new(size: usize) -> Self {
        Self {
            lines: vec![Line::default(); size],
            bits: vec![0; size / 8],
            frames: 0.0,
            counts: Counts::default(),
            queue: VecDeque::with_capacity(16),
            ask_code: false,
            sweep_cuts: false,
        }
    }

    fn hash(&self, key: u64) -> (usize, usize, u64) {
        let hash = key.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let bit = (hash >> 32) as usize & (self.bits.len() * 64 - 1);
        ((hash >> 16) as usize & (self.lines.len() - WAYS), bit / 64, 1 << (bit % 64))
    }

    fn record(&mut self, list: &List, time: u64, phase: usize, key: u64, hit: bool, scale: f32) {
        let position = self.hash(key & KEY);
        let base = self.lines.as_ptr().wrapping_add(position.0).cast::<i8>();
        for offset in (0..WAYS * size_of::<Line>()).step_by(64) {
            unsafe { _mm_prefetch::<_MM_HINT_T0>(base.wrapping_add(offset)) };
        }
        if self.queue.len() == 16 {
            let sample = self.queue.pop_front().unwrap();
            self.apply(list, sample);
        }
        self.queue.push_back(Sample { time, phase, key, hit, scale, position });
    }

    fn flush(&mut self, list: &List) {
        while let Some(sample) = self.queue.pop_front() {
            self.apply(list, sample);
        }
    }

    fn apply(&mut self, list: &List, sample: Sample) {
        let Sample { time, phase, key, hit, scale, position: (start, word, bit) } = sample;
        let code = key & CODE;
        let key = key & KEY;
        if key == 0 || phase >= 200_000 {
            return;
        }
        if hit && self.bits[word] & bit == 0 {
            return;
        }
        let group = &mut self.lines[start..start + WAYS];
        let index = match group.iter().position(|line| line.key & KEY == key) {
            Some(i) => i,
            None if hit => return,
            None => {
                let i = group.iter().position(|line| line.key == 0).unwrap_or_else(|| {
                    group
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, line)| line.visits.iter().map(|v| v.weight).max())
                        .unwrap()
                        .0
                });
                group[i] = Line::default();
                self.bits[word] |= bit;
                i
            }
        };
        let line = &mut group[index];
        line.key = key | code | (line.key & CODE);
        let mut near = false;
        let mut asked = false;
        let mut closest = 1500;
        let mut found = None;
        let mut weak = 0;
        for (i, visit) in line.visits.iter().enumerate() {
            if visit.weight < line.visits[weak].weight {
                weak = i;
            }
            let distance = phase.abs_diff(visit.phase as usize * 4);
            if visit.weight != 0 && distance < closest {
                closest = distance;
                found = Some(i);
            }
            if visit.listed == HOT {
                let last = (list.slots.len() - 1) / STRIDE;
                near = phase.abs_diff((phase / 1500).min(last) * 1500) < 1500;
                if hit && i == 0 {
                    asked = list.slots.iter().step_by(STRIDE).any(|batch| {
                        let when = batch.asked.load(Relaxed);
                        when != 0 && when <= time && time - when < 4000
                    });
                }
            } else if visit.listed != 0 {
                let slot = visit.listed as usize - 1;
                near |= phase.abs_diff(slot * SLOT) < 1500;
                if hit {
                    let when = list.slots[slot].asked.load(Relaxed);
                    asked |= when != 0 && when <= time && time - when < 4000;
                }
            }
        }
        if hit {
            self.counts.hits += f64::from(scale) * f64::from(asked);
        } else {
            self.counts.misses += f64::from(scale);
            self.counts.near += f64::from(scale) * f64::from(near);
        }
        let v = &mut line.visits[found.unwrap_or(weak)];
        let weight = (scale * if hit { (256 * HIT / EVERY) as f32 } else { 256.0 }).round() as u16;
        if found.is_some() {
            v.phase = ((7 * v.phase as usize + phase / 4 + 4) / 8) as u16;
            v.weight = v.weight.saturating_add(weight);
        } else {
            v.phase = (phase / 4) as u16;
            // Extra instruction fetches share the weakest visit once all four are occupied.
            v.weight = if line.key & CODE != 0 { v.weight.saturating_add(weight) } else { weight };
        }
    }

    fn close(&mut self, frames: u64, period: f64) -> List {
        self.frames = self.frames * 0.85 + frames as f32;
        let threshold = self.frames * cut() * 256.0 / EVERY as f32;
        let mut list = List::default();
        list.slots.resize_with((period / SLOT as f64).ceil() as usize, Batch::default);
        if self.sweep_cuts {
            for _ in sweep::CUTS {
                let mut variant = List::default();
                variant.slots.resize_with(list.slots.len(), Batch::default);
                list.variants.push(variant);
            }
        }
        self.bits.fill(0);
        for i in 0..self.lines.len() {
            let key = self.lines[i].key & KEY;
            if key == 0 {
                continue;
            }
            let (_, word, bit) = self.hash(key);
            let line = &mut self.lines[i];
            if line.key >> 56 >= 9 {
                *line = Line::default();
                continue;
            }
            line.key += 1 << 56;
            self.bits[word] |= bit;
            list.known += 1;
            let code = line.key & CODE != 0;
            let publish = (!code || self.ask_code) && !list.slots.is_empty();
            if publish {
                for (variant, cut) in list.variants.iter_mut().zip(sweep::CUTS) {
                    variant.add(key, code, &mut line.visits, threshold * (cut * 4.0));
                }
                list.add(key, code, &mut line.visits, threshold);
            }
            for v in &mut line.visits {
                if !publish {
                    v.listed = 0;
                }
                v.weight = ((v.weight as u32 * 85 + 50) / 100) as u16;
            }
        }
        list
    }
}

#[derive(Default)]
struct Exchange {
    boundaries: Vec<sweep::Boundary>,
    clock: Clock,
    changes: Vec<Point>,
    period: f64,
    list: Arc<List>,
    counts: Counts,
    through: u64,
}

#[derive(Default)]
pub(super) struct Learner {
    shared: Option<Arc<Mutex<Exchange>>>,
    history: VecDeque<Point>,
    changes: Vec<Point>,
    model: Option<Model>,
    list: Arc<List>,
    period: f64,
    round: Option<Instant>,
    frame: u64,
    scan: Option<Instant>,
    pub(super) extra: HashMap<i32, Ring>,
    samples: super::Samples,
    pending: Vec<(u64, u64, Event, bool, f32)>,
    report: Option<sweep::Report>,
    cuts: bool,
    meter: Option<(Instant, f64)>,
    received: u64,
    index: usize,
    through: u64,
    lost: u64,
    /// The last frame with samples, while none are taken.
    paused: Option<u64>,
}

/// How often a line has to be missed at its moment, per frame, to be asked for: `PENGVIN_DELANTE_CORTE`, 0.25 without it.
fn cut() -> f32 {
    static CUT: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *CUT.get_or_init(|| {
        let cut = std::env::var("PENGVIN_DELANTE_CORTE").ok().and_then(|text| text.trim().parse().ok());
        cut.filter(|cut| (0.02..=4.0).contains(cut)).unwrap_or(0.25)
    })
}

fn selected(name: &str, sources: &str) -> bool {
    sources != "sim" && (name.starts_with("title thread") || sources == "todo" && name.starts_with("title rec"))
}

impl Learner {
    pub(super) fn reset(&mut self) {
        // Dropping the owner stops the reader, even if learning is restarted immediately.
        *self = Self::default();
    }

    fn discover(&mut self, code: bool, workers: usize) {
        if self.scan.is_some_and(|t| t.elapsed().as_secs() < 2) {
            return;
        }
        self.scan = Some(Instant::now());
        // Threads named "title rec" touch mostly new data every frame, so they only join on request.
        let sources = std::env::var("PENGVIN_DELANTE_FUENTES").unwrap_or_default();
        if sources.trim() == "sim" {
            return;
        }
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return };
        let mut found = Vec::new();
        for task in tasks.flatten() {
            let Ok(tid) = task.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            let Ok(name) = std::fs::read_to_string(task.path().join("comm")) else {
                continue;
            };
            if !selected(&name, sources.trim()) || LANE.iter().any(|lane| lane.tid.load(Acquire) == tid)
            {
                continue;
            }
            found.push(tid);
            if !self.extra.contains_key(&tid) {
                let rings = workers + self.extra.len();
                match Ring::open(tid, code, rings).and_then(|mut ring| {
                    ring.start(rings + 1)?;
                    Ok(ring)
                }) {
                    Ok(ring) => { self.extra.insert(tid, ring); }
                    Err(error) => super::refused(error, rings, "D1/20"),
                }
            }
        }
        self.extra.retain(|tid, _| found.contains(tid));
    }

    pub(super) fn poll(&mut self, clock: Clock, code: bool, workers: usize) {
        self.meter.get_or_insert_with(|| (Instant::now(), cpu_seconds()));
        if self.shared.is_none() {
            let mode = std::env::var("PENGVIN_DELANTE_BARRE").unwrap_or_default();
            self.cuts = mode.trim() == "2";
            if self.cuts || mode.trim() == "1" {
                self.report = Some(sweep::Report::new(self.cuts));
            }
        }
        let shared = self.shared.get_or_insert_with(|| {
            let shared = Arc::new(Mutex::new(Exchange::default()));
            let schedule = self.report.as_ref().map(|_| sweep::Schedule::new(self.cuts, unsafe { _rdtsc() }));
            let weak = Arc::downgrade(&shared);
            if let Err(error) = std::thread::Builder::new().name("title warm ahead".into()).spawn(move || run(weak, schedule)) {
                tracing::warn!(%error, "warm ahead: no reader");
            }
            shared
        });
        {
            let mut state = shared.lock().unwrap();
            state.clock = clock;
            if let Some(report) = &mut self.report {
                for boundary in state.boundaries.drain(..) {
                    report.start(boundary);
                }
            }
            self.period = state.period;
            self.through = state.through;
            std::mem::swap(&mut self.changes, &mut state.changes);
        }
        self.history.extend(self.changes.drain(..));
        let now = clock.at(unsafe { _rdtsc() }) / 1000;
        while self.history.get(1).is_some_and(|point| point.time + 200_000 < now) {
            self.history.pop_front();
        }
        let mut pending = std::mem::take(&mut self.pending);
        pending.retain(|&(ns, address, event, sim, weight)| {
            if ns / 1000 > self.through {
                return true;
            }
            self.date(ns, address, event, sim, weight);
            false
        });
        self.pending = pending;
        self.discover(code, workers);
        let mut samples = std::mem::take(&mut self.samples);
        let mut extra = std::mem::take(&mut self.extra);
        for ring in extra.values_mut() {
            ring.read(&mut samples, &mut self.lost);
            for (time, address, event, weight) in samples.drain(..) {
                self.received += 1;
                self.date(time, address, event, false, weight);
            }
        }
        self.samples = samples;
        self.extra = extra;
    }

    #[cfg(test)]
    pub(super) fn sample(&mut self, ns: u64, address: u64, event: Event) {
        self.weighted(ns, address, event, 1.0);
    }

    pub(super) fn weighted(&mut self, ns: u64, address: u64, event: Event, weight: f32) {
        self.received += 1;
        self.date(ns, address, event, true, weight);
    }

    fn date(&mut self, ns: u64, address: u64, event: Event, sim: bool, weight: f32) {
        let time = ns / 1000;
        // A ring can already contain samples from a frame whose first job has not reached us yet.
        if self.shared.is_some() && time > self.through {
            if self.pending.len() < SIZE {
                self.pending.push((ns, address, event, sim, weight));
            }
            return;
        }
        // Consecutive records from one ring usually share a clock interval.
        if self.index == 0 || self.history.get(self.index - 1).is_none_or(|p| p.time > time)
            || self.history.get(self.index).is_some_and(|p| p.time <= time)
        {
            self.index = self.history.partition_point(|p| p.time <= time);
        }
        let index = self.index;
        if index == 0 {
            return;
        }
        let point = self.history[index - 1];
        if sim && let Some(report) = &mut self.report {
            report.sample(point.frame, event, weight);
        }
        let key = (address >> 6) | if matches!(event, Event::Code) { CODE } else { 0 };
        self.model
            .get_or_insert_with(|| Model::new(SIZE))
            .record(&self.list, time, point.at(time) as usize, key, matches!(event, Event::Hit), weight);
    }

    /// No more samples for now. The next [`Self::publish`] closes the round with the frames until here.
    pub(super) fn pause(&mut self) {
        self.paused = self.history.back().map(|point| point.frame);
    }

    /// Samples again: the frames without them count for nothing.
    pub(super) fn resume(&mut self) {
        self.paused = None;
        self.round = Some(Instant::now());
        self.frame = self.history.back().map_or(self.frame, |point| point.frame);
    }

    pub(super) fn publish(&mut self) {
        if let Some((since, cpu)) = self.meter && since.elapsed().as_secs() >= 4 {
            let elapsed = since.elapsed().as_secs_f64();
            let used = cpu_seconds();
            tracing::info!(
                busy_pct = (used - cpu) * 100.0 / elapsed,
                samples_per_second = (self.received as f64 / elapsed) as u64,
                "warm learner"
            );
            self.received = 0;
            self.meter = Some((Instant::now(), used));
        }
        if let Some(report) = &mut self.report {
            report.log();
        }
        let Some(model) = &mut self.model else { return };
        model.flush(&self.list);
        model.sweep_cuts = self.cuts;
        model.ask_code = MODE.load(Relaxed) & ASK_CODE != 0;
        let round = self.round.get_or_insert_with(Instant::now);
        if self.paused.is_none() && round.elapsed().as_millis() < 500 || self.period == 0.0 {
            return;
        }
        *round = Instant::now();
        let frame = self.paused.unwrap_or_else(|| self.history.back().unwrap().frame);
        if frame <= self.frame {
            return;
        }
        self.list = Arc::new(model.close(frame - self.frame, self.period));
        self.frame = frame;
        let mut state = self.shared.as_ref().unwrap().lock().unwrap();
        state.list = self.list.clone();
        let counts = std::mem::take(&mut model.counts);
        state.counts.misses += counts.misses;
        state.counts.near += counts.near;
        state.counts.hits += counts.hits;
        state.counts.extra_lost += std::mem::take(&mut self.lost);
    }
}

fn cpu_seconds() -> f64 {
    unsafe {
        let mut t = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t);
        t.tv_sec as f64 + t.tv_nsec as f64 * 1e-9
    }
}

fn run(owner: std::sync::Weak<Mutex<Exchange>>, mut sweep: Option<sweep::Schedule>) {
    pin(true);
    let (_, nice) = pengvin_linux::thread::raise_current(-5);
    let slack = pengvin_linux::thread::set_timer_slack_ns(1000);
    tracing::info!(nice, ?slack, "warm ahead: tracking job starts");
    let mut watch = Watch::default();
    for (next, lane) in watch.next.iter_mut().zip(&LANE) {
        *next = lane.at.load(Acquire);
    }
    let mut cursor = Cursor::default();
    let (mut since, mut cpu, mut frame, mut asked) = (Instant::now(), cpu_seconds(), 0, 0usize);
    let supported = waitpkg();
    while let Some(shared) = owner.upgrade() {
        let mode = MODE.load(Relaxed);
        if mode & LEARN == 0 {
            std::thread::sleep(Duration::from_millis(3));
            continue;
        }
        let began = Instant::now();
        let mut gap = 0;
        let (clock, list) = {
            let state = shared.lock().unwrap();
            (state.clock, state.list.clone())
        };
        if clock.mult != 0 {
            let through = clock.at(unsafe { _rdtsc() }) / 1000;
            let now = watch.poll(clock);
            {
                let mut state = shared.lock().unwrap();
                state.period = watch.period;
                state.through = through;
                if !list.slots.is_empty() && let Some(schedule) = &mut sweep {
                    for point in &watch.changes {
                        if let Some(boundary) = schedule.advance(point.frame, point.time) {
                            state.boundaries.push(boundary);
                            if schedule.changed() {
                                cursor = Cursor::default();
                            }
                        }
                    }
                }
                state.changes.append(&mut watch.changes);
            }
            let (active, advance) = match &sweep {
                Some(s) => (list.variants.get(s.index).unwrap_or(&list), s.lead()),
                None => (&*list, if mode & ASK != 0 { lead(mode) } else { 0 }),
            };
            if advance != 0 {
                asked += cursor.issue(active, watch.point, now, watch.period, advance, prefetch);
                if !active.slots.is_empty() {
                    gap = cursor.gap(watch.point, now, watch.period, advance);
                }
            } else {
                cursor = Cursor::default();
            }
        }
        if since.elapsed().as_secs() >= 4 {
            let elapsed = since.elapsed().as_secs_f64();
            let counts = std::mem::take(&mut shared.lock().unwrap().counts);
            let frames = watch.point.frame - frame;
            let used = cpu_seconds();
            tracing::info!(
                fps = frames as f64 / elapsed,
                period_ms = watch.period / 1000.0,
                marks = watch.count,
                error_ms = watch.error / watch.corrections.max(1) as f64 / 1000.0,
                known = list.known,
                listed = list.total,
                asked_frame = asked as u64 / frames.max(1),
                missed_near_pct = counts.near * 100.0 / counts.misses.max(1.0),
                l3_hits = counts.hits,
                extra_lost = counts.extra_lost,
                busy_pct = (used - cpu) * 100.0 / elapsed,
                "warm ahead"
            );
            (since, cpu, frame, asked) = (Instant::now(), used, watch.point.frame, 0);
            watch.error = 0.0;
            watch.corrections = 0;
        }
        drop(list);
        rest(began, gap, clock, supported);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noisy_marks_follow_variable_frames_and_expire() {
        let mut watch = Watch::default();
        let mut time = 0;
        for i in 0..300 {
            watch.job(time, START);
            watch.job(time + 500, START);
            for j in 1..=8 {
                watch.job(time + j * 1500 + (i * 73 + j * 97) % 401, j as u32);
            }
            time += 15000 + i * 241 % 3500;
        }
        assert_eq!((watch.point.frame, watch.count), (300, 8));
        println!("mean error {:.2} us", watch.error / watch.corrections as f64);
        assert!(watch.corrections > 1000 && watch.error / (watch.corrections as f64) < 300.0);
        for _ in 0..9 {
            watch.job(time, START);
            time += 16000;
        }
        assert_eq!(watch.count, 0);
    }

    #[test]
    fn extra_sources() {
        for (setting, thread, rec) in [("", true, false), ("sim", false, false), ("todo", true, true)] {
            assert_eq!(selected("title thread 1", setting), thread);
            assert_eq!(selected("title rec 2", setting), rec);
            assert!(!selected("title warm", setting));
        }
    }

    #[test]
    fn long_frame_and_late_restart() {
        let mut list = List::default();
        list.slots.resize_with(80, Batch::default);
        for (i, slot) in list.slots.iter_mut().enumerate() {
            slot.lines.push(i as u64);
        }
        let mut cursor = Cursor::default();
        let first = Point { time: 0, frame: 1, phase: 0.0 };
        assert_eq!(cursor.issue(&list, first, 10_000, 10_000.0, 1000, |_| {}), 89);
        assert_eq!(cursor.issue(&list, first, 14_000, 10_000.0, 1000, |_| {}), 0);
        let next = Point { time: 16_000, frame: 2, phase: 0.0 };
        let mut got = Vec::new();
        cursor.issue(&list, next, 16_000, 10_000.0, 1000, |key| got.push(key));
        assert_eq!(got, (0..9).collect::<Vec<_>>());
    }

    #[test]
    #[ignore]
    fn learner_load() {
        let mut learner = Learner { model: Some(Model::new(SIZE)), period: 16667.0, ..Learner::default() };
        for i in 0..400 {
            learner.history.push_back(Point { time: i * 500, frame: i / 33, phase: (i % 33 * 500) as f64 });
        }
        let mut seed = 42u64;
        let wall = Instant::now();
        let cpu = cpu_seconds();
        for round in 0..5 {
            let start = cpu_seconds();
            for i in 0..1_500_000 {
                if i % 9000 == 0 {
                    learner.model.as_mut().unwrap().flush(&learner.list);
                    let due = Duration::from_nanos((round * 1_500_000 + i) * 1000 / 3);
                    if let Some(wait) = due.checked_sub(wall.elapsed()) {
                        std::thread::sleep(wait);
                    }
                }
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let key = 1 + (seed >> 32) * 700_000 / (1 << 32);
                learner.sample((i % 600_000) * 333, key << 6, Event::Miss);
            }
            learner.model.as_mut().unwrap().flush(&learner.list);
            learner.list = Arc::new(learner.model.as_mut().unwrap().close(30, learner.period));
            println!("round {round}: {} known, {:.2}% CPU", learner.list.known, (cpu_seconds() - start) * 200.0);
        }
        let elapsed = wall.elapsed().as_secs_f64();
        println!("{:.0} samples/s, {:.2}% CPU", learner.received as f64 / elapsed, (cpu_seconds() - cpu) * 100.0 / elapsed);
    }

    #[test]
    fn wrap_jump_and_limit() {
        let mut list = List::default();
        list.slots.resize_with(80, Batch::default);
        for (i, slot) in list.slots.iter_mut().enumerate() {
            slot.lines.push(i as u64);
        }
        list.slots[32].lines = vec![32; LIMIT + 1];
        let mut cursor = Cursor::default();
        let mut got = Vec::new();
        let mut issue = |frame, phase| cursor.issue(&list, Point { time: 0, frame, phase }, 0, 10000.0, 1000, |key| got.push(key));
        assert_eq!(issue(1, 0.0), 9);
        assert_eq!(issue(1, 5000.0), LIMIT);
        assert_eq!(issue(1, 5000.0), 40);
        assert_eq!(issue(1, 4000.0), 0);
        assert_eq!(issue(1, 9500.0), 36);
        assert_eq!(issue(2, 0.0), 4);
        assert_eq!(&got[LIMIT + 80..], &(0..9).collect::<Vec<_>>());
    }

    #[test]
    fn thresholds_share_the_same_weights_and_decay_once() {
        let mut model = Model::new(64);
        model.sweep_cuts = true;
        model.lines[0].key = 42;
        model.lines[0].visits[0].weight = 64;
        let list = model.close(EVERY, 16000.0);
        assert_eq!(list.variants.iter().map(|v| v.total).collect::<Vec<_>>(), [1, 1, 0, 0, 0]);
        assert_eq!(model.lines[0].visits[0].weight, 54);
        assert_eq!(list.total, 0);
    }

    #[test]
    fn code_learns_before_enabled_and_cools() {
        let mut learner = Learner { model: Some(Model::new(64)), ..Learner::default() };
        learner.history.push_back(Point { time: 100, phase: 0.0, frame: 1 });
        for i in 0..18 {
            learner.sample((100 + (i % 9) * 1700) * 1000, (42 << 6) + 35, Event::Code);
        }
        let model = learner.model.as_mut().unwrap();
        model.flush(&learner.list);
        let off = model.close(30, 16000.0);
        assert_eq!((off.known, off.total), (1, 0));
        model.ask_code = true;
        let hot = model.close(30, 16000.0);
        assert_eq!(hot.total, 11);
        for (i, slot) in hot.slots.iter().enumerate() {
            assert_eq!(slot.lines.contains(&42), i % 12 == 0);
        }
        for _ in 0..6 {
            model.close(30, 16000.0);
        }
        let cool = model.close(30, 16000.0);
        assert_eq!((cool.known, cool.total), (1, 0));
    }

    #[test]
    fn two_visits_hits_and_expiry() {
        let mut model = Model::new(64);
        let empty = List::default();
        model.record(&empty, 100, 100, 42, true, 1.0);
        model.flush(&empty);
        assert_eq!(model.close(1, 16000.0).known, 0);
        for phase in [1000, 1200, 8000, 8100] {
            model.record(&empty, phase, phase as usize, 42, false, 1.0);
        }
        model.flush(&empty);
        let list = model.close(30, 16000.0);
        assert_eq!(list.total, 2);
        list.slots[8].asked.store(100, Relaxed);
        model.record(&list, 1100, 1100, 42, true, 1.0);
        model.flush(&list);
        assert_eq!(model.counts.hits, 1.0);
        assert_eq!(model.close(30, 16000.0).total, 2);
        for _ in 0..8 {
            model.close(30, 16000.0);
        }
        assert_eq!(model.close(30, 16000.0).known, 0);
    }

    #[test]
    fn a_sample_can_arrive_before_the_frame_notice() {
        let shared = Arc::new(Mutex::new(Exchange::default()));
        let mut learner = Learner {
            shared: Some(shared.clone()),
            model: Some(Model::new(64)),
            scan: Some(Instant::now()),
            ..Learner::default()
        };
        learner.sample(17_000_000, 42 << 6, Event::Miss);
        assert_eq!(learner.pending.len(), 1);
        {
            let mut state = shared.lock().unwrap();
            state.changes.push(Point {
                frame: 2,
                phase: 0.0,
                time: 16000,
            });
            state.through = 18000;
        }
        learner.poll(Clock::default(), false, 0);
        assert!(learner.pending.is_empty());
        learner.model.as_mut().unwrap().flush(&learner.list);
        let list = learner.model.as_mut().unwrap().close(2, 16000.0);
        assert_eq!(list.slots[8].lines, [42]);
        assert_eq!([640, 1664, 2688, 4736].map(lead), [1000, 500, 2000, 3000]);
    }

    #[test]
    fn publication_during_a_pass() {
        let shared = Mutex::new(Exchange::default());
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let old = shared.lock().unwrap().list.clone();
                barrier.wait();
                barrier.wait();
                assert_eq!(old.total, 0);
                assert_eq!(shared.lock().unwrap().list.total, 100);
            });
            barrier.wait();
            for total in 1..=100 {
                shared.lock().unwrap().list = Arc::new(List { total, ..List::default() });
            }
            barrier.wait();
        });
    }

    #[test]
    #[ignore = "wall clock comparison on a slow core"]
    fn reader_load() {
        let _ = pengvin_linux::thread::set_timer_slack_ns(1000);
        let supported = waitpkg();
        let start = Instant::now();
        let ticks = unsafe { _rdtsc() };
        std::thread::sleep(Duration::from_millis(20));
        let span = unsafe { _rdtsc() } - ticks;
        let clock = Clock { mult: ((start.elapsed().as_nanos() << 32) / span as u128) as u64, shift: 32, zero: 0 };
        let list = List {
            slots: (0..128).map(|_| Batch { lines: (1..=320).collect(), ..Batch::default() }).collect(),
            ..List::default()
        };
        for adaptive in [false, true, true, false] {
            let mut cursor = Cursor::default();
            let mut watch = Watch::default();
            let mut asked = 0;
            let epoch = clock.at(unsafe { _rdtsc() }) / 1000;
            let start = Instant::now();
            let cpu = cpu_seconds();
            while start.elapsed().as_secs() < 1 {
                let began = Instant::now();
                let now = watch.poll(clock);
                let frame = (now - epoch) / 16000;
                let point = Point { time: epoch + frame * 16000, phase: 0.0, frame: frame + 1 };
                asked += cursor.issue(&list, point, now, 16000.0, 1000, |line| { std::hint::black_box(line); });
                let gap = if adaptive { cursor.gap(point, now, 16000.0, 1000) } else { 0 };
                rest(began, gap, clock, supported);
            }
            let busy = (cpu_seconds() - cpu) * 100.0 / start.elapsed().as_secs_f64();
            println!("adaptive={adaptive} waitpkg={supported} busy={busy:.3}% asked={asked}");
            assert!(asked > 2_500_000);
        }
    }

    #[test]
    fn sampled_walk_is_early() {
        let mut learner = Learner {
            model: Some(Model::new(8192)),
            ..Learner::default()
        };
        let mut watch = Watch::default();
        let mut cursor = Cursor::default();
        let mut asked = vec![0; 4001];
        let mut good = 0;
        let mut seed = 7u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed >> 32
        };
        let mut start = 0;
        for frame in 0..330 {
            start += 15000 + random() % 2001;
            watch.job(start, START);
            watch.job(start + 1000 + frame * 11 % 100, 1);
            learner.history.extend(watch.changes.drain(..));
            for t in (1200..16000).step_by(30) {
                cursor.issue(&learner.list, watch.point, start + t, watch.period, 1000, |key| {
                    asked[key as usize] = start + t
                });
            }
            for key in 1..=4000 {
                // Twelve independent uniforms give about 300 us standard deviation.
                let noise: u64 = (0..12).map(|_| random() % 301).sum();
                let time = start + 3000 + key * 2 + noise - 1800;
                if frame >= 300 && (100..=3000).contains(&time.saturating_sub(asked[key as usize])) {
                    good += 1;
                }
                if random() % EVERY == 0 {
                    learner.sample(time * 1000, key << 6, Event::Miss);
                }
            }
            if frame % 30 == 29 {
                learner.model.as_mut().unwrap().flush(&learner.list);
                learner.list = Arc::new(learner.model.as_mut().unwrap().close(30, watch.period));
            }
        }
        println!("early {good}/120000");
        assert!(good > 108000);
    }

    /// The allowed test CPUs are slow cores. Sample the training walk in software in place of core PEBS.
    #[test]
    #[ignore = "short timing experiment on two separate L2 groups"]
    fn real_chain() {
        use std::arch::x86_64::{_mm_clflush, _mm_mfence};
        use std::sync::mpsc;
        const N: usize = 40000;
        #[repr(align(64))]
        #[derive(Clone, Copy)]
        struct Link(usize);
        let mut links = vec![Link(0); N];
        let mut order: Vec<_> = (0..N).collect();
        let mut seed = 43u64;
        for i in (1..N).rev() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            order.swap(i, (seed >> 32) as usize % (i + 1));
        }
        for i in 0..N {
            links[order[i]].0 = order[(i + 1) % N];
        }
        let base = links.as_ptr() as u64 >> 6;
        let begin = Instant::now();
        let ticks = unsafe { _rdtsc() };
        std::thread::sleep(Duration::from_millis(20));
        let span = unsafe { _rdtsc() } - ticks;
        let mult = ((begin.elapsed().as_nanos() << 32) / span as u128) as u64;
        let clock = Clock { mult, shift: 32, zero: 0 };
        let (tx, rx) = mpsc::channel::<Vec<(u64, u64)>>();
        let enabled = AtomicU64::new(0);
        let mut times = [Vec::new(), Vec::new()];
        let bind = |cpu| unsafe {
            let mut set = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut set);
            assert_eq!(libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set), 0);
        };
        std::thread::scope(|scope| {
            let active = &enabled;
            let reader = scope.spawn(move || {
                bind(16);
                let _ = pengvin_linux::thread::set_timer_slack_ns(1000);
                let mut watch = Watch::default();
                let mut cursor = Cursor::default();
                let mut learner = Learner {
                    model: Some(Model::new(1 << 17)),
                    ..Learner::default()
                };
                let mut asked = 0;
                loop {
                    let now = watch.poll(clock);
                    learner.history.extend(watch.changes.drain(..));
                    match rx.try_recv() {
                        Ok(samples) => {
                            for (time, address) in samples {
                                learner.sample(time, address, Event::Miss);
                            }
                            if watch.point.frame % 30 == 0 {
                                learner.model.as_mut().unwrap().flush(&learner.list);
                                learner.list = Arc::new(learner.model.as_mut().unwrap().close(30, watch.period));
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => return (learner.list.total, asked),
                        _ => {}
                    }
                    if watch.point.frame != 0 && active.load(Acquire) == watch.point.frame {
                        asked += cursor.issue(&learner.list, watch.point, now, watch.period, 2000, prefetch);
                    } else {
                        cursor = Cursor::default();
                    }
                    std::thread::sleep(Duration::from_micros(20));
                }
            });
            bind(12);
            let epoch = Instant::now();
            let wait = |at: Duration| {
                if let Some(rest) = at.checked_sub(epoch.elapsed()) {
                    std::thread::sleep(rest);
                }
            };
            for frame in 0..210 {
                let start = Duration::from_nanos(frame as u64 * 1_000_000_000 / 60);
                wait(start);
                for link in &links {
                    unsafe { _mm_clflush(std::ptr::from_ref(link).cast()) };
                }
                unsafe { _mm_mfence() };
                let on = frame >= 120 && frame % 2 == 1;
                enabled.store(if on { frame as u64 + 1 } else { 0 }, Release);
                super::super::note(START, true, None);
                let mark = Instant::now();
                std::thread::sleep(Duration::from_millis(1));
                super::super::note(1234, true, None);
                if let Some(rest) = Duration::from_millis(4).checked_sub(mark.elapsed()) {
                    std::thread::sleep(rest);
                }
                let mut samples = Vec::with_capacity(3100);
                let mut at = order[0];
                let began = Instant::now();
                if frame < 120 {
                    for i in 0..N {
                        if (i + frame) % 13 == 0 {
                            samples.push((unsafe { _rdtsc() }, (base + at as u64) << 6));
                        }
                        at = links[at].0;
                    }
                    for sample in &mut samples {
                        sample.0 = clock.at(sample.0);
                    }
                    tx.send(samples).unwrap();
                } else {
                    for _ in 0..N {
                        at = links[at].0;
                    }
                    std::hint::black_box(at);
                    times[on as usize].push(began.elapsed().as_nanos());
                }
                assert_eq!(at, order[0]);
                super::super::note(5678, true, None);
            }
            drop(tx);
            let (listed, asked) = reader.join().unwrap();
            println!("listed {listed}, asked {asked}");
            assert!(listed > 35000 && asked > N);
        });
        let [off, on] = times.map(|mut runs| {
            runs.sort_unstable();
            runs[runs.len() / 2] as f64 / N as f64
        });
        println!("median ns/link off {off:.2}, on {on:.2}, saved {:.2}%", 100.0 * (1.0 - on / off));
    }
}
