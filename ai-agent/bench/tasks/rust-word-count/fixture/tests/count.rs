use word_count::word_count;

#[test]
fn spaces() {
    assert_eq!(word_count("one two  three"), 3);
}

#[test]
fn tabs_and_newlines() {
    assert_eq!(word_count("one\ttwo\nthree\r\nfour"), 4);
}

#[test]
fn empty() {
    assert_eq!(word_count("   \n "), 0);
}
