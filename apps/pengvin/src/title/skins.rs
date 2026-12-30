//! The title's skinning matrices. `SKIN` and `BONES` write them with `vmovntps`, which hands each
//! line to RAM and leaves nothing in the cache, and right behind them we read the lines again to
//! copy them to the card's twin (`arena::skin_streamed`). Each line then travels to RAM twice.
//!
//! With `PENGVIN_MATRICES=1` BONES writes its rows in a notebook of ours, per thread and small
//! enough to stay in the cache, and [`arena::skin_notebook`] copies them from there: once to the
//! RAM copy the title's own stores would have written (the title's CPU and, while the twin is not
//! there, the card read it), once to the card's twin. The RAM copy is still written, but nothing
//! reads it back.
//!
//! For that BONES is entered through its own entry, which SKIN jumps to without a call of ours to
//! hook, and the three stores of its loop become `vmovaps` (opcode `2B` -> `29`, the same length),
//! which leave the line in the cache. SKIN's own loop (the rows with inverses) is left as it is:
//! its stores are the only ones of its lines, so caching them would cost a read of the line (RFO)
//! what the copy's read costs now.

use pengvin_gpu::um::arena;
use pengvin_loader::near::{absolute_jump, place_near};
use pengvin_loader::replace::{Call, Entry, ReplaceError, patch_group, replace_all};
use std::alloc::{Layout, alloc_zeroed};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

type Handle = [usize; 2];
type Skin = unsafe extern "win64" fn(*mut Handle, usize, usize, u32, u8);
type Bones = unsafe extern "win64" fn(usize, usize, u32, usize);

const SKIN: usize = 0x534_d620;
const BONES: usize = 0x534_dba0;
const SKIN_CALLS: [usize; 5] = [0x3b_1a18, 0x3b_1d47, 0x133_a798, 0x39e_31e8, 0x39e_3254];
const BONES_CALLS: [usize; 2] = [0x44_6f31, 0x338_19ef];
const ROW: usize = 48;
/// BONES's prologue: the eight pushes its body expects on the stack, which the entry's replacement takes away.
const BONES_PUSHES: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
/// BONES from its entry to the function behind it (its cold blocks included), which the row stores are looked for in.
const BONES_BYTES: usize = 0x3fc;
/// The last three bytes of each of the loop's row stores: `vmovntps xmm4, [rdx+rax]`,
/// `vmovntps xmm0, [rdx+rax+0x10]` and `vmovntps xmm2, [rdx+rax+0x20]` are opcode `2B`, a ModRM
/// and a SIB; the last two end in their `disp8`. The VEX prefix in front is not matched: which of
/// its forms the title's code has is not in the listing.
const ROW_STORES: [[u8; 3]; 3] = [
    [0x2b, 0x24, 0x02],
    [0x2b, 0x44, 0x02],
    [0x2b, 0x54, 0x02],
];
/// How many rows a notebook holds (about 64 KiB, which stays in a core's L2); a longer run takes the title's own path.
const NOTEBOOK_ROWS: usize = 1368;
const NOTEBOOK_BYTES: usize = NOTEBOOK_ROWS * ROW;

const _: () = assert!(NOTEBOOK_BYTES.is_multiple_of(64) && BONES_PUSHES.len() < BONES_BYTES);

static BASE: AtomicUsize = AtomicUsize::new(0);
/// BONES's body behind the pushes, for the hook at its entry to call.
static BODY: AtomicUsize = AtomicUsize::new(0);
/// Whether BONES's loop writes its rows where the cache keeps them.
static ROWS: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// This thread's notebook, null until its first rows. Never given back: the threads that write rows live as long as the title.
    static NOTEBOOK: Cell<*mut u8> = const { Cell::new(std::ptr::null_mut()) };
    /// How many runs of BONES this thread has sent, for SKIN to tell whether the rows of its own run were BONES's.
    static SENT: Cell<usize> = const { Cell::new(0) };
}

unsafe extern "win64" fn skin(out: *mut Handle, pose: usize, map: usize, count: u32, inverse: u8) {
    unsafe {
        let title = std::mem::transmute::<usize, Skin>(BASE.load(Ordering::Relaxed) + SKIN);
        let sent = SENT.get();
        title(out, pose, map, count, inverse);
        // Without inverses SKIN jumps to BONES, which sent the rows itself; with them SKIN wrote its own.
        if inverse != 0 || SENT.get() == sent {
            arena::skin_streamed((*out)[0], count as usize * ROW);
        }
    }
}

unsafe extern "win64" fn bones(pose: usize, rows: usize, count: u32, map: usize) {
    unsafe {
        let len = count as usize * ROW;
        let body = BODY.load(Ordering::Relaxed);
        let book = if ROWS.load(Ordering::Relaxed) && len <= NOTEBOOK_BYTES { notebook() } else { std::ptr::null_mut() };
        // With its entry ours BONES is always run through the body behind the pushes, wherever the rows go.
        let (title, to) = match (body, book.is_null()) {
            (0, _) => (std::mem::transmute::<usize, Bones>(BASE.load(Ordering::Relaxed) + BONES), rows),
            (_, true) => (std::mem::transmute::<usize, Bones>(body), rows),
            (_, false) => (std::mem::transmute::<usize, Bones>(body), book as usize),
        };
        // `to` is the title's own buffer or a notebook of this thread's, which BONES writes `len` bytes into and nothing else reads.
        title(pose, to, count, map);
        if book.is_null() {
            arena::skin_streamed(rows, len);
        } else {
            arena::skin_notebook(rows, len, book);
        }
        SENT.set(SENT.get() + 1);
    }
}

/// This thread's notebook: `NOTEBOOK_BYTES` of whole lines, zeroed, the same one for the thread's life.
fn notebook() -> *mut u8 {
    let known = NOTEBOOK.get();
    if !known.is_null() {
        return known;
    }
    let Ok(layout) = Layout::from_size_align(NOTEBOOK_BYTES, 64) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `NOTEBOOK_BYTES` is not zero, so the layout has a size; the block is fresh, as large and as aligned as asked, and only read and written as bytes.
    let made = unsafe { alloc_zeroed(layout) };
    if !made.is_null() {
        NOTEBOOK.set(made);
    }
    made
}

/// The length of the VEX prefix in front of the opcode at `at` (2 or 3), 0 where there is none.
fn vex(code: &[u8], at: usize) -> usize {
    if at >= 3 && code[at - 3] == 0xc4 && code[at - 2] & 0x1f == 0x01 {
        3
    } else if at >= 2 && code[at - 2] == 0xc5 {
        2
    } else {
        0
    }
}

/// Where the loop's three row stores are in BONES's `code`, as the offsets of their opcodes; only
/// when they are there once, each behind the one before.
fn row_stores(code: &[u8]) -> Option<[usize; 3]> {
    let mut found = (0..code.len().checked_sub(17)?).filter(|&first| {
        let second = first + vex(code, first) + 3;
        let third = second + vex(code, second) + 4;
        vex(code, first) != 0
            && code[first..first + 3] == ROW_STORES[0]
            && code[second..second + 4] == [ROW_STORES[1][0], ROW_STORES[1][1], ROW_STORES[1][2], 0x10]
            && code[third..third + 4] == [ROW_STORES[2][0], ROW_STORES[2][1], ROW_STORES[2][2], 0x20]
    });
    let first = found.next()?;
    found.next().is_none().then(|| {
        let second = first + vex(code, first) + 3;
        [first, second, second + vex(code, second) + 4]
    })
}

/// What BONES needs for the notebook: its body to call, and the opcodes of its row stores to turn into `vmovaps`.
struct Planned {
    body: usize,
    rows: [usize; 3],
}

fn plan(base: usize) -> Option<Planned> {
    if !arena::matrices() {
        return None;
    }
    let at = base + BONES;
    // SAFETY: the title's image is mapped at `base`, far longer than BONES, and nothing of it runs yet.
    let code = unsafe { std::slice::from_raw_parts(at as *const u8, BONES_BYTES) };
    let rows = (code[..BONES_PUSHES.len()] == BONES_PUSHES).then(|| row_stores(code)).flatten();
    let Some(rows) = rows else {
        tracing::warn!("skins: BONES is not the code expected, so its rows keep going straight to RAM");
        return None;
    };
    // The pushes the entry's replacement takes away, then the body behind them: where the hook's call arrives, the stack is as BONES's own entry found it.
    let mut stub = Vec::with_capacity(BONES_PUSHES.len() + 14);
    stub.extend_from_slice(&BONES_PUSHES);
    stub.extend_from_slice(&absolute_jump(at + BONES_PUSHES.len()));
    let Some(body) = place_near("bones body", at, &stub) else {
        tracing::warn!("skins: no room near BONES for its body, so its rows keep going straight to RAM");
        return None;
    };
    Some(Planned { body, rows: rows.map(|row| at + row) })
}

fn call(base: usize, at: usize, target: usize, with: usize) -> Call<'static> {
    let [a, b, c, d] = (target as i32 - at as i32 - 5).to_le_bytes();
    Call { name: "skin", at: base + at, expected: [0xe8, a, b, c, d], with }
}

pub(super) unsafe fn install(base: usize) -> Result<(), ReplaceError> {
    BASE.store(base, Ordering::Release);
    let mut calls: Vec<_> = SKIN_CALLS
        .map(|at| call(base, at, SKIN, skin as *const () as usize))
        .into_iter()
        .collect();
    let planned = plan(base);
    let mut entries = Vec::new();
    match &planned {
        Some(_) => entries.push(Entry { name: "bones", at: base + BONES, expected: &BONES_PUSHES, with: bones as *const () as usize }),
        None => calls.extend(BONES_CALLS.map(|at| call(base, at, BONES, bones as *const () as usize))),
    }
    match unsafe { replace_all(&entries, &calls) } {
        Ok(_) => {
            arena::skins_told();
            if let Some(planned) = &planned {
                BODY.store(planned.body, Ordering::Release);
            }
        }
        Err(error @ ReplaceError::NotPutBack { .. }) => return Err(error),
        Err(error) => {
            tracing::warn!(%error, "skins: the title's own calls stay, the card reads them from RAM");
            return Ok(());
        }
    }
    let Some(planned) = planned else {
        return Ok(());
    };
    match unsafe { patch_group("bones rows", planned.rows.map(|row| (row, &[0x29u8][..]))) } {
        Ok(()) => {
            ROWS.store(true, Ordering::Release);
            let rows: Vec<String> = planned.rows.map(|row| format!("{row:#x}")).to_vec();
            tracing::info!(
                rows = ?rows,
                notebook_rows = NOTEBOOK_ROWS,
                "skins: BONES writes its rows in a notebook of ours, which the card's copy is read from"
            );
        }
        Err(error) => tracing::warn!(%error, "skins: BONES still writes its rows straight to RAM, so the card reads them from there"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 64 bytes of something else, then the loop's three row stores as the listing has them behind
    /// `vex`, then what follows.
    fn loop_bytes(vex: &[u8]) -> Vec<u8> {
        let mut code = vec![0x90u8; 64];
        for (tail, disp) in [(ROW_STORES[0], &[][..]), (ROW_STORES[1], &[0x10][..]), (ROW_STORES[2], &[0x20][..])] {
            code.extend_from_slice(vex);
            code.extend_from_slice(&tail);
            code.extend_from_slice(disp);
        }
        code.extend_from_slice(&[0x48, 0x39, 0xee]);
        code
    }

    #[test]
    fn the_row_stores_are_found_by_their_bytes_only_when_they_are_there_once() {
        // Either form of the VEX prefix: the opcodes of the three stores, which start at 64, 70 and 77.
        for (vex, opcodes) in [(&[0xc4, 0xe1, 0x78][..], [67, 73, 80]), (&[0xc5, 0xf8][..], [66, 71, 77])] {
            let code = loop_bytes(vex);
            assert_eq!(row_stores(&code), Some(opcodes), "{vex:02x?}");
            let mut twice = code.clone();
            twice.extend_from_slice(&code);
            assert_eq!(row_stores(&twice), None, "two loops are not patched");
        }
        let code = loop_bytes(&[0xc4, 0xe1, 0x78]);
        assert_eq!(row_stores(&[0x90; 64]), None);
        assert_eq!(row_stores(&[]), None);
        assert_eq!(row_stores(&loop_bytes(&[])), None, "no VEX prefix in front of the opcodes");
        assert_eq!(row_stores(&loop_bytes(&[0x0f])), None, "the opcode without a VEX prefix is another instruction");

        let mut cached = code.clone();
        cached[80] = 0x29;
        assert_eq!(row_stores(&cached), None, "the third store is not `vmovntps`");
        let mut apart = code.clone();
        apart[73] = 0x90;
        assert_eq!(row_stores(&apart), None, "the second store is not right behind the first");
        let mut moved = code.clone();
        moved[76] = 0x30;
        assert_eq!(row_stores(&moved), None, "the second store is not the one of [rdx+rax+0x10]");
    }

    #[test]
    fn a_notebook_is_whole_lines_of_zeroed_rows_and_the_thread_keeps_it() {
        let book = notebook();
        assert!(!book.is_null());
        assert_eq!(book as usize % 64, 0, "`vmovaps` wants 16, a line wants 64");
        assert_eq!(notebook(), book, "one notebook per thread");
        // SAFETY: `NOTEBOOK_BYTES` bytes of the notebook this test's thread just got, only read here.
        let bytes = unsafe { std::slice::from_raw_parts(book, NOTEBOOK_BYTES) };
        assert!(bytes.iter().all(|&b| b == 0));
    }
}
