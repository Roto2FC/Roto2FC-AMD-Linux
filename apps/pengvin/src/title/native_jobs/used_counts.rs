// Copyright (C) 2026 the Coroq contributors.
// SPDX-License-Identifier: GPL-3.0-or-later
// From Coroq 1.6.0, title_opt/native_jobs/used_counts.rs.

use super::STRIDE;
use super::image::global;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const SWITCH: &str = "PENGVIN_USED_COUNTS";
const FRAME: usize = 0xabb_ef44;
const SPREAD: u32 = 0x9e37_79b1;
const ONE_IN: u64 = 1024;
const PLACES: usize = 64;

static ENABLED: AtomicBool = AtomicBool::new(false);
static WRITTEN: Written = Written::NONE;
static LOOKS: AtomicU64 = AtomicU64::new(0);
static BLOCKS: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);

pub(super) fn install() {
    let on = std::env::var_os(SWITCH).as_deref() == Some(std::ffi::OsStr::new("1"));
    ENABLED.store(on, Relaxed);
    if on {
        tracing::info!(
            "used_counts: las tareas del grafo solo escriben los bloques de contadores que usan ({SWITCH}=1)"
        );
    }
}

#[inline(always)]
pub(super) unsafe fn only(graph: *mut u8) -> bool {
    if !ENABLED.load(Relaxed) {
        return false;
    }
    let image = unsafe { global::<u32>(FRAME) };
    if !WRITTEN.first_of(graph as usize, image) {
        return unsafe { std::arch::x86_64::_rdtsc() } % ONE_IN != 0
            || unsafe { still_in_step(graph) };
    }
    unsafe {
        let rows = graph.add(0x1aa0).cast::<*const [u8; STRIDE]>().read();
        let tasks = u32::from(graph.add(0x1aa8).cast::<u16>().read());
        if tasks != 0 {
            tell(blocks_used(
                &*rows.add((image.wrapping_mul(SPREAD) % tasks) as usize),
            ));
        }
    }
    false
}

#[cold]
unsafe fn still_in_step(graph: *mut u8) -> bool {
    CHECKED.fetch_add(1, Relaxed);
    let counts = unsafe { &*graph.add(0x310).cast::<[[u8; STRIDE]; 8]>() };
    let kept = in_step(counts);
    if !kept {
        ENABLED.store(false, Relaxed);
        tracing::warn!(
            "used_counts: la tabla de contadores difiere del plano pendiente; se vuelve a escribir entera ({SWITCH})"
        );
    }
    kept
}

fn in_step(counts: &[[u8; STRIDE]; 8]) -> bool {
    let (waits, planes) = counts.split_last().expect("eight planes");
    (0..STRIDE).all(|at| waits[at] == planes.iter().fold(0, |any, plane| any | plane[at]))
}

struct Written([AtomicU64; PLACES]);

impl Written {
    const NONE: Written = Written([const { AtomicU64::new(u64::MAX) }; PLACES]);

    #[inline(always)]
    fn first_of(&self, graph: usize, image: u32) -> bool {
        let mixed = (graph as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let now = mixed << 32 | u64::from(image);
        let last = &self.0[(mixed >> 58) as usize];
        let first = last.load(Relaxed) != now;
        if first {
            last.store(now, Relaxed);
        }
        first
    }
}

fn blocks_used(row: &[u8; STRIDE]) -> u64 {
    row.chunks(32)
        .filter(|block| block.iter().any(|&byte| byte != 0))
        .count() as u64
}

fn tell(used: u64) {
    let blocks = BLOCKS.fetch_add(used, Relaxed) + used;
    let looks = LOOKS.fetch_add(1, Relaxed) + 1;
    if looks.is_power_of_two() && looks.trailing_zeros() % 3 == 0 {
        tracing::info!(
            "used_counts: {looks} muestras (1/fotograma y grafo): {:.1} de {} bloques usados; {} comprobaciones OK ({SWITCH})",
            blocks as f64 / looks as f64,
            STRIDE.div_ceil(32),
            CHECKED.load(Relaxed)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_invariant_detects_mismatch() {
        let mut counts = [[0; STRIDE]; 8];
        assert!(in_step(&counts));
        counts[2][40] = 3;
        assert!(!in_step(&counts));
        counts[7][40] = 3;
        assert!(in_step(&counts));
    }
}
