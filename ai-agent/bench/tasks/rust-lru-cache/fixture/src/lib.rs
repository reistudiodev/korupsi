use std::collections::VecDeque;

/// Keeps at most `capacity` entries; when full, inserting drops the least
/// recently used one. `get` counts as a use.
pub struct Lru<V> {
    capacity: usize,
    /// Front: least recently used. Back: most recently used.
    entries: VecDeque<(String, V)>,
}

impl<V: Clone> Lru<V> {
    pub fn new(capacity: usize) -> Self {
        Lru { capacity, entries: VecDeque::new() }
    }

    pub fn get(&mut self, key: &str) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        let value = entry.1.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    pub fn put(&mut self, key: &str, value: V) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == key) {
            self.entries.remove(pos);
        } else if self.entries.len() == self.capacity {
            self.entries.pop_back();
        }
        self.entries.push_back((key.to_string(), value));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}
