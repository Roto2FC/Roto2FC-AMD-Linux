//! Logical bytes skipped by workers between two frame boundaries.
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

static MODE: AtomicU8 = AtomicU8::new(0);
static A: AtomicU64 = AtomicU64::new(0);
static B: AtomicU64 = AtomicU64::new(0);

#[inline]
pub fn pose() -> bool {
    MODE.load(Relaxed) & 1 != 0
}

#[inline]
pub fn tape() -> bool {
    MODE.load(Relaxed) & 2 != 0
}

pub fn saved_pose(bytes: u64) {
    A.fetch_add(bytes, Relaxed);
}

pub fn saved_tape(bytes: u64) {
    B.fetch_add(bytes, Relaxed);
}

static NEXT: AtomicU8 = AtomicU8::new(0);

fn setting(path: &Option<PathBuf>, fallback: u8) -> u8 {
    path.as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<u8>().ok())
        .filter(|&n| n <= 3)
        .unwrap_or(fallback)
}

type Sample = (u64, u8, u64, u64);

pub fn frame(now: u64, log: fn(u64, u8, u64, u64)) {
    use std::sync::mpsc::{Sender, channel};
    static TX: OnceLock<Option<Sender<Sample>>> = OnceLock::new();
    let Some(tx) = TX.get_or_init(|| {
        let on = |key| u8::from(std::env::var(key).as_deref() == Ok("1"));
        let initial = on("PENGVIN_DIETA_A") | (on("PENGVIN_DIETA_B") << 1);
        let path = std::env::var_os("PENGVIN_DIETA_ARCHIVO").map(PathBuf::from);
        if initial == 0 && path.is_none() {
            return None;
        }
        NEXT.store(initial, Relaxed);
        let (tx, rx) = channel::<Sample>();
        std::thread::Builder::new()
            .name("pengvin-dieta".into())
            .spawn(move || {
                let mut mode = initial;
                for (time, old, a, b) in rx {
                    mode = setting(&path, mode);
                    NEXT.store(mode, Relaxed);
                    if old != 0 {
                        log(time, old & 3, a, b);
                    }
                }
            })
            .ok()?;
        Some(tx)
    }) else {
        return;
    };
    // Bit 2 distinguishes a completed interval in mode zero from startup.
    let old = MODE.swap(NEXT.load(Relaxed) | 4, Relaxed);
    let _ = tx.send((now, old, A.swap(0, Relaxed), B.swap(0, Relaxed)));
}
