use config::{parse, ConfigError};

#[test]
fn parses() {
    let map = parse("# server\nport = 8080\nhost=localhost\n").unwrap();
    assert_eq!(map["port"], "8080");
    assert_eq!(map["host"], "localhost");
}

#[test]
fn typed_errors() {
    assert_eq!(parse("host = x"), Err(ConfigError::Missing("port".into())));
    assert_eq!(parse("port = 0"), Err(ConfigError::InvalidPort("0".into())));
    assert_eq!(parse("port = 80\noops"), Err(ConfigError::Syntax { line: 2 }));
}

#[test]
fn messages() {
    assert_eq!(ConfigError::Missing("port".into()).to_string(), "missing key: port");
    assert_eq!(ConfigError::InvalidPort("x".into()).to_string(), "invalid port: x");
    assert_eq!(ConfigError::Syntax { line: 3 }.to_string(), "line 3: expected key = value");
}
