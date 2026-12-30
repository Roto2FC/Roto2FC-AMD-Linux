//! The title's frame trace, through which the pacing policy holds the beginning of each frame
//! ([`pengvin_gpu::pacing::frame_trace_mark`]).

use std::sync::atomic::{AtomicUsize, Ordering};

use pengvin_game::hooks::FrameTrace;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);

fn doing() -> pengvin_gpu::pacing::Doing {
    use pengvin_game::armed::{Player, player};
    use pengvin_gpu::pacing::Doing;
    match player(BASE.load(Ordering::Acquire)) {
        Some(Player::OnFoot { armed }) => Doing::OnFoot { armed },
        Some(Player::InVehicle) => Doing::Driving,
        None => Doing::Away,
    }
}

/// In place of `gfxFrameTrace_Mark(frame, phase, value)`: the pacing policy's turn, then the title's own.
extern "win64" fn mark(frame: u64, phase: u8, value: u64) {
    if pengvin_gpu::pacing::frame_trace_mark(frame, phase) {
        pengvin_hle::request_input_poll();
        pengvin_game::texture_flow::frame();
        pengvin_gpu::d3d12x::streamed::set_unpaced(!matches!(doing(), pengvin_gpu::pacing::Doing::OnFoot { .. }));
        pengvin_gpu::d3d12x::streamed::frame(pengvin_game::texture_flow::braking());
        pengvin_gpu::pacing::policy().player(doing);
        crate::compare::frame(|| doing() != pengvin_gpu::pacing::Doing::Away);
    }
    if !pengvin_gpu::pacing::drawing() {
        pengvin_hle::modules::dstorage::drawing_ended();
    }
    if pengvin_gpu::pacing::simulation_frame().is_none() {
        pengvin_hle::modules::dstorage::simulation_ended();
    }
    // SAFETY: `place` stored the way to the title's function, of this signature, before the detour could be reached.
    let original = unsafe { std::mem::transmute::<usize, extern "win64" fn(u64, u8, u64)>(ORIGINAL.load(Ordering::Acquire)) };
    original(frame, phase, value);
}

/// # Safety
/// `base` is the mapped retail image, whose bytes `trace` was checked against (`pengvin_game::hooks::for_build`), and
/// no title thread has run yet.
pub unsafe fn place(base: usize, trace: &FrameTrace) -> Result<(), pengvin_loader::detour::DetourError> {
    let mark_fn = trace.mark;
    BASE.store(base, Ordering::Release);
    // SAFETY: the same checked retail image, before any title thread runs.
    if let Err(error) = unsafe { crate::haste::place(base) } {
        tracing::warn!(?error, "speed-dependent detail unavailable");
    }
    // SAFETY: as above.
    if let Err(error) = unsafe { crate::popin::place(base) } {
        tracing::warn!(?error, "coarser models unavailable");
    }
    pengvin_gpu::frame_cost::watch_render_wait(trace.render_wait_counters().map(|rva| base + rva));
    // SAFETY: as this function's contract: the function's first whole instructions, checked, hold no relative branch,
    // and `mark` has its signature and lives for the process.
    unsafe { pengvin_loader::detour::detour(base + mark_fn.rva, mark_fn.entry, mark_fn.rip_relative, mark as *const () as usize, &ORIGINAL) }
}
