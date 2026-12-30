use std::sync::atomic::{AtomicUsize, Ordering};

const SPAN: usize = 0x77a_e390;
const COUNT: usize = 0x8f2_3604;
const LIST: usize = 0x8f2_3608;
const TABLES: usize = 24;

static BASE: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
struct Table {
    taken: usize,
    rows: usize,
    first: usize,
    links: u64,
    stride: u32,
    count: u32,
}

unsafe fn read<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

pub fn install(base: usize) {
    BASE.store(base, Ordering::Release);
}

unsafe fn used(table: &Table) -> usize {
    let mut end = table.count as usize;
    while end >= 8 && unsafe { read::<u64>(table.taken + end - 8) } == 0 {
        end -= 8;
    }
    while end > 0 && unsafe { read::<u8>(table.taken + end - 1) } == 0 {
        end -= 1;
    }
    end
}

fn whole(at: usize, len: usize, span: [usize; 2], count: impl FnOnce() -> u32) -> bool {
    span == [at, len] && count() as usize == TABLES
}

#[test]
fn arreglo27_only_the_exact_scene_span_can_drain_rows() {
    let span = [0x1008, 8000];
    assert!(whole(0x1008, 8000, span, || 24));
    assert!(!whole(0x1008, 8000, span, || 23));
    assert!(!whole(0x1008, 7999, span, || unreachable!()));
    assert!(!whole(0x1010, 7992, span, || unreachable!()));
}

pub fn live(at: usize, len: usize, rows: &mut dyn FnMut() -> bool, tell: &mut dyn FnMut(usize, usize)) -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !whole(at, len, unsafe { read(base + SPAN) }, || unsafe { read(base + COUNT) }) {
        return false;
    }
    // Only the entire declared span can own the watch. Skip the occupancy scan on success.
    if rows() {
        return true;
    }
    let mut next = at;
    for index in 0..TABLES {
        let table = unsafe { read::<usize>(base + LIST + index * 8) };
        if table == 0 {
            return false;
        }
        let table = unsafe { read::<Table>(table) };
        let end = table.rows + table.stride as usize * table.count as usize;
        if table.taken == 0 || table.rows < next || end > at + len {
            return false;
        }
        tell(next, table.rows + table.stride as usize * unsafe { used(&table) });
        next = end;
    }
    tell(next, at + len);
    true
}
