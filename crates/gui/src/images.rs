//! Lazy artwork: decode only what's on screen, keep a bounded set of GPU textures.
//!
//! Each frame the UI hands the loader the keys it wants but doesn't have. That
//! list *replaces* the pending queue, so scrolling past items drops their
//! requests. Workers take the newest key first and send back decoded pixels;
//! texture upload happens on the UI thread (it's a GPU call).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use marquee_core::images::image_path;

/// (cache stem, width)
pub type Key = (String, u32);

#[derive(Default)]
struct Queue {
    wanted: Vec<Key>,
    in_flight: HashSet<Key>,
}

pub struct ImageLoader {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<(Key, Option<ColorImage>)>,
    last_request: Vec<Key>,
}

impl ImageLoader {
    pub fn new(ctx: egui::Context, dir: PathBuf, threads: usize) -> Self {
        let shared = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        for i in 0..threads.max(1) {
            let (shared, tx, ctx, dir) = (Arc::clone(&shared), tx.clone(), ctx.clone(), dir.clone());
            thread::Builder::new()
                .name(format!("marquee-img-{i}"))
                .spawn(move || worker(shared, tx, ctx, dir))
                .expect("spawn image worker");
        }
        ImageLoader { shared, rx, last_request: Vec::new() }
    }

    /// Replace the pending queue with `keys` (first = most important).
    pub fn request(&mut self, keys: Vec<Key>) {
        if keys == self.last_request {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut q = lock.lock().unwrap();
        // Workers pop from the back, so store in reverse priority order.
        q.wanted = keys.iter().rev().filter(|k| !q.in_flight.contains(*k)).cloned().collect();
        drop(q);
        cvar.notify_all();
        self.last_request = keys;
    }

    pub fn drain(&self) -> impl Iterator<Item = (Key, Option<ColorImage>)> + '_ {
        self.rx.try_iter()
    }
}

fn worker(
    shared: Arc<(Mutex<Queue>, Condvar)>,
    tx: Sender<(Key, Option<ColorImage>)>,
    ctx: egui::Context,
    dir: PathBuf,
) {
    let (lock, cvar) = &*shared;
    loop {
        let key = {
            let mut q = lock.lock().unwrap();
            loop {
                if let Some(k) = q.wanted.pop() {
                    q.in_flight.insert(k.clone());
                    break k;
                }
                q = cvar.wait(q).unwrap();
            }
        };
        let img = decode(&dir, &key);
        lock.lock().unwrap().in_flight.remove(&key);
        if tx.send((key, img)).is_err() {
            return; // UI gone
        }
        ctx.request_repaint();
    }
}

fn decode(dir: &std::path::Path, (stem, width): &Key) -> Option<ColorImage> {
    let img = image::open(image_path(dir, stem, *width)).ok()?.into_rgb8();
    let size = [img.width() as usize, img.height() as usize];
    Some(ColorImage::from_rgb(size, img.as_raw()))
}

/// GPU textures with least-recently-used eviction. Textures used in the current
/// frame are never evicted (the cache grows past `capacity` instead).
pub struct TextureCache {
    map: HashMap<Key, (TextureHandle, u64)>,
    /// Keys whose file is missing/undecodable — don't keep asking.
    failed: HashSet<Key>,
    frame: u64,
    capacity: usize,
}

impl TextureCache {
    pub fn new(capacity: usize) -> Self {
        TextureCache { map: HashMap::new(), failed: HashSet::new(), frame: 0, capacity }
    }

    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// Texture if loaded (marks it used this frame).
    pub fn get(&mut self, key: &Key) -> Option<TextureHandle> {
        let frame = self.frame;
        self.map.get_mut(key).map(|(tex, used)| {
            *used = frame;
            tex.clone()
        })
    }

    pub fn is_failed(&self, key: &Key) -> bool {
        self.failed.contains(key)
    }

    pub fn insert(&mut self, ctx: &egui::Context, key: Key, image: Option<ColorImage>) {
        let Some(image) = image else {
            self.failed.insert(key);
            return;
        };
        let name = format!("{}_{}", key.0, key.1);
        let tex = ctx.load_texture(name, image, TextureOptions::LINEAR);
        self.map.insert(key, (tex, self.frame));
        self.evict();
    }

    fn evict(&mut self) {
        while self.map.len() > self.capacity {
            let oldest = self
                .map
                .iter()
                .filter(|(_, (_, used))| *used < self.frame)
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.map.remove(&k); // dropping the handle frees the GPU texture
                }
                None => break,
            }
        }
    }

    /// Forget failures (e.g. after a sync wrote new images).
    pub fn clear_failed(&mut self) {
        self.failed.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img() -> Option<ColorImage> {
        Some(ColorImage::filled([2, 3], egui::Color32::RED))
    }

    fn key(n: u32) -> Key {
        (format!("movie/{n}_poster"), 200)
    }

    #[test]
    fn lru_evicts_oldest_but_never_this_frames_textures() {
        let ctx = egui::Context::default();
        let mut cache = TextureCache::new(2);
        for n in 0..3 {
            cache.begin_frame();
            cache.insert(&ctx, key(n), img());
        }
        // Capacity 2: the texture from the oldest frame went first.
        assert_eq!(cache.map.len(), 2);
        assert!(cache.get(&key(0)).is_none());

        // Touching key 1 makes key 2 the oldest.
        cache.begin_frame();
        assert!(cache.get(&key(1)).is_some());
        cache.begin_frame();
        cache.insert(&ctx, key(3), img());
        assert!(cache.get(&key(1)).is_some() && cache.get(&key(3)).is_some());
        assert!(cache.get(&key(2)).is_none());

        // Everything used this frame: grow past capacity rather than evict visible art.
        cache.insert(&ctx, key(4), img());
        cache.insert(&ctx, key(5), img());
        assert_eq!(cache.map.len(), 4);
    }

    #[test]
    fn failures_are_remembered_until_cleared() {
        let ctx = egui::Context::default();
        let mut cache = TextureCache::new(4);
        cache.insert(&ctx, key(9), None);
        assert!(cache.is_failed(&key(9)));
        cache.clear_failed();
        assert!(!cache.is_failed(&key(9)));
    }
}
