// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later

pub(super) const UPDATE: usize = 0x22_CBA0;
pub(super) const UPDATE_ENTRY: [u8; 12] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xE8, 0x00, 0x00, 0x00];
const RAYS: usize = 0x22_9B60;
const RAYS_ENTRY: [u8; 9] = [0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0xC7, 0xD1, 0x04];
const CUT: usize = 0x202_E660;
const CUT_ENTRY: [u8; 16] =
    [0x80, 0x3D, 0x61, 0xBA, 0x73, 0x06, 0x00, 0x0F, 0x84, 0x03, 0xE7, 0xD7, 0x02, 0xB0, 0x01, 0xC3];
const TIME_JUMPS: usize = 0x356_5E20;
const TIME_JUMPS_ENTRY: [u8; 13] = [0x8B, 0x05, 0x6A, 0x4B, 0x81, 0x05, 0x89, 0xC1, 0xF7, 0xD9, 0x0F, 0x48, 0xC8];

pub(super) const KNOWN: [(usize, &[u8]); 4] =
    [(UPDATE, &UPDATE_ENTRY), (RAYS, &RAYS_ENTRY), (CUT, &CUT_ENTRY), (TIME_JUMPS, &TIME_JUMPS_ENTRY)];

#[derive(Clone, Copy)]
pub(super) struct Title(pub(super) usize);

impl Title {
    pub(super) unsafe fn read<T: Copy>(self, rva: usize) -> T {
        unsafe { ((self.0 + rva) as *const T).read_volatile() }
    }

    pub(super) unsafe fn write<T>(self, rva: usize, value: T) {
        unsafe { ((self.0 + rva) as *mut T).write_volatile(value) };
    }

    unsafe fn says(self, rva: usize) -> bool {
        let question: extern "win64" fn() -> u8 = unsafe { std::mem::transmute(self.0 + rva) };
        question() != 0
    }

    pub(super) unsafe fn rays(self) -> bool {
        unsafe { self.says(RAYS) }
    }

    pub(super) unsafe fn cut(self) -> bool {
        unsafe { self.says(CUT) || self.says(TIME_JUMPS) }
    }
}
