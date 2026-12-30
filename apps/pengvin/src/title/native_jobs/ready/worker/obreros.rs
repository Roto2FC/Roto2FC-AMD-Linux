use super::super::{backlog, crew_queue};
use super::*;
use pengvin_linux::cpu::{self, CpuSet};
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};
use std::time::{Duration, Instant};

pub(in crate::title::native_jobs::ready) static ISOLATED: AtomicBool = AtomicBool::new(false);
static EXTRA: AtomicU64 = AtomicU64::new(0);
static LIMIT: AtomicU32 = AtomicU32::new(0);
static ELIGIBLE: AtomicU32 = AtomicU32::new(0);
static READY: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static READERS: AtomicU32 = AtomicU32::new(0);
static BUSY: AtomicU32 = AtomicU32::new(0);
static MODE: AtomicU32 = AtomicU32::new(0);
static VARIABLE: AtomicBool = AtomicBool::new(false);
static HINT: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];
static ALLOWED: [[AtomicU64; SLOTS]; PRIORITIES] =
    [const { [const { AtomicU64::new(0) }; SLOTS] }; PRIORITIES];

fn parse_mode(s: &str) -> Option<u32> {
    s.trim().parse().ok().filter(|&m| m <= 3)
}

fn configure_mode() {
    let initial = std::env::var("PENGVIN_OBREROS_MODO")
        .ok()
        .and_then(|v| parse_mode(&v))
        .unwrap_or(0);
    MODE.store(initial, Relaxed);
    let Some(path) = std::env::var_os("PENGVIN_OBREROS_ARCHIVO") else {
        return;
    };
    VARIABLE.store(true, Relaxed);
    let refresh = move || {
        if let Ok(value) = std::fs::read_to_string(&path)
            && let Some(mode) = parse_mode(&value)
            && MODE.swap(mode, Relaxed) != mode
        {
            tracing::info!(mode, "obreros: cambio de modo");
        }
    };
    refresh();
    if let Err(error) = std::thread::Builder::new()
        .name("modo-obreros".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(100));
                if STOP.load(Relaxed) {
                    break;
                }
                refresh();
            }
        })
    {
        tracing::warn!(%error, "obreros: sin lectura periódica");
    }
}

#[repr(align(64))]
struct Lane {
    completed: AtomicU64,
}
static RUN: [Lane; 15] = [const {
    Lane {
        completed: AtomicU64::new(0),
    }
}; 15];
thread_local! {
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
    static BORROWED: Cell<Option<Loan>> = const { Cell::new(None) };
}

// Queue zero is destroyed before queue one. Drain outstanding reads and borrowed
// jobs before the first join, including the gap between pop and execute.
pub(super) struct Access;
impl Drop for Access {
    fn drop(&mut self) {
        READERS.fetch_sub(1, SeqCst);
    }
}
fn enter() -> Option<Access> {
    READERS.fetch_add(1, SeqCst);
    let access = Access;
    (!STOP.load(SeqCst)).then_some(access)
}
unsafe extern "win64" fn shutdown() {
    STOP.store(true, SeqCst);
    while READERS.load(SeqCst) != 0 {
        std::thread::yield_now();
    }
    let destroy: unsafe extern "win64" fn(*mut Queue) =
        unsafe { std::mem::transmute(SIGNALS.get().unwrap().base + 0x221_c3f0) };
    for i in 0..4 {
        unsafe { destroy(crew_queue(i)) };
    }
}

pub(super) unsafe fn configure(base: usize) -> (bool, bool) {
    let n = std::env::var("PENGVIN_OBREROS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0)
        .min(RENDER_WORKERS);
    let count = std::env::var("PENGVIN_OBREROS_CUENTA").as_deref() == Ok("1");
    if n == 0 && !count {
        return (false, false);
    }
    let code = unsafe { std::slice::from_raw_parts((base + 0x221_c480) as *const u8, 56) };
    if code != b"\x48\x83\xec\x28\x48\x8d\x0d\x75\x38\xfa\x04\xe8\x60\xff\xff\xff\x48\x8d\x0d\xa9\x38\xfa\x04\xe8\x54\xff\xff\xff\x48\x8d\x0d\xdd\x38\xfa\x04\xe8\x48\xff\xff\xff\x48\x8d\x0d\x11\x39\xfa\x04\x48\x83\xc4\x28\xe9\x38\xff\xff\xff" {
        tracing::warn!("obreros: cierre desconocido");
        return (false,false);
    }
    if n != 0 {
        configure_mode();
    }
    LIMIT.store(n, Relaxed);
    (n != 0, count)
}
pub(super) fn closer() -> [u8; 14] {
    near::absolute_jump(shutdown as *const () as usize)
}

pub(super) fn register(lane: usize) {
    if lane >= LIMIT.load(Relaxed) as usize || REGISTERED.replace(true) {
        return;
    }
    let cpus = pengvin_linux::cpu::allowed();
    if ISOLATED.load(Relaxed) && (12..20).any(|i| cpus.contains(i)) {
        ELIGIBLE.fetch_or(1 << lane, Relaxed);
    } else {
        tracing::warn!(lane,%cpus,"obreros: sin aislamiento por hilo o sin CPU 12-19");
    }
}
fn full() -> bool {
    BUSY.load(Relaxed) == 8
}
pub(super) unsafe fn start(group: usize, lane: usize, help: bool) -> usize {
    if group == 1 && !READY.load(Relaxed) {
        READY.store(true, Ordering::Release);
    }
    let i = match group {
        0 => lane,
        1 => 8 + lane,
        _ => 11 + group,
    };
    if group == 0 && BUSY.fetch_add(1, Relaxed) == 7 && help {
        unsafe { wake() };
    }
    i
}
pub(super) fn finish(i: usize, done: bool, extra: bool) {
    if i < 8 {
        BUSY.fetch_sub(1, Relaxed);
    }
    if done {
        RUN[i].completed.fetch_add(1, Relaxed);
        if extra {
            EXTRA.fetch_add(1, Relaxed);
        }
    }
}
// Ring::push owns the live queue here. Only tag simulation's shared rings.
// Lane mailboxes and fan::join(priority, local_id) remain with simulation.
pub(in crate::title::native_jobs::ready) unsafe fn priority(
    ring: *mut Ring,
    jobs: *const *mut Job,
) -> Option<usize> {
    if LIMIT.load(Relaxed) == 0 || unsafe { (*jobs.read()).queue != 0 } {
        return None;
    }
    let rings = unsafe { (*crew_queue(0)).rings };
    let i = ring.addr().wrapping_sub(rings.addr()) / size_of::<Ring>();
    (i < PRIORITIES && rings.wrapping_add(i) == ring).then_some(i)
}

fn tied(rva: usize) -> bool {
    // 221c223/22c set TLS +530 (lane) and +534 (queue) once per worker.
    // 26777b0 calls 51f71b0 at 26777c3, compares queue with 1 and calls
    // 2677880 only on draw. simulation::updates replaces calls AFTER this branch.
    // 614573, 1be380a and 52a8285 write (queue == 1) to object+76c.
    // 51f718b selects +10/+18. Match enclosing functions, not call sites.
    // 502fd60 supplies the lane for logs (+188+8*lane) and levels
    // (87668a0+4*lane). identity::install isolates all six before register.
    matches!(
        rva,
        0x26777b0
            | 0x6141f0
            | 0x1be35b0
            | 0x52a7f20
            | 0x51f7160
            | 0x502fd30
            | 0x2531e0
            | 0x5104c50
            | 0x52e3b40
            | 0x3509850
            | 0xc48bd0
    )
}

unsafe fn transferable(job: *mut Job, base: usize) -> bool {
    unsafe { !tied((*job).run.wrapping_sub(base)) && !tied(family(job, base)) }
}

pub(in crate::title::native_jobs::ready) unsafe fn mark(level: usize, pos: u32, job: *mut Job) {
    if !VARIABLE.load(Relaxed) && !matches!(MODE.load(Relaxed), 1 | 2) {
        return;
    }
    let base = SIGNALS.get().unwrap().base;
    let allowed = unsafe { transferable(job, base) };
    // Publish before turn.release. A losing consumer must never dereference job.
    ALLOWED[level][pos as usize & (SLOTS - 1)]
        .store(if allowed { u64::from(pos) + 1 } else { 0 }, Relaxed);
}

unsafe fn blocked(sim: *mut Queue, render: *mut Queue) -> bool {
    unsafe {
        !(*render).source.load(Ordering::Acquire).is_null()
            || !(*sim).helpers.load(Ordering::Acquire).is_null()
            || (*render).weight.load(Relaxed) != 0
            || backlog(render, 1) != 0
            || (*sim).running.load(Relaxed) == 0
            || (*render).running.load(Relaxed) == 0
            || (*sim).highest != 6
            || (*sim).count != 8
            || (*render).count != 5
    }
}

unsafe fn published(r: *mut Ring, level: usize, mode: u32, limit: u32) -> u32 {
    unsafe {
        let spare = u32::from(mode == 0);
        let head = (*r).head.load(Ordering::Acquire);
        let n = (*r).tail.load(Relaxed).wrapping_sub(head);
        if n <= spare || n > SLOTS as u32 {
            return 0;
        }
        (0..n.min(limit + spare))
            .take_while(|&offset| {
                let pos = head.wrapping_add(offset);
                let slot = pos as usize & (SLOTS - 1);
                (*r).turns[slot].load(Ordering::Acquire) == pos.wrapping_add(1)
                    && (mode == 0 || ALLOWED[level][slot].load(Relaxed) == u64::from(pos) + 1)
            })
            .count() as u32
    }
}

unsafe fn candidate(sim: *mut Queue, render: *mut Queue, mode: u32) -> Option<(usize, u32)> {
    unsafe {
        if mode == 3 || blocked(sim, render) {
            return None;
        }
        let spare = u32::from(mode == 0);
        let highest = if mode == 0 { 0 } else { PRIORITIES - 1 };
        for level in (0..=highest).rev() {
            let r = (*sim).rings.add(level);
            let ready = published(r, level, mode, RENDER_WORKERS);
            if ready > spare {
                return Some((level, ready - spare));
            }
        }
        None
    }
}

pub(in crate::title::native_jobs::ready) unsafe fn wake() {
    let mask = ELIGIBLE.load(Relaxed);
    let mode = MODE.load(Relaxed);
    if mask == 0 || !full() || mode == 3 {
        return;
    }
    let Some(_access) = enter() else { return };
    let render = crew_queue(1);
    unsafe {
        if let Some((level, n)) = candidate(crew_queue(0), render, mode) {
            for (lane, hint) in HINT.iter().enumerate() {
                if mask & (1 << lane) != 0 {
                    hint.store(1 + level as u32, Ordering::Release);
                }
            }
            crew::invite_idle(render, mask, n);
        }
    }
}

// Claim exactly the checked generation. A normal pop retries on a new head,
// which could belong to a different family.
unsafe fn claim(r: *mut Ring, level: usize) -> *mut Job {
    unsafe {
        let pos = (*r).head.load(Relaxed);
        let slot = pos as usize & (SLOTS - 1);
        let next = pos.wrapping_add(1);
        if (*r).turns[slot].load(Ordering::Acquire) != next
            || ALLOWED[level][slot].load(Relaxed) != u64::from(pos) + 1
            || (*r)
                .head
                .compare_exchange(pos, next, Relaxed, Relaxed)
                .is_err()
        {
            return ptr::null_mut();
        }
        let job = (*r).jobs[slot];
        (*r).turns[slot].store(pos.wrapping_add(SLOTS as u32), Ordering::Release);
        job
    }
}

pub(super) unsafe fn extra(render: *mut Queue, lane: usize) -> *mut Job {
    let mode = MODE.load(Relaxed);
    if mode == 3
        || ELIGIBLE.load(Relaxed) & (1 << lane) == 0
        || !full()
        || HINT[lane].load(Relaxed) == 0
    {
        return ptr::null_mut();
    }
    let Some(access) = enter() else {
        return ptr::null_mut();
    };
    let sim = crew_queue(0);
    let hint = HINT[lane].swap(0, Ordering::Acquire);
    if hint == 0 || (mode == 0 && hint != 1) || unsafe { blocked(sim, render) } {
        return ptr::null_mut();
    }
    let level = hint as usize - 1;
    let ring = unsafe { (*sim).rings.add(level) };
    // A simulator may already have consumed the invitation. Check this
    // priority before paying for either affinity syscall.
    if mode != 2 && unsafe { published(ring, level, mode, 1) } <= u32::from(mode == 0) {
        return ptr::null_mut();
    }
    let mut loan = Loan {
        _access: access,
        restore: None,
        lane,
    };
    if mode != 2 {
        let prior = cpu::allowed();
        let mut slow = CpuSet::new();
        for i in 12..20 {
            if prior.contains(i) {
                slow.insert(i);
            }
        }
        if slow.is_empty() {
            return ptr::null_mut();
        }
        if slow != prior {
            if cpu::pin_current(&slow).is_err() {
                return ptr::null_mut();
            }
            loan.restore = Some(prior);
        }
    }
    unsafe {
        if full() && MODE.load(Relaxed) == mode && (mode == 2 || !blocked(sim, render)) {
            let job = if mode == 0 {
                Ring::pop_inner::<true>(ring)
            } else {
                claim(ring, level)
            };
            if !job.is_null() {
                // Drain this invitation without scanning the other priorities.
                let _ = HINT[lane].compare_exchange(0, hint, Relaxed, Relaxed);
                BORROWED.set(Some(loan));
                return job;
            }
        }
    }
    ptr::null_mut()
}
pub(super) struct Loan {
    _access: Access,
    restore: Option<CpuSet>,
    lane: usize,
}
impl Drop for Loan {
    fn drop(&mut self) {
        if let Some(prior) = self.restore
            && let Err(error) = cpu::pin_current(&prior)
        {
            ELIGIBLE.fetch_and(!(1 << self.lane), Relaxed);
            let retry = cpu::pin_current(&prior);
            tracing::warn!(%error, ?retry, lane=self.lane, "obreros: préstamos desactivados en este hilo");
        }
    }
}
pub(super) fn borrowed() -> Option<Loan> {
    BORROWED.take()
}

fn bin(n: u32) -> usize {
    match n {
        0 => 0,
        1 => 1,
        2..=3 => 2,
        4..=7 => 3,
        _ => 4,
    }
}
pub(super) fn monitor() {
    if let Err(error) = std::thread::Builder::new()
        .name("obreros".into())
        .spawn(|| {
            let mut since = Instant::now();
            let mut samples = 0u32;

            let mut hist = [[0u32; 6]; 5];
            loop {
                std::thread::sleep(Duration::from_micros(500));
                if STOP.load(SeqCst) {
                    break;
                }
                if !READY.load(Ordering::Acquire) {
                    since = Instant::now();
                    continue;
                }
                samples += 1;
                if full() {
                    let Some(_access) = enter() else { break };
                    unsafe {
                        hist[bin(backlog(crew_queue(0), 8))][crew::idle_count(crew_queue(1))] += 1;
                    }
                }
                if since.elapsed() >= Duration::from_secs(5) {
                    let tasks = RUN.each_ref().map(|l| l.completed.swap(0, Relaxed));
                    let pct =
                        hist.map(|row| 100.0 * row.iter().sum::<u32>() as f32 / samples as f32);
                    tracing::info!(
                        samples,
                        ?pct,
                        mode = MODE.load(Relaxed),
                        extra = EXTRA.swap(0, Relaxed),
                        ?hist,
                        sim = tasks[..8].iter().sum::<u64>(),
                        dibujo = tasks[8..13].iter().sum::<u64>(),
                        otros = tasks[13..].iter().sum::<u64>(),
                        "obreros: pendientes 0/1/2-3/4-7/8+, columnas libres 0..5"
                    );
                    since = Instant::now();
                    samples = 0;

                    hist = [[0; 6]; 5];
                }
            }
        })
    {
        tracing::warn!(%error,"obreros: sin muestreo");
    }
}

#[test]
fn buckets() {
    assert_eq!([0, 1, 2, 3, 4, 7, 8, 99].map(bin), [0, 1, 2, 2, 3, 3, 4, 4]);
}

#[test]
fn reserve_one() {
    let mut ring = Ring::empty();
    let mut first = std::mem::MaybeUninit::<Job>::uninit();
    let mut second = std::mem::MaybeUninit::<Job>::uninit();
    let jobs = [first.as_mut_ptr(), second.as_mut_ptr()];
    unsafe {
        Ring::push(&mut ring, jobs.as_ptr(), 2);
        assert_eq!(Ring::pop_inner::<true>(&mut ring), jobs[0]);
        assert!(Ring::pop_inner::<true>(&mut ring).is_null());
        assert_eq!(Ring::pop(&mut ring), jobs[1]);
        assert!(Ring::pop(&mut ring).is_null());
    }
}

#[test]
fn respects_render_and_native_windows() {
    fn queue(index: u32, rings: *mut Ring) -> Queue {
        Queue {
            workers: 0,
            rings,
            index,
            count: if index == 0 { 8 } else { 5 },
            highest: if index == 0 { 6 } else { 0 },
            weight: AtomicU32::new(0),
            running: AtomicU32::new(1),
            helpers: AtomicPtr::new(ptr::null_mut()),
            source: AtomicPtr::new(ptr::null_mut()),
        }
    }
    let mut rings = [const { Ring::empty() }; PRIORITIES];
    let mut sim = queue(0, rings.as_mut_ptr());
    let low = &mut rings[0];
    let mut draw = Ring::empty();

    let mut render = queue(1, &mut draw);
    let jobs = [ptr::dangling_mut::<Job>(); 3];
    unsafe {
        Ring::push(low, jobs.as_ptr(), 3);
        assert_eq!(candidate(&mut sim, &mut render, 0).unwrap().1, 2);
        render.source.store(&mut sim, Relaxed);
        assert!(candidate(&mut sim, &mut render, 0).is_none());
        render.source.store(ptr::null_mut(), Relaxed);
        render.weight.store(1, Relaxed);
        assert!(candidate(&mut sim, &mut render, 0).is_none());
        render.weight.store(0, Relaxed);
        Ring::push(&mut draw, jobs.as_ptr(), 1);
        assert!(candidate(&mut sim, &mut render, 0).is_none());
        Ring::pop(&mut draw);
        low.turns[1].store(1, Relaxed);
        assert!(candidate(&mut sim, &mut render, 0).is_none());

        let high = &mut rings[6];
        Ring::push(high, jobs.as_ptr(), 1);
        assert!(candidate(&mut sim, &mut render, 1).is_none());
        assert!(claim(high, 6).is_null());
        ALLOWED[6][0].store(1, Relaxed);
        for mode in [1, 2] {
            assert_eq!(candidate(&mut sim, &mut render, mode), Some((6, 1)));
        }
        assert!(candidate(&mut sim, &mut render, 3).is_none());
        assert_eq!(claim(high, 6), jobs[0]);
        assert!(Ring::pop(high).is_null());
        ALLOWED[6][0].store(0, Relaxed);
    }
}

#[test]
fn modes_and_queue_dependent_callbacks() {
    assert_eq!(
        ["0", "1", "2", "3\n", "4", ""].map(parse_mode),
        [Some(0), Some(1), Some(2), Some(3), None, None]
    );
    // 2570310 -> group+30 -> 5129810 -> aligned capture+8.
    #[repr(C, align(16))]
    struct Group([usize; 7]);
    #[repr(C)]
    struct Wrapped(Job, usize, *const Group);
    unsafe extern "win64" fn stub(_: *mut Job) -> u8 {
        1
    }
    let mut group = Group([0; 7]);
    group.0[1] = 0x26777b0;
    group.0[6] = 0x5129810;
    let mut w = Wrapped(Job::ticket(stub, 0, 5, 1), 0, &raw const group);
    unsafe {
        w.0.run = 0x26777b0;
        assert!(!transferable(&raw mut w.0, 0));
        w.0.run = 0x2570310;
        assert!(!transferable(&raw mut w.0, 0));
        group.0[1] = 0x4200;
        w.2 = &raw const group;
        assert!(transferable(&raw mut w.0, 0));
    }
}
