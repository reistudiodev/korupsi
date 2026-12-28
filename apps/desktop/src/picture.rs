//! Pictures from plugins (a message's attached images, the composer's
//! thumbnails, Review's before/after), decoded no bigger than they are
//! shown. A 12-megapixel photo is 48 MB decoded, and as much again as a
//! texture, for a 240-point box: kept at full size, a few of them held
//! hundreds of megabytes until the app restarted. A bigger picture is
//! shrunk once into a PNG in the temp folder and loaded from there, so
//! Slint still caches it (and its texture) by path.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Decoded pixels kept for pictures that may come back (a chat's rows are
/// rebuilt on every change, the composer's on every key typed).
const BUDGET: usize = 48 * 1024 * 1024;

/// Formats shrunk here. SVG is already drawn at its box's size; a GIF may
/// move, and a frame of it wouldn't.
const SHRUNK: [&str; 7] = ["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"];

/// A file's change time and length: a file changed on disk is read again.
type Stamp = Option<(SystemTime, u64)>;

struct Entry {
    stamp: Stamp,
    image: slint::Image,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
struct Cache {
    /// By path and the longest side asked for (`side`).
    entries: HashMap<(String, u32), Entry>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    /// The least recently used pictures go until the rest fit the budget
    /// (the one just asked for always stays).
    fn evict(&mut self) {
        while self.bytes > BUDGET && self.entries.len() > 1 {
            let Some(key) = self.entries.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone()) else { return };
            if let Some(gone) = self.entries.remove(&key) {
                self.bytes -= gone.bytes;
            }
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

/// The picture at `path` for a box whose longest side is `longest` points.
pub fn plugin_image(path: &str, longest: f32) -> slint::Image {
    let side = side(longest);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let stamp = std::fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
        let key = (path.to_owned(), side);
        cache.clock += 1;
        let now = cache.clock;
        if let Some(entry) = cache.entries.get_mut(&key) {
            if entry.stamp == stamp {
                entry.used = now;
                return entry.image.clone();
            }
        }
        let image = match load(Path::new(path), side, stamp) {
            Some(image) => image,
            // A half-typed SVG doesn't parse: the last good picture stays.
            None => cache.entries.get(&key).map(|e| e.image.clone()).unwrap_or_default(),
        };
        let size = image.size();
        let bytes = size.width as usize * size.height as usize * 4;
        if let Some(old) = cache.entries.insert(key, Entry { stamp, image: image.clone(), bytes, used: now }) {
            cache.bytes -= old.bytes;
        }
        cache.bytes += bytes;
        cache.evict();
        image
    })
}

/// A raster file's own width and height (its header only), whatever size
/// `plugin_image` shows it at.
pub fn original_size(path: &str) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

/// Pixels for `longest` points on a 2× screen, rounded up to a power of
/// two so a few sizes share one copy.
fn side(longest: f32) -> u32 {
    ((longest.max(1.0) * 2.0).ceil() as u32).clamp(128, 4096).next_power_of_two()
}

fn load(path: &Path, side: u32, stamp: Stamp) -> Option<slint::Image> {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    if SHRUNK.contains(&ext.as_str()) && image::image_dimensions(path).is_ok_and(|(w, h)| w.max(h) > side) {
        if let Some(small) = shrunk(path, side, stamp) {
            return slint::Image::load_from_path(&small).ok();
        }
    }
    slint::Image::load_from_path(path).ok()
}

/// `path` shrunk to fit `side`×`side` (upright, as its EXIF says), saved
/// once as a PNG named after the file, its stamp and `side`.
fn shrunk(path: &Path, side: u32, stamp: Stamp) -> Option<PathBuf> {
    use image::ImageDecoder;
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (path, side, stamp).hash(&mut hasher);
    let dir = std::env::temp_dir().join("korupsi-thumbnails");
    let out = dir.join(format!("{:016x}.png", hasher.finish()));
    if out.exists() {
        return Some(out);
    }
    let mut decoder = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    std::fs::create_dir_all(&dir).ok()?;
    // Written aside and renamed: another window never reads half a file.
    let part = out.with_extension("part");
    picture.thumbnail(side, side).save_with_format(&part, image::ImageFormat::Png).ok()?;
    std::fs::rename(&part, &out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_round_up_to_a_few_sizes() {
        assert_eq!(side(48.0), 128);
        assert_eq!(side(240.0), 512);
        assert_eq!(side(1024.0), 2048);
        assert_eq!(side(10_000.0), 4096);
    }

    #[test]
    fn a_big_picture_is_shown_shrunk_and_a_small_one_as_it_is() {
        let dir = std::env::temp_dir().join(format!("korupsi-picture-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big.png");
        image::RgbImage::from_pixel(3000, 2000, image::Rgb([200, 40, 40])).save(&big).unwrap();
        let small = dir.join("small.png");
        image::RgbImage::from_pixel(100, 50, image::Rgb([0, 0, 0])).save(&small).unwrap();

        let shown = plugin_image(big.to_str().unwrap(), 240.0).size();
        assert_eq!((shown.width, shown.height), (512, 341));
        assert_eq!(original_size(big.to_str().unwrap()), Some((3000, 2000)));
        let shown = plugin_image(small.to_str().unwrap(), 240.0).size();
        assert_eq!((shown.width, shown.height), (100, 50));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cache_stays_within_its_budget() {
        let mut cache = Cache::default();
        for i in 0..20u64 {
            let bytes = 8 * 1024 * 1024;
            cache.entries.insert((i.to_string(), 512), Entry { stamp: None, image: slint::Image::default(), bytes, used: i });
            cache.bytes += bytes;
            cache.evict();
        }
        assert!(cache.bytes <= BUDGET);
        assert!(cache.entries.contains_key(&("19".to_owned(), 512)));
        assert!(!cache.entries.contains_key(&("0".to_owned(), 512)));
    }
}
