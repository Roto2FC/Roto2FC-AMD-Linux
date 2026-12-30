//! One capture per launch. Frame boundaries and task starts share one atomic order.
use std::io::{BufWriter, Write};
use std::sync::{OnceLock, atomic::{AtomicU64, AtomicUsize, Ordering::*}};

const LIMIT: usize = 1 << 22;
const OFF: usize = usize::MAX;
static NEXT: AtomicUsize = AtomicUsize::new(OFF);
static TRACE: OnceLock<Capture> = OnceLock::new();

struct Capture {
    trigger: std::path::PathBuf,
    records: Vec<[AtomicU64; 4]>,
    ends: [AtomicUsize; 60],
    phase: AtomicUsize,
}

pub fn init() {
    if std::env::var_os("PENGVIN_RUTAS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let Some(path) = std::env::var_os("PENGVIN_RUTAS_ARCHIVO") else {
        tracing::warn!("Falta PENGVIN_RUTAS_ARCHIVO");
        return;
    };
    TRACE.get_or_init(|| Capture {
        trigger: path.into(),
        records: (0..LIMIT).map(|_| std::array::from_fn(|_| AtomicU64::new(0))).collect(),
        ends: std::array::from_fn(|_| AtomicUsize::new(0)),
        phase: AtomicUsize::new(0),
    });
}

// Called by the frame thread only. A task crossing a boundary belongs to its start.
pub(crate) fn frame() {
    let Some(c) = TRACE.get() else { return };
    let n = c.phase.load(Relaxed);
    match n {
        0 if c.trigger.exists() => { NEXT.store(0, Release); }
        1..=59 => c.ends[n - 1].store(NEXT.load(Acquire), Relaxed),
        60 => {
            let count = NEXT.swap(OFF, AcqRel);
            c.ends[59].store(count, Relaxed);
            if count > LIMIT {
                tracing::warn!("PENGVIN_RUTAS: captura descartada por exceso de tareas");
            } else if let Err(e) = std::thread::Builder::new().spawn(move || {
                if let Err(e) = dump(c, count) {
                    tracing::warn!(%e, "PENGVIN_RUTAS: error de escritura");
                }
            }) {
                tracing::warn!(%e, "PENGVIN_RUTAS: error al iniciar el volcado");
            }
        }
        _ => return,
    }
    c.phase.store(n + 1, Relaxed);
}

#[inline]
pub fn reserve() -> Option<usize> {
    if NEXT.load(Relaxed) == OFF { return None }
    NEXT.fetch_update(Relaxed, Relaxed, |i| (i != OFF).then(|| i + 1))
        .ok().filter(|&i| i < LIMIT)
}

#[inline]
pub fn ticks() -> u64 {
    unsafe {
        std::arch::x86_64::_mm_lfence();
        let t = std::arch::x86_64::_rdtsc();
        std::arch::x86_64::_mm_lfence();
        t
    }
}

pub fn finish(i: usize, start: u64, end: u64, data: usize, function: usize, lane: usize) {
    let r = &TRACE.get().unwrap().records[i];
    r[0].store(start, Relaxed);
    r[2].store(data as u64, Relaxed);
    r[3].store(i as u64 | (lane as u64) << 24 | (function as u64) << 32, Relaxed);
    r[1].store(end, Release);
}

fn dump(c: &Capture, count: usize) -> std::io::Result<()> {
    let path = format!("/dev/shm/pengvin-rutas-{}.bin", std::process::id());
    let mut out = BufWriter::new(std::fs::File::create_new(&path)?);
    out.write_all(b"RUTAS001")?;
    for end in &c.ends {
        out.write_all(&(end.load(Relaxed) as u32).to_le_bytes())?;
    }
    for r in &c.records[..count] {
        while r[1].load(Acquire) == 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        for word in r {
            out.write_all(&word.load(Relaxed).to_le_bytes())?;
        }
    }
    out.flush()?;
    tracing::info!(%path, count, "PENGVIN_RUTAS");
    Ok(())
}
