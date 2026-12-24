//! Decoded media for the UI: avatars, thumbnails and images, keyed by source and size.
//!
//! Views ask for pixels while they build; a miss queues one engine download and returns
//! nothing until the bytes arrive, then Rune decodes them on its image workers and wakes the
//! window. Entries are evicted least-recently-drawn first once the cache holds too much.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::Arc,
};

use ferrune_core::{
    Command, Engine,
    vm::{MediaRef, MediaSize},
};
use rune::{ImageCache, Pixels, Waker, image::Image};

/// Decoded bytes kept before evicting (counting RGBA pixels, not encoded size).
const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;

type Key = (Arc<str>, MediaSize);

enum Slot {
    Pending,
    Ready { image: Image, used: Cell<u64> },
    Failed,
}

#[derive(Default)]
pub struct Images {
    cache: Option<ImageCache>,
    slots: RefCell<HashMap<Key, Slot>>,
    /// Bytes loaded before `setup`, decoded once the cache exists (headless scenes).
    staged: RefCell<HashMap<Key, Arc<[u8]>>>,
    frame: Cell<u64>,
}

impl Images {
    pub fn setup(&mut self, waker: Waker) {
        self.cache = Some(ImageCache::new(waker));
        let staged: Vec<(Key, Arc<[u8]>)> = self.staged.get_mut().drain().collect();
        for ((key, size), bytes) in staged {
            self.loaded(key, size, Ok(bytes));
        }
    }

    /// The decoder, for pictures kept elsewhere; `None` before the window exists.
    pub fn cache(&self) -> Option<&ImageCache> {
        self.cache.as_ref()
    }

    /// Pixels for `media` at `size`, requesting them on a miss.
    pub fn pixels(&self, engine: Option<&Engine>, media: &MediaRef, size: MediaSize) -> Option<Pixels> {
        let key = (media.key().clone(), size);
        let mut slots = self.slots.borrow_mut();
        match slots.get(&key) {
            Some(Slot::Ready { image, used }) => {
                used.set(self.frame.get());
                Some(image.pixels().clone())
            }
            Some(Slot::Pending | Slot::Failed) => None,
            None => {
                if let Some(engine) = engine {
                    slots.insert(key, Slot::Pending);
                    engine.send(Command::Media { media: media.clone(), size });
                }
                None
            }
        }
    }

    /// Whether a load finished without an image (unsupported or failed download).
    pub fn failed(&self, media: &MediaRef, size: MediaSize) -> bool {
        matches!(self.slots.borrow().get(&(media.key().clone(), size)), Some(Slot::Failed))
    }

    pub fn loaded(&mut self, key: Arc<str>, size: MediaSize, bytes: Result<Arc<[u8]>, String>) {
        if self.cache.is_none() {
            if let Ok(bytes) = bytes {
                self.staged.get_mut().insert((key, size), bytes);
            }
            return;
        }
        let slot = match (&self.cache, bytes) {
            (Some(cache), Ok(bytes)) => Slot::Ready { image: cache.load(bytes), used: Cell::new(self.frame.get()) },
            (_, Err(err)) => {
                tracing::debug!("media {key} failed: {err}");
                Slot::Failed
            }
            (None, Ok(_)) => Slot::Failed,
        };
        self.slots.get_mut().insert((key, size), slot);
        self.frame.set(self.frame.get() + 1);
        self.evict();
    }

    fn evict(&mut self) {
        let slots = self.slots.get_mut();
        let mut ready: Vec<(u64, usize, Key)> = slots
            .iter()
            .filter_map(|(key, slot)| match slot {
                Slot::Ready { image, used } => Some((used.get(), image.decoded_bytes(), key.clone())),
                _ => None,
            })
            .collect();
        let mut decoded: usize = ready.iter().map(|(_, bytes, _)| bytes).sum();
        if slots.len() <= MAX_ENTRIES && decoded <= MAX_DECODED_BYTES {
            return;
        }
        ready.sort_unstable_by_key(|(used, ..)| *used);
        for (_, bytes, key) in ready {
            if slots.len() <= MAX_ENTRIES * 3 / 4 && decoded <= MAX_DECODED_BYTES * 3 / 4 {
                break;
            }
            slots.remove(&key);
            decoded -= bytes;
        }
    }

    /// Forgets everything, e.g. on logout.
    pub fn clear(&mut self) {
        self.slots.get_mut().clear();
    }
}
