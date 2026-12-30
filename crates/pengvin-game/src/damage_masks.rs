//! Keeps the title's per-object masks for the card in ordinary memory while its jobs fill them in.
//!
//! For each of up to 128 broken or burning objects the title fills a record of 0x5C0 bytes a frame: 64 values and,
//! from +0x1C0, 64 masks of 128 bits, a bit for each part of the object a layer touches. The records lie in a buffer
//! it maps for the card each frame (+0x501_EA40 maps and clears it, +0x527_ACE0 finishes and unmaps it), and
//! +0x3A_FA00 sets the masks bit by bit with `or [mask], bit`. The buffer is write-combined, so each `or` reads the
//! memory uncached. With a handful of cars burning this one instruction took 18 ms of CPU a frame
//! (6P+8E CPU, RX 9070 XT), and nothing in a scene without them.
//!
//! Here the pointer the title keeps to the mapped buffer (+0xAB1_A6C8, its only way to the records) names a copy of
//! ours from the map to the unmap, when the finished records go to the buffer in one piece. The card gets the same
//! bytes. If the title's code is not the code expected, nothing is changed.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use pengvin_loader::near::{absolute_jump, emit_near_stub};
use pengvin_probe::Mutex;

use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};

/// Behind the call that maps the buffer: `mov edi, 0xa0; add rdi, [records]`.
const MAPPED: Site = Site {
    at: 0x501_eb2e,
    what: "the object masks' buffer mapped",
    bytes: &[
        0xbf, 0xa0, 0x00, 0x00, 0x00, 0x48, 0x03, 0x3d, 0x8e, 0xbb, 0xaf, 0x05,
    ],
};
/// Ahead of the call that unmaps it: `lea rcx, [records]`, and the call, which stays.
const FINISHED: Site = Site {
    at: 0x527_ad33,
    what: "the object masks finished",
    bytes: &[0x48, 0x8d, 0x0d, 0x8e, 0xf9, 0x89, 0x05],
};
/// The title's pointer to the mapped records.
const RECORDS: usize = 0xab1_a6c8;
const BYTES: usize = 0x80 * 0x5c0;

#[repr(C, align(4096))]
struct Copy(UnsafeCell<[u8; BYTES]>);
// SAFETY: written only through the title's own pointer, by the jobs that shared the buffer it stands in for, and
// read here once they are done.
unsafe impl Sync for Copy {}

static COPY: Copy = Copy(UnsafeCell::new([0; BYTES]));
static POINTER: AtomicUsize = AtomicUsize::new(0);
static BUFFER: Mutex<usize> = Mutex::new(0);
static LIVE: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(true);
static FRAMES: AtomicU64 = AtomicU64::new(0);

fn mode() -> bool {
    if LIVE.load(Ordering::Relaxed) {
        if let Ok(value) = std::fs::read_to_string(std::env::var("PENGVIN_SWITCH_FILE").unwrap_or_default()) {
            let on = match value.trim() {
                "0" => false,
                "1" => true,
                _ => return ON.load(Ordering::Relaxed),
            };
            if ON.swap(on, Ordering::Relaxed) != on {
                tracing::info!(
                    on,
                    copied = FRAMES.load(Ordering::Relaxed),
                    "object masks switched at map"
                );
            }
        }
    }
    ON.load(Ordering::Relaxed)
}

fn records() -> &'static AtomicUsize {
    // SAFETY: the title's own aligned pointer in its mapped data, set before the hooks were placed.
    unsafe { &*(POINTER.load(Ordering::Relaxed) as *const AtomicUsize) }
}

extern "win64" fn mapped() {
    let mut pending = BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    let buffer = records().load(Ordering::Acquire);
    if *pending != 0 || buffer == COPY.0.get() as usize {
        return;
    }
    if buffer == 0 || !mode() {
        return;
    }
    *pending = buffer;
    records().store(COPY.0.get() as usize, Ordering::Release);
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

extern "win64" fn finished() {
    let mut pending = BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    let buffer = std::mem::take(&mut *pending);
    if buffer == 0 || records().load(Ordering::Acquire) != COPY.0.get() as usize {
        return;
    }
    // SAFETY: the title's mapping of the 128 records, which it clears whole after each map, and our copy as long.
    unsafe { std::ptr::copy_nonoverlapping(COPY.0.get().cast::<u8>(), buffer as *mut u8, BYTES) };
    // SAFETY: SSE2 is baseline. Flush write-combined stores before submission.
    unsafe { std::arch::x86_64::_mm_sfence() };
    records().store(buffer, Ordering::Release);
}

fn call(code: &mut Vec<u8>, to: extern "win64" fn()) {
    code.extend([0x48, 0xb8]); // mov rax, to
    code.extend((to as usize as u64).to_le_bytes());
    code.extend([0xff, 0xd0]); // call rax
}

fn mapped_stub(base: usize) -> Vec<u8> {
    let mut code = Vec::new();
    call(&mut code, mapped);
    code.extend(&MAPPED.bytes[..5]);
    code.extend([0x48, 0xb8]); // mov rax, &records
    code.extend(((base + RECORDS) as u64).to_le_bytes());
    code.extend([0x48, 0x03, 0x38]); // add rdi, [rax]
    code.extend(absolute_jump(base + MAPPED.at + MAPPED.bytes.len()));
    code
}

fn finished_stub(base: usize) -> Vec<u8> {
    let mut code = Vec::new();
    call(&mut code, finished);
    code.extend([0x48, 0xb9]); // mov rcx, &records
    code.extend(((base + RECORDS) as u64).to_le_bytes());
    code.extend(absolute_jump(base + FINISHED.at + FINISHED.bytes.len()));
    code
}

fn place(base: usize, size: usize) -> Result<(), &'static str> {
    if RECORDS + size_of::<usize>() > size {
        return Err("object masks pointer");
    }
    // SAFETY: the image is mapped and nothing runs it yet (the caller's promise).
    for site in [&MAPPED, &FINISHED] {
        if unsafe { matches(base, size, site) } != Patched::Done {
            return Err(site.what);
        }
    }
    POINTER.store(base + RECORDS, Ordering::Relaxed);
    let stub = |site: &Site, code: Vec<u8>| {
        // SAFETY: a jump over bytes just compared, to code that runs them and returns behind them.
        let jump = unsafe { emit_near_stub(site.what, base + site.at, |_| Some(code)) }
            .ok_or(site.what)?;
        let mut bytes = vec![0x90; site.bytes.len()];
        bytes[..5].copy_from_slice(&jump);
        Ok(bytes)
    };
    // Both are made before either is placed; the end goes first, which does nothing without the start.
    let start = stub(&MAPPED, mapped_stub(base))?;
    let end = stub(&FINISHED, finished_stub(base))?;
    // SAFETY: as above.
    unsafe {
        if write(base, size, &FINISHED, &end) != Patched::Done {
            return Err(FINISHED.what);
        }
        if write(base, size, &MAPPED, &start) != Patched::Done {
            return Err(MAPPED.what);
        }
    }
    Ok(())
}

/// Places the two hooks. The image is mapped and no thread runs its code yet.
pub fn install(base: usize, size: usize) {
    match place(base, size) {
        Ok(()) => tracing::info!(
            "object masks: filled in ordinary memory and copied to the card's buffer once a frame"
        ),
        Err(what) => tracing::warn!(
            what,
            "object masks: the title's code differs, so they stay in the card's buffer"
        ),
    }
    if std::env::var("PENGVIN_MASKS_LIVE").as_deref() == Ok("1") {
        ON.store(false, Ordering::Relaxed);
        LIVE.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The copy goes to the buffer whole, and the title's pointer comes back.
    #[test]
    fn a_frame_ends_in_the_buffer() {
        let buffer = Box::leak(Box::new([0u8; BYTES]));
        let pointer: &'static AtomicUsize =
            Box::leak(Box::new(AtomicUsize::new(buffer.as_ptr() as usize)));
        POINTER.store(std::ptr::from_ref(pointer) as usize, Ordering::Relaxed);
        mapped();
        let there = pointer.load(Ordering::Relaxed);
        assert_ne!(there, buffer.as_ptr() as usize);
        // SAFETY: inside the copy, which only this test uses.
        unsafe {
            *(there as *mut u8) = 7;
            *((there + BYTES - 1) as *mut u8) = 9;
        }
        ON.store(false, Ordering::Relaxed);
        finished();
        ON.store(true, Ordering::Relaxed);
        assert_eq!(pointer.load(Ordering::Relaxed), buffer.as_ptr() as usize);
        assert_eq!((buffer[0], buffer[BYTES - 1]), (7, 9));
        mapped();
        pointer.store(0, Ordering::Release);
        mapped();
        finished();
        assert_eq!(pointer.load(Ordering::Acquire), 0);
        pointer.store(buffer.as_mut_ptr() as usize, Ordering::Release);
        mapped();
        let mut next = vec![0u8; BYTES];
        pointer.store(next.as_mut_ptr() as usize, Ordering::Release);
        mapped();
        finished();
        assert_eq!(next[0], 0);
        assert_eq!(pointer.load(Ordering::Acquire), next.as_ptr() as usize);
        pointer.store(buffer.as_mut_ptr() as usize, Ordering::Release);
        ON.store(false, Ordering::Relaxed);
        mapped();
        assert_eq!(pointer.load(Ordering::Relaxed), buffer.as_ptr() as usize);
        ON.store(true, Ordering::Relaxed);
    }

    #[test]
    fn the_stubs_return_behind_what_they_replace() {
        let base = 0x1_4000_0000;
        assert!(mapped_stub(base).ends_with(&absolute_jump(base + 0x501_eb3a)));
        assert!(finished_stub(base).ends_with(&absolute_jump(base + 0x527_ad3a)));
    }
}
