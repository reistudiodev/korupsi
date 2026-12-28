use lru::Lru;

#[test]
fn evicts_least_recently_used() {
    let mut c = Lru::new(2);
    c.put("a", 1);
    c.put("b", 2);
    assert_eq!(c.get("a"), Some(1)); // a is now the most recent
    c.put("c", 3); // evicts b
    assert_eq!(c.get("b"), None);
    assert_eq!(c.get("a"), Some(1));
    assert_eq!(c.get("c"), Some(3));
    assert_eq!(c.len(), 2);
}

#[test]
fn updating_does_not_evict() {
    let mut c = Lru::new(2);
    c.put("a", 1);
    c.put("b", 2);
    c.put("a", 10);
    assert_eq!(c.get("a"), Some(10));
    assert_eq!(c.get("b"), Some(2));
}
