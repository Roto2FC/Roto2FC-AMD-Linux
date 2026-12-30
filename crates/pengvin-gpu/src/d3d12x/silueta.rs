//! The title's focus silhouettes, seen through walls and tinted by up to four times the title's own strength.
//!
//! A mod in the title's process leads: it and this module map the same small file (`PENGVIN_SILUETA`). Word 0 is
//! whether the mod is on, word 1 the process it runs in, words 2 and 3 how much of the mask it writes is kept where
//! the camera sees who is marked and where something stands in front (floats). With no mod, or in another run, the
//! title is drawn as shipped.
//!
//! Each draw of the mask is issued twice: as the title does, and then where the depth test fails. One's own far side
//! is hidden too, so the first marks two stencil bits and the second leaves alone the pixels that have both.
//!
//! The title draws whoever focus marks into a mask (R8G8B8A8 and R8G8 with a D32S8 depth, the only pass with those
//! targets) and its last composite (`PS_Composite*MaskedLUTs`, eight shipped variants) blends six colour tables by
//! `clamp(mask * scale)`. A mask is at most 1, so the tables' whole weight is as far as a tint goes. Here the clamp of
//! those six products becomes the instruction's own `* 4`, and the mod writes masks a quarter of the title's for the
//! title's look.

use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use super::draw_state::DrawState;
use super::pipeline::Targets;

const FILE: &str = "PENGVIN_SILUETA";
type Words = [AtomicU32; 4];

fn words() -> Option<&'static Words> {
    static WORDS: OnceLock<Option<&'static Words>> = OnceLock::new();
    *WORDS.get_or_init(|| {
        let path = std::env::var_os(FILE)?;
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).ok()?;
        if file.metadata().ok()?.len() < 4096 {
            file.set_len(4096).ok()?;
        }
        // SAFETY: a page of a file of at least 4096 bytes, shared and never unmapped; both sides use atomics.
        let page = unsafe {
            libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0)
        };
        (page != libc::MAP_FAILED).then(|| unsafe { &*page.cast::<Words>() })
    })
}

fn led() -> Option<&'static Words> {
    words().filter(|w| w[1].load(Relaxed) == std::process::id())
}

const fn mask_pass(targets: &Targets) -> bool {
    targets.count == 2 && targets.colors[0] == 37 && targets.colors[1] == 16 && targets.depth == 130
}

/// Whether a mod leads what is drawn into `targets`.
#[inline]
pub(super) fn through(targets: &Targets) -> bool {
    mask_pass(targets) && led().is_some_and(|w| w[0].load(Relaxed) != 0)
}

/// How much of the mask is kept where it is seen and where it is hidden.
#[inline]
pub(super) fn strengths(targets: &Targets) -> Option<[f32; 2]> {
    if !mask_pass(targets) {
        return None;
    }
    let w = led().filter(|w| w[0].load(Relaxed) != 0)?;
    Some([&w[2], &w[3]].map(|w| {
        let v = f32::from_bits(w.load(Relaxed));
        if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }
    }))
}

/// The low three bits hold a material's class and 16 is the title's own mark in this pass. Of the shipped states that
/// test part of a stencil, one tests the 8 and those of the G-buffer the 32.
const SEEN: u32 = 8 | 32;
const KEEP: u32 = 0;
const REPLACE: u32 = 2;
const LESS: u32 = 1;
const NOT_EQUAL: u32 = 5;
const GREATER_OR_EQUAL: u32 = 6;
const ALWAYS: u32 = 7;
const ZERO: u32 = 0;
const ONE: u32 = 1;
const CONSTANT_COLOR: u32 = 10;
const CONSTANT_ALPHA: u32 = 12;

#[derive(Clone, Copy, Debug)]
pub(super) struct Part {
    pub state: DrawState,
    pub strength: f32,
    seen: Option<bool>,
}

impl Part {
    /// The stencil reference, from the title's own.
    pub fn reference(&self, title: u32) -> u32 {
        match self.seen {
            Some(true) => title | SEEN,
            Some(false) => SEEN,
            None => title,
        }
    }
}

/// `state` with what it writes multiplied by the blend constants; what already mixes otherwise stays.
fn tinted(state: &DrawState) -> DrawState {
    let mut s = *state;
    for k in 0..s.blend.count {
        let e = &mut s.blend.equations[k];
        if s.blend.enabled[k] == 0 {
            s.blend.enabled[k] = 1;
            *e = [CONSTANT_COLOR, ZERO, 0, CONSTANT_ALPHA, ZERO, 0];
        } else {
            if e[0] == ONE {
                e[0] = CONSTANT_COLOR;
            }
            if e[3] == ONE {
                e[3] = CONSTANT_ALPHA;
            }
        }
    }
    s
}

/// The draws one of the title's becomes.
pub(super) fn parts(state: &DrawState, [seen, hidden]: [f32; 2]) -> [Option<Part>; 2] {
    let mut front = tinted(state);
    let whole = state.depth_test != 0 && state.depth_compare_op == GREATER_OR_EQUAL
        && state.stencil_test != 0 && state.stencil.iter().all(|f| f.ops[3] == ALWAYS);
    if !whole {
        return [Some(Part { state: front, strength: seen, seen: None }), None];
    }
    for f in &mut front.stencil {
        f.write = if f.ops[1] == REPLACE { f.write | SEEN } else { SEEN };
        f.ops[1] = REPLACE;
    }
    let mut back = tinted(state);
    back.depth_compare_op = LESS;
    back.depth_write = 0;
    for f in &mut back.stencil {
        (f.ops, f.read, f.write) = ([KEEP, KEEP, KEEP, NOT_EQUAL], SEEN, 0);
    }
    [Some(Part { state: front, strength: seen, seen: Some(true) }), Some(Part { state: back, strength: hidden, seen: Some(false) })]
}

/// (program, bytes of code, where the first of the six products is).
const COMPOSITES: [(u32, usize, usize); 8] = [
    (0x30f9_8acc, 7768, 0xdbc),
    (0x366c_8d0f, 7640, 0xd80),
    (0x9200_ff30, 7704, 0xda4),
    (0x9444_4f3c, 7704, 0xda4),
    (0xcb22_cbec, 7704, 0xd9c),
    (0xf368_2c7c, 7704, 0xdbc),
    (0xfae1_a61c, 7704, 0xd9c),
    (0xff74_c1c3, 7704, 0xd80),
];
/// Four products, an `s_waitcnt`, the other two.
const PRODUCTS: [usize; 6] = [0, 8, 16, 24, 36, 44];
const CLAMP: u32 = 1 << 15;
/// VOP3 output modifier `mul:4`.
const TIMES_FOUR: u32 = 2 << 27;

fn stronger(code: &mut [u8]) -> bool {
    let word = |code: &[u8], at: usize| u32::from_le_bytes(code[at..at + 4].try_into().expect("four bytes"));
    let Some(&(program, _, first)) = COMPOSITES.iter().find(|c| c.1 == code.len() && word(code, c.2) & 0xffff_ff00 == 0xd508_8000)
        .and_then(|_| {
            let id = pengvin_shader::spirv::program_id(code);
            COMPOSITES.iter().find(|c| c.0 == id && c.1 == code.len())
        })
    else {
        return false;
    };
    let scale = word(code, first + 4) & 0x1ff;
    let product = |at: usize| word(code, at) & 0xffff_ff00 == 0xd508_8000 && word(code, at + 4) >> 27 == 0 && word(code, at + 4) & 0x1ff == scale;
    if !PRODUCTS.iter().all(|at| product(first + at)) {
        return false;
    }
    for at in PRODUCTS.map(|at| first + at) {
        let (a, b) = (word(code, at) & !CLAMP, word(code, at + 4) | TIMES_FOUR);
        code[at..at + 4].copy_from_slice(&a.to_le_bytes());
        code[at + 4..at + 8].copy_from_slice(&b.to_le_bytes());
    }
    tracing::info!(program = format_args!("{program:08x}"), "focus silhouettes: the composite takes them up to four times as strong");
    true
}

/// At graphics pipeline creation, with a mod leading.
pub(super) fn apply(pixel: &mut [u8]) {
    if COMPOSITES.iter().any(|c| c.1 == pixel.len()) && led().is_some() {
        stronger(pixel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_mask_pass_shows_through() {
        let mut t = Targets { count: 2, depth: 130, ..Targets::default() };
        t.colors[..2].copy_from_slice(&[37, 16]);
        assert!(mask_pass(&t));
        assert!(!mask_pass(&Targets { count: 1, ..t }) && !mask_pass(&Targets { depth: 0, ..t }));
    }

    #[test]
    fn a_mask_draw_is_split_by_what_stands_in_front() {
        use super::super::draw_state::{Blend, Face};
        let face = Face { ops: [0, 2, 0, 7], read: 255, write: 248 };
        let state = DrawState {
            depth_test: 1, depth_write: 1, depth_compare_op: 6, stencil_test: 1, stencil: [face; 2], depth_bias: 0,
            polygon_mode: 0, depth_clamp: 0, conservative: 0, alpha_to_coverage: 0, logic_op_enable: 0, logic_op: 3,
            samples: 1, sample_mask: u32::MAX, blend: Blend { count: 2, masks: [15; 8], ..Blend::default() },
        };
        let [Some(front), Some(back)] = parts(&state, [0.25, 1.0]) else { panic!() };
        assert_eq!((front.state.depth_compare_op, front.state.depth_write, front.strength, front.reference(0x40)), (6, 1, 0.25, 0x68));
        assert_eq!((back.state.depth_compare_op, back.state.depth_write, back.strength, back.reference(0x40)), (1, 0, 1.0, SEEN));
        assert_eq!((front.state.stencil[0].write, back.state.stencil[1].write, back.state.stencil[1].read), (248, 0, SEEN));
        assert_eq!(back.state.blend.equations[1], [10, 0, 0, 12, 0, 0]);
        let own = DrawState { depth_test: 0, ..state };
        let [Some(only), None] = parts(&own, [0.25, 1.0]) else { panic!() };
        assert_eq!((only.reference(3), only.state.stencil), (3, own.stencil));
    }

    /// `SILUETA_CODE`: a folder of shipped `<id>.bin` programs.
    #[test]
    #[ignore = "reads shipped programs"]
    fn the_shipped_composites_are_the_ones_it_was_written_for() {
        let dir = std::env::var("SILUETA_CODE").unwrap();
        for (id, len, first) in COMPOSITES {
            let was = std::fs::read(format!("{dir}/{id:08x}.bin")).unwrap();
            let mut now = was.clone();
            assert!(was.len() == len && stronger(&mut now), "{id:08x}");
            let changed: Vec<_> = (0..len / 4).filter(|k| was[k * 4..k * 4 + 4] != now[k * 4..k * 4 + 4]).map(|k| k * 4 - first).collect();
            assert_eq!(changed, PRODUCTS.iter().flat_map(|p| [*p, p + 4]).collect::<Vec<_>>());
            assert!(!stronger(&mut now));
        }
    }

    /// `SILUETA_GAME`: the title's folder. Prints the states the mask pass draws with.
    #[test]
    #[ignore = "reads the shipped database"]
    fn the_mask_pass_states() {
        let game = std::env::var("SILUETA_GAME").unwrap();
        let db = super::super::shipped::Shipped::open(game.as_ref()).unwrap();
        let mut seen: std::collections::HashMap<String, usize> = Default::default();
        for k in 0..db.graphics_count() {
            let Ok(g) = db.graphics(k) else { continue };
            if let Some(line) = super::super::pipeline::mask_state(&g) {
                *seen.entry(line).or_default() += 1;
            }
        }
        for (line, n) in seen {
            println!("{n} {line}");
        }
        let mut low: std::collections::BTreeMap<String, usize> = Default::default();
        for k in 0..db.graphics_count() {
            let Ok(g) = db.graphics(k) else { continue };
            if let Some(line) = super::super::pipeline::low_stencil(&g) {
                *low.entry(line).or_default() += 1;
            }
        }
        for (line, n) in low {
            println!("low {n} {line}");
        }
    }
}
