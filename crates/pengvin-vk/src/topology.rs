use std::cell::Cell;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use pengvin_linux::cpu::{self, CpuSet, Kind, Placement, Why};
use pengvin_linux::thread::{self, Class, Info};

pub const SIM_WORKERS: u32 = 8;
pub const RENDER_WORKERS: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    #[default]
    Split,
    All,
}

pengvin_core::choices!(Affinity {
    Affinity::Split => "Split",
    Affinity::All => "All cores",
});

/// Which of our threads between the title and the card run on the fast cores of a processor that has two kinds
/// (`display.send_cores`). The others keep to the slow ones, where they take no time from the title's threads: every
/// piece of work for the card passes through them, so a slow one can leave the card with nothing to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendCores {
    #[default]
    Slow,
    /// The one that sends, and those that feed title memory to the card with it.
    Sender,
    /// Those, and all others the card or the screen waits for.
    All,
}

pengvin_core::choices!(rows SendCores {
    SendCores::Slow => "Como viene",
    SendCores::Sender => "Solo el envío",
    SendCores::All => "Todos",
});

impl SendCores {
    fn moves(self, class: Option<Class>, name: &str) -> bool {
        class == Some(Class::Present)
            && match self {
                SendCores::Slow => false,
                SendCores::Sender => name == "pengvin-send" || name.starts_with("pengvin-feed"),
                SendCores::All => true,
            }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub affinity: Affinity,
    pub why: Why,
    pub sim: Option<CpuSet>,
    pub sim_workers: Option<[CpuSet; SIM_WORKERS as usize]>,
    pub render: Option<CpuSet>,
    pub render_workers: Option<[CpuSet; RENDER_WORKERS as usize]>,
    pub feed: Option<CpuSet>,
    pub workers: Option<CpuSet>,
}

impl Plan {
    pub fn from(affinity: Affinity, placement: &Placement) -> Plan {
        let sides = matches!(placement.why, Why::Domains { .. } | Why::Domain(_));
        let sim = sides.then_some(placement.sim);
        let workers = placement.partitioned().then_some(placement.workers);
        let apart = matches!(placement.why, Why::Domains { .. });
        let (sim, render, feed, workers) = match affinity {
            Affinity::Split => {
                let render = sides.then_some(placement.render);
                (sim, render, if apart { render } else { workers }, workers)
            }
            Affinity::All => (None, None, None, None),
        };
        Plan {
            affinity,
            why: placement.why,
            sim,
            sim_workers: None,
            render,
            render_workers: None,
            feed,
            workers,
        }
    }

    fn give_each_worker_a_core(&mut self, host: &cpu::Topology) {
        let (Why::Domains { .. }, Some(sim), Some(render)) = (self.why, self.sim, self.render) else {
            return;
        };
        let Ok(sim) = host.cores(&sim).try_into() else {
            return;
        };
        self.sim_workers = Some(sim);
        self.render_workers = host.cores(&render).first_chunk().copied();
    }

    fn split_small_caches(&mut self, host: &cpu::Topology, placement: &Placement) {
        if self.affinity != Affinity::Split || self.why != Why::TooSmall || host.l3.len() < 4 {
            return;
        }
        let all = placement.all();
        let width = host.l3[0].cpus.len();
        if all != host.online() || width < cpu::MIN_TITLE_CPUS / 2 {
            return;
        }
        let mut seen = CpuSet::new();
        for domain in &host.l3 {
            let set = domain.cpus;
            if set.len() != width || !seen.and(&set).is_empty() {
                return;
            }
            for cpu in host.cpus.iter().filter(|cpu| set.contains(cpu.id)) {
                if cpu.kind != cpu::Kind::Only || !cpu.siblings.without(&set).is_empty() {
                    return;
                }
            }
            seen = seen.or(&set);
        }
        if seen != all {
            return;
        }
        let groups = [host.l3[0].cpus, host.l3[1].cpus];
        let sim = groups[0].or(&groups[1]);
        self.sim_workers = Some(std::array::from_fn(|i| groups[i * groups.len() / SIM_WORKERS as usize]));
        self.sim = Some(sim);
        self.render = Some(all.without(&sim));
    }

    pub fn shares_render_workers(&self) -> bool {
        self.sim_workers.is_some() && self.render_workers.is_some()
    }

    pub fn ours(&self, class: Option<Class>) -> Option<CpuSet> {
        match class {
            Some(Class::Present) => self.feed,
            _ => self.workers,
        }
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cpus = |set: Option<CpuSet>| set.map_or_else(|| "unpinned".to_string(), |set| set.to_string());
        let each = |cores: Option<&[CpuSet]>| {
            cores.map_or_else(String::new, |cores| {
                let cores: Vec<_> = cores.iter().map(CpuSet::to_string).collect();
                format!(" (one worker on each of {})", cores.join(" "))
            })
        };
        write!(
            f,
            "{:?} ({:?}): the title's simulation {}{}, its render workers {}{}, our feed {}, our workers {}",
            self.affinity,
            self.why,
            cpus(self.sim),
            each(self.sim_workers.as_ref().map(|cores| &cores[..])),
            cpus(self.render),
            each(self.render_workers.as_ref().map(|cores| &cores[..])),
            cpus(self.feed),
            cpus(self.workers),
        )
    }
}

pub fn plan() -> &'static Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    PLAN.get_or_init(|| {
        let (host, placement) = cpu::host();
        let mut plan = Plan::from(crate::settings::settings().affinity, placement);
        plan.give_each_worker_a_core(host);
        plan.split_small_caches(host, placement);
        plan
    })
}

static WORKERS: Mutex<Vec<(i32, &'static CpuSet)>> = Mutex::new(Vec::new());

pub fn pin_title_worker(core: &'static CpuSet) -> io::Result<()> {
    let tid = pengvin_linux::sys::tid() as i32;
    let mut workers = WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    match workers.iter_mut().find(|(worker, _)| *worker == tid) {
        Some((_, cpus)) => *cpus = core,
        None => workers.push((tid, core)),
    }
    cpu::pin_current(core)
}

pub fn pin_title_thread(tid: i32, side: &CpuSet) -> io::Result<()> {
    let tid = if tid == 0 { pengvin_linux::sys::tid() as i32 } else { tid };
    let workers = WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    let core = workers.iter().find(|(worker, core)| *worker == tid && core.without(side).is_empty());
    cpu::pin(tid, core.map_or(side, |(_, core)| core))
}

pub fn pin_title_driver() -> io::Result<()> {
    plan().sim.as_ref().map_or(Ok(()), cpu::pin_current)
}

pub fn pin_free_thread(tid: i32, side: &CpuSet) -> io::Result<()> {
    let workers = WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    if workers.iter().any(|(worker, _)| *worker == tid) {
        return Ok(());
    }
    cpu::pin(tid, side)
}

pub fn worker_cpus() -> Option<CpuSet> {
    plan().workers
}

static SEND_CORES: AtomicU8 = AtomicU8::new(0);
/// Our threads moved to the fast cores, and the CPUs each had before. Its lock is the turn between a thread's own pin at
/// its start and [`set_send_cores`].
static MOVED: Mutex<Vec<(u32, CpuSet)>> = Mutex::new(Vec::new());

pub fn send_cores() -> SendCores {
    SendCores::at(SEND_CORES.load(Ordering::Relaxed).into())
}

/// The fast cores, where our threads were given the slow ones of a processor with both.
fn fast_cores() -> Option<CpuSet> {
    let (host, placement) = cpu::host();
    let plan = plan();
    (plan.why == Why::PerformanceCores && plan.workers.is_some())
        .then(|| host.of_kind(Kind::Performance).and(&placement.all()))
        .filter(|cpus| !cpus.is_empty())
}

/// Moves our threads between the title and the card to the cores of `cores`, live, or back to those each had; one that
/// starts later follows.
pub fn set_send_cores(cores: SendCores) {
    let mut homes = MOVED.lock().unwrap_or_else(|e| e.into_inner());
    SEND_CORES.store(cores as u8, Ordering::Relaxed);
    let Some(fast) = fast_cores() else {
        tracing::info!(?cores, "send cores set: this processor's cores are not of two kinds, so no thread moves");
        return;
    };
    let (mut to_fast, mut back, mut failed) = (0, 0, 0);
    let mut before = std::mem::take(&mut *homes);
    for one in thread::live().filter(|one| one.class == Class::Present) {
        let Ok(now) = pengvin_linux::sys::affinity(one.tid as i32).map(CpuSet::from) else { continue };
        let home = before.iter().position(|&(tid, _)| tid == one.tid).map(|at| before.swap_remove(at).1);
        let done = if cores.moves(Some(one.class), one.name()) {
            homes.push((one.tid, home.unwrap_or(now)));
            to_fast += 1;
            cpu::pin(one.tid as i32, &fast)
        } else if now == fast && let Some(cpus) = home.or_else(|| plan().ours(Some(one.class))) {
            back += 1;
            cpu::pin(one.tid as i32, &cpus)
        } else {
            Ok(())
        };
        failed += usize::from(done.is_err());
    }
    tracing::info!(?cores, %fast, to_fast, back, failed, "send cores set");
}

static MAIN_ON_FAST: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The CPUs a main thread of the title had before it was kept to the fast cores.
    static MAIN_HOME: Cell<Option<CpuSet>> = const { Cell::new(None) };
}

/// Keeps the title's two main threads, its simulation and its drawing, to the fast cores (`display.main_on_fast`),
/// live: each moves as it begins its next frame. The kernel wakes a thread on any core that is idle, a slow one too,
/// and everything else of the frame waits for these two.
pub fn set_main_on_fast(on: bool) {
    let fast = fast_cores();
    MAIN_ON_FAST.store(on && fast.is_some(), Ordering::Relaxed);
    match fast {
        Some(fast) => tracing::info!(on, %fast, "main threads on the fast cores set"),
        None => tracing::info!(on, "main threads on the fast cores set: this processor's cores are not of two kinds, so none moves"),
    }
}

pub(crate) fn main_on_fast() -> bool {
    MAIN_ON_FAST.load(Ordering::Relaxed)
}

/// The calling thread, one of the title's two main ones, begins its part of a frame. Threads it starts do not take its
/// CPUs (`pengvin_linux::thread::spawn`).
pub(crate) fn main_thread() {
    let on = main_on_fast();
    let home = MAIN_HOME.get();
    if on == home.is_some() {
        return;
    }
    let moved = match home {
        Some(home) => cpu::pin_current(&home).map(|()| None),
        None => {
            let Some(fast) = fast_cores() else { return };
            pengvin_linux::sys::affinity(0).and_then(|now| cpu::pin_current(&fast).map(|()| Some(now.into())))
        }
    };
    match moved {
        Ok(home) => {
            MAIN_HOME.set(home);
            tracing::info!(on, tid = thread::tid(), "a main thread moved");
        }
        Err(error) => {
            MAIN_HOME.set(None);
            MAIN_ON_FAST.store(false, Ordering::Relaxed);
            tracing::warn!(%error, "a main thread could not be moved, so none is");
        }
    }
}

static CLEAR_FAST: AtomicBool = AtomicBool::new(false);

struct Saved {
    tid: u32,
    start_ns: u64,
    cpus: CpuSet,
}

static CLEARED: Mutex<Vec<Saved>> = Mutex::new(Vec::new());

fn slow_cores() -> Option<CpuSet> {
    let plan = plan();
    (plan.why == Why::PerformanceCores).then_some(plan.workers).flatten()
}

fn move_off_fast(cleared: &mut Vec<Saved>, tid: u32, slow: &CpuSet) -> bool {
    let Some(start_ns) = thread::info(tid).map(|info| info.start_ns) else {
        return false;
    };
    cleared.retain(|s| thread::info(s.tid).is_some_and(|info| info.start_ns == s.start_ns));
    if cleared.iter().any(|s| s.tid == tid) {
        return false;
    }
    let Ok(now) = pengvin_linux::sys::affinity(tid as i32).map(CpuSet::from) else {
        return false;
    };
    if now.without(slow).is_empty() {
        return false;
    }
    if cpu::pin(tid as i32, slow).is_ok() {
        cleared.push(Saved { tid, start_ns, cpus: now });
        return true;
    }
    false
}

/// Moves unpinned PengVIn helpers (`pengvin-feed-*`, `urgent-retile`, etc.) onto the slow cores
/// (`display.clear_fast`), live.
pub fn set_clear_fast(on: bool) {
    // Four slow cores cannot hold every helper at once (8P+4E): there they stay where they were.
    let slow = slow_cores().filter(|slow| (0..1024).filter(|&i| slow.contains(i)).count() >= 6);
    let active = on && slow.is_some();
    CLEAR_FAST.store(active, Ordering::Relaxed);
    let mut cleared = CLEARED.lock().unwrap_or_else(|e| e.into_inner());
    if !active {
        let mut restored = 0usize;
        for saved in cleared.drain(..) {
            if thread::info(saved.tid).is_some_and(|info| info.start_ns == saved.start_ns) {
                let _ = cpu::pin(saved.tid as i32, &saved.cpus);
                restored += 1;
            }
        }
        tracing::info!(on = false, restored, "clear fast cores set");
        return;
    }
    let slow = slow.unwrap();
    let mut moved = 0usize;
    let send = send_cores();
    for one in thread::live() {
        let helper = match one.class {
            Class::Present => !send.moves(Some(one.class), one.name()),
            Class::Io | Class::Compile | Class::Background => true,
            Class::Title { .. } | Class::TitleRecording | Class::Audio => false,
        };
        if helper {
            moved += usize::from(move_off_fast(&mut cleared, one.tid, &slow));
        }
    }
    tracing::info!(on = true, %slow, moved, "clear fast cores set");
}

static TITLE_BASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn set_title_base(base: usize) {
    TITLE_BASE.store(base, Ordering::Relaxed);
}

/// `PENGVIN_OFF_FAST=43c4370,2a8b840`: with `display.clear_fast`, the title's threads that start at these
/// offsets stay off the fast cores.
pub fn title_started(start: usize) {
    static CHOSEN: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
    let chosen = CHOSEN.get_or_init(|| {
        let set = std::env::var("PENGVIN_OFF_FAST").unwrap_or_default();
        set.split(',').filter_map(|v| usize::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok()).collect()
    });
    let offset = start.wrapping_sub(TITLE_BASE.load(Ordering::Relaxed));
    if !chosen.contains(&offset) || !CLEAR_FAST.load(Ordering::Relaxed) {
        return;
    }
    let Some(slow) = slow_cores() else { return };
    let mut cleared = CLEARED.lock().unwrap_or_else(|e| e.into_inner());
    let moved = move_off_fast(&mut cleared, thread::tid(), &slow);
    tracing::info!(offset = format_args!("{offset:#x}"), moved, "title thread off the fast cores");
}

pub fn pin_if_clear_fast() {
    if !CLEAR_FAST.load(Ordering::Relaxed) {
        return;
    }
    let Some(slow) = slow_cores() else { return };
    let tid = thread::tid();
    let me = thread::info(tid);
    if me.as_ref().is_some_and(|info| send_cores().moves(Some(info.class), info.name())) {
        return;
    }
    let mut cleared = CLEARED.lock().unwrap_or_else(|e| e.into_inner());
    move_off_fast(&mut cleared, tid, &slow);
}

static SIM_ON_FAST: AtomicBool = AtomicBool::new(false);
static SIM_HOMES: Mutex<Vec<Saved>> = Mutex::new(Vec::new());

/// Keeps the title's simulation workers (`title sim 0..7`) on the fast cores (`display.sim_on_fast`), live.
pub fn set_sim_on_fast(on: bool) {
    let mut homes = SIM_HOMES.lock().unwrap_or_else(|e| e.into_inner());
    let fast = fast_cores();
    let active = on && fast.is_some();
    SIM_ON_FAST.store(active, Ordering::Relaxed);
    homes.retain(|saved| thread::info(saved.tid).is_some_and(|info| info.start_ns == saved.start_ns));
    let (mut moved, mut failed) = (0usize, 0usize);
    for saved in homes.iter() {
        let target = if active { fast.as_ref().unwrap() } else { &saved.cpus };
        match cpu::pin(saved.tid as i32, target) {
            Ok(()) => moved += 1,
            Err(_) => failed += 1,
        }
    }
    tracing::info!(on = active, ?fast, moved, failed, "sim workers on the fast cores set");
}

fn sim_slice(tid: u32) {
    use pengvin_linux::wait::factors;
    if let Some(bits) = factors::mask() {
        let ns = if bits & factors::SHORT != 0 {
            100_000
        } else if bits & factors::QUARTER != 0 {
            250_000
        } else {
            500_000
        };
        let _ = pengvin_linux::sys::set_fair_slice(tid, ns);
    }
}

pub fn refresh_sim_slice() {
    let homes = SIM_HOMES.lock().unwrap_or_else(|e| e.into_inner());
    for saved in homes.iter() {
        if thread::info(saved.tid).is_some_and(|info| info.start_ns == saved.start_ns) {
            sim_slice(saved.tid);
        }
    }
}

pub fn note_sim_worker() {
    let mut homes = SIM_HOMES.lock().unwrap_or_else(|e| e.into_inner());
    let tid = thread::tid();
    sim_slice(tid);
    let Some(start_ns) = thread::info(tid).map(|info| info.start_ns) else { return };
    let Ok(now) = pengvin_linux::sys::affinity(0).map(CpuSet::from) else { return };
    homes.retain(|saved| saved.tid != tid || saved.start_ns == start_ns);
    if !homes.iter().any(|saved| saved.tid == tid) {
        homes.push(Saved { tid, start_ns, cpus: now });
    }
    if SIM_ON_FAST.load(Ordering::Relaxed) && let Some(fast) = fast_cores() {
        let _ = cpu::pin_current(&fast);
    }
}

pub fn pin_background_worker() {
    let mut homes = MOVED.lock().unwrap_or_else(|e| e.into_inner());
    let class = thread::current_class();
    let Some(mut cpus) = plan().ours(class) else {
        return;
    };
    let me = thread::info(thread::tid());
    if send_cores().moves(class, me.as_ref().map_or("", Info::name)) && let Some(fast) = fast_cores() {
        homes.push((thread::tid(), cpus));
        cpus = fast;
    }
    if let Err(e) = cpu::pin_current(&cpus) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, %cpus, "a thread of ours could not be pinned to its CPUs"));
    }
}

/// Pins a storage decompression worker to one slow core when a slow-core pool exists,
/// leaving the remaining slow cores free for audio, frame submission and overflowing title threads.
pub fn pin_dstorage_worker() {
    let Some(workers) = plan().workers else {
        return;
    };
    let cpus = match workers.iter().last() {
        Some(last) if workers.len() >= 2 => {
            let mut one = CpuSet::new();
            one.insert(last);
            one
        }
        _ => workers,
    };
    if let Err(e) = cpu::pin_current(&cpus) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, %cpus, "a dstorage worker could not be pinned to its CPU"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_threads_asked_for_go_to_the_fast_cores() {
        let present = Some(Class::Present);
        // (the choice, who sends, a feeder, a player of lists, a compiler)
        for (cores, want) in [
            (SendCores::Slow, [false; 4]),
            (SendCores::Sender, [true, true, false, false]),
            (SendCores::All, [true, true, true, false]),
        ] {
            let got = [
                cores.moves(present, "pengvin-send"),
                cores.moves(present, "pengvin-feed-1"),
                cores.moves(present, "pengvin-tape"),
                cores.moves(Some(Class::Compile), "pengvin-send"),
            ];
            assert_eq!(got, want, "{cores:?}");
            assert_eq!(SendCores::at(cores as i32), cores);
        }
    }
}
