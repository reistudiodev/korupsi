/// Sum of every integer from `from` to `to`, both included.
pub fn sum_range(from: i64, to: i64) -> i64 {
    let mut total = 0;
    for n in from..=to {
        total += n;
    }
    total
}

/// Average of `values`, or None when there are none.
pub fn average(values: &[i64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(values.iter().sum::<i64>() as f64 / values.len() as f64)
}
