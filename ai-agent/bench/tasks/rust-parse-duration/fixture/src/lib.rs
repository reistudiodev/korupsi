/// Parses durations like "90s", "5m", "1h30m" or "2h5m10s" into seconds.
/// Units are h, m and s, each at most once and in that order. Anything else
/// (empty input, unknown units, a number without a unit) is None.
pub fn parse_duration(text: &str) -> Option<u64> {
    let _ = text;
    todo!()
}
