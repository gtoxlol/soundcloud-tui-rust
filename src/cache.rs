use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::sc::models::{Comment, Track, WaveformData};

/// Lightweight bounded in-memory + optional disk cache for waveforms, track metadata, comments, and artwork.
pub struct AppCache {
    cache_dir: Option<PathBuf>,
    waveforms: Mutex<LruMap<u64, WaveformData>>,
    tracks: Mutex<LruMap<u64, Track>>,
    comments: Mutex<LruMap<u64, Vec<Comment>>>,
    artwork: Mutex<LruMap<String, Vec<u8>>>,
}

impl AppCache {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        if let Some(ref dir) = cache_dir {
            let _ = fs::create_dir_all(dir.join("waveforms"));
        }
        Self {
            cache_dir,
            waveforms: Mutex::new(LruMap::new(128)),
            tracks: Mutex::new(LruMap::new(512)),
            comments: Mutex::new(LruMap::new(64)),
            artwork: Mutex::new(LruMap::new(48)),
        }
    }

    pub fn get_waveform(&self, track_id: u64) -> Option<WaveformData> {
        if let Ok(mut guard) = self.waveforms.lock()
            && let Some(val) = guard.get(&track_id).cloned()
        {
            return Some(val);
        }
        if let Some(ref dir) = self.cache_dir {
            let p = dir.join("waveforms").join(format!("{track_id}.json"));
            if let Ok(raw) = fs::read_to_string(p)
                && let Ok(parsed) = serde_json::from_str::<WaveformData>(&raw)
            {
                if let Ok(mut guard) = self.waveforms.lock() {
                    guard.insert(track_id, parsed.clone());
                }
                return Some(parsed);
            }
        }
        None
    }

    pub fn put_waveform(&self, track_id: u64, data: WaveformData) {
        if let Some(ref dir) = self.cache_dir {
            let p = dir.join("waveforms").join(format!("{track_id}.json"));
            if let Ok(raw) = serde_json::to_string(&data) {
                let _ = fs::write(p, raw);
            }
        }
        if let Ok(mut guard) = self.waveforms.lock() {
            guard.insert(track_id, data);
        }
    }

    pub fn get_track(&self, track_id: u64) -> Option<Track> {
        self.tracks
            .lock()
            .ok()
            .and_then(|mut m| m.get(&track_id).cloned())
    }

    pub fn put_track(&self, track: Track) {
        if let Ok(mut m) = self.tracks.lock() {
            m.insert(track.id, track);
        }
    }

    pub fn get_comments(&self, track_id: u64) -> Option<Vec<Comment>> {
        self.comments
            .lock()
            .ok()
            .and_then(|mut m| m.get(&track_id).cloned())
    }

    pub fn put_comments(&self, track_id: u64, list: Vec<Comment>) {
        if let Ok(mut m) = self.comments.lock() {
            m.insert(track_id, list);
        }
    }

    pub fn get_artwork(&self, url: &str) -> Option<Vec<u8>> {
        self.artwork
            .lock()
            .ok()
            .and_then(|mut m| m.get(&url.to_string()).cloned())
    }

    pub fn put_artwork(&self, url: String, bytes: Vec<u8>) {
        if let Ok(mut m) = self.artwork.lock() {
            m.insert(url, bytes);
        }
    }
}

struct LruMap<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.touch(key);
            self.map.get(key)
        } else {
            None
        }
    }

    fn insert(&mut self, key: K, val: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), val);
            self.touch(&key);
            return;
        }
        if self.map.len() >= self.cap
            && let Some(oldest) = self.order.pop_front()
        {
            self.map.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }

    fn touch(&mut self, key: &K) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }
}
