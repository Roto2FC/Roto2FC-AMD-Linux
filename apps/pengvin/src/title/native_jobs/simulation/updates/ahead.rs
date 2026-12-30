// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later
// From Coroq 1.6.0, title_opt/sim_pieces/ahead.rs. PENGVIN_DELANTE=1 turns it on.

use super::Entry;
use crate::title::native_jobs::peek::{guarded, peek};
use pengvin_linux::mem::SPACE;
use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
use std::ptr::null;
use std::sync::OnceLock;

const MOST: usize = super::WIDTH as usize;
const WITH_PARTS: usize = 0x0008_eee0;
const WITH_BONES: usize = 0x0007_92d0;
const WIDE: usize = 0x04ee_aa70;

const ACTOR_OF_AN_OBJECT: usize = 0x28;
const SHAPE: usize = 0x08;
const PARTS_COUNT: usize = 0x1c;
const PARTS_LIST: usize = 0x20;
const PARTS_KINDS: usize = 0x28;
const KIND_LOOKED_FOR: u64 = 1 << (31 + 9);
const KIND_OF_A_PART: usize = 0x10;

const LINES_OF_AN_OBJECT: [usize; 5] = [0x70, 0x9c, 0xc4, 0x100, 0x138];
const LINES_OF_AN_ACTOR: [usize; 3] = [0xc4, 0x100, 0x138];
const LINES_WITH_BONES: [usize; 6] = [0x228, 0x298, 0x2d0, 0x2f0, 0x310, 0x33c];
const LINES_WHEN_WIDE: [usize; 7] = [0x208, 0x240, 0x280, 0x2c0, 0x320, 0x37c, 0x39c];
const NAMED_BY_AN_OBJECT_WITH_BONES: [(usize, usize); 4] = [(0x110, 0x90), (0x130, 0), (0x148, 0), (0x80, 0x148)];


pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("PENGVIN_DELANTE").as_deref() == Some(std::ffi::OsStr::new("1")) && guarded();
        tracing::info!(on, "simulation: object lines asked for in advance (PENGVIN_DELANTE)");
        on
    })
}

// Only hints depend on these speculative loads. A mapping may disappear even
// after a range check. The guarded assembly load returns zero on SIGSEGV/SIGBUS.
#[inline(always)]
unsafe fn word(from: *const u8, offset: usize) -> usize {
    let at = from.addr();
    if at < SPACE.start || at > SPACE.end - 8 - offset || !at.is_multiple_of(8) {
        return 0;
    }
    peek(at + offset)
}

#[inline(always)]
unsafe fn named(from: *const u8, offset: usize) -> *const u8 {
    unsafe { word(from, offset) as *const u8 }
}

unsafe fn parts(actor: *const u8) -> Option<(*const u8, usize)> {
    unsafe {
        if word(actor, PARTS_KINDS) & KIND_LOOKED_FOR as usize == 0 {
            return None;
        }
        // The count is the high half of the aligned word at 0x18.
        let count = (word(actor, PARTS_COUNT - 4) >> 32).min(MOST);
        let list = named(actor, PARTS_LIST);
        (count != 0 && SPACE.contains(&list.addr()) && list.addr().is_multiple_of(8)).then_some((list, count))
    }
}

/// Requires the guards installed by `on` and at most WIDTH claimed entries.
#[inline]
pub(super) unsafe fn ask(taken: &[Entry], next: &[Entry], title: usize) {
    let line = |at: *const u8| unsafe { _mm_prefetch::<_MM_HINT_T0>(at.cast()) };
    let object = |record: &Entry| (record.flags & 1 != 0 && !record.object.is_null()).then_some(record.object.cast_const());
    let mut parted = 0;
    let mut met = [(null::<u8>(), null::<u8>()); MOST];
    let mut found = 0;
    for object in taken.iter().chain(next).filter_map(object) {
        line(object.wrapping_add(ACTOR_OF_AN_OBJECT));
    }
    unsafe {
        for object in taken.iter().filter_map(object) {
            let actor = named(object, ACTOR_OF_AN_OBJECT);
            if !actor.is_null() {
                line(actor);
                met[found] = (object, actor);
                found += 1;
            }
        }
        for (object, actor) in &met[..found] {
            LINES_OF_AN_OBJECT.iter().for_each(|at| line(object.wrapping_add(*at)));
            LINES_OF_AN_ACTOR.iter().for_each(|at| line(actor.wrapping_add(*at)));
        }
        let mut with_parts = [(null::<u8>(), 0); MOST];
        for &(object, actor) in &met[..found] {
            let update = word(named(actor, 0), 16).wrapping_sub(title);
            if update == WITH_PARTS {
                let shape = named(actor, SHAPE);
                if !shape.is_null() {
                    line(shape.wrapping_add(0x10));
                }
                if let Some(pair) = parts(actor) {
                    line(pair.0);
                    with_parts[parted] = pair;
                    parted += 1;
                }
            } else if update == WITH_BONES {
                LINES_WITH_BONES.iter().for_each(|at| line(actor.wrapping_add(*at)));
                for (from, at) in NAMED_BY_AN_OBJECT_WITH_BONES {
                    let to = named(object, from);
                    if !to.is_null() {
                        line(to.wrapping_add(at));
                    }
                }
            } else if update == WIDE {
                LINES_WHEN_WIDE.iter().for_each(|at| line(actor.wrapping_add(*at)));
            }
        }
        for &(list, count) in &with_parts[..parted] {
            for i in 0..count {
                let part = named(list, i * 8);
                if !part.is_null() {
                    line(part.wrapping_add(KIND_OF_A_PART));
                }
            }
        }
    }
}

#[test]
fn arreglo27_speculation_stops_at_bad_or_lost_pointers() {
    use pengvin_linux::mem::{self, Access, Owner, PAGE, Place};
    assert!(guarded());
    let place = Place::Within { lowest: 1 << 32, highest: SPACE.end };
    let base = mem::reserve(place, 2 * PAGE, PAGE, Owner::Title).unwrap();
    mem::commit(base, PAGE, Access::ReadWrite).unwrap();
    let actor = base as *const u8;
    let list = base + PAGE;
    // The second page is reserved but unreadable.
    unsafe {
        assert_eq!(word(null(), 16), 0);
        assert_eq!(word(actor.wrapping_add(1), 0), 0);
        assert_eq!(word(list as *const u8, 0), 0);
        ((base + PARTS_COUNT) as *mut u32).write(99);
        ((base + PARTS_LIST) as *mut usize).write(list + 1);
        ((base + PARTS_KINDS) as *mut u64).write(KIND_LOOKED_FOR);
        assert!(parts(actor).is_none());
        ((base + PARTS_LIST) as *mut usize).write(list);
        assert_eq!(parts(actor), Some((list as *const u8, MOST)));
        ((base + ACTOR_OF_AN_OBJECT + 128) as *mut usize).write(base);
        let entry = Entry { object: (base + 128) as *mut u8, _reserved: 0, flags: 1, data: 0, _tail: 0 };
        ask(std::slice::from_ref(&entry), &[], base); // null vtable
        (base as *mut usize).write(base + 512);
        ((base + 528) as *mut usize).write(base + WITH_PARTS);
        ask(&[entry], &[], base); // inaccessible parts
    }
    mem::release(base).unwrap();
}
