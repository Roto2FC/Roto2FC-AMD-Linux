//! Two independent four-component reductions in the simulation. Keep the order
//! (x+y)+(z+w), including the order of the operands for NaN propagation.
//! Only enabled explicitly. Code pages never change after title startup.
use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};
use pengvin_loader::near::{emit_near_with_data, jump};
use std::sync::atomic::{AtomicUsize, Ordering};

const SITES: &[(usize, u8, u8)] = &[
    (0x50a8f6a, 5, 6),
    (0x4fee5c2, 0, 2),
    (0x50318eb, 0, 1),
    (0x516259c, 0, 1),
    (0x543e5c8, 4, 5),
    (0x155e05d, 0, 1),
    (0x546d1f7, 2, 0),
    (0x506a6f1, 1, 0),
    (0xf74bfa, 5, 0),
    (0x501b239, 3, 2),
    (0x5145b2e, 1, 2),
    (0x4decd54, 4, 6),
];

fn reductions(a: u8, b: u8, paired: bool) -> [u8; 16] {
    assert!(a < 8 && b < 8 && a != b);
    let hadd = |x: u8, y: u8| [0xc5, 0xfb ^ (x << 3), 0x7c, 0xc0 | (x << 3) | y];
    let ops = if paired {
        // [ax+ay,az+aw,bx+by,bz+bw] -> [A,B,A,B]. Duplicate odd, then even.
        [
            hadd(a, b),
            hadd(a, a),
            [0xc5, 0xfa, 0x16, 0xc0 | (b << 3) | a],
            [0xc5, 0xfa, 0x12, 0xc0 | (a << 3) | a],
        ]
    } else {
        [hadd(a, a), hadd(b, b), hadd(a, a), hadd(b, b)]
    };
    ops.as_flattened().try_into().unwrap()
}

fn relative(code: &mut Vec<u8>, base: usize, target: usize) -> Option<()> {
    let displacement = i32::try_from(target as i64 - (base + code.len() + 4) as i64).ok()?;
    code.extend(displacement.to_le_bytes());
    Some(())
}

// Check stub runs both on private stack copies. Win64 has no red zone.
// The title receives the original outputs. All GPRs and flags are restored.
fn compare(code: &mut Vec<u8>, base: usize, data: usize, a: u8, b: u8) -> Option<()> {
    code.extend([0x9c, 0x50, 0x52, 0x48, 0x83, 0xec, 0x40]); // flags, rax, rdx, 64 bytes
    let pair = |code: &mut Vec<u8>, op: u8, offset: u8| {
        for (reg, disp) in [(a, offset), (b, offset + 16)] {
            code.extend([0xc5, 0xf8, op, 0x44 | (reg << 3), 0x24, disp]); // vmovups
        }
    };
    pair(code, 0x11, 0);
    code.extend(reductions(a, b, true));
    pair(code, 0x11, 32);
    pair(code, 0x10, 0);
    code.extend(reductions(a, b, false));
    pair(code, 0x11, 0);
    code.extend([0x31, 0xd2]); // xor edx,edx
    for i in [0, 8, 16, 24] {
        code.extend([
            0x48,
            0x8b,
            0x44,
            0x24,
            i,
            0x48,
            0x33,
            0x44,
            0x24,
            i + 32,
            0x48,
            0x09,
            0xc2,
        ]);
    }
    code.extend([0x74, 8, 0xf0, 0x48, 0xff, 0x05]); // jz +8, lock incq [failures]
    relative(code, base, data + 16)?;
    code.extend([0xf0, 0x48, 0xff, 0x05]);
    relative(code, base, data + 8)?;
    code.extend([0x48, 0x83, 0xc4, 0x40, 0x5a, 0x58, 0x9d]);
    Some(())
}

struct Switch {
    data: usize,
    code: usize,
}
impl Switch {
    fn slot(&self, i: usize) -> &AtomicUsize {
        // SAFETY: emit_near_with_data retains the aligned writable page.
        unsafe { &*((self.data + i * 8) as *const AtomicUsize) }
    }
    fn select(&self, enabled: bool) {
        self.slot(0)
            .store(self.code + if enabled { 32 } else { 6 }, Ordering::Release);
    }
}

fn place(base: usize, size: usize, at: usize, a: u8, b: u8, check: bool) -> Option<Switch> {
    let site = Site {
        at,
        what: "paired vector sums",
        bytes: Box::leak(Box::new(reductions(a, b, false))),
    };
    // SAFETY: title is mapped and stopped during installation.
    if unsafe { matches(base, size, &site) } != Patched::Done {
        return None;
    }
    let ip = base + at;
    let (code, data) = emit_near_with_data(site.what, ip, ip..ip + 16, |start, data| {
        let mut bytes = vec![0xff, 0x25]; // jmp [rip + slot]
        relative(&mut bytes, start, data)?;
        if check {
            compare(&mut bytes, start, data, a, b)?;
            bytes.extend(jump(start + bytes.len(), ip + 16)?);
        } else {
            for paired in [false, true] {
                if paired {
                    bytes.resize(32, 0x90);
                }
                bytes.extend(reductions(a, b, paired));
                bytes.extend(jump(start + bytes.len(), ip + 16)?);
            }
        }
        Some(bytes)
    })?;
    let switch = Switch { code, data };
    switch.select(false);
    let entry = jump(ip, code)?;
    // SAFETY: exact bytes rechecked by write, before any worker runs.
    (unsafe { write(base, size, &site, &entry) } == Patched::Done).then_some(switch)
}

pub fn install(base: usize, size: usize) {
    let check = match std::env::var("PENGVIN_SUMAS").as_deref() {
        Ok("check") => true,
        Ok("live") => false,
        _ => return,
    };
    if !is_x86_feature_detected!("avx2") {
        return;
    }
    let slots: Vec<_> = SITES
        .iter()
        .filter_map(|&(at, a, b)| place(base, size, at, a, b, check))
        .collect();
    tracing::info!(sites = slots.len(), check, "paired vector sums");
    if slots.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("sumas".into())
        .spawn(move || {
            let mut active = false;
            loop {
                if check {
                    let totals: Vec<_> = slots
                        .iter()
                        .map(|s| s.slot(1).load(Ordering::Acquire))
                        .collect();
                    let errors: usize = slots
                        .iter()
                        .map(|s| s.slot(2).load(Ordering::Acquire))
                        .sum();
                    tracing::info!(?totals, errors, "paired vector sums checked");
                } else if let Ok(value) = std::fs::read_to_string(std::env::var("PENGVIN_SWITCH_FILE").unwrap_or_default()) {
                    let next = value.trim() == "1";
                    if active != next {
                        for s in &slots {
                            s.select(next);
                        }
                        active = next;
                        tracing::info!(active, "paired vector sums switched");
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(if check {
                    1000
                } else {
                    25
                }));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_linux::mem;

    #[test]
    fn exact_machine_code_on_private_vectors() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        for &(_, a, b) in SITES {
            for check in [true, false] {
                // A standalone SysV function taking one mutable array in RDI.
                let anchor = reductions as *const () as usize;
                let image = mem::near(anchor..anchor + 1, 4096).unwrap();
                let mut code = Vec::new();
                let transfer = |code: &mut Vec<u8>, op: u8| {
                    for (r, offset) in [(a, 0), (b, 16)] {
                        code.extend([0xc5, 0xf8, op, 0x47 | (r << 3), offset]);
                    }
                };
                transfer(&mut code, 0x10);
                let at = code.len();
                code.extend(reductions(a, b, false));
                transfer(&mut code, 0x11);
                code.push(0xc3);
                // SAFETY: private writable page, then sealed before execution.
                unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), image.as_ptr(), code.len()) };
                mem::seal(image, 4096).unwrap();
                let base = image.as_ptr() as usize;
                let slots = place(base, code.len(), at, a, b, check).unwrap();
                // SAFETY: only volatile XMM registers, inputs and outputs within the array.
                let run =
                    unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut u32)>(base) };
                let mut state = 123u32;
                for i in 0..8192 {
                    let mut input = std::array::from_fn::<_, 8, _>(|_| {
                        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                        state
                    });
                    if i == 0 {
                        input = [
                            0, 0x80000000, 1, 0x80000001, 0x7fc00001, 0x7fc00002, 0xff800000,
                            0x7f800000,
                        ];
                    }
                    let mut old = input;
                    // SAFETY: private test vectors, no worker can see them.
                    unsafe { run(old.as_mut_ptr()) };
                    if !check {
                        slots.select(true);
                        unsafe { run(input.as_mut_ptr()) };
                        slots.select(false);
                        assert_eq!(input, old);
                    }
                }
                if check {
                    assert_eq!(slots.slot(1).load(Ordering::Acquire), 8192);
                    assert_eq!(slots.slot(2).load(Ordering::Acquire), 0);
                }
                mem::unmap_near(image);
                mem::unmap_near(std::ptr::NonNull::new(slots.code as *mut u8).unwrap());
            }
        }
    }
}
