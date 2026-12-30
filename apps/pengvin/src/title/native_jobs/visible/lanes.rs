// Stable expansion of the eight bits used by camera, lights and object lists.
// The caller consumes only the prefix. All stores are to private scratch space.
use std::arch::x86_64::*;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};

static MODE: AtomicU8 = AtomicU8::new(0);
static BAD: AtomicBool = AtomicBool::new(false);
static CHECKED: AtomicU64 = AtomicU64::new(0);

pub(super) fn install() {
    if !is_x86_feature_detected!("avx2") {
        return;
    }
    match std::env::var("PENGVIN_LISTAS").as_deref() {
        Ok("check") => MODE.store(2, Relaxed),
        Ok("live") => {
            let _ = std::thread::Builder::new().name("listas".into()).spawn(|| {
                loop {
                    if let Ok(value) = std::fs::read_to_string(std::env::var("PENGVIN_SWITCH_FILE").unwrap_or_default()) {
                        let enabled = u8::from(value.trim() == "1");
                        if MODE.swap(enabled, Relaxed) != enabled {
                            tracing::info!(enabled, "ordered visibility lists");
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            });
        }
        _ => {}
    }
}

#[inline]
pub(super) fn mode() -> u8 {
    MODE.load(Relaxed)
}

static ORDER: [[u8; 8]; 256] = {
    let mut table = [[0; 8]; 256];
    let mut i = 1usize;
    while i < 256 {
        let mut mask = i;
        let mut j = 0;
        while mask != 0 {
            table[i][j] = mask.trailing_zeros() as u8;
            j += 1;
            mask &= mask - 1;
        }
        i += 1;
    }
    table
};

#[inline(always)]
fn original(out: &mut [u16], at: usize, mut mask: u8) -> usize {
    let mut n = 0;
    while mask != 0 {
        out[n] = (at + mask.trailing_zeros() as usize) as u16;
        n += 1;
        mask &= mask - 1;
    }
    n
}

#[inline(always)]
fn packed(at: usize, mask: u8) -> [u16; 8] {
    // SAFETY: gated at install, exactly eight bytes per table entry.
    unsafe {
        let offsets = _mm_loadl_epi64(ORDER[mask as usize].as_ptr().cast());
        let values = _mm_add_epi16(_mm_set1_epi16(at as i16), _mm_cvtepu8_epi16(offsets));
        std::mem::transmute::<__m128i, [u16; 8]>(values)
    }
}

#[inline(always)]
pub(super) fn append(mode: u8, out: &mut [u16], at: usize, mask: u32) -> usize {
    let mask = mask as u8;
    if mode == 0 || out.len() < 8 {
        return original(out, at, mask);
    }
    let next = packed(at, mask);
    let len = mask.count_ones() as usize;
    if mode == 2 {
        let n = original(out, at, mask);
        if (len != n || next[..len] != out[..n]) && !BAD.swap(true, Relaxed) {
            tracing::error!(at, mask, "ordered visibility mismatch");
        }
        let count = CHECKED.fetch_add(1, Relaxed) + 1;
        if count.is_power_of_two() {
            tracing::info!(
                count,
                failed = BAD.load(Relaxed),
                "ordered visibility checked"
            );
        }
        return n;
    }
    out[..8].copy_from_slice(&next);
    len
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_groups_and_masks() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        for at in (0..320).step_by(8) {
            for mask in 0..256 {
                let mut old = [0xffff; 8];
                let mut new = [0xffff; 8];
                let n = append(0, &mut old, at, mask);
                assert_eq!(append(1, &mut new, at, mask), n);
                assert_eq!(old[..n], new[..n]);
                assert_eq!(append(2, &mut new, at, mask), n);
            }
        }
        assert!(!BAD.load(Relaxed));
    }
}
