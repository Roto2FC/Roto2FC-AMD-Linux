//! Less detail while the player drives fast through a busy scene, where it goes by too quickly to be made out.
//!
//! The title has a scale of its world detail for one frame (`+0x3E5_7BB0`: the scale at +0xA15E204, and [`ASKED`] in
//! [`FLAGS`]), which its evaluation of the detail (`+0x3E5_71F0`) takes and clears. This asks for it at the start of
//! each frame, on the simulation's thread, and leaves a frame alone that the title has asked for itself.
//!
//! What is drawn only ever starts it: less detail draws less, and a scene that stopped it would start it again.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};

use pengvin_linux::wait::factors;

const HASTE_DETAIL: u64 = 1 << 31;
const HASTE_RATES: u64 = 1 << 32;
/// With [`HASTE_DETAIL`]: what has no simpler version behind it is drawn as far as ever.
const HASTE_ALONE: u64 = 1 << 37;
/// The title's scale for entities of the sixth kind, the ones with nothing to stand in for them.
const ALONE: usize = 0xa15_e140;
/// The scale asked for this frame that those are to be spared, or 1.
static SPARED: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// What the title's own distance for the end of a drawable is to be divided by.
pub(crate) fn spared() -> f32 {
    f32::from_bits(SPARED.load(Relaxed))
}
/// Coarser models from closer (`popin`): nothing stops being drawn any sooner.
const HASTE_MODELS: u64 = 1 << 34;
/// What has a simpler version behind it gives way to that sooner (`native_jobs/visible/record.rs`).
const HASTE_SWAP: u64 = 1 << 36;
const CAMERA: usize = 0xa02_cf00;
const STEP: usize = 0xa94_3774;
const FLAGS: usize = 0xa15_e238;
/// The scale the title ended up with, for the log.
const USED: usize = 0xa15_e100;
const ASKED: u8 = 2;
const SECTOR: f32 = 32.0;

const KMH: f32 = 3.6;
const BUSY: f32 = 4000.0;
const SETTLES: f32 = 0.5;
const CUT: f32 = 10.0;
const RETURN: f32 = 4.0;
const LIMIT: f32 = 15.0;

#[derive(Clone, Copy)]
pub(crate) struct Config {
    pub detail: bool,
    pub models: bool,
    pub rates: bool,
    pub start: f32,
    pub full: f32,
    pub minimum: f32,
    pub hold: f32,
}

const DEFAULT: Config = Config {
    detail: false,
    models: false,
    rates: false,
    start: 80.,
    full: 140.,
    minimum: 0.7,
    hold: 5.,
};
static CONFIG: Mutex<Config> = Mutex::new(DEFAULT);
pub(crate) fn configure(edit: impl FnOnce(&mut Config)) {
    edit(&mut CONFIG.lock().unwrap_or_else(|e| e.into_inner()));
}

static NEARER: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static SWAP: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// What the reach of the first tier is to be multiplied by: 1, or less while it is on.
pub(crate) fn swap() -> f32 {
    f32::from_bits(SWAP.load(Relaxed))
}
static VEHICLE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn nearer() -> f32 {
    f32::from_bits(NEARER.load(Relaxed))
}

pub(crate) fn vehicle_distance(entity: *const u8) -> f32 {
    let factor = nearer();
    if factor != 1. && entity.addr() == VEHICLE.load(Relaxed) {
        1.
    } else {
        factor
    }
}

#[derive(Clone, Copy, Default)]
struct Haste {
    amount: f32,
    speed: f32,
    draws: f32,
    average: f32,
    ready: f32,
    on: bool,
    elapsed: f32,
    recovered: f32,
    peak: f32,
}

impl Haste {
    fn frame(
        &mut self,
        config: Config,
        driving: bool,
        moved: f32,
        draws: u64,
        step: f32,
        force: bool,
    ) {
        if !driving || !(0.0..=CUT).contains(&moved) || !step.is_finite() || step <= 0.0 {
            *self = Self::default();
            return;
        }
        let blend = (step / 0.25).min(1.0);
        self.speed += (moved / step * KMH - self.speed) * blend;
        self.draws += (draws as f32 - self.draws) * blend;
        self.average += (step - self.average) * blend;
        let fast = self.speed > config.start;
        if !self.on {
            self.ready = if fast && (force || self.draws > BUSY) {
                self.ready + step
            } else {
                0.0
            };
            self.on = self.ready >= SETTLES;
            if !self.on {
                return;
            }
        }
        let target =
            ((self.speed - config.start) / (config.full - config.start).max(5.)).clamp(0., 1.);
        if target >= self.amount && fast {
            self.amount = target.min(self.amount + 0.5 * step);
            self.peak = self.amount;
            self.elapsed = 0.;
            self.recovered = 0.;
            return;
        }
        // Keep the pre-impact value even while the speed filter catches up.
        let before = self.elapsed;
        self.elapsed += step;
        if self.average <= 0.0166 {
            self.recovered += (self.elapsed - before.max(config.hold)).max(0.);
        }
        let progress = if self.elapsed >= LIMIT {
            1.
        } else {
            self.recovered / RETURN
        };
        self.amount = target.max(self.peak * (1. - progress.min(1.)));
        if self.amount == 0. {
            self.on = false;
            self.ready = 0.;
        }
    }

    fn detail(self, config: Config) -> f32 {
        1. - self.amount * (1. - config.minimum.clamp(0.5, 1.))
    }
}

// Keep the output alive after the driving trigger resets. Each option can be
// switched off independently, including while another keeps the trigger hot.
#[derive(Default)]
struct Release {
    reduction: f32,
    elapsed: f32,
}

impl Release {
    fn scale(&mut self, target: f32, moved: f32, step: f32) -> f32 {
        const DURATION: f32 = 0.4;
        if !(0.0..=CUT).contains(&moved) {
            *self = Self::default();
        } else if target < 1. {
            self.reduction = 1. - target;
            self.elapsed = 0.;
        } else if step.is_finite() && step > 0. {
            self.elapsed += step;
            if self.elapsed >= DURATION - 1e-6 {
                *self = Self::default();
            }
        }
        1. - self.reduction * (1. - self.elapsed / DURATION)
    }
}

#[derive(Default)]
struct Seen {
    detail: Release,
    models: Release,
    swaps: Release,
    haste: Haste,
    at: Option<[f32; 3]>,
    drawn: u64,
    logged: f32,
    requested: bool,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// # Safety
/// The retail image is mapped and its threads have not started yet.
pub(crate) unsafe fn place(base: usize) -> Result<(), pengvin_loader::detour::DetourError> {
    BASE.store(base, Relaxed);
    // SAFETY: +0x80d263 calls this parameterless evaluator first. Three complete pushes, no relative operands.
    unsafe {
        pengvin_loader::detour::detour(
            base + 0x3e5_71f0,
            &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            &[],
            evaluate as *const () as usize,
            &ORIGINAL,
        )
    }
}

extern "win64" fn evaluate() {
    // SAFETY: place installed this on the simulation thread's path before the flag read at +0x3e577aa.
    unsafe {
        SPARED.store(1.0f32.to_bits(), Relaxed);
        frame(BASE.load(Relaxed));
        std::mem::transmute::<usize, extern "win64" fn()>(
            ORIGINAL.load(std::sync::atomic::Ordering::Acquire),
        )();
        // The evaluation has just written it, with the scale in it. It is copied for the frame after this returns.
        let scale = spared();
        if scale < 1. {
            let alone = (BASE.load(Relaxed) + ALONE) as *mut f32;
            alone.write_volatile(alone.read_volatile() / scale);
        }
    }
}

// Replace only this adapter when model-only distances are available.
unsafe fn request_detail(base: usize, scale: f32) -> bool {
    // SAFETY: one-frame setter and its flags on the same simulation thread.
    unsafe {
        if ((base + FLAGS) as *const u8).read_volatile() & ASKED != 0 {
            return false;
        }
        std::mem::transmute::<usize, extern "win64" fn(f32)>(base + 0x3e5_7bb0)(scale);
    }
    true
}

unsafe fn frame(base: usize) {
    let config = *CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let mask = factors::mask();
    let detail = mask.map_or(config.detail, |m| m & HASTE_DETAIL != 0);
    let rates = mask.map_or(config.rates, |m| m & HASTE_RATES != 0);
    let mut state = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let models = mask.map_or(config.models, |m| m & HASTE_MODELS != 0);
    let swap = mask.map_or(config.models, |m| m & HASTE_SWAP != 0);
    let enabled = detail || rates || models || swap;
    if !enabled && state.is_none() {
        return;
    }
    let seen = state.get_or_insert_default();
    let camera = base + CAMERA;
    // SAFETY: retail globals and query functions used by IS_GAMEPLAY_CAM_RENDERING,
    // IS_CUTSCENE_PLAYING and GET_PLAYER_WANTED_LEVEL, on the simulation thread.
    let (within, sector, step, driving, player) = unsafe {
        let read = |offset: usize| ((base + offset) as *const usize).read_volatile();
        let gameplay = read(0x99f_ece8);
        let cutscene = std::mem::transmute::<usize, extern "win64" fn() -> u8>(base + 0x1d7_b350);
        let driving = pengvin_game::armed::player(base)
            == Some(pengvin_game::armed::Player::InVehicle)
            && ((camera + 0x90) as *const f32).read_volatile() >= 50.
            && gameplay != 0
            && gameplay == read(0x98c_14e8)
            && !rico::turn::aiming_now()
            && !rico::turn::vehicle_aim()
            && cutscene() == 0;
        (
            ((camera + 0x70) as *const [f32; 3]).read_unaligned(),
            ((camera + 0x7c) as *const [i16; 2]).read_unaligned(),
            ((base + STEP) as *const f32).read_volatile(),
            driving,
            read(0xab5_6e38),
        )
    };
    let at = [
        within[0] + f32::from(sector[0]) * SECTOR,
        within[1] + f32::from(sector[1]) * SECTOR,
        within[2],
    ];
    let drawn = pengvin_gpu::frame::drawn();
    let draws = drawn.saturating_sub(std::mem::replace(&mut seen.drawn, drawn));
    let Some(before) = seen.at.replace(at) else {
        return;
    };
    let moved = at
        .iter()
        .zip(before)
        .map(|(now, was)| (now - was) * (now - was))
        .sum::<f32>()
        .sqrt();
    seen.haste
        .frame(config, driving && enabled, moved, draws, step, mask.is_some());
    let haste = seen.haste;
    let target = haste.detail(config);
    let scale = seen.detail.scale(if detail { target } else { 1. }, moved, step);
    let coarser = seen.models.scale(if models { target } else { 1. }, moved, step);
    crate::popin::set(coarser);
    let swap = seen.swaps.scale(if swap { target } else { 1. }, moved, step);
    SWAP.store(swap.to_bits(), Relaxed);
    // SAFETY: the title's own request always wins.
    seen.requested =
        (scale < 1. || seen.requested) && unsafe { request_detail(base, scale) } && scale < 1.;
    if seen.requested && mask.is_some_and(|m| m & HASTE_ALONE != 0) {
        SPARED.store(scale.to_bits(), Relaxed);
    }
    let mut rate = 1.;
    if rates
        && haste.amount > 0.
        && player != 0
        && !crate::title::has_target()
        && let Some(vehicle) = pengvin_game::armed::local_vehicle(base)
    {
        // SAFETY: the query takes the resolved player ped. Suspend all extra throttling throughout a pursuit.
        let wanted = unsafe {
            std::mem::transmute::<usize, extern "win64" fn(usize) -> i32>(base + 0x53_c100)(player)
        };
        if wanted == 0 {
            VEHICLE.store(vehicle, Relaxed);
            rate += haste.amount;
        }
    }
    NEARER.store((1.0f32 / rate).to_bits(), Relaxed);
    if !enabled && scale == 1. && coarser == 1. && swap == 1. {
        *state = None;
        return;
    }
    if step.is_finite() && step > 0. {
        seen.logged += step;
    }
    if seen.logged >= 1.0 {
        // SAFETY: final scale from the preceding evaluation.
        let used = unsafe { ((base + USED) as *const f32).read_volatile() };
        tracing::info!(
            speed = haste.speed,
            draws = haste.draws,
            rate,
            scale,
            coarser,
            swap,
            used,
            requested = seen.requested,
            "haste"
        );
        seen.logged %= 1.;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_from_partial_or_full_scale_and_cut_during_release() {
        for start in [0.7, 0.85] {
            let mut output = Release::default();
            assert_eq!(output.scale(start, 0.4, 0.01), start);
            assert_eq!(output.scale(1., 0., 0.), start);
            for i in 1..=40 {
                let scale = output.scale(1., 0.4, 0.01);
                assert!((scale - (start + (1. - start) * i as f32 / 40.)).abs() < 1e-6);
            }
            assert_eq!(output.reduction, 0.);
            output.scale(start, 0., 0.01);
            assert!(output.scale(1., 0., 0.1) < 1.);
            assert_eq!(output.scale(1., CUT + 1., 0.01), 1.);
        }
    }

    fn run(h: &mut Haste, speed: f32, draws: u64, ms: u32, frames: usize) {
        let step = ms as f32 * 0.001;
        for _ in 0..frames {
            h.frame(DEFAULT, true, speed / KMH * step, draws, step, false);
        }
    }

    #[test]
    fn fast_and_busy_lowers_it_and_drawing_less_does_not_stop_it() {
        let mut h = Haste::default();
        run(&mut h, 75., 12000, 10, 300);
        run(&mut h, 150., 2000, 10, 300);
        assert_eq!(h.amount, 0.);
        run(&mut h, 110., 12000, 10, 300);
        assert!((h.amount - 0.5).abs() < 0.001);
        run(&mut h, 150., 2000, 10, 300);
        assert_eq!(h.amount, 1.);
        assert_eq!(h.detail(DEFAULT), 0.7);
        assert_eq!(
            h.detail(Config {
                minimum: 0.5,
                ..DEFAULT
            }),
            0.5
        );
    }

    #[test]
    fn crash_hold_pause_and_four_seconds_of_recovery() {
        let mut h = Haste::default();
        run(&mut h, 150., 12000, 10, 400);
        run(&mut h, 0., 0, 10, 500);
        assert_eq!(h.amount, 1.);
        run(&mut h, 0., 0, 10, 200);
        assert!((h.amount - 0.5).abs() < 0.02);
        run(&mut h, 0., 0, 25, 40);
        let held = h.amount;
        run(&mut h, 0., 0, 25, 40);
        assert_eq!(held, h.amount);
        run(&mut h, 0., 0, 10, 250);
        assert_eq!(h.amount, 0.);
    }

    #[test]
    fn hard_deadline_in_a_busy_scene() {
        let mut h = Haste::default();
        run(&mut h, 150., 12000, 25, 160);
        run(&mut h, 0., 12000, 25, 590);
        assert_eq!(h.amount, 1.);
        run(&mut h, 0., 12000, 25, 20);
        assert_eq!(h.amount, 0.);
    }

    #[test]
    fn forced_still_needs_speed_and_resets_on_cut_or_aim() {
        for (drive, moved) in [(true, 10.1), (false, 0.4), (true, f32::NAN)] {
            let mut h = Haste::default();
            for _ in 0..400 {
                h.frame(DEFAULT, true, 0.1, 0, 0.01, true);
            }
            assert_eq!(h.amount, 0.);
            for _ in 0..400 {
                h.frame(DEFAULT, true, 0.4, 0, 0.01, true);
            }
            assert_eq!(h.amount, 1.);
            h.frame(DEFAULT, drive, moved, 0, 0.01, true);
            assert_eq!(h.amount, 0.);
            assert!(!h.on);
        }
    }
}
