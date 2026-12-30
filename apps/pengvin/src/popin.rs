//! Coarser models from closer, without anything disappearing any sooner.
//!
//! The title picks a mesh's level at `+0xB_0760`: the first whose authored distance, times a scale, is past the
//! camera's, and the last one it has when none is. What stops being drawn is decided elsewhere, so scaling this alone
//! only ever changes which model is drawn. Batches walk the ends of the levels ([`ends`]) instead, and there the last
//! end stays where the title put it.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use pengvin_loader::detour::{DetourError, detour};

const LEVEL: usize = 0xb_0760;
/// Up to here, in meters, the title's own levels: the player's vehicle and what is beside it.
const NEAR: f32 = 15.0;
/// From here the whole scale.
const FAR: f32 = 40.0;
const LEAST: f32 = 0.3;

static SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The scale of the distances between models: 1 for the title's own, less for coarser ones sooner.
pub(crate) fn set(scale: f32) {
    let scale = if scale.is_finite() { scale.clamp(LEAST, 1.0) } else { 1.0 };
    SCALE.store(scale.to_bits(), Ordering::Relaxed);
    if scale < 1.0 && CALLS.fetch_add(1, Ordering::Relaxed) % 60 == 59 {
        let [meshes, coarser, batches] = SEEN.each_ref().map(|seen| seen.swap(0, Ordering::Relaxed));
        tracing::info!(scale, meshes, coarser, batches, "popin");
    }
}

static CALLS: AtomicU32 = AtomicU32::new(0);
/// Of the meshes looked at, one in 64: how many, and how many got a coarser model than the title's own. And of the
/// batches, those with moved ends, one in 64 or fewer.
static SEEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

fn scale() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Relaxed))
}

/// The scale for something `distance` away.
fn at(scale: f32, distance: f32) -> f32 {
    1.0 - (1.0 - scale) * ((distance - NEAR) / (FAR - NEAR)).clamp(0.0, 1.0)
}

/// Where a level that ended at `end` ends now: the distance `d` that is `end * at(scale, d)`.
fn moved(scale: f32, end: f32) -> f32 {
    if !(end > NEAR && end.is_finite()) {
        return end;
    }
    let slope = (1.0 - scale) / (FAR - NEAR);
    let within = end * (1.0 + NEAR * slope) / (1.0 + end * slope);
    if within < FAR { within } else { end * scale }
}

/// The ends of a batch's levels, and how long each takes to fade into the next: all but the last.
pub(crate) fn ends(ends: &mut [f32; 4], widths: &mut [f32; 4], last: usize) {
    let scale = scale();
    if scale < 1.0 && (1..4).contains(&last) {
        if ends[0].to_bits() & 63 == 0 {
            SEEN[2].fetch_add(1, Ordering::Relaxed);
        }
        bring(scale, ends, widths, last);
    }
}

fn bring(scale: f32, ends: &mut [f32; 4], widths: &mut [f32; 4], last: usize) {
    for (end, width) in ends.iter_mut().zip(widths).take(last) {
        let now = moved(scale, *end);
        if *end > 0.0 {
            *width *= now / *end;
        }
        *end = now;
    }
}

type Level = extern "win64" fn(usize, usize, usize, u32, u32, u32, f32, u32, u8, f32);

#[allow(clippy::too_many_arguments)]
extern "win64" fn level(out: usize, fade: usize, model: usize, mask: u32, shift: u32, last: u32, distance: f32, forced: u32, force: u8, scaled: f32) {
    // SAFETY: `detour` stored the title's function, of this signature, before this could be reached.
    let original = unsafe { std::mem::transmute::<usize, Level>(ORIGINAL.load(Ordering::Acquire)) };
    let scale = scale();
    if scale >= 1.0 {
        return original(out, fade, model, mask, shift, last, distance, forced, force, scaled);
    }
    let now = scaled * at(scale, distance);
    if distance.to_bits() & 63 != 0 {
        return original(out, fade, model, mask, shift, last, distance, forced, force, now);
    }
    // SAFETY: the callers' own two results, which the function leaves alone when it has nothing to say.
    let mut own = unsafe { [(out as *const u32).read(), (fade as *const u32).read()] };
    let own_out = own.as_mut_ptr();
    original(own_out as usize, own_out.wrapping_add(1) as usize, model, mask, shift, last, distance, forced, force, scaled);
    original(out, fade, model, mask, shift, last, distance, forced, force, now);
    SEEN[0].fetch_add(1, Ordering::Relaxed);
    // SAFETY: as above; the second pointer is into `own`, which outlives both calls.
    if unsafe { (out as *const u32).read() > own_out.read() } {
        SEEN[1].fetch_add(1, Ordering::Relaxed);
    }
}

/// # Safety
/// `base` is the mapped retail image, and no title thread runs yet.
pub(crate) unsafe fn place(base: usize) -> Result<(), DetourError> {
    // SAFETY: three whole pushes at the function's start, which nothing jumps back to.
    unsafe { detour(base + LEVEL, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], &[], level as *const () as usize, &ORIGINAL) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The title's choice, as at `+0xB_08A5`.
    fn chosen(thresholds: &[f32], scale: f32, distance: f32) -> usize {
        thresholds.iter().position(|end| end * scale > distance).unwrap_or(thresholds.len() - 1)
    }

    #[test]
    fn batches_and_single_meshes_change_model_at_the_same_place() {
        for scale in [0.3, 0.5, 0.7, 0.99] {
            for end in [5.0, 15.0, 20.0, 41.0, 60.0, 90.0, 400.0] {
                let d = moved(scale, end);
                assert!((d - end * at(scale, d)).abs() < 1e-3 * end, "{scale} {end} {d}");
                assert!(d <= end);
            }
        }
    }

    #[test]
    fn farther_is_never_finer() {
        let thresholds = [18.0, 45.0, 120.0, 300.0];
        for scale in [0.3, 0.5, 0.7] {
            let levels: Vec<_> = (0..4000).map(|d| d as f32 / 10.0).map(|d| (chosen(&thresholds, at(scale, d), d), chosen(&thresholds, 1.0, d))).collect();
            assert!(levels.windows(2).all(|w| w[0].0 <= w[1].0));
            assert!(levels.iter().all(|(now, was)| now >= was));
        }
    }

    #[test]
    fn the_last_end_and_what_is_near_stay() {
        let (mut ends, mut widths) = ([12.0, 60.0, 150.0, 300.0], [1.0, 1.0, 1.0, 20.0]);
        bring(0.5, &mut ends, &mut widths, 3);
        assert_eq!((ends[0], ends[3], widths[3]), (12.0, 300.0, 20.0));
        assert!(ends.windows(2).all(|w| w[0] < w[1]) && ends[2] == 75.0);
        let mut only = [80.0, 0.0, 0.0, 0.0];
        bring(0.5, &mut only, &mut [20.0, 0.0, 0.0, 0.0], 0);
        assert_eq!(only[0], 80.0);
    }
}
