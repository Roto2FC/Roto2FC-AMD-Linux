use super::{Indices, lookup};

pub(super) fn enabled() -> bool {
    std::env::var_os("PENGVIN_NATIVO").as_deref() == Some(std::ffi::OsStr::new("1"))
}

// +746e0 iterates the maps at +18, adding each failed map's u16 count.
// Only the first successful lookup writes to the caller's (possibly unaligned) output.
pub(super) unsafe extern "win64" fn series(owner: *const u8, key: u32, result: *mut u32) -> bool {
    unsafe {
        let count = owner.add(0x14).cast::<i32>().read_unaligned();
        let mut offset = 0u32;
        for i in 0..count {
            let map = owner
                .add(0x18 + i as usize * 8)
                .cast::<*const Indices>()
                .read_unaligned();
            let mut found = 0;
            if lookup(map, key, &mut found) {
                result.write_unaligned(offset.wrapping_add(found));
                return true;
            }
            if i + 1 < count {
                offset = offset.wrapping_add(u32::from((*map).count));
            }
        }
        false
    }
}
