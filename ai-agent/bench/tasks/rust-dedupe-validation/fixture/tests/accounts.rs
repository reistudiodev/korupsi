use accounts::*;

#[test]
fn valid_names() {
    assert_eq!(create_user(" ana "), Ok("user:ana".into()));
    assert_eq!(create_team("core"), Ok("team:core".into()));
    assert_eq!(rename("a", "b"), Ok("a -> b".into()));
}

#[test]
fn invalid_names() {
    let long = "x".repeat(33);
    for f in [create_user as fn(&str) -> Result<String, String>, create_team] {
        assert_eq!(f("  "), Err("name must not be empty".into()));
        assert_eq!(f(&long), Err("name is too long".into()));
    }
    assert_eq!(rename("a", ""), Err("name must not be empty".into()));
}
