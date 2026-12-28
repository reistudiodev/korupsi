//! Where each chat left off: a chat switched away from while scrolled up
//! comes back to that place, for a while. A chat left at its end (or one
//! not left in the last few minutes, or pushed out by newer ones) opens at
//! its end.

use std::time::{Duration, Instant};

/// How long a chat that isn't shown keeps its place.
pub const KEEP_FOR: Duration = Duration::from_secs(3 * 60);
/// How many chats keep their place (the ones left longest ago go first).
pub const KEEP_AT_MOST: usize = 5;

/// A chat's place: a row and how far down into it the view starts.
pub type Place = (usize, f32);

#[derive(Default)]
pub struct ScrollMemory {
    /// Oldest first: `(chat, place, when it was left)`.
    kept: Vec<(String, Place, Instant)>,
}

impl ScrollMemory {
    /// Chat `key` was left at `place` (None: at its end, nothing to keep).
    pub fn leave(&mut self, key: &str, place: Option<Place>, now: Instant) {
        self.kept.retain(|(k, _, at)| k != key && now.duration_since(*at) < KEEP_FOR);
        if let Some(place) = place {
            self.kept.push((key.to_owned(), place, now));
            if self.kept.len() > KEEP_AT_MOST {
                self.kept.remove(0);
            }
        }
    }

    /// Chat `key` is shown again: where it was left, if it still is kept
    /// (it's then forgotten: the shown chat's place is the view's own).
    pub fn enter(&mut self, key: &str, now: Instant) -> Option<Place> {
        let i = self.kept.iter().position(|(k, _, _)| k == key)?;
        let (_, place, at) = self.kept.remove(i);
        (now.duration_since(at) < KEEP_FOR).then_some(place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_comes_back_where_it_was_left() {
        let mut m = ScrollMemory::default();
        let t = Instant::now();
        m.leave("a", Some((12, 30.0)), t);
        assert_eq!(m.enter("a", t + Duration::from_secs(10)), Some((12, 30.0)));
        // Shown again: forgotten until it's left again.
        assert_eq!(m.enter("a", t + Duration::from_secs(11)), None);
    }

    #[test]
    fn a_chat_left_at_its_end_opens_at_its_end() {
        let mut m = ScrollMemory::default();
        let t = Instant::now();
        m.leave("a", Some((12, 30.0)), t);
        m.leave("a", None, t + Duration::from_secs(5));
        assert_eq!(m.enter("a", t + Duration::from_secs(6)), None);
    }

    #[test]
    fn a_place_is_kept_three_minutes() {
        let mut m = ScrollMemory::default();
        let t = Instant::now();
        m.leave("a", Some((1, 0.0)), t);
        m.leave("b", Some((2, 0.0)), t);
        assert_eq!(m.enter("a", t + KEEP_FOR - Duration::from_secs(1)), Some((1, 0.0)));
        assert_eq!(m.enter("b", t + KEEP_FOR), None);
    }

    #[test]
    fn five_chats_keep_their_place_the_oldest_goes() {
        let mut m = ScrollMemory::default();
        let t = Instant::now();
        for (i, k) in ["1", "2", "3", "4", "5", "6"].iter().enumerate() {
            m.leave(k, Some((i, 0.0)), t + Duration::from_secs(i as u64));
        }
        let later = t + Duration::from_secs(10);
        assert_eq!(m.enter("1", later), None);
        for (i, k) in ["2", "3", "4", "5", "6"].iter().enumerate() {
            assert_eq!(m.enter(k, later), Some((i + 1, 0.0)));
        }
    }
}
