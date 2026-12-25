//! What stands for images and samplers in descriptor tables: a number under which the device
//! knows them. The same image and sampler always have the same number.

use crate::cache::{Key, key_of};
use crate::image::{BufferView, ImageView, Sampler};
use crate::system::Lock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The bytes of an entry of either kind.
pub(super) const ENTRY_BYTES: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum View {
    Image(ImageView),
    Texels(BufferView),
}

/// Things with numbers, the first of them one.
#[derive(Debug)]
struct Numbered<T> {
    numbers: BTreeMap<Key, u32>,
    all: Vec<Arc<T>>,
}

impl<T: core::hash::Hash> Numbered<T> {
    const fn new() -> Self {
        Self {
            numbers: BTreeMap::new(),
            all: Vec::new(),
        }
    }

    fn number(&mut self, own: T) -> u32 {
        let key = key_of(&own);
        if let Some(&number) = self.numbers.get(&key) {
            return number;
        }
        self.all.push(Arc::new(own));
        let number = self.all.len() as u32;
        self.numbers.insert(key, number);
        number
    }

    fn get(&self, number: u32) -> Option<Arc<T>> {
        let place = (number as usize).checked_sub(1)?;
        self.all.get(place).cloned()
    }
}

#[derive(Debug)]
pub(super) struct Entries {
    views: Lock<Numbered<View>>,
    samplers: Lock<Numbered<Sampler>>,
}

fn put(entry: &mut [u8], number: u32) {
    entry.fill(0);
    entry[..4].copy_from_slice(&number.to_le_bytes());
}

impl Entries {
    pub(super) const fn new() -> Self {
        Self {
            views: Lock::new(Numbered::new()),
            samplers: Lock::new(Numbered::new()),
        }
    }

    pub(super) fn write_view(&self, view: View, entry: &mut [u8]) {
        put(entry, self.views.with(|views| views.number(view)));
    }

    pub(super) fn write_sampler(&self, sampler: Sampler, entry: &mut [u8]) {
        let number = self.samplers.with(|samplers| samplers.number(sampler));
        put(entry, number);
    }
}

/// What one thread knows of the entries, so that it asks the device for each only once.
#[derive(Debug)]
pub(super) struct Known<'a> {
    entries: &'a Entries,
    views: BTreeMap<u32, Option<Arc<View>>>,
    samplers: BTreeMap<u32, Option<Arc<Sampler>>>,
}

impl<'a> Known<'a> {
    pub(super) const fn new(entries: &'a Entries) -> Self {
        Self {
            entries,
            views: BTreeMap::new(),
            samplers: BTreeMap::new(),
        }
    }

    pub(super) fn view(&mut self, number: u32) -> Option<Arc<View>> {
        let entries = self.entries;
        self.views
            .entry(number)
            .or_insert_with(|| entries.views.with(|views| views.get(number)))
            .clone()
    }

    pub(super) fn sampler(&mut self, number: u32) -> Option<Arc<Sampler>> {
        let entries = self.entries;
        self.samplers
            .entry(number)
            .or_insert_with(|| entries.samplers.with(|samplers| samplers.get(number)))
            .clone()
    }
}
