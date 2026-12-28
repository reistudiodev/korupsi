/// Mean of the readings, rounded down. Readings are sensor values that can
/// each go up to i32::MAX.
pub fn mean(readings: &[i32]) -> Option<i32> {
    if readings.is_empty() {
        return None;
    }
    let mut sum: i32 = 0;
    for r in readings {
        sum += r;
    }
    Some(sum / readings.len() as i32)
}
