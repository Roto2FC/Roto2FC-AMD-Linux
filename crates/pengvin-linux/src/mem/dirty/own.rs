use std::ops::Range;
use std::sync::{Mutex, MutexGuard};

use super::super::table::{Table, transact};
use super::{kernel, pages};

static OWNED: Mutex<Vec<Range<usize>>> = Mutex::new(Vec::new());

fn owned() -> MutexGuard<'static, Vec<Range<usize>>> {
    OWNED.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Debug)]
pub struct Own(Range<usize>);

fn free(table: &Table, range: &Range<usize>) -> bool {
    match table.reservation(range.start) {
        Some(held) => range.end <= held.range.end && table.watched(range.start).is_none(),
        None => table.next_reservation(range.start).is_none_or(|next| next >= range.end),
    }
}

impl Own {
    pub fn new(at: usize, len: usize) -> Option<Self> {
        Self::begin(pages(at, len).ok()?, |range| {
            kernel::register(range.start, range.len())?;
            kernel::drain(range.start, range.end, &mut Vec::new()).map(drop)
        }).ok()
    }

    pub(super) fn begin(range: Range<usize>, arm: impl Fn(&Range<usize>) -> std::io::Result<()>) -> std::io::Result<Self> {
        if !kernel::fast_drain_supported() {
            return Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP));
        }
        // Serialize admission and every drain with watch(), including a later takeover.
        transact(|table| {
            if !free(table, &range) || owned().iter().any(|other| other.start < range.end && range.start < other.end) {
                return Err(std::io::Error::from_raw_os_error(libc::EBUSY));
            }
            arm(&range)?;
            owned().push(range.clone());
            Ok(Self(range.clone()))
        })
    }

    pub fn range(&self) -> &Range<usize> {
        &self.0
    }

    pub fn drain(&self, pages: &mut Vec<usize>) -> bool {
        transact(|table| {
            free(table, &self.0) && kernel::drain(self.0.start, self.0.end, pages).is_ok()
        })
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        transact(|table| {
            let mut owned = owned();
            if let Some(at) = owned.iter().position(|range| *range == self.0) {
                owned.swap_remove(at);
            }
            if free(table, &self.0) {
                let _ = kernel::unprotect(self.0.start, self.0.len());
            }
        });
    }
}

pub(super) fn give_back(watched: &Range<usize>) {
    for range in owned().iter() {
        if range.start < watched.end && watched.start < range.end {
            let _ = kernel::unprotect(range.start, range.len());
        }
    }
}
