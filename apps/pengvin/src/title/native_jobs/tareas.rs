use super::image::{Code, call, fetch, place, read, same, title};
use pengvin_loader::replace::ReplaceError;

const UPDATE: usize = 0x257_0b90;
type Update = unsafe extern "win64" fn(usize, usize, usize);

pub(super) fn install() -> Result<(), ReplaceError> {
    let name = "task_object_flags";
    if same(
        name,
        &[
            Code(
                0x47_edd0,
                0x47_ee75,
                "3940c54a4a64a0d8ae68aeb6fbeab55d5d3b80dd99b12c613f0ec972d3c7a834",
            ),
            Code(
                UPDATE,
                0x257_0ee1,
                "1c5f6cd5ac3ff8c2953641ad1352e9178502177411be351599dfdd2baefc6a58",
            ),
        ],
    ) {
        let site = call(name, 0x47_ee24, UPDATE, update as *const () as usize);
        place(name, &[], &[site])?;
    }
    Ok(())
}

#[inline(always)]
unsafe fn warm(group: usize, mut hint: impl FnMut(usize)) {
    unsafe {
        // 2570ece can rebuild the list before even reading its length.
        if read::<u8>(group + 0xc9) & 0x20 != 0 {
            return;
        }
        let count = read::<i32>(group + 0xa8);
        // Inline pointers end where the count starts. Leave unusual layouts alone.
        if !(1..=10).contains(&count) {
            return;
        }
        for i in 0..count as usize {
            let object = read::<usize>(group + 0x58 + i * 8);
            // 2570be0 already hints object+0. 2570c1f reads flags first.
            hint(object.wrapping_add(0xc0));
        }
    }
}

unsafe extern "win64" fn update(group: usize, remaining: usize, request: usize) {
    unsafe {
        warm(group, fetch);
        title::<Update>(UPDATE)(group, remaining, request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_only_live_flags_and_preserves_input() {
        let objects = [[0x55u8; 0xd0]; 10];
        for (flags, count, expected) in [
            (0, -1i32, 0),
            (0, 0, 0),
            (0, 1, 1),
            (0, 10, 10),
            (0, 11, 0),
            (0x20, 10, 0),
        ] {
            let mut group = [0u8; 0xd0];
            group[0xc9] = flags;
            group[0xa8..0xac].copy_from_slice(&count.to_le_bytes());
            for (slot, object) in group[0x58..0xa8].chunks_exact_mut(8).zip(&objects) {
                slot.copy_from_slice(&object.as_ptr().addr().to_le_bytes());
            }
            let before = group;
            let mut hints = Vec::new();
            let at = group.as_ptr().expose_provenance();
            unsafe {
                warm(at, |address| hints.push(address));
                warm(at, fetch);
            }
            assert_eq!(group, before);
            assert_eq!(objects, [[0x55; 0xd0]; 10]);
            assert_eq!(
                hints,
                objects[..expected]
                    .iter()
                    .map(|object| object.as_ptr().addr() + 0xc0)
                    .collect::<Vec<_>>()
            );
        }
    }
}
