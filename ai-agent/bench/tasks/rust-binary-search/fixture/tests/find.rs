use search::find;

#[test]
fn finds_every_element() {
    let items = [1, 3, 5, 7, 9, 11];
    for (i, v) in items.iter().enumerate() {
        assert_eq!(find(&items, *v), Some(i), "{v}");
    }
}

#[test]
fn missing_values() {
    let items = [1, 3, 5];
    for v in [0, 2, 4, 6] {
        assert_eq!(find(&items, v), None);
    }
    assert_eq!(find(&[], 1), None);
    assert_eq!(find(&[4], 4), Some(0));
}
