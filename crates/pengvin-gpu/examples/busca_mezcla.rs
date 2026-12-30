//! busca_mezcla GAME_DIR OUT ID...: shipped graphics programs by runtime id, their code written to OUT.
use std::collections::{BTreeMap, HashSet};
use pengvin_gpu::d3d12x::shipped::Shipped;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let want: HashSet<u32> = a[2..].iter().map(|x| u32::from_str_radix(x, 16).unwrap()).collect();
    let db = Shipped::open(a[0].as_ref()).unwrap();
    let mut n: BTreeMap<u32, (usize, usize, Vec<usize>)> = BTreeMap::new();
    let mut blends = BTreeMap::new();
    for k in 0..db.graphics_count() {
        let Ok(g) = db.graphics(k) else { continue };
        for (code, meta) in [g.pixel, g.vertex, g.primitive].into_iter().flatten() {
            let dwords = u32::from_le_bytes(meta[8..12].try_into().unwrap()) as usize;
            let code = if dwords > 0 && dwords * 4 <= code.len() { &code[..dwords * 4] } else { code };
            let id = pengvin_shader::spirv::program_id(code);
            let e = n.entry(id).or_default();
            e.0 += 1; e.1 = code.len(); e.2.push(k);
            if want.contains(&id) { std::fs::write(format!("{}/{id:08x}.bin", a[1]), code).unwrap(); }
            let w: Vec<u32> = code.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
            for i in 0..w.len().saturating_sub(16) {
                let m = |j: usize| w[j] & 0xffff_ff00 == 0xd508_8000 && w[j + 1] >> 27 == 0 && w[j + 1] & 0x1ff == w[i + 1] & 0x1ff;
                if (0..4).all(|j| m(i + 2 * j)) && let Some(j) = (8..12).find(|&j| m(i + j) && m(i + j + 2)) { blends.insert((id, i * 4), (j * 4, code.len())); }
            }
        }
    }
    eprintln!("{} programs", n.len());
    for id in &want { println!("{id:08x} {:?}", n.get(id).map(|e| (e.0, e.1, e.2[0]))); }
    for ((id, at), (j, len)) in blends { println!("  {id:08x} {len} {at:#x} +{j:#x} x{}", n[&id].0); }
}
