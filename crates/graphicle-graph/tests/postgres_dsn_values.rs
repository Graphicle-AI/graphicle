//! The values of a PostgreSQL connection string reach libpq as they were
//! given. libpq reads `\x` as `x`, and in an address `%20`, not `+`, as a
//! space.
use graphicle::pg_introspect::validate_pg_dsn;

#[test]
fn an_escape_outside_quotes_is_read_once() {
    for (given, kept) in [
        (r"password=a\ b", "password='a b'"),
        (r"password=a\'b", r"password='a\'b'"),
        (r"password=a\\b", r"password='a\\b'"),
        (r"password='a\'b'", r"password='a\'b'"),
        (r"password=\é", "password=é"),
        ("password=plain", "password=plain"),
    ] {
        let dsn = validate_pg_dsn(&format!("host=localhost {given} dbname=x")).unwrap();
        assert!(dsn.contains(&format!(" {kept} dbname=x")), "{given}: {dsn}");
    }
}

#[test]
fn a_space_in_an_address_stays_a_space() {
    let dsn = validate_pg_dsn(
        "postgresql://u@localhost/x?application_name=my%20app&password=a+b%2Bc%26d",
    )
    .unwrap();
    assert!(dsn.contains("application_name=my%20app&"), "{dsn}");
    assert!(dsn.contains("password=a%2Bb%2Bc%26d&"), "{dsn}");
}
