/// Index of `target` in the sorted slice `items`, or None.
pub fn find(items: &[i32], target: i32) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let (mut lo, mut hi) = (0, items.len() - 1);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if items[mid] == target {
            return Some(mid);
        } else if items[mid] < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    None
}
