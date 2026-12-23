//! A failed fetch names its cause, not the URL: a redirect target can carry
//! a signed query.
use graphicle::security::{PinnedHttpTransport, Transport};
use std::net::TcpListener;
use std::time::Duration;

#[test]
fn a_failed_connection_does_not_echo_the_url() {
    // A port that was free a moment ago refuses the connection.
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let url = format!(
        "http://files.example:{}/x?X-Amz-Signature=5EC12E7",
        address.port()
    )
    .parse()
    .unwrap();
    let Err(error) = PinnedHttpTransport.get(&url, address, Duration::from_secs(5)) else {
        panic!("nothing listens there");
    };
    let text = error.to_string();
    assert!(text.contains("URLError"), "{text}");
    assert!(
        !text.contains("5EC12E7") && !text.contains("files.example"),
        "{text}"
    );
}
