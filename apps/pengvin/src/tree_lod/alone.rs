//! +0x4E65350 dispatches through slot +0x180. The two retail tables with
//! +0x4E656E0 there are +0x646D6D0 and +0x646D060. Capture the owner's
//! LOD tier at construction, before the latter constructor replaces RDX
//! with the model (+0xB6BCA). Never retain or dereference a past owner.
use super::{AtomicUsize, DetourError, Ordering, detour};
use std::collections::HashSet;
use std::sync::{LazyLock, RwLock};

static NORMAL: AtomicUsize = AtomicUsize::new(0);
static OTHER: AtomicUsize = AtomicUsize::new(0);
type Constructor = extern "win64" fn(usize, usize, usize) -> usize;

type Bucket = RwLock<HashSet<usize>>;
static ALONE: LazyLock<[Bucket; 64]> = LazyLock::new(default_buckets);

fn default_buckets() -> [Bucket; 64] {
    std::array::from_fn(|_| Bucket::default())
}

fn bucket(draw: usize) -> &'static Bucket {
    &ALONE[(draw >> 6) & 63]
}

fn remember(draw: usize, flags: u8) {
    let mut set = bucket(draw).write().unwrap_or_else(|e| e.into_inner());
    // single/shown.rs::detail and visible/emit.rs. Not actor type +0x30.
    if flags & 15 == 5 {
        set.insert(draw);
    } else {
        set.remove(&draw);
    }
}

fn construct(target: &AtomicUsize, draw: usize, owner: usize, data: usize) -> usize {
    // SAFETY: both sites take the live entity in RDX. +0xB60B9 reads
    // this nibble, +0xB6C06 reads the same entity's visibility flags.
    let flags = unsafe { ((owner + 0x96) as *const u8).read() };
    remember(draw, flags);
    // SAFETY: install publishes the corresponding three-argument trampoline.
    let original =
        unsafe { std::mem::transmute::<usize, Constructor>(target.load(Ordering::Acquire)) };
    original(draw, owner, data)
}

extern "win64" fn normal(draw: usize, owner: usize, data: usize) -> usize {
    construct(&NORMAL, draw, owner, data)
}

extern "win64" fn other(draw: usize, owner: usize, data: usize) -> usize {
    construct(&OTHER, draw, owner, data)
}

pub(super) fn restore(draw: usize, stock: f32, scale: f32) -> f32 {
    if scale < 1.
        && bucket(draw)
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&draw)
    {
        stock / scale
    } else {
        stock
    }
}

// SAFETY: same mapped Scarlett image and startup exclusion as place().
pub(super) unsafe fn install(base: usize) -> Result<(), DetourError> {
    // SAFETY: whole pushes and stack adjustment, no relative operands.
    unsafe {
        detour(
            base + 0xb_5f60,
            &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57],
            &[],
            normal as *const () as usize,
            &NORMAL,
        )?;
        detour(
            base + 0xb_6bc0,
            &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20],
            &[],
            other as *const () as usize,
            &OTHER,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sixth_tier_even_after_reuse() {
        let draw = 0x1000;
        assert_eq!(restore(draw, 0.4, 0.5), 0.4);
        for tier in 0..16 {
            remember(draw, 0xa5);
            assert_eq!(restore(draw, 0.4, 0.5), 0.8);
            assert_eq!(restore(draw, 0.4, 1.), 0.4);
            remember(draw, 0xf0 | tier);
            assert_eq!(restore(draw, 0.4, 0.5), if tier == 5 { 0.8 } else { 0.4 });
        }
    }
}
