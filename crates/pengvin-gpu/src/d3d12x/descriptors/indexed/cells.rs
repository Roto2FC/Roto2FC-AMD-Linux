use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ptr::null;
use std::sync::atomic::{AtomicU64, Ordering};

use pengvin_probe::Mutex;
use pengvin_shader::indexed_abi::{BINDING_CELLS, BINDING_STORED_CELLS, CELL_READY, MAX_CELLS};

use crate::um::CardView;
use crate::vk::context::TexelOffsets;
use crate::vk::{VkContext, VkError, ffi::*};

pengvin_core::switch!(pub(super) CARD_CELLS = "dev.gpu.card_cells", Never, Launch, "The card's texel units read and write the title's formatted buffers, instead of the shader decoding each element.");

const LOG_ELEMENTS: u32 = 27;
const MOST_ELEMENTS: u32 = 1 << (LOG_ELEMENTS - 1);

pub(crate) struct Cells {
    ctx: &'static VkContext,
    from: Origin,
    places: Places,
}

/// Multiply-rotate hasher for the small integer keys of `Places`; the keys are the title's own addresses, not attacker chosen.
#[derive(Default)]
struct Quick(u64);

impl Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type Map = HashMap<(VkFormat, u64), Option<(u32, u32)>, BuildHasherDefault<Quick>>;

const RECENT: usize = 32;

#[derive(Clone, Copy)]
struct Recent {
    owner: u64,
    format: VkFormat,
    start: u64,
    value: Option<(u32, u32)>,
}

const NOBODY: Recent = Recent { owner: 0, format: 0, start: 0, value: None };

thread_local! {
    static SEEN: Cell<[Recent; RECENT]> = const { Cell::new([NOBODY; RECENT]) };
}

static OWNERS: AtomicU64 = AtomicU64::new(1);

/// What each `(format, start)` came out as, made once. Entries never change after they are made, so each thread
/// keeps the recent ones and only goes to the shared map, under its lock, for one it has not seen.
struct Places {
    owner: u64,
    map: Mutex<Map>,
}

impl Default for Places {
    fn default() -> Self {
        Self { owner: OWNERS.fetch_add(1, Ordering::Relaxed), map: Mutex::default() }
    }
}

impl Places {
    fn get(&self, format: VkFormat, start: u64, make: impl FnOnce() -> Option<(u32, u32)>) -> Option<(u32, u32)> {
        let at = ((start >> 4) ^ (start >> 12) ^ u64::from(format).wrapping_mul(0x9e37)) as usize % RECENT;
        let hit = SEEN.with(|seen| {
            let line = seen.take_at(at);
            (line.owner == self.owner && line.format == format && line.start == start).then_some(line.value)
        });
        if let Some(value) = hit {
            return value;
        }
        let value = {
            let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
            *map.entry((format, start)).or_insert_with(make)
        };
        SEEN.with(|seen| seen.put_at(at, Recent { owner: self.owner, format, start, value }));
        value
    }
}

trait Lines {
    fn take_at(&self, at: usize) -> Recent;
    fn put_at(&self, at: usize, line: Recent);
}

impl Lines for Cell<[Recent; RECENT]> {
    fn take_at(&self, at: usize) -> Recent {
        self.as_array_of_cells()[at].get()
    }

    fn put_at(&self, at: usize, line: Recent) {
        self.as_array_of_cells()[at].set(line)
    }
}

enum Origin {
    Sets(Sets),
    Driver(PFN_vkGetDescriptorEXT),
}

struct Sets {
    sets: [VkDescriptorSet; 2],
    create: PFN_vkCreateBufferView,
    destroy: PFN_vkDestroyBufferView,
    held: Mutex<Held>,
}

struct Held {
    memory: CardView,
    views: Vec<VkBufferView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    start: u64,
    first: u32,
}

fn place(at: u64, bytes: u64) -> Place {
    let span = bytes * u64::from(MOST_ELEMENTS);
    let base = (at / span * span).max(crate::um::SPACE.0 as u64);
    let into = at.saturating_sub(base);
    Place { start: base + into % bytes, first: (into / bytes) as u32 }
}

fn aligned(offset: u64, bytes: u64, offsets: TexelOffsets) -> bool {
    offset.is_multiple_of(if offsets.by_texel { offsets.bytes.min(texel(bytes)) } else { offsets.bytes })
}

fn texel(bytes: u64) -> u64 {
    if bytes.is_multiple_of(3) { bytes / 3 } else { bytes }
}

impl Cells {
    pub(super) fn new(ctx: &'static VkContext, stored: VkDescriptorSet) -> Result<Self, VkError> {
        if ctx.properties.limits.max_texel_buffer_elements < 1 << LOG_ELEMENTS {
            return Err(VkError::Unsupported(format!("texel buffers of {} elements", ctx.properties.limits.max_texel_buffer_elements)));
        }
        let missing = |name: &str| VkError::Unsupported(name.to_owned());
        let (proc, device) = (ctx.inst.get_device_proc_addr, ctx.device);
        // SAFETY: both names are core functions of this device, and the types are theirs.
        let create = unsafe { load_device_fn(proc, device, c"vkCreateBufferView") }.ok_or_else(|| missing("vkCreateBufferView"))?;
        // SAFETY: as above.
        let destroy = unsafe { load_device_fn(proc, device, c"vkDestroyBufferView") }.ok_or_else(|| missing("vkDestroyBufferView"))?;
        let memory = CardView::now().ok_or_else(|| missing("a buffer over the title's memory"))?;
        let held = Mutex::new(Held { memory, views: Vec::new() });
        let from = Origin::Sets(Sets { sets: [stored; 2], create, destroy, held });
        let cells = Self { ctx, from, places: Places::default() };
        let empty = cells.slot(VK_FORMAT_R32G32B32A32_UINT, 16, crate::um::SPACE.0 as u64);
        if empty != Some((0, 0)) {
            return Err(missing("a texel buffer over the title's memory"));
        }
        Ok(cells)
    }

    /// Texel buffers by the card's own number, of the ones NVK keeps over the whole address space.
    pub(super) fn numbered(ctx: &'static VkContext) -> Option<Self> {
        let get = ctx.dev.get_descriptor_ext.filter(|_| ctx.extensions.descriptor_buffer)?;
        Some(Self { ctx, from: Origin::Driver(get), places: Places::default() })
    }

    pub(crate) fn in_sets(&self) -> bool {
        matches!(self.from, Origin::Sets(_))
    }

    fn slot(&self, format: VkFormat, bytes: u64, at: u64) -> Option<(u32, u32)> {
        let Place { start, first } = place(at, bytes);
        let slot = self.places.get(format, start, || {
            let made = self.made(format, bytes, start, at);
            if let Err(why) = &made {
                tracing::error!(format, at = format_args!("{at:#x}"), %why, "formatted buffers here are read as empty");
            }
            made.ok()
        });
        slot.map(|(slot, before)| (slot, before + first))
    }

    fn made(&self, format: VkFormat, bytes: u64, start: u64, at: u64) -> Result<(u32, u32), VkError> {
        let mut properties = VkFormatProperties::default();
        // SAFETY: the physical device is the context's and `properties` is written whole.
        unsafe { (self.ctx.inst.get_physical_device_format_properties)(self.ctx.physical_device, format, &mut properties) };
        let features = properties.bufferFeatures;
        if features & VK_FORMAT_FEATURE_UNIFORM_TEXEL_BUFFER_BIT == 0 {
            return Err(VkError::Unsupported("texel buffers of this format".into()));
        }
        match &self.from {
            Origin::Sets(sets) => Ok((self.view(sets, features, format, bytes, start, at)?, 0)),
            Origin::Driver(get) => self.number(*get, format, bytes, start),
        }
    }

    fn number(&self, get: PFN_vkGetDescriptorEXT, format: VkFormat, bytes: u64, start: u64) -> Result<(u32, u32), VkError> {
        if !start.is_multiple_of(texel(bytes)) {
            return Err(VkError::Unsupported(format!("texel buffers at an address of {}", start % 16)));
        }
        let place = VkDescriptorAddressInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_ADDRESS_INFO_EXT,
            pNext: std::ptr::null_mut(),
            address: start,
            range: bytes << LOG_ELEMENTS,
            format,
        };
        let ask = VkDescriptorGetInfoEXT {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT,
            pNext: null(),
            r#type: VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER,
            data: VkDescriptorDataEXT { pUniformTexelBuffer: &place },
        };
        let mut words = [0u32; 4];
        // SAFETY: NVK writes four words of a texel buffer: its number, its first element, how many, and an alpha.
        unsafe { get(self.ctx.device, &ask, size_of_val(&words), words.as_mut_ptr().cast()) };
        match words {
            [0, ..] => Err(VkError::Unsupported("no texel buffer over this address".into())),
            [number, first, ..] => Ok((number, first)),
        }
    }

    fn view(&self, sets: &Sets, features: VkFlags, format: VkFormat, bytes: u64, start: u64, at: u64) -> Result<u32, VkError> {
        let mut held = sets.held.lock().unwrap_or_else(|e| e.into_inner());
        let slot = held.views.len() as u32;
        if slot == MAX_CELLS {
            return Err(VkError::Unsupported(format!("more than {MAX_CELLS} texel buffers")));
        }
        let reach = |memory: &CardView| {
            let (buffer, offset, range) = memory.reach(start, bytes << LOG_ELEMENTS)?;
            (at - start < range).then_some((buffer, offset, range / bytes * bytes))
        };
        if reach(&held.memory).is_none()
            && let Some(memory) = CardView::now()
        {
            held.memory = memory;
        }
        let (buffer, offset, range) = reach(&held.memory).ok_or_else(|| VkError::Unsupported("no buffer over this memory".into()))?;
        let [read, stored] = self.ctx.descriptor_indexing.texel_offsets;
        if !aligned(offset, bytes, read) {
            return Err(VkError::Unsupported(format!("texel buffers at an offset of {}", offset % 256)));
        }
        let info = VkBufferViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO,
            pNext: null(),
            flags: 0,
            buffer,
            format,
            offset,
            range,
        };
        let mut view = VK_NULL_HANDLE;
        // SAFETY: the buffer is the arena's own, made for texel buffers, and outlives every view of it.
        VkError::check("vkCreateBufferView", unsafe { (sets.create)(self.ctx.device, &info, null(), &mut view) })?;
        held.views.push(view);
        let stores = features & VK_FORMAT_FEATURE_STORAGE_TEXEL_BUFFER_BIT != 0 && aligned(offset, bytes, stored);
        let kinds = [
            (sets.sets[0], BINDING_CELLS, VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER),
            (sets.sets[1], BINDING_STORED_CELLS, VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER),
        ];
        for (set, binding, kind) in kinds.into_iter().take(1 + usize::from(stores)) {
            let write = VkWriteDescriptorSet { pTexelBufferView: &view, ..super::descriptor(set, binding, slot, kind, null(), null()) };
            super::write(self.ctx, &[write]);
        }
        Ok(slot)
    }

    pub(crate) fn words(&self, dxgi: u32, bytes: u32, step: u32, at: u64, count: u32) -> Option<[u32; 4]> {
        let format = crate::vk::image::dxgi_to_vk_format(dxgi)?;
        if step != bytes || count > MOST_ELEMENTS {
            return None;
        }
        let (slot, first) = self.slot(format, u64::from(bytes), at)?;
        Some([slot, first, count, CELL_READY])
    }
}

impl Drop for Cells {
    fn drop(&mut self) {
        let Origin::Sets(sets) = &mut self.from else { return };
        let held = sets.held.get_mut().unwrap_or_else(|e| e.into_inner());
        for view in held.views.drain(..) {
            // SAFETY: the descriptors go with the device, which no longer runs anything that names them.
            unsafe { (sets.destroy)(self.ctx.device, view, null()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    mod reference {
        use super::*;

        #[derive(Default)]
        pub struct Old(pub Mutex<HashMap<(VkFormat, u64), Option<(u32, u32)>>>);

        impl Old {
            pub fn get(&self, format: VkFormat, start: u64, make: impl FnOnce() -> Option<(u32, u32)>) -> Option<(u32, u32)> {
                let mut places = self.0.lock().unwrap_or_else(|e| e.into_inner());
                *places.entry((format, start)).or_insert_with(make)
            }
        }
    }

    fn made(salt: u64, format: VkFormat, start: u64) -> Option<(u32, u32)> {
        let h = (start ^ u64::from(format) << 40 ^ salt).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (h >> 60 != 0).then_some(((h >> 20) as u32 % MAX_CELLS, (h >> 40) as u32 % 1000))
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn keys(seed: u64, n: usize, distinct: u64) -> Vec<(VkFormat, u64)> {
        let mut rng = Rng(seed);
        let mut out = vec![(0, 0), (u32::MAX, u64::MAX), (VK_FORMAT_R32G32B32A32_UINT, crate::um::SPACE.0 as u64)];
        out.extend((0..n).map(|_| {
            let r = rng.next();
            ([37u32, 109, 41, 0, 1000][(r % 5) as usize], 0x1_0000_0000 + (r >> 8) % distinct * 16)
        }));
        out
    }

    #[test]
    fn same_places_and_same_makes_as_the_map_alone() {
        for (seed, distinct) in [(1u64, 3u64), (2, 40), (3, 5000), (4, 1 << 30)] {
            let (old, new) = (reference::Old::default(), Places::default());
            let (old_made, new_made) = (AtomicUsize::new(0), AtomicUsize::new(0));
            for (format, start) in keys(seed, 20_000, distinct) {
                let a = old.get(format, start, || { old_made.fetch_add(1, Ordering::Relaxed); made(7, format, start) });
                let b = new.get(format, start, || { new_made.fetch_add(1, Ordering::Relaxed); made(7, format, start) });
                assert_eq!(a, b, "{format} {start:#x}");
            }
            assert_eq!(old_made.load(Ordering::Relaxed), new_made.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn two_owners_on_one_thread_keep_apart() {
        let (a, b) = (Places::default(), Places::default());
        for (format, start) in keys(9, 5000, 20).into_iter().cycle().take(20_000) {
            assert_eq!(a.get(format, start, || made(1, format, start)), made(1, format, start));
            assert_eq!(b.get(format, start, || made(2, format, start)), made(2, format, start));
        }
    }

    #[test]
    fn eight_threads_agree_and_make_each_place_once() {
        let (old, new) = (reference::Old::default(), Places::default());
        let (old_made, new_made) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for t in 0..8u64 {
                let (old, new, old_made, new_made) = (&old, &new, &old_made, &new_made);
                scope.spawn(move || {
                    for (format, start) in keys(100 + t, 20_000, 700) {
                        let a = old.get(format, start, || { old_made.fetch_add(1, Ordering::Relaxed); made(5, format, start) });
                        let b = new.get(format, start, || { new_made.fetch_add(1, Ordering::Relaxed); made(5, format, start) });
                        assert_eq!(a, b);
                    }
                });
            }
        });
        assert_eq!(old_made.load(Ordering::Relaxed), new_made.load(Ordering::Relaxed));
    }

    #[test]
    #[ignore]
    fn bench_places() {
        use std::time::Instant;
        const N: usize = 2_000_000;
        // A recorded-looking stream: a few hot buffers, with some others.
        let mut rng = Rng(77);
        let stream: Vec<(VkFormat, u64)> = (0..N)
            .map(|_| {
                let r = rng.next();
                let k = if r % 8 == 0 { (r >> 8) % 300 } else { (r >> 8) % 12 };
                ([37u32, 109, 41][(k % 3) as usize], 0x1_0000_0000 + k * 4096)
            })
            .collect();
        for threads in [1usize, 5] {
            let (old, new) = (reference::Old::default(), Places::default());
            let run = |f: &(dyn Fn(VkFormat, u64) -> Option<(u32, u32)> + Sync)| {
                let t = Instant::now();
                std::thread::scope(|s| {
                    for _ in 0..threads {
                        s.spawn(|| {
                            let mut sum = 0u64;
                            for &(format, start) in &stream {
                                sum += f(format, start).map_or(0, |p| u64::from(p.0));
                            }
                            std::hint::black_box(sum);
                        });
                    }
                });
                t.elapsed().as_nanos() as f64 / (N * threads) as f64
            };
            let a = run(&|f, s| old.get(f, s, || made(3, f, s)));
            let b = run(&|f, s| new.get(f, s, || made(3, f, s)));
            println!("threads={threads}: old {a:.1} ns/op, new {b:.1} ns/op");
        }
    }
}
