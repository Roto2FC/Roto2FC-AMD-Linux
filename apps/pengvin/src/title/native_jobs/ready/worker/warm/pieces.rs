//! Report work already selected by the title. Keys are live registers only.
use pengvin_loader::{near, prologue::Prologue, replace::patch_group};

struct Site {
    kind: u32,
    at: usize,
    register: u8,
    bytes: &'static [u8],
}

const fn site(kind: u32, at: usize, register: u8, bytes: &'static [u8]) -> Site {
    Site {
        kind,
        at,
        register,
        bytes,
    }
}

const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R12: u8 = 12;
const R14: u8 = 14;
const R15: u8 = 15;

#[rustfmt::skip]
const SITES: &[Site] = &[
    site(0x3d9_72b0, 0x267_78d7, RCX, &[0x48, 0x8b, 0x01, 0x41, 0x89, 0xf0]),
    site(0x3d9_72b0, 0x4ee_aa18, RCX, &[0x48, 0x01, 0xd8, 0x41, 0x89, 0xf8]),
    site(0x395_d4f0, 0x395_d58e, RSI, &[0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xf1]),
    site(0x2db_5b40, 0x2db_5b50, RSI, &[0x8b, 0x88, 0x9c, 0x00, 0x00, 0x00]),
    site(0x2db_5b40, 0x257_0ba0, RCX, &[0xf6, 0x81, 0xc9, 0x00, 0x00, 0x00, 0x20]),
    site(0x4fb_ab00, 0x4fb_ab17, RCX, &[0x48, 0x8b, 0x81, 0x90, 0x00, 0x00, 0x00]),
    site(0x4fb_ab00, 0x11_102f, R15, &[0x41, 0x0f, 0xb7, 0x7f, 0x08]),
    site(0x257_06f0, 0x257_0767, RBX, &[0x8a, 0x93, 0xc8, 0x00, 0x00, 0x00]),
    site(0x9d_93f0, 0x9d_9439, R8, &[0x4c, 0x89, 0xf1, 0x48, 0x89, 0xf2]),
    site(0x9d_93f0, 0x258_b203, RAX, &[0x44, 0x0f, 0xb7, 0x6d, 0x1a]),
    site(0x48b_4600, 0x48b_4610, RBX, &[0x80, 0xbb, 0xbc, 0x00, 0x00, 0x00, 0x00]),
    site(0x23e_00f0, 0x23e_0104, RDX, &[0x44, 0x0f, 0xb7, 0x41, 0x28]),
    site(0x23e_00f0, 0x4f2_d240, RDX, &[0x4c, 0x8b, 0x82, 0x08, 0x07, 0x00, 0x00]),
    site(0x31b_7fa0, 0x4ee_bd30, RCX, &[0x80, 0xa1, 0xcb, 0x00, 0x00, 0x00, 0xf7]),
    site(0x48b_3640, 0x48b_36ee, R8, &[0x48, 0x83, 0xec, 0x30, 0x4c, 0x89, 0xf1]),
    site(0x392_1d50, 0x4f5_4d2f, RAX, &[0x4d, 0x8d, 0x48, 0x28, 0x49, 0x81, 0xc0, 0xf0, 0x8a, 0x00, 0x00]),
    site(0x392_1d50, 0xc_015b, R12, &[0x41, 0x8b, 0xbc, 0x24, 0x30, 0x01, 0x00, 0x00]),
    site(0x3e6_c040, 0x3e6_c3f1, R14, &[0x48, 0x8b, 0x05, 0x80, 0xea, 0xb3, 0x05]),
    site(0x3e6_c040, 0x3e6_c459, R15, &[0x66, 0x44, 0x89, 0x7c, 0x24, 0x2e]),
    site(0x3e6_c040, 0x3e6_c4d5, RAX, &[0x66, 0x89, 0x44, 0x24, 0x2e]),
    site(0x3e6_c040, 0x3e6_c539, RDX, &[0x48, 0x8b, 0x48, 0x28, 0x8b, 0x0c, 0x91]),
    site(0x401_8a50, 0x401_8ace, RCX, &[0x8b, 0x14, 0x8a, 0xc4, 0xe2, 0x68, 0xf2, 0x50, 0x30]),
    site(0x401_8a50, 0x401_8b1f, RAX, &[0x66, 0x89, 0x44, 0x24, 0x22]),
    site(0x3d7_72c0, 0x4f6_037c, RAX, &[0xc7, 0x84, 0x24, 0x30, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
    site(0x502_b700, 0x502_b729, RAX, &[0x8b, 0x88, 0x9c, 0x00, 0x00, 0x00]),
    site(0x395_08c0, 0x4ee_4d8a, RDX, &[0x0f, 0xb7, 0xca, 0x41, 0x89, 0xd0]),
    site(0x48b_0590, 0x48b_05ba, RDX, &[0x4c, 0x8b, 0x41, 0x30, 0x48, 0x8d, 0x7c, 0x24, 0x50]),
    site(0x3d7_5390, 0x4f1_b59a, RDI, &[0x8b, 0x8f, 0x9c, 0x00, 0x00, 0x00]),
    site(0x48b_4960, 0x48b_4975, RSI, &[0x40, 0x8a, 0xae, 0xbc, 0x00, 0x00, 0x00]),
    site(0x3fb_2750, 0x2bd_b9eb, R14, &[0x41, 0x8a, 0xae, 0xf4, 0x00, 0x00, 0x00]),
    site(0x48a_e510, 0x48a_e56a, R12, &[0x48, 0x8b, 0x69, 0x38, 0x40, 0x8a, 0x71, 0x60]),
    site(0x22b_2810, 0x22b_2814, RAX, &[0x48, 0x8d, 0x48, 0x0f, 0x48, 0x83, 0xe1, 0xf0]),
    site(0x50f_85a0, 0x50f_85a8, RCX, &[0x48, 0x8d, 0x15, 0x41, 0x00, 0x00, 0x00]),
    site(0x273_4c40, 0x273_4c58, RSI, &[0x48, 0x8d, 0x7c, 0x24, 0x20]),
    site(0x4f2_3980, 0x4f2_3b40, RAX, &[0x48, 0x8b, 0x15, 0x91, 0x6d, 0xd1, 0x04]),
    site(0x35d_2a80, 0x35d_2c9a, R12, &[0x44, 0x89, 0xe1, 0x48, 0x8b, 0x35, 0x34, 0x8b, 0x76, 0x05]),
    site(0x3d7_6980, 0x52e_519d, RAX, &[0xc7, 0x84, 0x24, 0x20, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
    site(0x4e_12f0, 0x4f6_5ffc, RCX, &[0x8b, 0xa9, 0x9c, 0x00, 0x00, 0x00]),
    site(0x48a_db00, 0x48a_db18, RSI, &[0x48, 0x8b, 0x79, 0x30, 0x48, 0x8b, 0x59, 0x38]),
    site(0x3fd_7840, 0x3fd_78ba, RDX, &[0x48, 0x8b, 0x48, 0x28, 0x8b, 0x0c, 0x91]),
    site(0x3fd_7840, 0x3fd_7906, RAX, &[0x66, 0x89, 0x44, 0x24, 0x22]),
    site(0x2e1_fcd0, 0x30f_873c, RSI, &[0x80, 0xbe, 0xee, 0x00, 0x00, 0x00, 0x00]),
    site(0x51d_cc20, 0x51d_cc54, RSI, &[0x48, 0x8b, 0x04, 0xc2, 0x80, 0xb8, 0x08, 0x00, 0x00, 0x00, 0x00]),
    site(0x51f_6e60, 0x51f_6e79, RSI, &[0x48, 0x8b, 0x38, 0x66, 0xff, 0x87, 0xa4, 0x13, 0x00, 0x00]),
    site(0x3d8_d390, 0x3d8_d40a, RDX, &[0x48, 0x8b, 0x48, 0x28, 0x8b, 0x0c, 0x91]),
    site(0x3d8_d390, 0x3d8_d456, RAX, &[0x66, 0x89, 0x44, 0x24, 0x22]),
    site(0x4ec_8bd0, 0x4ec_8bf9, RAX, &[0x8b, 0x88, 0x9c, 0x00, 0x00, 0x00]),
    site(0x3d7_7230, 0x3d7_7239, RDI, &[0x48, 0x8d, 0x74, 0x24, 0x28]),
    site(0x392_9550, 0x392_95ca, RDX, &[0x48, 0x8b, 0x48, 0x28, 0x8b, 0x0c, 0x91]),
    site(0x392_9550, 0x392_9616, RAX, &[0x66, 0x89, 0x44, 0x24, 0x22]),
    site(0x119_5980, 0x119_5bef, RAX, &[0x4e, 0x8d, 0x2c, 0xef, 0x41, 0x0f, 0xb6, 0x55, 0x26]),
];

type Callback = extern "win64" fn(u32, u64);

// The title uses AVX. Even the upper halves of nonvolatile XMM registers
// can be cleared by a vzeroupper in the callback.
fn vectors(code: &mut Vec<u8>, opcode: u8) {
    for reg in 0..16u8 {
        // vmovdqu [rsp + 32 + reg * 32], ymmN or its inverse
        code.extend([
            0xc5,
            if reg < 8 { 0xfe } else { 0x7e },
            opcode,
            0x84 | (reg & 7) << 3,
            0x24,
        ]);
        code.extend((32 + u32::from(reg) * 32).to_le_bytes());
    }
}

// Private calling convention: rax = key, rdx = kind << 32. Carry means
// "possibly listed". Only rax, rcx, rdx and flags may change, even with LTO.
#[unsafe(naked)]
unsafe extern "C" fn probe() {
    std::arch::naked_asm!(
        "lea rcx, [rip + {lists}]", // Published::marks, always live
        "xor rax, rdx",
        "mov rdx, rax", "shr rdx, 30", "xor rax, rdx",
        "movabs rdx, 0xbf58476d1ce4e5b9", "imul rax, rdx",
        "mov rdx, rax", "shr rdx, 27", "xor rax, rdx",
        "movabs rdx, 0x94d049bb133111eb", "imul rax, rdx",
        "mov rdx, rax", "shr rdx, 31", "xor eax, edx",
        "or eax, 0x80000000",
        "imul eax, eax, 0x9e3779b1", "shr eax, 12",
        "bt [rcx], rax",
        "ret",
        lists = sym super::learn::LISTS,
    )
}

fn report(
    site: &Site,
    callback: Callback,
    mode: &'static std::sync::atomic::AtomicU64,
    moved: impl FnOnce(&mut Vec<u8>) -> Option<()>,
) -> Option<Vec<u8>> {
    let mut code = Vec::with_capacity(512);
    code.extend([0x51, 0x48, 0xb9]); // push rcx; movabs rcx, &mode
    code.extend((mode.as_ptr() as usize).to_le_bytes());
    code.extend([0x48, 0x8b, 0x09, 0xe3, 0]); // mov rcx,[rcx]; jrcxz restore
    let off = code.len();
    code.extend([0x9c, 0x50, 0x52]); // flags, rax, rdx
    code.extend([0xf6, 0xc1, super::LEARN as u8, 0x75, 0]); // learning always needs Rust
    let learn = code.len();
    if site.register == RCX {
        code.extend([0x48, 0x8b, 0x44, 0x24, 24]); // original rcx
    } else {
        code.extend([
            0x48 | (site.register >> 3),
            0x8b,
            0xc0 | (site.register & 7),
        ]);
    }
    code.extend([0x48, 0xba]);
    code.extend((u64::from(site.kind) << 32).to_le_bytes());
    code.extend([0x48, 0xb9]);
    code.extend((probe as *const () as usize).to_le_bytes());
    code.extend([0xff, 0xd1, 0x72, 0]); // call rcx; jc slow
    let hit = code.len();
    code.extend([0x5a, 0x58, 0x9d]);
    let restore = code.len();
    code[off - 1] = i8::try_from(restore - off).ok()? as u8;
    code.push(0x59); // pop rcx, then fall through to the displaced instructions
    moved(&mut code)?;
    let slow = code.len();
    code[learn - 1] = i8::try_from(slow - learn).ok()? as u8;
    code[hit - 1] = i8::try_from(slow - hit).ok()? as u8;
    // The probe may have overwritten the key. Read saved inputs before pushing r8..r11.
    match site.register {
        RDX => code.extend([0x48, 0x8b, 0x14, 0x24]),
        RAX => code.extend([0x48, 0x8b, 0x54, 0x24, 8]),
        RCX => code.extend([0x48, 0x8b, 0x54, 0x24, 24]),
        reg => code.extend([0x48 | (reg >> 3), 0x8b, 0xd0 | (reg & 7)]),
    }
    code.extend([0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]); // r8..r11
    code.extend([0x55, 0x48, 0x89, 0xe5]); // push rbp; mov rbp,rsp
    code.extend([0x48, 0x83, 0xe4, 0xf0]); // align down
    code.extend([0x48, 0x81, 0xec, 0x20, 0x02, 0, 0]); // shadow space and sixteen vectors
    vectors(&mut code, 0x7f);
    code.push(0xb9);
    code.extend(site.kind.to_le_bytes());
    code.extend([0x48, 0xb8]);
    code.extend((callback as usize).to_le_bytes());
    code.extend([0xfc, 0xff, 0xd0]); // cld; call rax
    vectors(&mut code, 0x6f);
    code.extend([
        0x48, 0x89, 0xec, 0x5d, // mov rsp,rbp; pop rbp
        0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x58, 0x9d,
    ]);
    code.extend(near::jump(code.len(), restore)?);
    Some(code)
}

fn place(
    base: usize,
    site: &Site,
    callback: Callback,
    mode: &'static std::sync::atomic::AtomicU64,
) -> Result<(), String> {
    let at = base + site.at;
    let back = at + site.bytes.len();
    if unsafe { std::slice::from_raw_parts(at as *const u8, site.bytes.len()) } != site.bytes {
        return Err("unexpected bytes".into());
    }
    let moved = Prologue::decode(at, site.bytes).ok_or("cannot relocate instructions")?;
    let jump = near::emit_near_stub_reaching("title piece", at, moved.reach.clone(), |stub| {
        report(site, callback, mode, |code| {
            moved.emit(stub, code)?;
            code.extend(near::jump(stub + code.len(), back)?);
            Some(())
        })
    })
    .ok_or("cannot place stub")?;
    let mut patch = vec![0x90; site.bytes.len()];
    patch[..5].copy_from_slice(&jump);
    unsafe { patch_group("title piece", [(at, &patch[..])]) }.map_err(|error| error.to_string())
}

pub(super) fn install(base: usize) {
    for site in SITES {
        if let Err(error) = place(base, site, super::piece, &super::PIECE_MODE) {
            tracing::warn!(rva = format_args!("{:x}", site.at), %error, "skipping title piece");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::arch::asm;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[test]
    fn sites_match_image() {
        let path = "/mnt/windows/Games/Grand Theft Auto VI/game/game_scarlett_master.exe";
        let bytes = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            result => result.unwrap(),
        };
        let image = pengvin_pe::ImageInfo::parse(&bytes).unwrap();
        for site in SITES {
            let at = image.rva_to_file_offset(site.at as u32).unwrap() as usize;
            assert_eq!(
                &bytes[at..at + site.bytes.len()],
                site.bytes,
                "{:x}",
                site.at
            );
            assert!(site.bytes.len() >= 5 && Prologue::decode(site.at, site.bytes).is_some());
        }
    }

    static SEEN: AtomicU64 = AtomicU64::new(0);

    extern "win64" fn clobber(kind: u32, key: u64) {
        SEEN.store((u64::from(kind) << 32) ^ key, Relaxed);
        unsafe {
            asm!(
                "xor eax,eax",
                "xor ecx,ecx",
                "xor edx,edx",
                "xor r8d,r8d",
                "xor r9d,r9d",
                "xor r10d,r10d",
                "xor r11d,r11d",
                "vzeroall",
                clobber_abi("C")
            );
        }
    }

    // Run alone: publishes a private list and changes the live mode.
    #[test]
    #[ignore]
    fn empty_list_cost() {
        use super::super::{DATA, KIND, LEARN, PIECE_MODE, learn, piece, piece_id, set_mode};
        let fake = site(37, 0, RCX, &[0x90; 5]);
        KIND.set((37, 37));
        learn::LISTS.publish(learn::Lists::new());
        unsafe {
            let page = libc::mmap(
                std::ptr::null_mut(),
                4096,
                3,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(page, libc::MAP_FAILED);
            let start = page.cast::<u8>();
            start.write_bytes(0x90, 5);
            start.add(5).write(0xc3);
            assert_eq!(libc::mprotect(page, 4096, 5), 0);
            let call: extern "win64" fn(u64) = std::mem::transmute(start);
            let mut attr = [0u64; 16];
            let pmu = std::fs::read_to_string("/sys/devices/cpu_atom/type").unwrap();
            attr[0] = (128 << 32) | pmu.trim().parse::<u64>().unwrap();
            attr[1] = 0x3c; // cpu_atom/cpu-cycles/
            attr[5] = 1 << 5 | 1 << 6;
            let fd =
                libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 8u64) as i32;
            let clock = || {
                let mut count = 0u64;
                if fd >= 0 {
                    assert_eq!(libc::read(fd, (&raw mut count).cast(), 8), 8);
                }
                std::arch::x86_64::_mm_lfence();
                (count, std::arch::x86_64::_rdtsc())
            };
            let measure = || {
                let mut cycles = [0; 11];
                let mut ticks = [0; 11];
                for i in 0..cycles.len() {
                    let begin = clock();
                    for key in 0..200_000 {
                        call(key);
                    }
                    let end = clock();
                    cycles[i] = end.0 - begin.0;
                    ticks[i] = end.1 - begin.1;
                }
                cycles.sort_unstable();
                ticks.sort_unstable();
                (cycles[5] as f64 / 200_000.0, ticks[5] as f64 / 200_000.0)
            };
            let base = measure();
            place(start as usize, &fake, piece, &PIECE_MODE).unwrap();
            for mode in [0, DATA, DATA | LEARN] {
                set_mode(mode);
                let cost = measure();
                println!(
                    "base={base:?} mode={mode} extra cycles={:.2} tsc={:.2}",
                    cost.0 - base.0,
                    cost.1 - base.1
                );
            }
            if fd >= 0 {
                libc::close(fd);
            }
            set_mode(DATA);
            let mut marked = learn::Lists::new();
            marked.add(piece_id(37, 42), &mut [1, 2, 3]);
            learn::LISTS.publish(marked);
            let mut carry: u8;
            asm!("call {probe}", "setc {carry}", probe = sym probe, carry = lateout(reg_byte) carry,
                inout("rax") 42u64 => _, inout("rdx") 37u64 << 32 => _, out("rcx") _);
            assert_eq!(carry, 1);
            call(42);
            set_mode(0);
        }
    }

    #[test]
    fn returns_with_live_registers() {
        if !is_x86_feature_detected!("avx") {
            return;
        }
        // A private function that increments rax with LEA, preserving carry.
        static MODE: AtomicU64 = AtomicU64::new(0);
        let fake = site(37, 0, RCX, &[0x48, 0x8d, 0x40, 1, 0x90]);
        unsafe {
            let page = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(page, libc::MAP_FAILED);
            let start = page.cast::<u8>();
            start.copy_from_nonoverlapping(fake.bytes.as_ptr(), 5);
            start.add(5).write(0xc3);
            assert_eq!(
                libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC),
                0
            );
            let wrong = site(37, 0, R8, &[0x90; 5]);
            assert!(place(start as usize, &wrong, clobber, &MODE).is_err());
            place(start as usize, &fake, clobber, &MODE).unwrap();
            for mode in [0, super::super::DATA, super::super::LEARN] {
                MODE.store(mode.into(), Relaxed);
                let mut out = [0u64; 8];
                let mut vectors = [0u64; 12];
                asm!(
                    "mov eax,1", "mov ecx,2", "mov edx,3", "mov r8d,4",
                    "mov r9d,5", "mov r10d,6", "mov r11d,7",
                    "movq xmm0,rax", "movq xmm1,rcx", "movq xmm2,rdx",
                    "movq xmm3,r8", "movq xmm4,r9", "movq xmm5,r10",
                    "cmp eax,ecx", "pushfq", "pop r13", "call rdi", "pushfq", "pop qword ptr [rsi+56]",
                    "xor [rsi+56],r13",
                    "mov [rsi],rax", "mov [rsi+8],rcx", "mov [rsi+16],rdx",
                    "mov [rsi+24],r8", "mov [rsi+32],r9", "mov [rsi+40],r10", "mov [rsi+48],r11",
                    "movdqu [r12],xmm0", "movdqu [r12+16],xmm1", "movdqu [r12+32],xmm2",
                    "movdqu [r12+48],xmm3", "movdqu [r12+64],xmm4", "movdqu [r12+80],xmm5",
                    out("r13") _, in("rdi") start, in("rsi") out.as_mut_ptr(), in("r12") vectors.as_mut_ptr(),
                    clobber_abi("C")
                );
                assert_eq!(out, [2, 2, 3, 4, 5, 6, 7, 0]);
                assert_eq!(vectors, [1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0]);
                assert_eq!(
                    SEEN.load(Relaxed),
                    if mode == super::super::LEARN {
                        (37 << 32) | 2
                    } else {
                        0
                    }
                );
            }
        }
    }
}
