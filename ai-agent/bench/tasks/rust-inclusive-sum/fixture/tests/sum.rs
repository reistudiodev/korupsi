use inclusive_sum::{average, sum_range};

#[test]
fn includes_both_ends() {
    assert_eq!(sum_range(1, 3), 6);
    assert_eq!(sum_range(5, 5), 5);
}

#[test]
fn empty_when_reversed() {
    assert_eq!(sum_range(3, 1), 0);
}

#[test]
fn averages() {
    assert_eq!(average(&[]), None);
    assert_eq!(average(&[1, 2, 3, 4]), Some(2.5));
}
