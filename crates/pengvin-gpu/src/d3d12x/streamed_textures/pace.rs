//! The exchanges of an aim, spread over frames (`title.aim_texture_loads`).
//!
//! The levels a zoom asks for land together however evenly they were asked for: on another runtime with this same
//! queue one frame took 1,600 to 3,500 ops, and in 26 of the 97 slow frames of a played session more than 400 came
//! at once. While the brake of `pengvin_game::texture_flow` is on, a frame takes [`MOST`] of them, or a quarter of
//! what waits if that is more, so the wait stays at some four frames. A handle whose exchange waits goes on showing
//! the texture it had, which its views hold. What has nothing older to show, and what any op taken depends on, is
//! never left behind, nor is anything when a reader needs it now.

use std::collections::HashSet;
use std::hash::BuildHasherDefault;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::Op;
use crate::d3d12x::slot_map::FastHasher;

pengvin_core::switch!(PACE_STREAM_BURSTS = "dev.gpu.pace_stream_bursts", Never, Live,
    "Spreads large non-aim streaming texture bursts across up to four frames while keeping new textures and dependencies immediate.");

/// Ops a frame.
const MOST: usize = 400;
/// Ops above which a non-aim burst is spread across frames when `dev.gpu.pace_stream_bursts` is on.
const BURST_MOST: usize = 256;
/// Ops a frame when `dev.smooth_aim_streaming` is on (~45-60 textures a frame).
/// The share of `PENGVIN_SMOOTH="KIB,LEVELS,OPS"` at `at`, for measuring; `usual` without it.
fn smooth_share(at: usize, usual: u64) -> u64 {
    std::env::var("PENGVIN_SMOOTH").ok().and_then(|v| v.split(',').nth(at)?.trim().parse().ok()).unwrap_or(usual)
}
fn smooth_most() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| smooth_share(2, 128) as usize)
}
/// Without a new frame for this long, a new allowance.
const STALE: Duration = Duration::from_millis(50);

static FRAME: AtomicU64 = AtomicU64::new(0);
static AIMS: AtomicBool = AtomicBool::new(false);
static UNPACED: AtomicBool = AtomicBool::new(false);
static SMOOTH_AIM: AtomicBool = AtomicBool::new(false);

/// Once as each frame of the title begins: whether an aim's textures are braked now.
pub fn frame(aims: bool) {
    AIMS.store(aims, Relaxed);
    FRAME.fetch_add(1, Relaxed);
}

pub fn set_unpaced(on: bool) {
    UNPACED.store(on, Relaxed);
}

pub fn set_smooth_aim(on: bool) {
    SMOOTH_AIM.store(on, Relaxed);
}

#[derive(Default)]
pub(super) struct Pace {
    frame: u64,
    opened: Option<Instant>,
    left: usize,
    /// Some ops wait: the pace is kept until they went, even past the aim.
    waiting: bool,
}

impl Pace {
    /// The ops the submission about to start takes, in order; the rest stay in `ops`. `whole` takes them all.
    pub(super) fn take<T, U>(&mut self, ops: &mut Vec<Op<T, U>>, whole: bool) -> Vec<Op<T, U>> {
        let unpaced = UNPACED.load(Relaxed);
        self.take_with(
            ops,
            whole || (unpaced && !PACE_STREAM_BURSTS.on()),
            !unpaced && AIMS.load(Relaxed),
            PACE_STREAM_BURSTS.on(),
            FRAME.load(Relaxed),
        )
    }

    #[cfg(test)]
    fn take_at<T, U>(&mut self, ops: &mut Vec<Op<T, U>>, whole: bool, aims: bool, frame: u64) -> Vec<Op<T, U>> {
        self.take_with(ops, whole, aims, false, frame)
    }

    fn take_with<T, U>(&mut self, ops: &mut Vec<Op<T, U>>, whole: bool, aims: bool, pace_bursts: bool, frame: u64) -> Vec<Op<T, U>> {
        let burst = pace_bursts && !aims && (self.waiting || ops.len() > BURST_MOST);
        if whole || ops.is_empty() || !(self.waiting || aims || burst) {
            self.waiting = false;
            return std::mem::take(ops);
        }
        if frame != self.frame || self.opened.is_none_or(|at| at.elapsed() > STALE) {
            let budget = if burst {
                BURST_MOST.max(ops.len() / 4)
            } else if SMOOTH_AIM.load(Relaxed) {
                smooth_most()
            } else {
                MOST.max(ops.len() / 4)
            };
            (self.frame, self.opened, self.left) = (frame, Some(Instant::now()), budget);
        }
        let (taken, rest) = split(std::mem::take(ops), self.left);
        self.left = self.left.saturating_sub(taken.len());
        self.waiting = !rest.is_empty();
        *ops = rest;
        taken
    }
}

/// What goes now and what waits, each in queue order: the ops that cannot wait with all they depend on, then from
/// the front up to `most`.
fn split<T, U>(ops: Vec<Op<T, U>>, most: usize) -> (Vec<Op<T, U>>, Vec<Op<T, U>>) {
    if ops.len() <= most {
        return (ops, Vec::new());
    }
    let id = |t: &Arc<T>| Arc::as_ptr(t);
    let mut go = vec![false; ops.len()];
    let mut textures = HashSet::<_, BuildHasherDefault<FastHasher<32>>>::default();
    let mut handles = HashSet::new();
    for (op, go) in ops.iter().zip(&mut go).rev() {
        *go = match op {
            Op::Shows { handle, texture, now, .. } => {
                // An older exchange of the same handle goes before a newer.
                let go = *now || handles.contains(handle);
                if go {
                    handles.insert(*handle);
                    textures.insert(id(texture));
                }
                go
            }
            Op::Upload { into, .. } => textures.contains(&id(into)),
            // A read of a texture a later op writes goes before that write.
            Op::Copy { from, into, .. } => {
                let go = textures.contains(&id(into)) || textures.contains(&id(from));
                if go {
                    textures.extend([id(from), id(into)]);
                }
                go
            }
        };
    }
    let mut taken = go.iter().filter(|&&go| go).count();
    for go in go.iter_mut().filter(|go| !**go) {
        if taken >= most {
            break;
        }
        *go = true;
        taken += 1;
    }
    let (mut now, mut later) = (Vec::with_capacity(taken), Vec::with_capacity(ops.len() - taken));
    for (op, go) in ops.into_iter().zip(go) {
        if go { now.push(op) } else { later.push(op) }
    }
    (now, later)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d3d12x::streamed_textures::CopyRange;

    type Ops = Vec<Op<u32, ()>>;

    fn upload(into: &Arc<u32>) -> Op<u32, ()> {
        Op::Upload { into: into.clone(), upload: () }
    }
    fn copy(from: &Arc<u32>, into: &Arc<u32>) -> Op<u32, ()> {
        Op::Copy { from: from.clone(), into: into.clone(), range: CopyRange { levels: 0..1, slices: 1 } }
    }
    fn shows(handle: u64, texture: &Arc<u32>, now: bool) -> Op<u32, ()> {
        Op::Shows { handle, first: 0, texture: texture.clone(), now }
    }
    fn names(ops: &Ops) -> Vec<(char, u32)> {
        ops.iter()
            .map(|op| match op {
                Op::Shows { texture, .. } => ('s', **texture),
                Op::Copy { into, .. } => ('c', **into),
                Op::Upload { into, .. } => ('u', **into),
            })
            .collect()
    }
    fn many(n: u32) -> Ops {
        (0..n).map(Arc::new).flat_map(|t| [upload(&t), shows(u64::from(*t), &t, false)]).collect()
    }

    #[test]
    fn a_burst_goes_in_order_over_several_frames_and_all_of_it_goes() {
        let (mut pace, mut ops) = (Pace::default(), many(800));
        let all = names(&ops);
        let first = pace.take_at(&mut ops, false, true, 1);
        assert_eq!(first.len(), MOST);
        assert!(pace.take_at(&mut ops, false, true, 1).is_empty(), "the frame's allowance is used");
        let mut sent = names(&first);
        for frame in 2..5 {
            sent.extend(names(&pace.take_at(&mut ops, false, false, frame)));
        }
        assert_eq!((sent, ops.len()), (all, 0));
    }

    #[test]
    fn without_an_aim_or_for_a_reader_all_go_at_once() {
        let (mut pace, mut ops) = (Pace::default(), many(800));
        assert_eq!(pace.take_at(&mut ops, false, false, 1).len(), 1600);
        let mut ops = many(800);
        assert_eq!(pace.take_at(&mut ops, false, true, 1).len(), MOST);
        assert_eq!((pace.take_at(&mut ops, true, true, 1).len(), ops.len()), (1200, 0));
    }

    #[test]
    fn what_cannot_wait_takes_along_what_it_reads_and_older_exchanges() {
        let [a, b, c, d, e] = [0, 1, 2, 3, 4].map(Arc::new);
        let ops = vec![
            copy(&d, &e),
            shows(9, &e, false),
            upload(&b),
            copy(&a, &b),
            shows(1, &b, false),
            copy(&b, &c),
            shows(1, &c, true),
        ];
        let (now, later) = split(ops, 1);
        assert_eq!(names(&now), [('u', 1), ('c', 1), ('s', 1), ('c', 2), ('s', 2)]);
        assert_eq!(names(&later), [('c', 4), ('s', 4)]);
    }

    #[test]
    fn a_kept_texture_shown_at_another_handle_takes_its_upload() {
        let [a, b] = [0, 1].map(Arc::new);
        let ops = vec![upload(&b), shows(5, &b, false), upload(&a), shows(1, &a, false), shows(2, &a, true)];
        let (now, later) = split(ops, 1);
        assert_eq!((names(&now), names(&later)), (vec![('u', 0), ('s', 0)], vec![('u', 1), ('s', 1), ('s', 0)]));
    }

    #[test]
    fn a_non_aim_burst_spreads_when_enabled_and_keeps_small_frames_immediate() {
        let (mut pace, mut small) = (Pace::default(), many(64));
        assert_eq!(pace.take_with(&mut small, false, false, true, 1).len(), 128);
        assert!(small.is_empty());

        let mut ops = many(800);
        let all = names(&ops);
        let first = pace.take_with(&mut ops, false, false, true, 2);
        assert_eq!(first.len(), 400);
        assert!(pace.take_with(&mut ops, false, false, true, 2).is_empty());
        let mut sent = names(&first);
        for frame in 3..8 {
            if ops.is_empty() {
                break;
            }
            sent.extend(names(&pace.take_with(&mut ops, false, false, true, frame)));
        }
        assert_eq!((sent, ops.len()), (all, 0));
    }
}
