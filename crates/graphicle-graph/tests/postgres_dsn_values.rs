//! The values of a PostgreSQL connection string reach libpq as they were
//! given. libpq reads `\x` as `x`, and in an address `%20`, not `+`, as a
//! space.
use graphicle::pg_introspect::{validate_pg_dsn, validate_pg_dsn_with};

/// Without TLS a server on another machine is read only with the user's
/// leave, which the message names. The leave opens nothing else.
#[test]
fn plaintext_to_another_machine_needs_the_users_leave() {
    for dsn in [
        "postgres://u:p@10.0.0.5/db",
        "postgres://u:p@10.0.0.5/db?sslmode=disable",
        "host=10.0.0.5 dbname=db",
        "host=10.0.0.5 dbname=db sslmode=prefer",
    ] {
        let refused = validate_pg_dsn_with(dsn, false).unwrap_err().to_string();
        assert!(
            refused.contains("GRAPHICLE_DATABASE_ALLOW_PLAINTEXT=1"),
            "{dsn}: {refused}"
        );
        let kept = validate_pg_dsn_with(dsn, true).unwrap();
        assert!(kept.contains("10.0.0.5"), "{dsn}: {kept}");
        assert!(!kept.contains("sslmode=require"), "{dsn}: {kept}");
    }
    for dsn in [
        "postgres://u:p@169.254.169.254/db",
        "host=169.254.169.254 dbname=db",
        "host=10.0.0.5 dbname=db service=x",
    ] {
        assert!(validate_pg_dsn_with(dsn, true).is_err(), "{dsn}");
    }
}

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
