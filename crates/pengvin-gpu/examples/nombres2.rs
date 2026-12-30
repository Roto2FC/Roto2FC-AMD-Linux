//! nombres2 GAME_DIR WANTED DUMP_DIR: names the ids of WANTED (whatever padding was trimmed) and writes their code.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use pengvin_gpu::d3d12x::shipped;
use pengvin_shader::native::native_programs;
fn main() {
    let a: Vec<_> = std::env::args_os().collect();
    let want: HashSet<u32> = std::fs::read_to_string(&a[2]).unwrap().split_whitespace().filter_map(|x| u32::from_str_radix(x, 16).ok()).collect();
    let mut out: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    let _ = shipped::visit_named_containers(a[1].as_ref(), "", |name, container| {
        let Ok(container) = container else { return };
        let Some(part) = pengvin_shader::selected_native_part(&container) else { return };
        for p in native_programs(part.data).unwrap_or_default() {
            let mut h = 0x811c_9dc5u32;
            for (i, &b) in p.code.iter().enumerate() {
                h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
                if i % 4 == 3 && i > 16 && want.contains(&h) {
                    if out.entry(h).or_default().insert(name.to_owned()) && out[&h].len() == 1 {
                        let _ = std::fs::write(std::path::Path::new(&a[3]).join(format!("{h:08x}.bin")), &p.code[..=i]);
                    }
                }
            }
        }
    });
    for (id, n) in out { println!("{id:08x}\t{}\t{}", n.len(), n.into_iter().take(3).collect::<Vec<_>>().join(",")); }
}
