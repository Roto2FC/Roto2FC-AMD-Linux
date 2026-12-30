//! When the card fills up the kernel moves part of our memory to RAM. The driver marks every card buffer as good in RAM too and keeps it always valid, so the
//! kernel never looks at it again and the card works over the bus until the buffer is freed. Once there is room, this asks the kernel to look again.

use std::os::fd::RawFd;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pengvin_linux::drm::{self, AMDGPU_GEM_DOMAIN_VRAM as CARD};

use crate::d3d12x::accounts;

const MB: i64 = 1 << 20;
const AWAY: i64 = 24 * MB;
const ROOM: i64 = 192 * MB;
const PIECE: usize = 64;

static WANTED: AtomicBool = AtomicBool::new(false);

pub fn want(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new().name("PengVInBack".into()).spawn(watch) {
            tracing::warn!(%error, "bring back: no thread");
        }
    });
}

/// `PENGVIN_VUELVE=1`.
pub fn from_env() {
    static READ: Once = Once::new();
    READ.call_once(|| {
        if std::env::var("PENGVIN_VUELVE").is_ok_and(|v| v == "1") {
            want(true);
        }
    });
}

#[derive(Clone, Copy)]
struct Seen {
    fd: RawFd,
    total: i64,
    /// Memory meant for the card and not in it. The kernel's two counts differ by a constant, so only its change means something.
    out: i64,
}

fn read(fd: RawFd) -> Option<Seen> {
    let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
    let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).map(str::trim).and_then(accounts::kib).map(|b| b as i64);
    let total = field("drm-total-vram:")?;
    Some(Seen { fd, total, out: total - field("drm-resident-vram:")? })
}

/// The open card file with the most card memory behind it: the driver's.
fn find() -> Option<RawFd> {
    std::fs::read_dir("/proc/self/fd")
        .ok()?
        .flatten()
        .filter(|e| std::fs::read_link(e.path()).is_ok_and(|to| to.starts_with("/dev/dri")))
        .filter_map(|e| e.file_name().to_str()?.parse::<RawFd>().ok())
        .filter_map(read)
        .max_by_key(|s| s.total)
        .map(|s| s.fd)
}

fn room() -> i64 {
    let card = accounts::refresh_budget_sample(Duration::from_millis(100));
    card.vram_total as i64 - card.vram_used as i64
}

fn watch() {
    let mut file = None;
    let mut looks = 0u32;
    let mut base = 0i64;
    let mut times = 0u32;
    let mut tries = 0u32;
    let mut fruitless = 0u32;
    let mut not_before = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        if looks % 40 == 0 {
            file = find().or(file);
        }
        looks = looks.wrapping_add(1);
        let Some(seen) = file.and_then(read) else {
            looks = 0;
            continue;
        };
        base = base.min(seen.out);
        let away = seen.out - base;
        if away < AWAY {
            times = 0;
            tries = 0;
            continue;
        }
        times += 1;
        if !WANTED.load(Ordering::Relaxed) || times < 2 || Instant::now() < not_before || room() < ROOM {
            continue;
        }
        let free = room();
        let left = ask(seen.fd, base, away, tries, free);
        tries += 1;
        fruitless = if left > away - away / 4 && free > away { fruitless + 1 } else { 0 };
        if fruitless >= 2 {
            // With room for all of it and nothing back, this is the difference between the two counts and not memory moved out.
            base += left;
            fruitless = 0;
        }
        not_before = Instant::now() + Duration::from_millis(250 << tries.min(7));
    }
}

/// One round over our buffers. Every other round leaves RAM out for a moment, for a kernel that takes RAM as good enough.
fn ask(fd: RawFd, base: i64, away: i64, tries: u32, free: i64) -> i64 {
    let began = Instant::now();
    let card_only = tries % 2 == 1;
    let mut buffers = match drm::amdgpu_buffers(fd) {
        Ok(buffers) => buffers,
        Err(error) => {
            tracing::warn!(error, "bring back: the kernel gives no list of buffers");
            return away;
        }
    };
    buffers.sort_unstable_by_key(|&(_, bytes)| std::cmp::Reverse(bytes));
    let left = || read(fd).map_or(away, |s| s.out - base);
    let mut asked = 0usize;
    let mut refused = 0usize;
    let mut why = 0;
    let mut turned = Vec::new();
    for &(handle, _) in &buffers {
        let Ok(own) = drm::amdgpu_buffer_domains(fd, handle) else { continue };
        if own & CARD == 0 {
            continue;
        }
        let place = if card_only { CARD } else { own };
        match drm::amdgpu_place_buffer(fd, handle, place) {
            Ok(()) => {
                asked += 1;
                if place != own {
                    turned.push((handle, own));
                }
            }
            Err(error) => {
                refused += 1;
                why = error;
            }
        }
        if (asked + refused) % PIECE == 0 {
            std::thread::sleep(Duration::from_millis(4));
            if (asked + refused) % (4 * PIECE) == 0 && left() < AWAY {
                break;
            }
        }
    }
    std::thread::sleep(Duration::from_millis(200));
    let after = left();
    for (handle, own) in turned {
        if drm::amdgpu_buffer_domains(fd, handle) == Ok(CARD) {
            let _ = drm::amdgpu_place_buffer(fd, handle, own);
        }
    }
    tracing::info!(
        tries,
        card_only,
        buffers = buffers.len(),
        asked,
        refused,
        why,
        away_mb = away / MB,
        left_mb = after / MB,
        room_mb = free / MB,
        took_ms = began.elapsed().as_millis() as u64,
        "bring back: asked the kernel to look again at the card's buffers"
    );
    after
}
