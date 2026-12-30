//! Each program of the title's shaders.rpf: `program_id`, bytes of code and the names it goes by.
use std::collections::{BTreeMap, BTreeSet};

use pengvin_gpu::d3d12x::shipped;
use pengvin_shader::{native::native_programs, spirv::program_id};

fn main() {
    let game = std::env::args_os().nth(1).expect("usage: nombres GAME_DIR");
    let mut known: BTreeMap<u32, (usize, BTreeSet<String>)> = BTreeMap::new();
    let read = shipped::visit_named_containers(game.as_ref(), "", |name, container| {
        let Ok(container) = container else { return };
        let Some(part) = pengvin_shader::selected_native_part(&container) else { return };
        for program in native_programs(part.data).unwrap_or_default() {
            let entry = known.entry(program_id(&program.code)).or_default();
            entry.0 = program.code.len();
            entry.1.insert(name.to_owned());
        }
    });
    if let Err(why) = read {
        eprintln!("{why}");
        std::process::exit(1);
    }
    for (id, (bytes, names)) in known {
        println!("{id:08x}\t{bytes}\t{}", names.into_iter().take(4).collect::<Vec<_>>().join(","));
    }
}
