#[cfg(target_feature = "avx2")]
use std::arch::x86_64::{
    __m256i, _MM_HINT_NTA, _mm_prefetch, _mm_sfence, _mm256_loadu_si256, _mm256_stream_si256,
};
#[cfg(not(target_feature = "avx2"))]
use std::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_sfence, _mm_stream_si128};
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};
use std::time::{Duration, Instant};

use pengvin_core::cuts::Cut;
use pengvin_core::switch::Switch;
use pengvin_probe::{Condvar, Mutex};

use super::{
    GRAIN, K64, Origin, State, Um, gpu_only_keep_cpu_intact, lock, map_gpu_only_keep_cpu, restore_gpu_identity,
    views_over,
};
use crate::footprint::Site;

const MIB: usize = 1 << 20;
const BYTES: usize = 100 * MIB;
const SKINS: usize = 43 * MIB + 512 * 1024;
const SKIN_BUFFER: usize = 10 * MIB + 128;
const KEPT: usize = SKINS + 3 * SKIN_BUFFER + 16;
const TABLES: usize = 84 * MIB + 512 * 1024;
const STRIPE_SHIFT: usize = 14;
const STRIPE_BYTES: usize = 1 << STRIPE_SHIFT;
const LOCKS: usize = 256;
const LINE: usize = 64;

#[repr(align(64))]
struct StripeLock(AtomicBool);

const _: () = assert!(SKINS.is_multiple_of(K64) && TABLES.is_multiple_of(K64) && KEPT <= TABLES);

pengvin_core::switch!(CARD_CONSTANTS = "dev.gpu.card_constants", Always, Live,
    "Keeps the constants the title writes each frame in the card's own memory, not in RAM read over PCIe.");
pengvin_core::switch!(CARD_SKINS = "dev.gpu.card_skins", Always, Live,
    "Keeps the title's skinning matrices in the card's own memory, not in RAM read over PCIe.");
pengvin_core::switch!(CARD_SCENE_TABLES = "dev.gpu.card_scene_tables", Always, Live,
    "Keeps the title's tables of the scene in the card's own memory, not in RAM read over PCIe.");

pub type Live = fn(usize, usize, &mut dyn FnMut() -> bool, &mut dyn FnMut(usize, usize)) -> bool;

struct Part {
    cut: Cut,
    name: &'static str,
    switch: &'static Switch,
    range: Range<usize>,
    shown: AtomicBool,
}

static PARTS: [Part; 3] = [
    Part::new(60, "constants-arena", &CARD_CONSTANTS, 0..SKINS),
    Part::new(61, "constants-skins", &CARD_SKINS, SKINS..TABLES),
    Part::new(62, "constants-tables", &CARD_SCENE_TABLES, TABLES..BYTES),
];
static AT: AtomicUsize = AtomicUsize::new(0);
static CARD: AtomicUsize = AtomicUsize::new(0);
static LIVE: OnceLock<Live> = OnceLock::new();
static SKINS_TOLD: AtomicBool = AtomicBool::new(false);
static SWEPT: AtomicUsize = AtomicUsize::new(0);
static HELD: [StripeLock; LOCKS] = [const { StripeLock(AtomicBool::new(false)) }; LOCKS];
static TWIN: Mutex<Option<Twin>> = Mutex::new(None);
static REFUSED: AtomicBool = AtomicBool::new(false);
static TOLD: AtomicBool = AtomicBool::new(false);
static TURN: Mutex<bool> = Mutex::new(false);
static TURNED: Condvar = Condvar::new();
/// The bytes that passed through [`written`], by zone ([`PARTS`]), since they were last told.
static ZONE_BYTES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The bytes of the title's rows handed over by [`skin_streamed`] (read from RAM) and by
/// [`skin_notebook`] (read from a notebook), since they were last told.
static ROW_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When [`BYTES`] were last told.
static BYTES_TOLD: Mutex<Option<Instant>> = Mutex::new(None);

const BYTES_EVERY: Duration = Duration::from_secs(5);

/// `PENGVIN_MATRICES=1`: the title's rows are written in a notebook of ours and the bytes that pass
/// through [`written`] are told by zone every five seconds.
pub fn matrices() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_MATRICES").is_some_and(|value| value == "1"))
}

impl Part {
    const fn new(bit: u32, name: &'static str, switch: &'static Switch, range: Range<usize>) -> Self {
        Self { cut: Cut::new(bit), name, switch, range, shown: AtomicBool::new(false) }
    }

    fn wanted(&self) -> bool {
        self.switch.on() && self.cut.on() && (self.range.start != SKINS || SKINS_TOLD.load(Ordering::Acquire))
    }

    fn turned(&self) -> bool {
        self.wanted() == self.shown.load(Ordering::Relaxed)
    }
}

struct Twin {
    memory: u64,
    at: usize,
    lead: usize,
}

struct Stripe(&'static AtomicBool);

impl Stripe {
    #[inline(always)]
    fn take(index: usize) -> Self {
        let held = &HELD[index & (LOCKS - 1)].0;
        let mut tries = 0u32;
        while held
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while held.load(Ordering::Relaxed) {
                tries += 1;
                if tries.is_multiple_of(256) {
                    std::thread::yield_now();
                } else {
                    std::hint::spin_loop();
                }
            }
        }
        Self(held)
    }
}

impl Drop for Stripe {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { _mm_sfence() };
        self.0.store(false, Ordering::Release);
    }
}

/// Streams aligned 64-byte lines to card memory and copies partial lines normally.
///
/// # Safety
/// Both ranges must be mapped, readable and writable respectively, and must not overlap.
/// The caller must issue a store fence before accessing or publishing the destination.
pub unsafe fn stream(from: *const u8, to: *mut u8, len: usize) {
    unsafe {
        let head = to.align_offset(LINE).min(len);
        let body = (len - head) / LINE * LINE;
        if head != 0 {
            std::ptr::copy_nonoverlapping(from, to, head);
        }
        #[cfg(target_feature = "avx2")]
        {
            const CHUNK: usize = LINE * 4;
            const PREFETCH_AHEAD: usize = CHUNK * 2;
            let wide = body / CHUNK * CHUNK;
            let end_wide = head + wide;
            let mut at = head;
            while at < end_wide {
                if at + PREFETCH_AHEAD < end_wide {
                    let ahead = from.add(at + PREFETCH_AHEAD).cast::<i8>();
                    _mm_prefetch::<_MM_HINT_NTA>(ahead);
                    _mm_prefetch::<_MM_HINT_NTA>(ahead.add(LINE));
                    _mm_prefetch::<_MM_HINT_NTA>(ahead.add(LINE * 2));
                    _mm_prefetch::<_MM_HINT_NTA>(ahead.add(LINE * 3));
                }
                let src = from.add(at).cast::<__m256i>();
                let dst = to.add(at).cast::<__m256i>();
                let v0 = _mm256_loadu_si256(src);
                let v1 = _mm256_loadu_si256(src.add(1));
                let v2 = _mm256_loadu_si256(src.add(2));
                let v3 = _mm256_loadu_si256(src.add(3));
                let v4 = _mm256_loadu_si256(src.add(4));
                let v5 = _mm256_loadu_si256(src.add(5));
                let v6 = _mm256_loadu_si256(src.add(6));
                let v7 = _mm256_loadu_si256(src.add(7));
                _mm256_stream_si256(dst, v0);
                _mm256_stream_si256(dst.add(1), v1);
                _mm256_stream_si256(dst.add(2), v2);
                _mm256_stream_si256(dst.add(3), v3);
                _mm256_stream_si256(dst.add(4), v4);
                _mm256_stream_si256(dst.add(5), v5);
                _mm256_stream_si256(dst.add(6), v6);
                _mm256_stream_si256(dst.add(7), v7);
                at += CHUNK;
            }
            let end_body = head + body;
            while at < end_body {
                let src = from.add(at).cast::<__m256i>();
                let dst = to.add(at).cast::<__m256i>();
                let a = _mm256_loadu_si256(src);
                let b = _mm256_loadu_si256(src.add(1));
                _mm256_stream_si256(dst, a);
                _mm256_stream_si256(dst.add(1), b);
                at += LINE;
            }
        }
        #[cfg(not(target_feature = "avx2"))]
        for at in (head..head + body).step_by(LINE) {
            let line = from.add(at).cast::<__m128i>();
            let parts = [0, 1, 2, 3].map(|i| _mm_loadu_si128(line.add(i)));
            for (i, part) in parts.into_iter().enumerate() {
                _mm_stream_si128(to.add(at).cast::<__m128i>().add(i), part);
            }
        }
        let done = head + body;
        let tail = len - done;
        if tail != 0 {
            std::ptr::copy_nonoverlapping(from.add(done), to.add(done), tail);
        }
    }
}

fn pieces(range: Range<usize>) -> impl Iterator<Item = Range<usize>> {
    let end = range.end;
    let mut from = range.start;
    std::iter::from_fn(move || {
        let to = ((from / STRIPE_BYTES + 1) * STRIPE_BYTES).min(end);
        (from < to).then(|| std::mem::replace(&mut from, to)..to)
    })
}

/// Sends `range` (from the arena's base) to the card's twin, read from `source`: where the arena's
/// first byte is in what is copied, the title's RAM copy or a notebook that holds the same bytes.
fn send(range: Range<usize>, source: usize) {
    let card = CARD.load(Ordering::Relaxed);
    for piece in pieces(range) {
        let _stripe = Stripe::take(piece.start >> STRIPE_SHIFT);
        unsafe { stream(source.wrapping_add(piece.start) as *const u8, (card + piece.start) as *mut u8, piece.len()) };
    }
}

/// The title says that it wrote all of its scene tables once a frame, and some 2 % of their pages
/// have changed. `PENGVIN_FILAS=1` sends the pages written since the last time and no others;
/// with `2` it also compares all of them with a copy now and then and tells what was missed.
struct Rows {
    /// The pages under watch, none before the first time or after a refusal.
    watched: Option<pengvin_linux::mem::dirty::Own>,
    refused: u32,
    pages: Vec<usize>,
    copy: Vec<u8>,
    calls: u64,
    sent: u64,
    missed: u64,
    told: Option<Instant>,
}

static ROWS: Mutex<Rows> = Mutex::new(Rows {
    watched: None,
    refused: 0,
    pages: Vec::new(),
    copy: Vec::new(),
    calls: 0,
    sent: 0,
    missed: 0,
    told: None,
});

fn rows_way() -> u32 {
    static WAY: OnceLock<u32> = OnceLock::new();
    let way = *WAY.get_or_init(|| std::env::var("PENGVIN_FILAS").ok().and_then(|way| way.parse().ok()).unwrap_or(0));
    // PENGVIN_FACTORES turns it on and off as the title runs.
    pengvin_linux::wait::factors::mask().map_or(way, |mask| if mask & pengvin_linux::wait::factors::ROWS != 0 { way.max(1) } else { 0 })
}

/// Whether [`ROWS`] holds pages under watch. All rows are sent again after it was turned off.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// Whether the pages of the tables at `at` that were written since the last call are on the card.
fn send_rows(base: usize, at: usize, len: usize) -> bool {
    use pengvin_linux::mem::{PAGE, dirty};
    let way = rows_way();
    if way == 0 {
        if WATCHING.swap(false, Ordering::Relaxed) {
            lock(&ROWS).watched = None;
        }
        return false;
    }
    let range = at / PAGE * PAGE..(at + len).next_multiple_of(PAGE);
    if range.start < base + TABLES || range.end > base + BYTES {
        return false;
    }
    // Held until the pages are sent: another caller must not go on before they are.
    let mut rows = lock(&ROWS);
    let rows = &mut *rows;
    if AT.load(Ordering::Acquire) != base {
        return false;
    }
    if rows.watched.as_ref().is_none_or(|watch| watch.range() != &range) {
        rows.watched = None;
        if rows.refused >= 3 {
            return false;
        }
        rows.watched = match dirty::watch_pages(range.start, range.len()) {
            Ok(watch) => Some(watch),
            Err(error) => {
                rows.refused += 1;
                tracing::warn!(%error, "scene tables: no watch over their pages, all rows are sent");
                return false;
            }
        };
        WATCHING.store(true, Ordering::Relaxed);
        tracing::info!(at = format_args!("{at:#x}"), len, "scene tables: only the pages written are sent");
        // Protected before they are read, as below.
        send(range.start - base..range.end - base, base);
        rows.copy.clear();
        return true;
    }
    rows.pages.clear();
    // The pages are protected again before they are read, so a later write is in the next list.
    let watch = rows.watched.as_ref().unwrap();
    if !watch.drain(&mut rows.pages) {
        rows.refused += 1;
        rows.watched = None;
        tracing::warn!("scene tables: the watch over their pages is gone, all rows are sent");
        return false;
    }
    for &page in &rows.pages {
        send(page - base..page - base + PAGE, base);
    }
    rows.calls += 1;
    rows.sent += rows.pages.len() as u64;
    if way == 2 {
        let now = unsafe { std::slice::from_raw_parts(range.start as *const u8, range.len()) };
        if rows.copy.len() == now.len() {
            for &page in &rows.pages {
                let from = page - range.start;
                rows.copy[from..from + PAGE].copy_from_slice(&now[from..from + PAGE]);
            }
            if rows.calls.is_multiple_of(64) {
                let differ: Vec<usize> = (0..now.len()).step_by(PAGE).filter(|&p| now[p..p + PAGE] != rows.copy[p..p + PAGE]).collect();
                // A page may have been written since the list: only those that a new list does not name were missed.
                let mut late = Vec::new();
                if !differ.is_empty() {
                    if !watch.drain(&mut late) {
                        rows.watched = None;
                        return false;
                    }
                    for &page in &late {
                        send(page - base..page - base + PAGE, base);
                        let from = page - range.start;
                        rows.copy[from..from + PAGE].copy_from_slice(&now[from..from + PAGE]);
                    }
                    rows.missed += differ.iter().filter(|&&p| !late.contains(&(range.start + p))).count() as u64;
                }
            }
        } else {
            rows.copy = now.to_vec();
        }
    }
    let now = Instant::now();
    if now.duration_since(*rows.told.get_or_insert(now)) >= BYTES_EVERY {
        tracing::info!(calls = rows.calls, pages_a_call = rows.sent / rows.calls.max(1), of = range.len() / PAGE, missed = rows.missed, "scene tables: pages sent");
        (rows.calls, rows.sent, rows.told) = (0, 0, Some(now));
    }
    true
}

fn send_live(base: usize, at: usize, len: usize) -> bool {
    let Some(live) = LIVE.get().filter(|_| at >= base + TABLES && at + len <= base + BYTES) else {
        return false;
    };
    live(at, len, &mut || send_rows(base, at, len), &mut |from, to| {
        if from < to {
            let lines = (from - base) / LINE * LINE..(to - base).next_multiple_of(LINE);
            send(lines, base);
        }
    })
}

pub fn offered() -> bool {
    crate::vk::VkContext::global().is_ok_and(|ctx| ctx.driver_id != crate::vk::ffi::VK_DRIVER_ID_NVIDIA_PROPRIETARY)
}

pub(super) fn on_nvk() -> bool {
    crate::vk::VkContext::global().is_ok_and(|ctx| ctx.driver_id == crate::vk::ffi::VK_DRIVER_ID_MESA_NVK)
}

pub fn told() {
    TOLD.store(offered(), Ordering::Release);
}

pub fn set_live(live: Live) {
    let _ = LIVE.set(live);
}

pub fn skins_told() {
    SKINS_TOLD.store(true, Ordering::Release);
}

fn swept() -> Range<usize> {
    match SWEPT.load(Ordering::SeqCst) {
        0 => 0..0,
        at => at..at + SKIN_BUFFER,
    }
}

pub fn skin_streamed(at: usize, len: usize) {
    if matrices() {
        ROW_BYTES[0].fetch_add(len as u64, Ordering::Relaxed);
    }
    fence(Ordering::SeqCst);
    if swept().contains(&at) {
        written(at, len);
    }
}

/// [`skin_streamed`] for `len` bytes of `at` that the title's function wrote in `notebook` instead
/// of at `at`: the RAM copy is written here (what the title's own stores did), the card's is read
/// from the notebook, whose lines are still in the cache.
///
/// # Safety
/// `notebook` is readable for `len` bytes, which do not overlap `at..at + len`; `at..at + len` is
/// title memory the function that wrote the notebook was to write.
pub unsafe fn skin_notebook(at: usize, len: usize, notebook: *const u8) {
    ROW_BYTES[1].fetch_add(len as u64, Ordering::Relaxed);
    fence(Ordering::SeqCst);
    // SAFETY: as this function's contract.
    unsafe {
        stream(notebook, at as *mut u8, len);
        _mm_sfence();
    }
    if swept().contains(&at) {
        tell(at, len, Some(notebook));
    }
}

pub(super) fn written(at: usize, len: usize) {
    tell(at, len, None);
}

/// [`written`] for bytes at `at` that are in the title's RAM copy, or in `notebook` where a title
/// function wrote them instead (the bytes of `at..at + len`).
fn tell(at: usize, len: usize, notebook: Option<*const u8>) {
    if !TOLD.load(Ordering::Relaxed) {
        return;
    }
    let mut base = AT.load(Ordering::Acquire);
    if base == 0 {
        fence(Ordering::SeqCst);
        base = AT.load(Ordering::Acquire);
        if base == 0 {
            return;
        }
    }
    let (from, to) = (at.max(base), at.saturating_add(len).min(base + BYTES));
    if from >= to {
        return;
    }
    let range = from - base..to - base;
    if (SKINS..KEPT).contains(&range.start) && !swept().contains(&at) {
        SWEPT.store(at, Ordering::SeqCst);
    }
    pengvin_probe::tally!("title parameters: bytes told to the card", range.len());
    if matrices() {
        count(&range);
    }
    // `send` counts from the arena's first byte, which lies `at - base` bytes before the notebook's.
    let source = match notebook {
        Some(notebook) => (notebook as usize).wrapping_sub(at.wrapping_sub(base)),
        None => base,
    };
    // A notebook is read for `range` alone: the tables' live pass rounds a range out to its lines, which lie before and behind what the notebook holds.
    if notebook.is_some() || !send_live(base, from, range.len()) {
        send(range, source);
    }
    if !PARTS.iter().all(Part::turned) {
        *lock(&TURN) = true;
        TURNED.notify_one();
    }
}

/// The bytes of `range` (from the arena's base) in each zone of [`PARTS`].
fn split(range: &Range<usize>) -> [u64; 3] {
    PARTS.each_ref().map(|part| range.end.min(part.range.end).saturating_sub(range.start.max(part.range.start)) as u64)
}

fn count(range: &Range<usize>) {
    for (zone, bytes) in split(range).into_iter().enumerate() {
        if bytes != 0 {
            ZONE_BYTES[zone].fetch_add(bytes, Ordering::Relaxed);
        }
    }
}

/// [`BYTES`] in MB/s by zone since they were last told, every [`BYTES_EVERY`].
fn tell_bytes() {
    let mut told = lock(&BYTES_TOLD);
    let now = Instant::now();
    let elapsed = now.duration_since(*told.get_or_insert(now));
    if elapsed < BYTES_EVERY {
        return;
    }
    *told = Some(now);
    let rate = |bytes: u64| (bytes as f64 / MIB as f64 / elapsed.as_secs_f64() * 100.0).round() / 100.0;
    let mb_s = ZONE_BYTES.each_ref().map(|zone| rate(zone.swap(0, Ordering::Relaxed)));
    let rows = ROW_BYTES.each_ref().map(|way| rate(way.swap(0, Ordering::Relaxed)));
    tracing::info!(
        constants_mb_s = mb_s[0],
        matrices_mb_s = mb_s[1],
        tables_mb_s = mb_s[2],
        rows_from_ram_mb_s = rows[0],
        rows_from_notebook_mb_s = rows[1],
        "title parameters: bytes through the card's copy"
    );
}

pub(super) fn pause(period: Duration) {
    if matrices() {
        tell_bytes();
    }
    let until = Instant::now() + period;
    let mut turn = lock(&TURN);
    loop {
        if std::mem::take(&mut *turn) {
            drop(turn);
            let mut held = lock(&TWIN);
            if held.as_ref().is_some_and(|twin| !twin.turn()) {
                *held = None;
            }
            drop(held);
            turn = lock(&TURN);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        turn = TURNED.wait_timeout(turn, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

fn shown(state: &State, at: usize, len: usize) -> bool {
    let mut next = at;
    for (from, to, id, _) in views_over(&state.views, at, at + len) {
        if from > next || !matches!(state.pools.get(id as usize), Some(Some(_))) {
            return false;
        }
        next = to;
    }
    next == at + len
}

impl Twin {
    fn make(um: &Um, at: usize) -> Option<Self> {
        if !TOLD.load(Ordering::Acquire)
            || REFUSED.load(Ordering::Relaxed)
            || !um.provider.shows_device_memory
            || !shown(&um.state(), at, BYTES)
        {
            return None;
        }
        let lead = at % GRAIN as usize;
        let bytes = (lead + BYTES).next_multiple_of(GRAIN as usize);
        if !um.ctx.device_local_fits(um.vram?, bytes as u64) {
            return None;
        }
        let (memory, cpu) = um.card_memory(bytes as u64, Origin::Ours, Site::UmPool)?;
        PARTS.iter().for_each(|part| part.cut.register(part.name));
        CARD.store(cpu + lead, Ordering::Release);
        AT.store(at, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        let began = Instant::now();
        send(0..BYTES, at);
        let twin = Self { memory, at, lead };
        if !twin.turn() {
            return None;
        }
        tracing::info!(
            at = format_args!("{at:#x}"),
            mb = bytes >> 20,
            shown = ?PARTS.each_ref().map(|part| part.shown.load(Ordering::Relaxed)),
            us = began.elapsed().as_micros(),
            "title parameters: the card reads them from its own memory"
        );
        Some(twin)
    }

    fn show(&self, range: &Range<usize>) -> bool {
        map_gpu_only_keep_cpu(self.memory, (self.lead + range.start) as u64, range.len(), self.at + range.start)
    }

    fn hide(&self, range: &Range<usize>) {
        restore_gpu_identity(self.at + range.start, range.len());
    }

    fn turn(&self) -> bool {
        PARTS.iter().filter(|part| !part.turned()).all(|part| {
            let on = part.wanted();
            if !on {
                self.hide(&part.range);
            } else if !self.show(&part.range) {
                self.leave();
                return false;
            }
            part.shown.store(on, Ordering::Relaxed);
            true
        })
    }

    fn whole(&self) -> bool {
        PARTS
            .iter()
            .filter(|part| part.shown.load(Ordering::Relaxed))
            .all(|part| gpu_only_keep_cpu_intact(self.at + part.range.start) == Some(true))
    }

    fn leave(&self) {
        REFUSED.store(true, Ordering::Relaxed);
        PARTS.iter().for_each(|part| self.hide(&part.range));
        AT.store(0, Ordering::SeqCst);
        lock(&ROWS).watched = None;
        tracing::warn!(at = format_args!("{:#x}", self.at), "title parameters: the card reads them from RAM again");
    }
}

pub(super) fn keep(um: &Um, base: Option<usize>) -> bool {
    let mut held = lock(&TWIN);
    if let Some(twin) = held.as_ref() {
        if base == Some(twin.at) && twin.whole() {
            if twin.turn() {
                return PARTS[0].shown.load(Ordering::Relaxed);
            }
        } else {
            twin.leave();
        }
        *held = None;
        return false;
    }
    let Some(base) = base.filter(|_| PARTS.iter().any(Part::wanted)) else {
        return false;
    };
    *held = Twin::make(um, base);
    held.is_some() && PARTS[0].shown.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `len` bytes 16 bytes into a heap block, so a copy of them has a head and a tail that are no whole lines.
    fn buffer(len: usize, fill: u8) -> Vec<u8> {
        let mut all = vec![fill; len + 16];
        all[..16].fill(0);
        all
    }

    #[test]
    fn arreglo27_first_upload_covers_every_stripe_once() {
        let start = TABLES + 4096;
        let mut next = start;
        for piece in pieces(start..BYTES) {
            assert_eq!(piece.start, next);
            assert_eq!(piece.start >> STRIPE_SHIFT, (piece.end - 1) >> STRIPE_SHIFT);
            next = piece.end;
        }
        assert_eq!(next, BYTES);
    }

    #[test]
    fn a_range_is_split_over_the_zones_it_covers() {
        assert_eq!(split(&(0..BYTES)), [SKINS as u64, (TABLES - SKINS) as u64, (BYTES - TABLES) as u64]);
        assert_eq!(split(&(0..SKINS)), [SKINS as u64, 0, 0]);
        assert_eq!(split(&(SKINS..SKINS + 48)), [0, 48, 0]);
        assert_eq!(split(&(TABLES..TABLES + 48)), [0, 0, 48]);
        assert_eq!(split(&(SKINS - 16..SKINS + 16)), [16, 16, 0]);
        assert_eq!(split(&(TABLES - 1..TABLES + 1)), [0, 1, 1]);
        assert_eq!(split(&(TABLES + 8..BYTES + 8)), [0, 0, (BYTES - TABLES - 8) as u64]);
        assert_eq!(split(&(BYTES..BYTES + 64)), [0, 0, 0]);
        assert_eq!(split(&(0..0)), [0, 0, 0]);
    }

    #[test]
    fn a_notebook_run_writes_the_ram_copy_even_when_nothing_is_swept() {
        let len = 48 * 9 + 5;
        let mut notebook = buffer(len, 0);
        for (at, byte) in notebook[16..].iter_mut().enumerate() {
            *byte = (at % 251) as u8;
        }
        let mut ram = buffer(len, 0xEE);
        // SAFETY: the notebook's `len` bytes after its lead do not overlap the RAM copy's.
        unsafe { skin_notebook(ram.as_mut_ptr().add(16) as usize, len, notebook.as_ptr().add(16)) };
        assert_eq!(ram[16..], notebook[16..]);
        assert!(ram[..16].iter().all(|&b| b == 0), "nothing is written before the range");
    }

    #[test]
    fn the_card_copy_is_read_from_the_notebook_not_from_the_ram_copy() {
        /// Puts the statics of the twin back as a test process has them.
        struct Undo;
        impl Drop for Undo {
            fn drop(&mut self) {
                TOLD.store(false, Ordering::Release);
                AT.store(0, Ordering::SeqCst);
                CARD.store(0, Ordering::Release);
            }
        }
        let _undo = Undo;
        // Long enough for two stripes, and for a head and a tail in each copy.
        let len = 48 * 400 + 7;
        let notebook = buffer(len, 0xA5);
        let mut ram = buffer(len, 0x5A);
        let mut card = buffer(len, 0);
        TOLD.store(true, Ordering::Release);
        // The bytes lie well into the arena, as the title's do.
        const INTO: usize = 4096;
        AT.store(ram.as_mut_ptr() as usize - INTO, Ordering::SeqCst);
        CARD.store(card.as_mut_ptr() as usize - INTO, Ordering::Release);

        tell(ram.as_ptr() as usize, len, Some(notebook[16..].as_ptr()));
        assert_eq!(card[..len], notebook[16..], "the notebook's bytes reached the card");
        assert!(ram[16..].iter().all(|&b| b == 0x5A), "the RAM copy was not read");

        tell(ram.as_ptr() as usize, len, None);
        assert_eq!(card[..len], ram[..len], "without a notebook the RAM copy is the source");
    }
}
