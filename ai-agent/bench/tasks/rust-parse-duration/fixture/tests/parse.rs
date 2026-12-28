use duration::parse_duration;

#[test]
fn single_units() {
    assert_eq!(parse_duration("90s"), Some(90));
    assert_eq!(parse_duration("5m"), Some(300));
    assert_eq!(parse_duration("2h"), Some(7200));
}

#[test]
fn combined() {
    assert_eq!(parse_duration("1h30m"), Some(5400));
    assert_eq!(parse_duration("2h5m10s"), Some(7510));
}

#[test]
fn rejects_bad_input() {
    for bad in ["", "10", "5x", "m", "1m2h", "1h1h", "-5s"] {
        assert_eq!(parse_duration(bad), None, "{bad:?}");
    }
}
