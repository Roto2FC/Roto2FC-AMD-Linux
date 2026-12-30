//! `title.crowd_density` and `title.traffic_density`: how many of the title's own people and cars are about.
//!
//! The title asks five small functions for its multipliers: how much of the ped pool to fill (`+0x40580`), the density
//! of walking peds and of the ones at scenarios, and of driven and of parked vehicles. Each gives a float, scaled here
//! on its way back, so a change works at once and nothing of the title's is written. The people of a mission, and the
//! police who answer, are not asked for here and stay as they are.
//!
//! The functions and the frame of the hooks (the callers keep registers across these leaves, so nothing but `xmm0` may
//! change) are Vodka's (`larp_game::hooks::Population`, GPL-3.0, after larpcity #2563).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use pengvin_loader::detour::{DetourError, detour};

const ONE: u32 = 1.0f32.to_bits();
/// The pool is never asked to hold more than the title gives it.
static POOL: AtomicU32 = AtomicU32::new(ONE);
static CROWD: AtomicU32 = AtomicU32::new(ONE);
static TRAFFIC: AtomicU32 = AtomicU32::new(ONE);

macro_rules! scaled {
    ($($hook:ident, $original:ident, $scale:ident;)+) => {$(
        static $original: AtomicUsize = AtomicUsize::new(0);

        #[unsafe(naked)]
        extern "win64" fn $hook() {
            std::arch::naked_asm!(
                "pushfq",
                "sub rsp, 0x20",
                "call qword ptr [rip + {original}]",
                "vmulss xmm0, xmm0, dword ptr [rip + {scale}]",
                "add rsp, 0x20",
                "popfq",
                "ret",
                original = sym $original,
                scale = sym $scale,
            )
        }
    )+};
}

scaled! {
    pool, POOL_ORIGINAL, POOL;
    walking, WALKING_ORIGINAL, CROWD;
    scenario, SCENARIO_ORIGINAL, CROWD;
    driven, DRIVEN_ORIGINAL, TRAFFIC;
    parked, PARKED_ORIGINAL, TRAFFIC;
}

/// The scale a setting asks for as the hooks take it: a number that is none asks for the title's own.
fn scale(asked: f32) -> f32 {
    if asked.is_finite() { asked.clamp(0.0, 1.5) } else { 1.0 }
}

pub fn set_crowd(density: f32) {
    let density = scale(density);
    POOL.store(density.min(1.0).to_bits(), Ordering::Relaxed);
    CROWD.store(density.to_bits(), Ordering::Relaxed);
}

pub fn set_traffic(density: f32) {
    TRAFFIC.store(scale(density).to_bits(), Ordering::Relaxed);
}

struct Getter {
    at: usize,
    entry: &'static [u8],
    rip_relative: &'static [usize],
    hook: extern "win64" fn(),
    original: &'static AtomicUsize,
}

static GETTERS: [Getter; 5] = [
    // sub rsp, 48h; vmovaps [rsp+30h], xmm7
    Getter { at: 0x4_0580, entry: &[0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x30], rip_relative: &[], hook: pool, original: &POOL_ORIGINAL },
    // The rest: vmovss xmm0, [rip+disp32]
    Getter { at: 0x4ed_4f00, entry: &[0xc5, 0xfa, 0x10, 0x05, 0x78, 0x09, 0xf0, 0x01], rip_relative: &[4], hook: walking, original: &WALKING_ORIGINAL },
    Getter { at: 0xe_9f40, entry: &[0xc5, 0xfa, 0x10, 0x05, 0x3c, 0xb9, 0xce, 0x06], rip_relative: &[4], hook: scenario, original: &SCENARIO_ORIGINAL },
    Getter { at: 0x513_f300, entry: &[0xc5, 0xfa, 0x10, 0x05, 0x0c, 0x8a, 0x36, 0x05], rip_relative: &[4], hook: driven, original: &DRIVEN_ORIGINAL },
    Getter { at: 0x4f5_66a0, entry: &[0xc5, 0xfa, 0x10, 0x05, 0x78, 0x16, 0x55, 0x05], rip_relative: &[4], hook: parked, original: &PARKED_ORIGINAL },
];

/// Hooks the five functions. One that is not as expected is left alone, with a warning: what it answers stays the
/// title's own.
///
/// # Safety
/// `base` is the mapped image, `size` bytes, and no title thread has run yet.
pub unsafe fn install(base: usize, size: usize) {
    for getter in &GETTERS {
        let placed = if getter.at + getter.entry.len() > size {
            Err(DetourError::OtherCode(base + getter.at))
        } else {
            // SAFETY: inside the mapped image; `detour` checks the entry, whole instructions no branch enters.
            unsafe { detour(base + getter.at, getter.entry, getter.rip_relative, getter.hook as *const () as usize, getter.original) }
        };
        if let Err(error) = placed {
            tracing::warn!(at = format_args!("{:#x}", getter.at), %error, "crowd and traffic density: this one stays the title's own");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "win64" fn half() -> f32 {
        0.5
    }

    #[test]
    fn the_answers_are_scaled_and_the_pool_never_past_the_title_s_own() {
        for (_, original) in GETTERS.iter().zip([&POOL_ORIGINAL, &WALKING_ORIGINAL, &SCENARIO_ORIGINAL, &DRIVEN_ORIGINAL, &PARKED_ORIGINAL]) {
            original.store(half as *const () as usize, Ordering::Relaxed);
        }
        let ask = |hook: extern "win64" fn()| {
            // SAFETY: the hooks answer in xmm0, as the functions they stand for.
            unsafe { std::mem::transmute::<extern "win64" fn(), extern "win64" fn() -> f32>(hook)() }
        };
        let all = || GETTERS.iter().map(|g| ask(g.hook)).collect::<Vec<_>>();
        assert_eq!(all(), [0.5; 5], "as the title has it by default");
        set_crowd(1.5);
        set_traffic(0.5);
        assert_eq!(all(), [0.5, 0.75, 0.75, 0.25, 0.25]);
        set_crowd(0.5);
        set_traffic(f32::NAN);
        assert_eq!(all(), [0.25, 0.25, 0.25, 0.5, 0.5]);
        set_crowd(-1.0);
        assert_eq!(all()[0], 0.0);
        set_crowd(1.0);
    }
}
