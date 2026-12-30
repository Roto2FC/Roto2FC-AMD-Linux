//! Whether the local player drives, or on foot has a weapon out, for `input.aim_half_pull`, `display.armed_cap` and
//! `display.drive_cap`.
//!
//! Two answers of the title's are read. `+0x76d1628` is the weapon its `Draw_Weapon` event last named (`+0x18b5250`
//! writes it, `+0x57d5f30` clears it at `Holster_Weapon`; both check the ped is the local player). The hands are
//! component 0x4b's attachment slots at `+0x1410`, indices 0 and 1 (`+0x3bf420`: hand primary and secondary; holsters
//! are 2 and up), followed as `+0xc170c0` follows them. Every read is guarded and only read: a table half written
//! gives a wrong answer for a frame, never a fault.
//!
//! What a weapon is, [`gun`] reads from the title's own record of it, as its script answers do: the record is found by
//! hash as `+0x81790` finds it, and its flags are the bits `+0x50e1330` tests from `+0x74` on. `IS_WEAPON_A_GUN` is
//! bit 4, the fishing rod 0x9c, the camera 0xc9, the binoculars 0xcb; its group is what `+0xfa3040` compares.

use std::sync::atomic::{AtomicU64, Ordering};

use pengvin_linux::title::read;

const FRONTEND: usize = 0x984_8c01;
const PAUSE_FLAGS: usize = 0xabb_e2e0;
const SYSTEM_PAUSE: usize = 0x744_6278;
const LOADING: usize = 0x745_3ed0;
const LOCAL_PLAYER: usize = 0xab5_6e38;
const DRAWN: usize = 0x76d_1628;
const PED_STRIDE: usize = 0xabb_eecc;
const PED_MAP: usize = 0xabb_eed8;
const PED_POOLS: usize = 0xabb_eee8;

const ENTITY_KIND: usize = 0x30;
const ENTITY_HANDLE: usize = 0x9c;
const VEHICLE: u8 = 2;
const PED: u8 = 3;

const VEHICLE_ALT: usize = 0x46;
const VEHICLE_SEAT: usize = 0x47;
const ATTACHMENTS: usize = 0x4b;
const UNARMED: u32 = 0xa271_9263;

/// The component `+0x213c790` reads the selected weapon from: its item at `+0x90`, the hash at `+0x28` of that.
const SELECTED: usize = 0x19;
const WEAPONS: usize = 0xa92_2fc0;
const WEAPON_HEAP: usize = 0xab8_3ec0;
const GUN: usize = 4;
/// Held and aimed with, and no gun: the fishing rod, the camera, the binoculars.
const TOOLS: [usize; 3] = [0x9c, 0xc9, 0xcb];
/// Their pull opens a scope, which half a one may not.
const SNIPERS: u32 = 0xb7bb_d827;

/// A pointer of the title's: aligned, in the low half, not near null.
fn pointer(at: usize, align: usize) -> Option<usize> {
    let to = read::<u64>(at)? as usize;
    (to >= 0x1_0000 && to >> 47 == 0 && to.is_multiple_of(align)).then_some(to)
}

fn component(base: usize, handle: u32, component: usize) -> Option<usize> {
    if handle & 0x003e_0000 != 0x0006_0000 {
        return None;
    }
    let stride = read::<u32>(base + PED_STRIDE)? as usize;
    let entity = (handle & 0x1_ffff) as usize;
    if entity >= 0x1_0000 || stride > 0x400 || component >= stride {
        return None;
    }
    let slot = read::<u16>(pointer(base + PED_MAP, 2)? + (entity * stride + component) * 2)?;
    if slot == u16::MAX {
        return None;
    }
    let pool = pointer(base + PED_POOLS, 4)? + component * 16;
    let size = read::<u64>(pool + 8)?;
    if !(1..=0x4_0000).contains(&size) {
        return None;
    }
    Some(pointer(pool, 4)? + usize::from(slot) * size as usize)
}

/// The local seat or alternate mount, for protecting the player’s vehicle from rate changes.
pub fn local_vehicle(base: usize) -> Option<usize> {
    let handle = read::<u32>(pointer(base + LOCAL_PLAYER, 4)? + ENTITY_HANDLE)?;
    [(VEHICLE_SEAT, 0x898), (VEHICLE_ALT, 0xda0)].into_iter().find_map(|(id, offset)| {
        let at = component(base, handle, id)?;
        let vehicle = pointer(at + offset, 4)?;
        (read::<u8>(vehicle + ENTITY_KIND)? == VEHICLE).then_some(vehicle)
    })
}

fn in_vehicle(base: usize, handle: u32) -> bool {
    let vehicle = |at| pointer(at, 4).is_some_and(|to| read::<u8>(to + ENTITY_KIND) == Some(VEHICLE));
    component(base, handle, VEHICLE_SEAT)
        .is_some_and(|at| read::<u32>(at + 0x10).is_some_and(|flags| flags & 0x20 != 0) && vehicle(at + 0x898))
        || component(base, handle, VEHICLE_ALT)
            .is_some_and(|at| read::<u8>(at + 0xdb2).is_some_and(|flags| flags & 1 != 0) && vehicle(at + 0xda0))
}

/// The weapon one hand holds, by hash; `None` for an empty or unreadable slot.
fn hand(table: usize, count: u16, index: u8) -> Option<u32> {
    if index == u8::MAX || u16::from(index) >= count {
        return None;
    }
    let entry = pointer(table + usize::from(index) * 8, 4)?;
    // `+0xc173e0`: the item at +0x20, or the one at +0x70 where there is none.
    let item = pointer(entry + 0x20, 4).or_else(|| pointer(entry + 0x70, 4))?;
    read::<u32>(pointer(item + 0x28, 4)? + 0x20)
}

fn weapon_in_hand(base: usize, handle: u32) -> Option<bool> {
    let slots = component(base, handle, ATTACHMENTS)? + 0x1410;
    let table = pointer(slots + 0x78, 4)?;
    let count = read::<u16>(slots + 0x80)?;
    let hands = read::<[u8; 2]>(slots + 0x88)?;
    Some(hands.into_iter().filter_map(|index| hand(table, count, index)).any(|hash| hash != 0 && hash != UNARMED))
}

/// The title's record of a weapon.
fn record(base: usize, hash: u32) -> Option<usize> {
    let table = pointer(base + WEAPONS, 4)?;
    let count = read::<u32>(table + 0x14)? as usize;
    let offsets = pointer(table + 0x18, 4)?;
    let heap = pointer(base + WEAPON_HEAP, 4)?;
    (0..count.min(4096)).find_map(|at| {
        let offset = read::<u32>(offsets + at * 4).filter(|&offset| offset != 0)?;
        let record = heap + offset as usize;
        (read::<u32>(record + 0x20)? == hash).then_some(record)
    })
}

fn is_gun(record: usize) -> Option<bool> {
    let flags = read::<[u32; 8]>(record + 0x74)?;
    let group = read::<u32>(pointer(pointer(record + 0x28, 4)? + 0x10, 4)? + 0x2c)?;
    Some(hand_gun(&flags, group))
}

fn hand_gun(flags: &[u32; 8], group: u32) -> bool {
    let has = |bit: usize| flags[bit / 32] >> (bit % 32) & 1 != 0;
    has(GUN) && !TOOLS.into_iter().any(has) && group != SNIPERS
}

/// The weapon the local player has selected, by hash, and whether it is a gun without a sniper's scope. Asked past
/// [`player`], so the ped is the player's and in play. A weapon stays what it is: only the last one's answer is kept.
pub fn gun(base: usize) -> Option<(u32, bool)> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let handle = read::<u32>(pointer(base + LOCAL_PLAYER, 4)? + ENTITY_HANDLE)?;
    let selected = component(base, handle, SELECTED)
        .and_then(|at| read::<u32>(pointer(at + 0x90, 4)? + 0x28))
        .filter(|&hash| hash != 0 && hash != UNARMED);
    let hash = selected.or_else(|| read::<u32>(base + DRAWN).filter(|&hash| hash != 0))?;
    let last = LAST.load(Ordering::Relaxed);
    if (last >> 32) as u32 == hash {
        return Some((hash, last & 1 != 0));
    }
    let gun = is_gun(record(base, hash)?)?;
    LAST.store(u64::from(hash) << 32 | u64::from(gun), Ordering::Relaxed);
    Some((hash, gun))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Player {
    OnFoot { armed: bool },
    InVehicle,
}

/// The local player in play; `None` in a menu, a pause or a load. `base` is the mapped retail image.
pub fn player(base: usize) -> Option<Player> {
    let quiet = read::<u8>(base + FRONTEND)? == 0
        && read::<[u8; 2]>(base + PAUSE_FLAGS)? == [0; 2]
        && read::<u8>(base + SYSTEM_PAUSE)? == 0
        && read::<u32>(base + LOADING)? == 0;
    if !quiet {
        return None;
    }
    let ped = pointer(base + LOCAL_PLAYER, 4)?;
    if read::<u8>(ped + ENTITY_KIND)? != PED {
        return None;
    }
    let handle = read::<u32>(ped + ENTITY_HANDLE)?;
    if in_vehicle(base, handle) {
        return Some(Player::InVehicle);
    }
    let drawn = read::<u32>(base + DRAWN)? != 0;
    Some(Player::OnFoot { armed: drawn || weapon_in_hand(base, handle).unwrap_or(false) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_pull_is_for_guns_and_no_tool_or_scope() {
        let flags = |bits: &[usize]| {
            let mut flags = [0u32; 8];
            bits.iter().for_each(|bit| flags[bit / 32] |= 1 << (bit % 32));
            flags
        };
        const RIFLES: u32 = 0x39d5_c192;
        // (case, flags, group, want)
        let cases = [
            ("a rifle", flags(&[GUN, 0x20]), RIFLES, true),
            ("a sniper rifle", flags(&[GUN]), SNIPERS, false),
            ("a grenade", flags(&[]), 0x5c4c_5883, false),
            ("the fishing rod", flags(&[GUN, 0x9c]), 0, false),
            ("the camera", flags(&[GUN, 0xc9]), 0, false),
            ("the binoculars", flags(&[0xcb]), 0, false),
        ];
        for (case, flags, group, want) in cases {
            assert_eq!(hand_gun(&flags, group), want, "{case}");
        }
    }
}
