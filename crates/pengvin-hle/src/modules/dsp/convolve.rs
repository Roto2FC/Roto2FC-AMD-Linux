//! Response layout: per `n`-sample partition, `2n` floats = bins 0..n-1 of the 2n-point FFT of [s_(p-1), s_p], re/im interleaved.
//! No Nyquist bin: recovered from the window overlap. A last `2n`-float block starting `0xfffface1` ends the response.
//! Scale is the unnormalised FFT: inverse / 2n gives the band gains the title mix expects [inference from band gains].

use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, Weak};

pub(super) const END: u32 = 0xffff_ace1;

/// Blocks per partition of the eco path's long level.
const ECO_LONG_BLOCKS: usize = 8;

/// Partitions of one block the eco path keeps on the short level. A long frame's spectrum is
/// only ready once the frame has ended, and the sums for the frame after it then take the next
/// frame to accumulate, so the long level's first partition starts two long frames into the
/// response; the short partitions cover the response up to there, which adds no delay.
const ECO_SHORT_PARTS: usize = 2 * ECO_LONG_BLOCKS;

/// Whether `PENGVIN_ECO=1` asks for the eco path. Read once per process.
fn eco_enabled() -> bool {
    static ECO: OnceLock<bool> = OnceLock::new();
    *ECO.get_or_init(|| eco_requested(std::env::var("PENGVIN_ECO").ok().as_deref()))
}

/// What [`eco_enabled`] makes of the variable's value.
fn eco_requested(value: Option<&str>) -> bool {
    value == Some("1")
}

struct StageTwiddles {
    stride: usize,
    w1_re: Vec<f32>,
    w1_im: Vec<f32>,
    w2_re: Vec<f32>,
    w2_im: Vec<f32>,
    w3_re: Vec<f32>,
    w3_im: Vec<f32>,
}

pub(super) struct Fft {
    n: usize,
    first_radix2: bool,
    perm: Vec<u32>,
    inv_perm: Vec<u32>,
    stages: Vec<StageTwiddles>,
}

impl Fft {
    pub(super) fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 2);
        let log2 = n.trailing_zeros() as usize;
        let first_radix2 = (log2 & 1) == 1;
        let mut radices = Vec::new();
        if first_radix2 {
            radices.push(2usize);
        }
        radices.extend(std::iter::repeat_n(4usize, log2 / 2));

        let mut perm = vec![0u32; n];
        let mut inv_perm = vec![0u32; n];
        for (dst, entry) in perm.iter_mut().enumerate() {
            let mut idx = dst;
            let mut src = 0usize;
            for &r in &radices {
                src = src * r + (idx % r);
                idx /= r;
            }
            *entry = src as u32;
            inv_perm[src] = dst as u32;
        }

        let mut stages = Vec::new();
        let mut stride = if first_radix2 { 2 } else { 1 };
        while stride * 4 <= n {
            let m = stride * 4;
            let mut w1_re = Vec::with_capacity(stride);
            let mut w1_im = Vec::with_capacity(stride);
            let mut w2_re = Vec::with_capacity(stride);
            let mut w2_im = Vec::with_capacity(stride);
            let mut w3_re = Vec::with_capacity(stride);
            let mut w3_im = Vec::with_capacity(stride);
            for k in 0..stride {
                let a1 = -2.0 * std::f64::consts::PI * k as f64 / m as f64;
                let a2 = 2.0 * a1;
                let a3 = 3.0 * a1;
                w1_re.push(a1.cos() as f32);
                w1_im.push(a1.sin() as f32);
                w2_re.push(a2.cos() as f32);
                w2_im.push(a2.sin() as f32);
                w3_re.push(a3.cos() as f32);
                w3_im.push(a3.sin() as f32);
            }
            stages.push(StageTwiddles {
                stride,
                w1_re,
                w1_im,
                w2_re,
                w2_im,
                w3_re,
                w3_im,
            });
            stride *= 4;
        }

        Self {
            n,
            first_radix2,
            perm,
            inv_perm,
            stages,
        }
    }

    /// In place; `inverse` turns the twiddles around and does not scale.
    #[cfg(test)]
    pub(super) fn run(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        debug_assert!(re.len() == n && im.len() == n);
        let mut tmp_re = vec![0f32; n];
        let mut tmp_im = vec![0f32; n];
        for (dst, &src) in self.perm.iter().enumerate() {
            let s = src as usize;
            tmp_re[dst] = re[s];
            tmp_im[dst] = im[s];
        }
        re.copy_from_slice(&tmp_re);
        im.copy_from_slice(&tmp_im);
        self.run_permuted(re, im, inverse);
    }

    /// Runs butterflies in place assuming `(re, im)` is already in `perm` order.
    #[inline]
    fn run_permuted(&self, re: &mut [f32], im: &mut [f32], inverse: bool) {
        let n = self.n;
        debug_assert!(re.len() == n && im.len() == n);

        if self.first_radix2 {
            let mut i = 0;
            while i < n {
                let (ar, ai) = (re[i], im[i]);
                let (br, bi) = (re[i + 1], im[i + 1]);
                re[i] = ar + br;
                im[i] = ai + bi;
                re[i + 1] = ar - br;
                im[i + 1] = ai - bi;
                i += 2;
            }
        }

        for stage in &self.stages {
            let stride = stage.stride;
            if stride == 1 {
                if inverse {
                    let mut i = 0;
                    while i < n {
                        let (r0, i0) = (re[i], im[i]);
                        let (r1, i1) = (re[i + 1], im[i + 1]);
                        let (r2, i2) = (re[i + 2], im[i + 2]);
                        let (r3, i3) = (re[i + 3], im[i + 3]);
                        let (u0r, u0i) = (r0 + r2, i0 + i2);
                        let (u1r, u1i) = (r0 - r2, i0 - i2);
                        let (u2r, u2i) = (r1 + r3, i1 + i3);
                        let (u3r, u3i) = (r1 - r3, i1 - i3);
                        re[i] = u0r + u2r;
                        im[i] = u0i + u2i;
                        re[i + 2] = u0r - u2r;
                        im[i + 2] = u0i - u2i;
                        re[i + 1] = u1r - u3i;
                        im[i + 1] = u1i + u3r;
                        re[i + 3] = u1r + u3i;
                        im[i + 3] = u1i - u3r;
                        i += 4;
                    }
                } else {
                    let mut i = 0;
                    while i < n {
                        let (r0, i0) = (re[i], im[i]);
                        let (r1, i1) = (re[i + 1], im[i + 1]);
                        let (r2, i2) = (re[i + 2], im[i + 2]);
                        let (r3, i3) = (re[i + 3], im[i + 3]);
                        let (u0r, u0i) = (r0 + r2, i0 + i2);
                        let (u1r, u1i) = (r0 - r2, i0 - i2);
                        let (u2r, u2i) = (r1 + r3, i1 + i3);
                        let (u3r, u3i) = (r1 - r3, i1 - i3);
                        re[i] = u0r + u2r;
                        im[i] = u0i + u2i;
                        re[i + 2] = u0r - u2r;
                        im[i + 2] = u0i - u2i;
                        re[i + 1] = u1r + u3i;
                        im[i + 1] = u1i - u3r;
                        re[i + 3] = u1r - u3i;
                        im[i + 3] = u1i + u3r;
                        i += 4;
                    }
                }
                continue;
            }

            #[cfg(target_arch = "x86_64")]
            if stride >= 8
                && std::is_x86_feature_detected!("avx2")
                && std::is_x86_feature_detected!("fma")
            {
                // SAFETY: runtime-checked avx2+fma; stride is a power of 2 >= 8.
                unsafe {
                    radix4_stage_avx2(re, im, stage, inverse);
                }
                continue;
            }

            radix4_stage_scalar(re, im, stage, inverse);
        }
    }
}

#[inline]
fn radix4_stage_scalar(re: &mut [f32], im: &mut [f32], stage: &StageTwiddles, inverse: bool) {
    let n = re.len();
    let s = stage.stride;
    let m = 4 * s;
    let sign = if inverse { -1.0f32 } else { 1.0f32 };
    let mut start = 0;
    while start < n {
        for k in 0..s {
            let (i0, i1, i2, i3) = (
                start + k,
                start + k + s,
                start + k + 2 * s,
                start + k + 3 * s,
            );
            let (t0r, t0i) = (re[i0], im[i0]);

            let (w1r, w1i) = (stage.w1_re[k], sign * stage.w1_im[k]);
            let (a1r, a1i) = (re[i1], im[i1]);
            let t1r = a1r * w1r - a1i * w1i;
            let t1i = a1r * w1i + a1i * w1r;

            let (w2r, w2i) = (stage.w2_re[k], sign * stage.w2_im[k]);
            let (a2r, a2i) = (re[i2], im[i2]);
            let t2r = a2r * w2r - a2i * w2i;
            let t2i = a2r * w2i + a2i * w2r;

            let (w3r, w3i) = (stage.w3_re[k], sign * stage.w3_im[k]);
            let (a3r, a3i) = (re[i3], im[i3]);
            let t3r = a3r * w3r - a3i * w3i;
            let t3i = a3r * w3i + a3i * w3r;

            let (u0r, u0i) = (t0r + t2r, t0i + t2i);
            let (u1r, u1i) = (t0r - t2r, t0i - t2i);
            let (u2r, u2i) = (t1r + t3r, t1i + t3i);
            let (u3r, u3i) = (t1r - t3r, t1i - t3i);

            re[i0] = u0r + u2r;
            im[i0] = u0i + u2i;
            re[i2] = u0r - u2r;
            im[i2] = u0i - u2i;
            if inverse {
                re[i1] = u1r - u3i;
                im[i1] = u1i + u3r;
                re[i3] = u1r + u3i;
                im[i3] = u1i - u3r;
            } else {
                re[i1] = u1r + u3i;
                im[i1] = u1i - u3r;
                re[i3] = u1r - u3i;
                im[i3] = u1i + u3r;
            }
        }
        start += m;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn radix4_stage_avx2(re: &mut [f32], im: &mut [f32], stage: &StageTwiddles, inverse: bool) {
    use std::arch::x86_64::*;

    let n = re.len();
    let s = stage.stride;
    let m = 4 * s;
    let re_ptr = re.as_mut_ptr();
    let im_ptr = im.as_mut_ptr();
    let w1r_ptr = stage.w1_re.as_ptr();
    let w1i_ptr = stage.w1_im.as_ptr();
    let w2r_ptr = stage.w2_re.as_ptr();
    let w2i_ptr = stage.w2_im.as_ptr();
    let w3r_ptr = stage.w3_re.as_ptr();
    let w3i_ptr = stage.w3_im.as_ptr();

    let mut start = 0;
    if inverse {
        while start < n {
            let mut k = 0;
            while k < s {
                let p0 = start + k;
                let p1 = p0 + s;
                let p2 = p1 + s;
                let p3 = p2 + s;
                unsafe {
                    let t0r = _mm256_loadu_ps(re_ptr.add(p0));
                    let t0i = _mm256_loadu_ps(im_ptr.add(p0));

                    let a1r = _mm256_loadu_ps(re_ptr.add(p1));
                    let a1i = _mm256_loadu_ps(im_ptr.add(p1));
                    let w1r = _mm256_loadu_ps(w1r_ptr.add(k));
                    let w1i = _mm256_loadu_ps(w1i_ptr.add(k));
                    // conj twiddle: (a1r * w1r + a1i * w1i, a1i * w1r - a1r * w1i)
                    let t1r = _mm256_fmadd_ps(a1r, w1r, _mm256_mul_ps(a1i, w1i));
                    let t1i = _mm256_fmsub_ps(a1i, w1r, _mm256_mul_ps(a1r, w1i));

                    let a2r = _mm256_loadu_ps(re_ptr.add(p2));
                    let a2i = _mm256_loadu_ps(im_ptr.add(p2));
                    let w2r = _mm256_loadu_ps(w2r_ptr.add(k));
                    let w2i = _mm256_loadu_ps(w2i_ptr.add(k));
                    let t2r = _mm256_fmadd_ps(a2r, w2r, _mm256_mul_ps(a2i, w2i));
                    let t2i = _mm256_fmsub_ps(a2i, w2r, _mm256_mul_ps(a2r, w2i));

                    let a3r = _mm256_loadu_ps(re_ptr.add(p3));
                    let a3i = _mm256_loadu_ps(im_ptr.add(p3));
                    let w3r = _mm256_loadu_ps(w3r_ptr.add(k));
                    let w3i = _mm256_loadu_ps(w3i_ptr.add(k));
                    let t3r = _mm256_fmadd_ps(a3r, w3r, _mm256_mul_ps(a3i, w3i));
                    let t3i = _mm256_fmsub_ps(a3i, w3r, _mm256_mul_ps(a3r, w3i));

                    let u0r = _mm256_add_ps(t0r, t2r);
                    let u0i = _mm256_add_ps(t0i, t2i);
                    let u1r = _mm256_sub_ps(t0r, t2r);
                    let u1i = _mm256_sub_ps(t0i, t2i);
                    let u2r = _mm256_add_ps(t1r, t3r);
                    let u2i = _mm256_add_ps(t1i, t3i);
                    let u3r = _mm256_sub_ps(t1r, t3r);
                    let u3i = _mm256_sub_ps(t1i, t3i);

                    _mm256_storeu_ps(re_ptr.add(p0), _mm256_add_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p0), _mm256_add_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p2), _mm256_sub_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p2), _mm256_sub_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p1), _mm256_sub_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p1), _mm256_add_ps(u1i, u3r));
                    _mm256_storeu_ps(re_ptr.add(p3), _mm256_add_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p3), _mm256_sub_ps(u1i, u3r));
                }
                k += 8;
            }
            start += m;
        }
    } else {
        while start < n {
            let mut k = 0;
            while k < s {
                let p0 = start + k;
                let p1 = p0 + s;
                let p2 = p1 + s;
                let p3 = p2 + s;
                unsafe {
                    let t0r = _mm256_loadu_ps(re_ptr.add(p0));
                    let t0i = _mm256_loadu_ps(im_ptr.add(p0));

                    let a1r = _mm256_loadu_ps(re_ptr.add(p1));
                    let a1i = _mm256_loadu_ps(im_ptr.add(p1));
                    let w1r = _mm256_loadu_ps(w1r_ptr.add(k));
                    let w1i = _mm256_loadu_ps(w1i_ptr.add(k));
                    let t1r = _mm256_fmsub_ps(a1r, w1r, _mm256_mul_ps(a1i, w1i));
                    let t1i = _mm256_fmadd_ps(a1r, w1i, _mm256_mul_ps(a1i, w1r));

                    let a2r = _mm256_loadu_ps(re_ptr.add(p2));
                    let a2i = _mm256_loadu_ps(im_ptr.add(p2));
                    let w2r = _mm256_loadu_ps(w2r_ptr.add(k));
                    let w2i = _mm256_loadu_ps(w2i_ptr.add(k));
                    let t2r = _mm256_fmsub_ps(a2r, w2r, _mm256_mul_ps(a2i, w2i));
                    let t2i = _mm256_fmadd_ps(a2r, w2i, _mm256_mul_ps(a2i, w2r));

                    let a3r = _mm256_loadu_ps(re_ptr.add(p3));
                    let a3i = _mm256_loadu_ps(im_ptr.add(p3));
                    let w3r = _mm256_loadu_ps(w3r_ptr.add(k));
                    let w3i = _mm256_loadu_ps(w3i_ptr.add(k));
                    let t3r = _mm256_fmsub_ps(a3r, w3r, _mm256_mul_ps(a3i, w3i));
                    let t3i = _mm256_fmadd_ps(a3r, w3i, _mm256_mul_ps(a3i, w3r));

                    let u0r = _mm256_add_ps(t0r, t2r);
                    let u0i = _mm256_add_ps(t0i, t2i);
                    let u1r = _mm256_sub_ps(t0r, t2r);
                    let u1i = _mm256_sub_ps(t0i, t2i);
                    let u2r = _mm256_add_ps(t1r, t3r);
                    let u2i = _mm256_add_ps(t1i, t3i);
                    let u3r = _mm256_sub_ps(t1r, t3r);
                    let u3i = _mm256_sub_ps(t1i, t3i);

                    _mm256_storeu_ps(re_ptr.add(p0), _mm256_add_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p0), _mm256_add_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p2), _mm256_sub_ps(u0r, u2r));
                    _mm256_storeu_ps(im_ptr.add(p2), _mm256_sub_ps(u0i, u2i));
                    _mm256_storeu_ps(re_ptr.add(p1), _mm256_add_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p1), _mm256_sub_ps(u1i, u3r));
                    _mm256_storeu_ps(re_ptr.add(p3), _mm256_sub_ps(u1r, u3i));
                    _mm256_storeu_ps(im_ptr.add(p3), _mm256_add_ps(u1i, u3r));
                }
                k += 8;
            }
            start += m;
        }
    }
}

/// Packed spectra of length `block`: `re[0]` is DC, `im[0]` is Nyquist, `re[k], im[k]` is bin `k`.
struct Rfft {
    block: usize,
    cfft: Fft,
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
}

impl Rfft {
    fn new(block: usize) -> Self {
        assert!(block.is_power_of_two() && block >= 2);
        let half = block / 2;
        let mut tw_re = Vec::with_capacity(half + 1);
        let mut tw_im = Vec::with_capacity(half + 1);
        for k in 0..=half {
            let angle = -std::f64::consts::PI * k as f64 / block as f64;
            tw_re.push(angle.cos() as f32);
            tw_im.push(angle.sin() as f32);
        }
        Self {
            block,
            cfft: Fft::new(block),
            tw_re,
            tw_im,
        }
    }

    fn forward(&self, first: &[f32], second: &[f32], out_re: &mut [f32], out_im: &mut [f32]) {
        let m = self.block;
        let half = m / 2;
        debug_assert!(first.len() == m && second.len() == m);
        debug_assert!(out_re.len() == m && out_im.len() == m);

        for (dst, &src) in self.cfft.perm.iter().enumerate() {
            let t = src as usize;
            if t < half {
                let idx = 2 * t;
                out_re[dst] = first[idx];
                out_im[dst] = first[idx + 1];
            } else {
                let idx = 2 * (t - half);
                out_re[dst] = second[idx];
                out_im[dst] = second[idx + 1];
            }
        }

        self.cfft.run_permuted(out_re, out_im, false);

        let (z0r, z0i) = (out_re[0], out_im[0]);
        out_re[0] = z0r + z0i;
        out_im[0] = z0r - z0i;

        for k in 1..half {
            let j = m - k;
            let (ar, ai) = (out_re[k], out_im[k]);
            let (br, bi) = (out_re[j], out_im[j]);
            let er = 0.5 * (ar + br);
            let ei = 0.5 * (ai - bi);
            let or = 0.5 * (ai + bi);
            let oi = 0.5 * (br - ar);
            let (wr, wi) = (self.tw_re[k], self.tw_im[k]);
            let tr = or * wr - oi * wi;
            let ti = or * wi + oi * wr;
            out_re[k] = er + tr;
            out_im[k] = ei + ti;
            out_re[j] = er - tr;
            out_im[j] = ti - ei;
        }
        out_im[half] = -out_im[half];
    }

    /// Inverse real FFT of packed spectrum `(in_re, in_im)` using scratch `(work_re, work_im)`,
    /// writing the second half (samples `block..2*block`, scaled by `1 / (2 * block)`) into `output`.
    fn inverse_second_half(
        &self,
        in_re: &[f32],
        in_im: &[f32],
        work_re: &mut [f32],
        work_im: &mut [f32],
        output: &mut [f32],
    ) {
        let m = self.block;
        let half = m / 2;
        debug_assert!(in_re.len() == m && in_im.len() == m);
        debug_assert!(work_re.len() == m && work_im.len() == m && output.len() == m);

        let inv_perm = &self.cfft.inv_perm;
        let half_scale = 0.5 / m as f32;

        let p0 = inv_perm[0] as usize;
        let (dc, nyq) = (in_re[0], in_im[0]);
        work_re[p0] = (dc + nyq) * half_scale;
        work_im[p0] = (dc - nyq) * half_scale;

        for k in 1..half {
            let j = m - k;
            let (ar, ai) = (in_re[k], in_im[k]);
            let (br, bi) = (in_re[j], in_im[j]);
            let er = (ar + br) * half_scale;
            let ei = (ai - bi) * half_scale;
            let dr = (ar - br) * half_scale;
            let di = (ai + bi) * half_scale;
            let (wr, wi) = (self.tw_re[k], self.tw_im[k]);
            let or = dr * wr + di * wi;
            let oi = di * wr - dr * wi;
            let pk = inv_perm[k] as usize;
            let pj = inv_perm[j] as usize;
            work_re[pk] = er - oi;
            work_im[pk] = ei + or;
            work_re[pj] = er + oi;
            work_im[pj] = or - ei;
        }
        let ph = inv_perm[half] as usize;
        let scale = 1.0 / m as f32;
        work_re[ph] = in_re[half] * scale;
        work_im[ph] = -in_im[half] * scale;

        self.cfft.run_permuted(work_re, work_im, true);

        for (k, chunk) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            chunk[0] = work_re[half + k];
            chunk[1] = work_im[half + k];
        }
    }
}

pub(super) fn response(ir: &[f32], block: usize, fft: &Fft) -> Option<Vec<f32>> {
    let stored = 2 * block;
    if fft.n != stored || ir.len() < stored || !ir.len().is_multiple_of(stored) {
        return None;
    }
    let end = ir.len() - stored;
    if ir[end].to_bits() != END || ir[..end].iter().any(|f| !f.is_finite()) {
        return None;
    }
    let (mut re, mut im) = (vec![0f32; stored], vec![0f32; stored]);
    let mut samples: Vec<f32> = Vec::with_capacity(end / 2);
    for (p, part) in ir[..end].chunks_exact(stored).enumerate() {
        for (dst, &src) in fft.perm.iter().enumerate() {
            let src = src as usize;
            let (r, i) = if src == block {
                (0.0, 0.0)
            } else if src < block {
                (part[2 * src], part[2 * src + 1])
            } else {
                let k = stored - src;
                (part[2 * k], -part[2 * k + 1])
            };
            re[dst] = r;
            im[dst] = i;
        }
        fft.run_permuted(&mut re, &mut im, true);
        let scale = 1.0 / stored as f32;
        // The left-out Nyquist bin adds `a * (-1)^t` to the window: the `a`
        // that best makes its first half the previous window's second half.
        let previous = (p > 0).then(|| &samples[samples.len() - block..]);
        let mut fit = 0f64;
        for (t, x) in re[..block].iter().enumerate() {
            let want = previous.map_or(0.0, |prev| prev[t]);
            let sign = if t % 2 == 0 { 1.0 } else { -1.0 };
            fit += f64::from(x * scale - want) * sign;
        }
        let a = (-fit / block as f64) as f32;
        samples.extend(re[block..].iter().enumerate().map(|(t, s)| {
            let sign = if (block + t).is_multiple_of(2) { 1.0 } else { -1.0 };
            s * scale + a * sign
        }));
    }
    let last = samples.iter().rposition(|s| *s != 0.0).map_or(0, |i| i + 1);
    samples.truncate(last.div_ceil(block) * block);
    Some(samples)
}

#[inline]
fn sanitize_nonfinite(samples: &mut [f32]) {
    for sample in samples {
        if !sample.is_finite() {
            *sample = 0.0;
        }
    }
}

#[inline]
fn is_all_zero(samples: &[f32]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if samples.len() >= 32 && std::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime-checked avx2.
        return unsafe { is_all_zero_avx2(samples) };
    }
    samples.iter().all(|&s| s == 0.0)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn is_all_zero_avx2(samples: &[f32]) -> bool {
    use std::arch::x86_64::*;
    let mask = _mm256_set1_epi32(0x7fff_ffff_u32 as i32);
    let mut acc0 = _mm256_setzero_si256();
    let mut acc1 = _mm256_setzero_si256();
    let ptr = samples.as_ptr().cast::<__m256i>();
    let n = samples.len();
    let mut i = 0;
    while i + 16 <= n {
        unsafe {
            let v0 = _mm256_and_si256(_mm256_loadu_si256(ptr.add(i / 8)), mask);
            let v1 = _mm256_and_si256(_mm256_loadu_si256(ptr.add(i / 8 + 1)), mask);
            acc0 = _mm256_or_si256(acc0, v0);
            acc1 = _mm256_or_si256(acc1, v1);
        }
        i += 16;
    }
    let acc = _mm256_or_si256(acc0, acc1);
    if _mm256_testz_si256(acc, acc) == 0 {
        return false;
    }
    samples[i..].iter().all(|&s| s == 0.0)
}

/// Bins of one frequency tile.
const TILE_BINS: usize = 32;

/// 32 bins of one spectrum, real parts then imaginary: 256 B, four cache lines, 64 B aligned.
///
/// The partition spectra and the input delay line are kept as `[tiles][partitions]` of these
/// rather than one flat spectrum per partition. The MAC then walks, for each tile, two forward
/// runs of 256 B steps (the responses by lag, the delay line from the newest slot on) instead of
/// four streams a whole spectrum (4 KiB for a 1024-frame block) apart: on Zen 5 those alias to
/// the same L1d sets and evict one another, and every block walks the DTLB anew for each of
/// them. The accumulation order over lags is the flat layout's, so the sums are its sums.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct FreqTile {
    re: [f32; TILE_BINS],
    im: [f32; TILE_BINS],
}

impl FreqTile {
    const ZERO: Self = Self {
        re: [0.0; TILE_BINS],
        im: [0.0; TILE_BINS],
    };
}

const _: () = {
    assert!(std::mem::offset_of!(FreqTile, re) == 0);
    assert!(std::mem::offset_of!(FreqTile, im) == TILE_BINS * 4);
    assert!(std::mem::size_of::<FreqTile>() == 256);
    assert!(std::mem::align_of::<FreqTile>() == 64);
};

/// Writes the packed spectrum `(re, im)` (`block` bins) into slot `slot` of every tile of
/// `tiles`, laid out `[tiles][slots]`; bins past `block` stay zero.
fn scatter_tiles(tiles: &mut [FreqTile], slots: usize, slot: usize, re: &[f32], im: &[f32]) {
    for (t, (re, im)) in re.chunks(TILE_BINS).zip(im.chunks(TILE_BINS)).enumerate() {
        let tile = &mut tiles[t * slots + slot];
        tile.re[..re.len()].copy_from_slice(re);
        tile.im[..im.len()].copy_from_slice(im);
    }
}

/// The convolution's kernels, chosen once per process.
fn mac_avx2_fma() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        static SIMD: OnceLock<bool> = OnceLock::new();
        *SIMD.get_or_init(|| {
            std::is_x86_feature_detected!("avx2")
                && std::is_x86_feature_detected!("fma")
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

struct Response {
    /// Partition spectra as `[tiles][short_parts]` tiles (DC in `re[0]`, Nyquist in `im[0]` of
    /// tile 0). `short_parts` is every partition on the default path; on the eco path it is the
    /// first `ECO_SHORT_PARTS`, which the short level convolves.
    parts: Vec<FreqTile>,
    nonzero: Vec<bool>,
    /// Eco path: the spectra of the long partitions, as `[long_tiles][long_parts]` tiles. Empty
    /// on the default path.
    long_parts: Vec<FreqTile>,
    long_nonzero: Vec<bool>,
}

static RESPONSES: Mutex<Vec<(u128, Weak<Response>)>> = Mutex::new(Vec::new());

impl Response {
    fn shared(response: &[f32], block: usize, rfft: &Rfft, eco: bool) -> Arc<Self> {
        // The eco path stores the response differently, so it gets its own entry.
        let seed = block as u128 + 1 + ((eco as u128) << 48);
        let key = response.iter().fold(seed, |h, s| {
            (h ^ u128::from(s.to_bits())).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b).rotate_left(41)
        });
        let mut kept = RESPONSES.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|(_, held)| held.strong_count() != 0);
        if let Some(held) = kept.iter().find(|(of, _)| *of == key).and_then(|(_, held)| held.upgrade()) {
            return held;
        }
        let made = Arc::new(Self::new(response, block, rfft, eco));
        kept.push((key, Arc::downgrade(&made)));
        made
    }

    fn new(response: &[f32], block: usize, rfft: &Rfft, eco: bool) -> Self {
        let part_count = response.len().div_ceil(block);
        let short_parts = if eco { part_count.min(ECO_SHORT_PARTS) } else { part_count };
        let mut parts = vec![FreqTile::ZERO; block.div_ceil(TILE_BINS) * short_parts];
        let mut nonzero = vec![false; short_parts];
        let zeros = vec![0f32; block];
        let mut padded = vec![0f32; block];
        let (mut re, mut im) = (vec![0f32; block], vec![0f32; block]);
        for (p, samples) in response.chunks(block).take(short_parts).enumerate() {
            if is_all_zero(samples) {
                continue;
            }
            nonzero[p] = true;
            let samples = if samples.len() == block {
                samples
            } else {
                padded.fill(0.0);
                padded[..samples.len()].copy_from_slice(samples);
                &padded
            };
            rfft.forward(samples, &zeros, &mut re, &mut im);
            scatter_tiles(&mut parts, short_parts, p, &re, &im);
        }

        let (mut long_parts, mut long_nonzero) = (Vec::new(), Vec::new());
        if eco && part_count > short_parts {
            let frame = ECO_LONG_BLOCKS * block;
            let long_count = (part_count - short_parts).div_ceil(ECO_LONG_BLOCKS);
            let long_rfft = Rfft::new(frame);
            long_parts = vec![FreqTile::ZERO; frame.div_ceil(TILE_BINS) * long_count];
            long_nonzero = vec![false; long_count];
            let zeros = vec![0f32; frame];
            let mut padded = vec![0f32; frame];
            let (mut re, mut im) = (vec![0f32; frame], vec![0f32; frame]);
            let long_response = &response[short_parts * block..];
            for (m, samples) in long_response.chunks(frame).enumerate() {
                if is_all_zero(samples) {
                    continue;
                }
                long_nonzero[m] = true;
                let samples = if samples.len() == frame {
                    samples
                } else {
                    padded.fill(0.0);
                    padded[..samples.len()].copy_from_slice(samples);
                    &padded
                };
                long_rfft.forward(samples, &zeros, &mut re, &mut im);
                scatter_tiles(&mut long_parts, long_count, m, &re, &im);
            }
        }
        Self {
            parts,
            nonzero,
            long_parts,
            long_nonzero,
        }
    }
}

/// The eco path's long level: partitions of [`ECO_LONG_BLOCKS`] blocks, convolved with the input
/// as long frames from [`ECO_SHORT_PARTS`] blocks into the response on. The spectrum of one long
/// frame's output is summed over the frame before it, a share per block, so that the work of a
/// block stays even and the output of the next frame is ready when it starts.
struct LongLevel {
    /// The convolver's block; a long frame is [`ECO_LONG_BLOCKS`] of them.
    block: usize,
    rfft: Rfft,
    /// The last three long frames of input as a ring: frame `j` starts at `(j % 3) * frame`.
    frames: Vec<f32>,
    /// Long frames started so far.
    frame: usize,
    /// Blocks taken in of the current frame.
    phase: usize,
    /// Whether the frame being taken in has had a block that is not all zero, and the one before.
    frame_nonzero: bool,
    previous_nonzero: bool,
    /// The input delay line as `[tiles][slots]` tiles, one slot per long partition. The newest
    /// frame is at `newest`, and the one `m` frames older at `(newest + m) % slots`.
    inputs: Vec<FreqTile>,
    inputs_nonzero: Vec<bool>,
    newest: usize,
    /// `(delay slot, partition)` of the pairs that make the next frame's output, by lag.
    pairs: Vec<(usize, usize)>,
    spec_re: Vec<f32>,
    spec_im: Vec<f32>,
    sum_re: Vec<f32>,
    sum_im: Vec<f32>,
    work_re: Vec<f32>,
    work_im: Vec<f32>,
    /// The long level's output for the current frame.
    out: Vec<f32>,
}

/// Where each block of a long frame stops taking pairs, out of 98. The first and the last block
/// of a frame each also run one long FFT, which costs about as much as three pairs, so they take
/// three fewer: with the usual 98 pairs, ten and then thirteen.
const ECO_SHARE_ENDS: [usize; ECO_LONG_BLOCKS] = [10, 23, 36, 49, 62, 75, 88, 98];
const ECO_SHARE_TOTAL: usize = 98;

const _: () = assert!(ECO_SHARE_ENDS[ECO_LONG_BLOCKS - 1] == ECO_SHARE_TOTAL);

/// The pairs, of `pairs`, that block `phase` of a long frame sums.
fn eco_share(pairs: usize, phase: usize) -> Range<usize> {
    let before = if phase == 0 { 0 } else { ECO_SHARE_ENDS[phase - 1] };
    (pairs * before / ECO_SHARE_TOTAL)..(pairs * ECO_SHARE_ENDS[phase] / ECO_SHARE_TOTAL)
}

impl LongLevel {
    fn new(block: usize, response: &Response) -> Self {
        let frame = ECO_LONG_BLOCKS * block;
        let slots = response.long_nonzero.len().max(1);
        let tiles = frame.div_ceil(TILE_BINS);
        Self {
            block,
            rfft: Rfft::new(frame),
            frames: vec![0f32; 3 * frame],
            frame: 0,
            phase: 0,
            frame_nonzero: false,
            previous_nonzero: false,
            inputs: vec![FreqTile::ZERO; tiles * slots],
            inputs_nonzero: vec![false; slots],
            newest: 0,
            pairs: Vec::with_capacity(slots),
            spec_re: vec![0f32; frame],
            spec_im: vec![0f32; frame],
            sum_re: vec![0f32; tiles * TILE_BINS],
            sum_im: vec![0f32; tiles * TILE_BINS],
            work_re: vec![0f32; frame],
            work_im: vec![0f32; frame],
            out: vec![0f32; frame],
        }
    }

    /// Takes in this block's input. At the first block of a long frame the two frames before it
    /// are whole, and the frame they make is transformed into the delay line.
    fn push(&mut self, input: &[f32], input_is_zero: bool) {
        let block = self.block;
        let frame = ECO_LONG_BLOCKS * block;
        debug_assert!(input.len() == block);
        let at = (self.frame % 3) * frame + self.phase * block;
        self.frames[at..at + block].copy_from_slice(input);
        if self.phase != 0 {
            self.frame_nonzero |= !input_is_zero;
            return;
        }

        // The delay line runs backwards, so that older frames are at higher slots.
        let slots = self.inputs_nonzero.len();
        self.newest = (self.newest + slots - 1) % slots;
        if self.frame_nonzero || self.previous_nonzero {
            let first = ((self.frame + 1) % 3) * frame;
            let second = ((self.frame + 2) % 3) * frame;
            self.rfft.forward(
                &self.frames[first..first + frame],
                &self.frames[second..second + frame],
                &mut self.spec_re,
                &mut self.spec_im,
            );
            scatter_tiles(&mut self.inputs, slots, self.newest, &self.spec_re, &self.spec_im);
            self.inputs_nonzero[self.newest] = true;
        } else {
            self.inputs_nonzero[self.newest] = false;
        }
        self.previous_nonzero = self.frame_nonzero;
        self.frame_nonzero = !input_is_zero;
    }

    /// Sums this block's share of the pairs into the spectrum of the next frame's output; with
    /// the last block of a frame, turns that spectrum into the output. Adds the block's part of
    /// it, with its share of the gain ramp, to `output` when there is one.
    fn process(
        &mut self,
        response: &Response,
        simd: bool,
        output: Option<&mut [f32]>,
        gains: [f32; 2],
    ) {
        let block = self.block;
        let frame = ECO_LONG_BLOCKS * block;
        let phase = self.phase;
        let slots = self.inputs_nonzero.len();
        if phase == 0 {
            // Frame `j` is starting: the pairs are the frames up to `j - 1` with the partitions
            // that much later, which is the output of frame `j + 1`.
            self.pairs.clear();
            for (m, &partition_nonzero) in response.long_nonzero.iter().enumerate() {
                let slot = (self.newest + m) % slots;
                if partition_nonzero && m < self.frame && self.inputs_nonzero[slot] {
                    self.pairs.push((slot, m));
                }
            }
        }

        let range = if self.pairs.is_empty() {
            0..0
        } else {
            eco_share(self.pairs.len(), phase)
        };
        if !range.is_empty() {
            mac_tiles(
                &self.inputs,
                &response.long_parts,
                slots,
                response.long_nonzero.len(),
                self.sum_re.len() / TILE_BINS,
                &self.pairs[range],
                &mut self.sum_re,
                &mut self.sum_im,
                simd,
                phase != 0,
            );
        } else if phase == 0 {
            // The first block's share can be empty, with few pairs: the sums then start from
            // zero rather than from the last frame's.
            self.sum_re.fill(0.0);
            self.sum_im.fill(0.0);
        }

        if let Some(out) = output {
            let part = &mut self.out[phase * block..(phase + 1) * block];
            gain_ramp(part, gains, simd);
            for (sample, &long) in out.iter_mut().zip(part.iter()) {
                *sample += long;
            }
            sanitize_nonfinite(out);
        }

        // Only now: the block above still took its part of the frame that ends here.
        if phase + 1 == ECO_LONG_BLOCKS {
            if self.pairs.is_empty() {
                self.out.fill(0.0);
            } else {
                self.rfft.inverse_second_half(
                    &self.sum_re[..frame],
                    &self.sum_im[..frame],
                    &mut self.work_re,
                    &mut self.work_im,
                    &mut self.out,
                );
            }
        }

        self.phase = (phase + 1) % ECO_LONG_BLOCKS;
        if self.phase == 0 {
            self.frame += 1;
        }
    }
}

pub(super) struct Convolver {
    block: usize,
    rfft: Rfft,
    part_count: usize,
    /// Partitions the short level convolves: all of them, or the first [`ECO_SHORT_PARTS`] on the
    /// eco path.
    short_parts: usize,
    /// Tiles per spectrum: `block / 32`, at least one.
    tiles: usize,
    response: Arc<Response>,
    /// The input delay line as `[tiles][slots]` tiles, `slots = max(short_parts, 1)`. The newest
    /// spectrum is at `newest`, and the one `k` blocks older at `(newest + k) % slots`.
    inputs: Vec<FreqTile>,
    inputs_nonzero: Vec<bool>,
    active_inputs: usize,
    newest: usize,
    previous: Vec<f32>,
    prev_is_zero: bool,
    input_scratch: Vec<f32>,
    spec_re: Vec<f32>,
    spec_im: Vec<f32>,
    work_re: Vec<f32>,
    work_im: Vec<f32>,
    /// The summed spectrum, `tiles * 32` bins, of which the first `block` are used.
    sum_re: Vec<f32>,
    sum_im: Vec<f32>,
    /// `(delay slot, partition)` of every lag where both are nonzero, by lag.
    active_pairs: Vec<(usize, usize)>,
    /// The eco path's long level, when it is on and the response is longer than the short level.
    long: Option<LongLevel>,
    simd: bool,
}

impl Convolver {
    pub(super) fn new(response: &[f32], block: usize, _fft: Fft) -> Self {
        Self::with_eco(response, block, eco_enabled())
    }

    /// [`Convolver::new`] with the eco path chosen outright instead of by the variable, which is
    /// what the tests compare against.
    fn with_eco(response: &[f32], block: usize, eco: bool) -> Self {
        let rfft = Rfft::new(block);
        let part_count = response.len().div_ceil(block);
        let tiles = block.div_ceil(TILE_BINS);
        // A response that fits the short level is convolved whole by it, eco path or not.
        let eco = eco && part_count > ECO_SHORT_PARTS;
        let response = Response::shared(response, block, &rfft, eco);
        let short_parts = response.nonzero.len();
        let long = eco.then(|| LongLevel::new(block, &response));

        let slots = short_parts.max(1);
        Self {
            block,
            rfft,
            part_count,
            short_parts,
            tiles,
            response,
            inputs: vec![FreqTile::ZERO; tiles * slots],
            inputs_nonzero: vec![false; slots],
            active_inputs: 0,
            newest: 0,
            previous: vec![0f32; block],
            prev_is_zero: true,
            input_scratch: vec![0f32; block],
            spec_re: vec![0f32; block],
            spec_im: vec![0f32; block],
            work_re: vec![0f32; block],
            work_im: vec![0f32; block],
            sum_re: vec![0f32; tiles * TILE_BINS],
            sum_im: vec![0f32; tiles * TILE_BINS],
            active_pairs: Vec::with_capacity(short_parts),
            long,
            simd: mac_avx2_fma(),
        }
    }

    pub(super) fn partitions(&self) -> usize {
        self.part_count
    }

    /// Copy of the input block, since the title may pass one buffer for input and output.
    pub(super) fn input_scratch_mut(&mut self) -> &mut [f32] {
        &mut self.input_scratch
    }

    /// Writes to `output` when present, scaled by a ramp from `gains[0]` at the first sample
    /// towards `gains[1]` (reached at the next block's first), else only updates the delay line
    /// so later blocks keep the tail.
    pub(super) fn process_scratch(&mut self, mut output: Option<&mut [f32]>, gains: [f32; 2]) {
        let block = self.block;
        sanitize_nonfinite(&mut self.input_scratch);
        let input = &self.input_scratch;
        debug_assert!(input.len() == block);
        if let Some(out) = output.as_ref() {
            debug_assert!(out.len() == block);
        }
        if self.part_count == 0 {
            if let Some(out) = output {
                out.fill(0.0);
            }
            return;
        }

        let input_is_zero = is_all_zero(input);
        if let Some(long) = self.long.as_mut() {
            long.push(input, input_is_zero);
        }
        let count = self.inputs_nonzero.len();
        // The delay line runs backwards, so that older blocks are at higher slots.
        self.newest = (self.newest + count - 1) % count;
        if self.inputs_nonzero[self.newest] {
            self.active_inputs -= 1;
        }

        if self.prev_is_zero && input_is_zero {
            self.inputs_nonzero[self.newest] = false;
        } else {
            self.rfft.forward(&self.previous, input, &mut self.spec_re, &mut self.spec_im);
            scatter_tiles(&mut self.inputs, count, self.newest, &self.spec_re, &self.spec_im);
            self.inputs_nonzero[self.newest] = true;
            self.active_inputs += 1;
            if input_is_zero {
                self.previous.fill(0.0);
                self.prev_is_zero = true;
            } else {
                std::mem::swap(&mut self.previous, &mut self.input_scratch);
                self.prev_is_zero = false;
            }
        }

        if let Some(out) = output.as_mut() {
            if self.active_inputs == 0 {
                out.fill(0.0);
            } else {
                self.active_pairs.clear();
                let slots = (self.newest..count).chain(0..self.newest);
                for (late, slot) in slots.enumerate() {
                    if self.response.nonzero[late] && self.inputs_nonzero[slot] {
                        self.active_pairs.push((slot, late));
                    }
                }

                if self.active_pairs.is_empty() {
                    out.fill(0.0);
                } else {
                    self.mac();

                    self.rfft.inverse_second_half(
                        &self.sum_re[..block],
                        &self.sum_im[..block],
                        &mut self.work_re,
                        &mut self.work_im,
                        out,
                    );
                    gain_ramp(out, gains, self.simd);
                    sanitize_nonfinite(out);
                }
            }
        }

        // The long level runs every block, asked for output or not: its output for a frame is
        // summed over the frame before, and has to be whole whenever it is asked for.
        if let Some(long) = self.long.as_mut() {
            long.process(&self.response, self.simd, output, gains);
        }
    }

    /// Sums the products of the active pairs into `sum_re`/`sum_im`.
    fn mac(&mut self) {
        let (slots, parts) = (self.inputs_nonzero.len(), self.short_parts);
        mac_tiles(
            &self.inputs,
            &self.response.parts,
            slots,
            parts,
            self.tiles,
            &self.active_pairs,
            &mut self.sum_re,
            &mut self.sum_im,
            self.simd,
            false,
        );
    }
}

/// Multiplies `output` by `gains[0] + (gains[1] - gains[0]) * i / len` at sample `i`; unity
/// gains leave it as it is.
fn gain_ramp(output: &mut [f32], gains: [f32; 2], simd: bool) {
    let [start, end] = gains;
    if start == 1.0 && end == 1.0 {
        return;
    }
    let step = (end - start) / output.len() as f32;
    #[cfg(target_arch = "x86_64")]
    if simd {
        // SAFETY: `simd` is set only where AVX2 and FMA were detected.
        let done = unsafe { gain_ramp_avx2(output, start, step) };
        gain_ramp_scalar(output, start, step, done);
        return;
    }
    let _ = simd;
    gain_ramp_scalar(output, start, step, 0);
}

fn gain_ramp_scalar(output: &mut [f32], start: f32, step: f32, from: usize) {
    for (i, sample) in output.iter_mut().enumerate().skip(from) {
        *sample *= start + step * i as f32;
    }
}

/// [`gain_ramp_scalar`] eight samples at a time, the same bits; returns the samples done.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn gain_ramp_avx2(output: &mut [f32], start: f32, step: f32) -> usize {
    use std::arch::x86_64::*;
    let lanes = _mm256_setr_ps(0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0);
    let (start, step) = (_mm256_set1_ps(start), _mm256_set1_ps(step));
    let (chunks, _) = output.as_chunks_mut::<8>();
    for (i, chunk) in chunks.iter_mut().enumerate() {
        // Indices below 2^24 are exact in f32; mul then add, as the scalar ramp rounds.
        let index = _mm256_add_ps(lanes, _mm256_set1_ps((8 * i) as f32));
        let gain = _mm256_add_ps(start, _mm256_mul_ps(step, index));
        // SAFETY: eight floats in `chunk`; unaligned access.
        unsafe {
            let v = _mm256_loadu_ps(chunk.as_ptr());
            _mm256_storeu_ps(chunk.as_mut_ptr(), _mm256_mul_ps(v, gain));
        }
    }
    chunks.len() * 8
}

/// Checks the shapes [`mac_tiles_avx2`] and [`mac_tiles_scalar`] rely on.
#[allow(clippy::too_many_arguments)]
fn check_tiles(
    inputs: &[FreqTile],
    parts: &[FreqTile],
    slots: usize,
    part_count: usize,
    tiles: usize,
    pairs: &[(usize, usize)],
    sum_re: &[f32],
    sum_im: &[f32],
) {
    assert!(
        inputs.len() >= tiles * slots
            && parts.len() >= tiles * part_count
            && sum_re.len() >= tiles * TILE_BINS
            && sum_im.len() >= tiles * TILE_BINS
            && pairs.iter().all(|&(x, p)| x < slots && p < part_count),
        "convolution tiles out of shape"
    );
}

/// The products' bin 0: the DC (real) and Nyquist (imaginary) parts multiply on their own.
/// Tile 0's slots are the first of each slab, so `x` and `p` index them directly.
fn dc_and_nyquist(
    inputs: &[FreqTile],
    parts: &[FreqTile],
    pairs: &[(usize, usize)],
    fused: bool,
) -> (f32, f32) {
    let (mut dc, mut nyq) = (0.0f32, 0.0f32);
    for &(x, p) in pairs {
        let (x, h) = (&inputs[x], &parts[p]);
        if fused {
            dc = x.re[0].mul_add(h.re[0], dc);
            nyq = x.im[0].mul_add(h.im[0], nyq);
        } else {
            dc += x.re[0] * h.re[0];
            nyq += x.im[0] * h.im[0];
        }
    }
    (dc, nyq)
}

#[allow(clippy::too_many_arguments)]
fn mac_tiles_scalar(
    inputs: &[FreqTile],
    parts: &[FreqTile],
    slots: usize,
    part_count: usize,
    tiles: usize,
    pairs: &[(usize, usize)],
    sum_re: &mut [f32],
    sum_im: &mut [f32],
    add: bool,
) {
    check_tiles(inputs, parts, slots, part_count, tiles, pairs, sum_re, sum_im);
    let (dc, nyq) = dc_and_nyquist(inputs, parts, pairs, false);
    // What the bins held before the tiles add their dropped sums to them.
    let held = if add { (sum_re[0], sum_im[0]) } else { (0.0, 0.0) };
    for t in 0..tiles {
        let xs = &inputs[t * slots..][..slots];
        let hs = &parts[t * part_count..][..part_count];
        let mut acc_re = [0f32; TILE_BINS];
        let mut acc_im = [0f32; TILE_BINS];
        for &(x, p) in pairs {
            let (x, h) = (&xs[x], &hs[p]);
            for i in 0..TILE_BINS {
                acc_re[i] += x.re[i] * h.re[i] - x.im[i] * h.im[i];
                acc_im[i] += x.re[i] * h.im[i] + x.im[i] * h.re[i];
            }
        }
        let sum_re = &mut sum_re[t * TILE_BINS..][..TILE_BINS];
        let sum_im = &mut sum_im[t * TILE_BINS..][..TILE_BINS];
        if add {
            for (sum, acc) in sum_re.iter_mut().zip(acc_re) {
                *sum += acc;
            }
            for (sum, acc) in sum_im.iter_mut().zip(acc_im) {
                *sum += acc;
            }
        } else {
            sum_re.copy_from_slice(&acc_re);
            sum_im.copy_from_slice(&acc_im);
        }
    }
    (sum_re[0], sum_im[0]) = (held.0 + dc, held.1 + nyq);
}

/// For each tile: eight YMM accumulators over the tile's 32 bins, two forward streams of tiles
/// (the delay line from the newest slot, the responses by lag), one store of the sums. With
/// `add` the sums go on top of the ones in `sum_re`/`sum_im`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn mac_tiles_avx2(
    inputs: &[FreqTile],
    parts: &[FreqTile],
    slots: usize,
    part_count: usize,
    tiles: usize,
    pairs: &[(usize, usize)],
    sum_re: &mut [f32],
    sum_im: &mut [f32],
    add: bool,
) {
    use std::arch::x86_64::*;
    check_tiles(inputs, parts, slots, part_count, tiles, pairs, sum_re, sum_im);
    let (dc, nyq) = dc_and_nyquist(inputs, parts, pairs, true);
    // What the bins held before the tiles add their dropped sums to them.
    let held = if add { (sum_re[0], sum_im[0]) } else { (0.0, 0.0) };
    for t in 0..tiles {
        // SAFETY: `check_tiles` bounds every slot and partition index within its tile's slab
        // and the sums to whole tiles; `FreqTile` is 64 B aligned, so every eight-float offset
        // into one is 32 B aligned for the aligned loads.
        unsafe {
            let xs = inputs.as_ptr().add(t * slots);
            let hs = parts.as_ptr().add(t * part_count);
            let mut ar0 = _mm256_setzero_ps();
            let mut ai0 = _mm256_setzero_ps();
            let mut ar1 = _mm256_setzero_ps();
            let mut ai1 = _mm256_setzero_ps();
            let mut ar2 = _mm256_setzero_ps();
            let mut ai2 = _mm256_setzero_ps();
            let mut ar3 = _mm256_setzero_ps();
            let mut ai3 = _mm256_setzero_ps();
            for &(x, p) in pairs {
                let xf = xs.add(x).cast::<f32>();
                let hf = hs.add(p).cast::<f32>();
                macro_rules! tile_cmac {
                    ($ar:ident, $ai:ident, $o:expr) => {{
                        let xr = _mm256_load_ps(xf.add($o));
                        let xi = _mm256_load_ps(xf.add(TILE_BINS + $o));
                        let hr = _mm256_load_ps(hf.add($o));
                        let hi = _mm256_load_ps(hf.add(TILE_BINS + $o));
                        $ar = _mm256_fmadd_ps(xr, hr, $ar);
                        $ar = _mm256_fnmadd_ps(xi, hi, $ar);
                        $ai = _mm256_fmadd_ps(xr, hi, $ai);
                        $ai = _mm256_fmadd_ps(xi, hr, $ai);
                    }};
                }
                tile_cmac!(ar0, ai0, 0);
                tile_cmac!(ar1, ai1, 8);
                tile_cmac!(ar2, ai2, 16);
                tile_cmac!(ar3, ai3, 24);
            }
            let r = sum_re.as_mut_ptr().add(t * TILE_BINS);
            let i = sum_im.as_mut_ptr().add(t * TILE_BINS);
            macro_rules! store_sum {
                ($at:expr, $acc:expr) => {{
                    let value = if add {
                        _mm256_add_ps(_mm256_loadu_ps($at), $acc)
                    } else {
                        $acc
                    };
                    _mm256_storeu_ps($at, value);
                }};
            }
            store_sum!(r, ar0);
            store_sum!(i, ai0);
            store_sum!(r.add(8), ar1);
            store_sum!(i.add(8), ai1);
            store_sum!(r.add(16), ar2);
            store_sum!(i.add(16), ai2);
            store_sum!(r.add(24), ar3);
            store_sum!(i.add(24), ai3);
        }
    }
    (sum_re[0], sum_im[0]) = (held.0 + dc, held.1 + nyq);
}

/// [`Convolver::mac`] for a part of the pairs: the SIMD kernel where there is one, else the
/// scalar one. With `add` the products go on top of the sums already in `sum_re`/`sum_im`.
#[allow(clippy::too_many_arguments)]
fn mac_tiles(
    inputs: &[FreqTile],
    parts: &[FreqTile],
    slots: usize,
    part_count: usize,
    tiles: usize,
    pairs: &[(usize, usize)],
    sum_re: &mut [f32],
    sum_im: &mut [f32],
    simd: bool,
    add: bool,
) {
    #[cfg(target_arch = "x86_64")]
    if simd {
        // SAFETY: `simd` is set only where AVX2 and FMA were detected; the tile slabs and sums
        // are as long as `mac_tiles_avx2` checks.
        unsafe {
            mac_tiles_avx2(
                inputs, parts, slots, part_count, tiles, pairs, sum_re, sum_im, add,
            );
        }
        return;
    }
    let _ = simd;
    mac_tiles_scalar(
        inputs, parts, slots, part_count, tiles, pairs, sum_re, sum_im, add,
    );
}

#[cfg(test)]
pub(super) fn stored(h: &[f32], block: usize) -> Vec<f32> {
    let fft = Fft::new(2 * block);
    let parts = h.len().div_ceil(block);
    let mut padded = vec![0f32; (parts + 1) * block];
    padded[block..block + h.len()].copy_from_slice(h);
    let mut out = Vec::new();
    for p in 0..parts {
        let mut re = padded[p * block..(p + 2) * block].to_vec();
        let mut im = vec![0f32; 2 * block];
        fft.run(&mut re, &mut im, false);
        for k in 0..block {
            out.push(re[k]);
            out.push(if k == 0 { 0.0 } else { im[k] });
        }
    }
    let mut end = vec![0f32; 2 * block];
    end[0] = f32::from_bits(END);
    end[1] = f32::from_bits(((parts as u32) << 16) | 0x20);
    out.extend(end);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift64: the same noise every run, without a dependency.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
        }
    }

    /// A decaying noise response of `parts` partitions, with its last `silent` partitions zero
    /// and its last `cut` samples left out, so that the last partition is not whole.
    fn response(parts: usize, block: usize, silent: usize, cut: usize, seed: u64) -> Vec<f32> {
        let mut noise = Noise(seed);
        let len = parts * block - cut;
        let mut h: Vec<f32> = (0..len)
            .map(|i| 0.3 * (-5.0 * i as f32 / len as f32).exp() * noise.next())
            .collect();
        let quiet = len.saturating_sub(silent * block);
        h[quiet..].fill(0.0);
        h
    }

    /// `blocks` blocks of noise, with the blocks `quiet` lists, `(from, to)`, left silent.
    fn input(blocks: usize, block: usize, quiet: &[(usize, usize)], seed: u64) -> Vec<f32> {
        let mut noise = Noise(seed);
        let mut x: Vec<f32> = (0..blocks * block).map(|_| 0.5 * noise.next()).collect();
        for &(from, to) in quiet {
            x[from * block..to * block].fill(0.0);
        }
        x
    }

    /// Convolves `input` with `response` on the eco path or on the default one. Block `b` asks
    /// for its output when `listen[b]` is true, or always when `listen` is empty, and takes its
    /// gains from `gains` in turn. A block that does not ask for output is left at zero.
    fn convolve(
        response: &[f32],
        block: usize,
        eco: bool,
        input: &[f32],
        listen: &[bool],
        gains: &[[f32; 2]],
    ) -> Vec<f32> {
        let mut conv = Convolver::with_eco(response, block, eco);
        let mut out = vec![0f32; input.len()];
        for (b, chunk) in input.chunks(block).enumerate() {
            conv.input_scratch_mut().copy_from_slice(chunk);
            let gains = gains[b % gains.len()];
            if listen.get(b).copied().unwrap_or(true) {
                conv.process_scratch(Some(&mut out[b * block..(b + 1) * block]), gains);
            } else {
                conv.process_scratch(None, gains);
            }
        }
        out
    }

    /// Like [`convolve`], with each response taking over at its block: a change of response
    /// starts a convolver anew.
    fn convolve_changing(
        block: usize,
        eco: bool,
        input: &[f32],
        responses: &[(usize, &[f32])],
    ) -> Vec<f32> {
        let mut out = vec![0f32; input.len()];
        for (w, &(from, response)) in responses.iter().enumerate() {
            let to = responses.get(w + 1).map_or(input.len() / block, |&(from, _)| from);
            let mut conv = Convolver::with_eco(response, block, eco);
            for (b, chunk) in input[from * block..to * block].chunks(block).enumerate() {
                conv.input_scratch_mut().copy_from_slice(chunk);
                let at = (from + b) * block;
                conv.process_scratch(Some(&mut out[at..at + block]), [1.0, 1.0]);
            }
        }
        out
    }

    /// The convolution of `x` with `h`, sample by sample.
    fn direct(h: &[f32], x: &[f32]) -> Vec<f32> {
        let mut y = vec![0f32; x.len()];
        for (n, out) in y.iter_mut().enumerate() {
            let mut acc = 0f32;
            for (k, &tap) in h.iter().enumerate().take(n + 1) {
                acc += x[n - k] * tap;
            }
            *out = acc;
        }
        y
    }

    /// The largest difference between `got` and `want`, in dB under the peak of `want`.
    fn error_db(got: &[f32], want: &[f32]) -> f32 {
        assert_eq!(got.len(), want.len());
        let peak = want.iter().fold(0f32, |m, s| m.max(s.abs()));
        let error = got
            .iter()
            .zip(want)
            .fold(0f32, |m, (g, w)| m.max((g - w).abs()));
        assert!(peak > 0.0, "the reference is silent");
        20.0 * (error / peak).log10()
    }

    /// Fails unless `got` is `want` to within -90 dB of the peak of `want`.
    fn assert_within_90_db(what: &str, got: &[f32], want: &[f32]) {
        let db = error_db(got, want);
        println!("{what}: {db:.1} dB under the reference's peak");
        assert!(db <= -90.0, "{what}: {db:.1} dB, over -90 dB");
    }

    #[test]
    fn eco_is_asked_for_by_one_only() {
        assert!(eco_requested(Some("1")));
        for value in [None, Some(""), Some("0"), Some("2"), Some("true"), Some(" 1"), Some("1 ")] {
            assert!(!eco_requested(value), "{value:?}");
        }
    }

    #[test]
    fn new_reads_the_variable() {
        let block = 64;
        let h = response(40, block, 0, 0, 91);
        let conv = Convolver::new(&h, block, Fft::new(2 * block));
        let wanted = eco_requested(std::env::var("PENGVIN_ECO").ok().as_deref());
        println!("PENGVIN_ECO={:?}: long level {}", std::env::var("PENGVIN_ECO"), if wanted { "on" } else { "off" });
        assert_eq!(conv.long.is_some(), wanted);
    }

    #[test]
    fn eco_path_needs_a_response_longer_than_the_short_level() {
        let block = 64;
        let short = response(ECO_SHORT_PARTS, block, 0, 0, 1);
        assert!(Convolver::with_eco(&short, block, true).long.is_none());

        let long = response(ECO_SHORT_PARTS + 1, block, 0, 0, 2);
        let conv = Convolver::with_eco(&long, block, true);
        assert!(conv.long.is_some());
        assert_eq!(conv.short_parts, ECO_SHORT_PARTS);
        assert_eq!(conv.partitions(), ECO_SHORT_PARTS + 1);

        // Off, nothing is split: the short level takes every partition, as before.
        let off = Convolver::with_eco(&long, block, false);
        assert!(off.long.is_none());
        assert_eq!(off.short_parts, ECO_SHORT_PARTS + 1);
        assert_eq!(off.partitions(), ECO_SHORT_PARTS + 1);
    }

    #[test]
    fn eco_share_gives_every_pair_to_one_block() {
        for pairs in [0usize, 1, 7, 8, 9, 97, 98, 99, 200] {
            let mut seen = vec![0u8; pairs];
            let mut next = 0;
            for phase in 0..ECO_LONG_BLOCKS {
                let share = eco_share(pairs, phase);
                assert_eq!(share.start, next);
                for pair in share.clone() {
                    seen[pair] += 1;
                }
                next = share.end;
            }
            assert_eq!(next, pairs);
            assert!(seen.iter().all(|&count| count == 1), "{pairs} pairs");
        }
        let shares: Vec<usize> = (0..ECO_LONG_BLOCKS).map(|phase| eco_share(98, phase).len()).collect();
        assert_eq!(shares, [10, 13, 13, 13, 13, 13, 13, 10]);
    }

    #[test]
    fn eco_matches_default_on_noise() {
        for &(block, parts) in &[(32usize, 40usize), (64, 100), (128, 37)] {
            let h = response(parts, block, 0, 0, 0x1234_5678);
            let x = input(parts + 40, block, &[], 0x9E37_79B9_7F4A_7C15);
            let want = convolve(&h, block, false, &x, &[], &[[1.0, 1.0]]);
            let got = convolve(&h, block, true, &x, &[], &[[1.0, 1.0]]);
            assert_within_90_db("noise", &got, &want);
        }
    }

    #[test]
    fn eco_matches_default_with_gain_ramps() {
        let block = 64;
        let h = response(60, block, 0, 0, 7);
        let x = input(120, block, &[], 11);
        let gains = [[0.0, 1.0], [1.0, 1.0], [0.8, 0.2], [0.5, 0.5], [1.0, 0.0]];
        let want = convolve(&h, block, false, &x, &[], &gains);
        let got = convolve(&h, block, true, &x, &[], &gains);
        assert_within_90_db("ramps", &got, &want);
    }

    #[test]
    fn eco_matches_default_when_response_changes() {
        let block = 64;
        let first = response(80, block, 0, 0, 21);
        // short enough for the eco path to convolve it whole on the short level
        let second = response(12, block, 0, 0, 22);
        // silent tail, last partition cut short
        let third = response(45, block, 3, 17, 23);
        let x = input(200, block, &[], 31);
        let responses = [(0usize, &first[..]), (60, &second[..]), (120, &third[..])];
        let want = convolve_changing(block, false, &x, &responses);
        let got = convolve_changing(block, true, &x, &responses);
        assert_within_90_db("changing response", &got, &want);
    }

    #[test]
    fn eco_matches_default_with_silence() {
        let block = 64;
        let h = response(70, block, 0, 0, 41);
        // Silence at the start, over whole long frames, inside one, and from the middle to the
        // end.
        let x = input(260, block, &[(0, 12), (40, 56), (88, 96), (100, 104), (150, 260)], 43);
        let want = convolve(&h, block, false, &x, &[], &[[1.0, 1.0]]);
        let got = convolve(&h, block, true, &x, &[], &[[1.0, 1.0]]);
        assert_within_90_db("silence", &got, &want);
        // Before any sound and after the tail there is nothing: zero itself, not just close.
        assert!(got[..10 * block].iter().all(|&s| s == 0.0));
        assert!(got[250 * block..].iter().all(|&s| s == 0.0));
        assert!(want[250 * block..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn eco_matches_default_at_both_ends() {
        let block = 64;
        // A response that ends in silent partitions and a last one that is not whole.
        let h = response(53, block, 2, 100, 51);
        // Sound for 24 blocks, then silence for the whole tail.
        let x = input(94, block, &[(24, 94)], 53);
        let want = convolve(&h, block, false, &x, &[], &[[1.0, 1.0]]);
        let got = convolve(&h, block, true, &x, &[], &[[1.0, 1.0]]);
        assert_within_90_db("ends", &got, &want);
        assert_within_90_db("first block", &got[..block], &want[..block]);
        assert!(got[90 * block..].iter().all(|&s| s == 0.0));
        assert!(want[90 * block..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn eco_matches_default_when_output_is_not_asked() {
        let block = 64;
        let h = response(50, block, 0, 0, 61);
        let x = input(150, block, &[], 63);
        // Blocks that only update the delay line: at the start, over two long frames, over one
        // frame boundary and at the very end.
        let mut listen = vec![true; 150];
        listen[..5].fill(false);
        listen[40..52].fill(false);
        listen[96..104].fill(false);
        listen[149] = false;
        let want = convolve(&h, block, false, &x, &listen, &[[1.0, 1.0]]);
        let got = convolve(&h, block, true, &x, &listen, &[[1.0, 1.0]]);
        assert_within_90_db("output not asked", &got, &want);
        assert!(got[149 * block..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn eco_matches_default_on_non_finite_input() {
        let block = 64;
        let h = response(40, block, 0, 0, 71);
        let mut x = input(80, block, &[], 73);
        x[100] = f32::NAN;
        x[9 * block + 5] = f32::INFINITY;
        x[17 * block + 2] = f32::NEG_INFINITY;
        let want = convolve(&h, block, false, &x, &[], &[[1.0, 1.0]]);
        let got = convolve(&h, block, true, &x, &[], &[[1.0, 1.0]]);
        assert!(got.iter().all(|s| s.is_finite()));
        assert_within_90_db("non-finite input", &got, &want);
    }

    #[test]
    fn both_paths_are_the_direct_convolution() {
        let block = 32;
        let h = response(40, block, 2, 5, 81);
        let x = input(90, block, &[(20, 28)], 83);
        let direct = direct(&h, &x);
        for eco in [false, true] {
            let got = convolve(&h, block, eco, &x, &[], &[[1.0, 1.0]]);
            let what = if eco { "direct, eco" } else { "direct, default" };
            assert_within_90_db(what, &got, &direct);
        }
    }
}
