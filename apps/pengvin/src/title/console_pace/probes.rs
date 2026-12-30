// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::Acquire, Ordering::Relaxed};

use super::title_has;
use super::title::Title;

const TABLES: usize = 0x358_9A40;
const TABLES_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40];
const CONSTANTS: usize = 0x357_3AD0;
const CONSTANTS_ENTRY: [u8; 8] = [0x56, 0x48, 0x81, 0xEC, 0x40, 0x03, 0x00, 0x00];
const KNOWN: [(usize, &[u8]); 2] = [(TABLES, &TABLES_ENTRY), (CONSTANTS, &CONSTANTS_ENTRY)];

const AT_WORK: usize = 0x876_D283;
const CURRENT: usize = 0x876_AA30;
const CHANGED: usize = 0x876_D281;
const WAS_CUT: usize = 0x876_D282;
const WAS_HURRIED: usize = 0x876_D284;
const ALL_AT_ONCE: [usize; 2] = [0xAB4_8E98, 0xAB4_8EA0];
const SMOKE_CURRENT: usize = 0x876_AA0C;
const PICTURES: usize = 0x876_AA34;
const LISTS: usize = 0x876_AA80;
const LIST: usize = 0xE04;
const COUNT: usize = 0xE00;
const LIGHT: usize = 28;
const MOST_LIGHTS: usize = COUNT / LIGHT;
const LIGHT_KIND: usize = 0x18;
const FIXED_LIGHTS: usize = 2;
const NO_LIGHT: u32 = 1;
const DRAWN: usize = 0x876_D2E0;
const DRAWN_COUNT: usize = 0x876_E0E0;
const SHARES: [usize; 2] = [0xAB4_A5DC, 0xAB4_A5E0];
const BUDGETS: [Place; 4] = [
    Place { budget: 0x6B4_DD80, share: SHARES[0], room: 2048 },
    Place { budget: 0x6B4_DD84, share: SHARES[1], room: 2048 },
    Place { budget: 0x6B4_DE0C, share: SHARES[0], room: 16384 },
    Place { budget: 0x6B4_DE10, share: SHARES[1], room: 16384 },
];
const LANES: u32 = 32;
const VOLUMES: [usize; 2] = [0x876_D0A0, 0x876_D190];
const BEFORE: usize = 0x50;

const RESTED: [usize; 21] = [
    0x357_44E7, 0x357_4BFA, 0x357_5943, 0x357_650C, 0x357_97D7, 0x357_A048, 0x357_A8F7, 0x357_ACB7, 0x357_B9A3, 0x357_C1D7,
    0x357_C7E7, 0x357_CCBA, 0x357_DA90, 0x358_05CC, 0x358_3EF4, 0x358_4540, 0x358_50D7, 0x358_55F0, 0x358_8117, 0x358_86F7,
    0x358_9E7C,
];
const LIGHTS_READ: [(usize, [u8; 2]); 8] = [
    (0x1E_6D06, [0x8B, 0x15]),
    (0x1E_6F72, [0x8B, 0x05]),
    (0x203_00FD, [0x8B, 0x05]),
    (0x203_0147, [0x8B, 0x05]),
    (0x358_41F2, [0x2B, 0x05]),
    (0x358_42E8, [0x8B, 0x0D]),
    (0x358_D0C0, [0x8B, 0x05]),
    (0x358_D0E5, [0x2B, 0x05]),
];

static TABLES_BODY: AtomicUsize = AtomicUsize::new(0);
static PLACED: OnceLock<Probes> = OnceLock::new();

type Corners = [[f32; 4]; 5];

struct Place {
    budget: usize,
    share: usize,
    room: u32,
}

#[derive(Default)]
struct Budget {
    titles: AtomicU32,
    ours: AtomicU32,
}

#[repr(C, align(8))]
struct Own {
    at_work: AtomicU8,
    lights: AtomicU32,
    budgets: [Budget; BUDGETS.len()],
}

impl Own {
    fn new(at_work: u8, lights: u32) -> Own {
        Own { at_work: AtomicU8::new(at_work), lights: AtomicU32::new(lights), budgets: Default::default() }
    }
}

fn enough_for(runs: f64, titles: u32, share: f32, room: u32) -> u32 {
    let room = if share > 0.0 { (f64::from(room) / f64::from(share)) as u32 } else { room };
    let asked = (f64::from(titles) * runs).ceil() as u32;
    if runs > 1.0 { asked.min(room / LANES * LANES).next_multiple_of(LANES).max(titles) } else { titles }
}

struct Edit {
    at: usize,
    old: Vec<u8>,
    new: Vec<u8>,
}

fn aimed(base: usize, at: usize, [code, field]: [u8; 2], compared: Option<u8>, target: usize) -> Option<Vec<u8>> {
    let next = base + at + 6 + usize::from(compared.is_some());
    let distance = i32::try_from(target as i64 - next as i64).ok()?;
    Some([code, field].into_iter().chain(distance.to_le_bytes()).chain(compared).collect())
}

fn edits(base: usize, own: &Own) -> Option<Vec<Edit>> {
    let (at_work, lights) = (own.at_work.as_ptr() as usize, own.lights.as_ptr() as usize);
    let rested = RESTED.map(|at| (at, [0x80, 0x3D], Some(1), AT_WORK, at_work));
    let read = LIGHTS_READ.map(|(at, code)| (at, code, None, CURRENT, lights));
    let edit = |(at, code, compared, title, ours)| {
        let aimed = |target| aimed(base, at, code, compared, target);
        Some(Edit { at: base + at, old: aimed(base + title)?, new: aimed(ours)? })
    };
    rested.into_iter().chain(read).map(edit).collect()
}

pub(super) unsafe fn place(base: usize) -> Result<(), String> {
    unsafe { title_has(base, &KNOWN)? };
    let own = super::near_data(base + TABLES, size_of::<Own>())? as *mut Own;
    unsafe { own.write(Own::new(0, 0)) };
    let own: &'static Own = unsafe { &*own };
    let edits = edits(base, own).ok_or("no memory in reach of the title's code")?;
    unsafe { pengvin_loader::detour::detour(base + TABLES, &TABLES_ENTRY, &[], tables as *const () as usize, &TABLES_BODY) }
        .map_err(|e| format!("title+{TABLES:#x}: {e}"))?;
    let edits: Vec<(usize, &[u8], &[u8])> = edits.iter().map(|edit| (edit.at, &edit.old[..], &edit.new[..])).collect();
    unsafe { super::patch_all(&edits) }?;
    let _ = PLACED.set(Probes { title: Title(base), own });
    Ok(())
}

pub(super) fn placed() -> Option<Probes> {
    PLACED.get().copied()
}

extern "win64" fn tables() {
    let original: extern "win64" fn() = unsafe { std::mem::transmute(TABLES_BODY.load(Acquire)) };
    match placed().filter(|probes| probes.rests()) {
        Some(probes) => probes.constants(),
        None => original(),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Probes {
    title: Title,
    own: &'static Own,
}

impl Probes {
    unsafe fn read<T: Copy>(self, rva: usize) -> T {
        unsafe { self.title.read(rva) }
    }

    unsafe fn write<T>(self, rva: usize, value: T) {
        unsafe { self.title.write(rva, value) };
    }

    fn rests(self) -> bool {
        self.own.at_work.load(Relaxed) == 0 && unsafe { self.read::<u8>(AT_WORK) } != 0
    }

    pub(super) unsafe fn unsettled(self) -> bool {
        let said = |rva: usize| unsafe { self.read::<u8>(rva) } != 0;
        [CHANGED, WAS_CUT, WAS_HURRIED].into_iter().any(said) || !said(AT_WORK) || !unsafe { self.title.rays() }
    }

    pub(super) unsafe fn wanted_now(self) -> bool {
        let value = |rva: usize| unsafe { self.read::<f32>(rva) };
        ALL_AT_ONCE.into_iter().any(|share| value(share) >= 1.0) || unsafe { self.a_light_of_its_own_came() }
    }

    fn list(self, of: u32) -> usize {
        LISTS + (of & 1) as usize * LIST
    }

    unsafe fn count(self, list: usize) -> usize {
        (unsafe { self.read::<u32>(list + COUNT) } as usize).min(MOST_LIGHTS)
    }

    unsafe fn a_light_of_its_own_came(self) -> bool {
        let mine = self.own.lights.load(Relaxed);
        let (now, before) = (self.list(mine), self.list(1 ^ mine));
        let lit = |list: usize, light: usize| unsafe {
            light < self.count(list) && self.read::<u32>(list + light * LIGHT + LIGHT_KIND) != NO_LIGHT
        };
        (0..FIXED_LIGHTS).any(|light| lit(now, light) && !lit(before, light))
    }

    pub(super) unsafe fn looks_after(self, runs: f64) -> f32 {
        let mut largest = 0.0f32;
        for (place, budget) in BUDGETS.iter().zip(&self.own.budgets) {
            let (now, share) = unsafe { (self.read::<u32>(place.budget), self.read::<f32>(place.share)) };
            if now != budget.ours.load(Relaxed) {
                budget.titles.store(now, Relaxed);
            }
            let ours = enough_for(runs, budget.titles.load(Relaxed), share, place.room);
            if ours != now {
                unsafe { self.write(place.budget, ours) };
            }
            budget.ours.store(ours, Relaxed);
            largest = largest.max(share);
        }
        largest
    }

    pub(super) unsafe fn run(self, update: extern "win64" fn()) {
        let list = self.list(self.own.lights.load(Relaxed));
        let count = unsafe { self.count(list) };
        let corners = unsafe { self.corners() };
        update();
        let at_work = unsafe { self.read::<u8>(AT_WORK) };
        self.own.at_work.store(at_work, Relaxed);
        if at_work != 0 {
            unsafe {
                self.volumes_were_at(corners);
                self.lights_drawn(count);
            }
        }
    }

    pub(super) unsafe fn rest(self) {
        self.own.at_work.store(0, Relaxed);
        unsafe {
            self.lights_drawn(self.count(self.list(self.own.lights.load(Relaxed))));
            self.write(SMOKE_CURRENT, 1u32.wrapping_sub(self.read(SMOKE_CURRENT)));
            self.write(PICTURES, self.read::<u32>(PICTURES).wrapping_add(1) & 0xFFFF);
        }
    }

    unsafe fn corners(self) -> [Corners; VOLUMES.len()] {
        VOLUMES.map(|volumes| unsafe { self.read(volumes) })
    }

    unsafe fn volumes_were_at(self, corners: [Corners; VOLUMES.len()]) {
        VOLUMES.into_iter().zip(corners).for_each(|(volumes, corners)| unsafe { self.write(volumes + BEFORE, corners) });
    }

    unsafe fn lights_drawn(self, count: usize) {
        let mine = self.own.lights.load(Relaxed) & 1;
        let (now, before) = (self.list(mine), self.list(1 ^ mine));
        unsafe {
            self.write(now + COUNT, count as u32);
            let base = self.title.0;
            std::ptr::copy_nonoverlapping((base + now) as *const u8, (base + DRAWN) as *mut u8, count * LIGHT);
            self.write(DRAWN_COUNT, count as u32);
            self.write(before + COUNT, 0u32);
        }
        self.own.lights.store(1 ^ mine, Relaxed);
    }

    fn constants(self) {
        let write: extern "win64" fn() = unsafe { std::mem::transmute(self.title.0 + CONSTANTS) };
        write();
    }
}
