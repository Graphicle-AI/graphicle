//! HTTPS clients, and connection errors that say why they failed.
//!
//! Every client trusts the WebPKI roots bundled with the program and the
//! operating system's certificate authorities: the Windows certificate store,
//! the macOS keychains, or the system bundle on Linux and other Unix systems.
//! When `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, the certificates there are
//! read instead of the system's. A certificate authority of a company network
//! that curl and browsers trust is therefore trusted here too.

/// A client from `configure`, which sets everything except the roots and the
/// proxies of the environment ([`proxies`]). When the system's roots cannot
/// be used (the store holds no certificate that parses), the client is built
/// again with the bundled roots alone, so it still reaches servers with
/// public certificates.
pub fn client(
    configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> reqwest::Result<reqwest::Client> {
    let builder = || {
        proxies(&environment).into_iter().fold(
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
            |builder, proxy| builder.proxy(proxy),
        )
    };
    configure(builder())
        .build()
        .or_else(|_| configure(builder().tls_built_in_native_certs(false)).build())
}

/// [`client`] for the blocking API.
pub fn blocking_client(
    configure: impl Fn(reqwest::blocking::ClientBuilder) -> reqwest::blocking::ClientBuilder,
) -> reqwest::Result<reqwest::blocking::Client> {
    let builder = || {
        proxies(&environment).into_iter().fold(
            reqwest::blocking::Client::builder().redirect(reqwest::redirect::Policy::none()),
            |builder, proxy| builder.proxy(proxy),
        )
    };
    configure(builder())
        .build()
        .or_else(|_| configure(builder().tls_built_in_native_certs(false)).build())
}

fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// This computer's own addresses, in the form of `NO_PROXY`.
const LOOPBACK: &str = "localhost,127.0.0.0/8,::1,::ffff:127.0.0.0/104";

/// The proxies that `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`
/// name, as reqwest reads them, except that a request to this computer never
/// goes through one: a model server here is asked over plain HTTP, and the
/// proxy would read the question, the source text and the key. None when no
/// proxy is named, or when one is written in a form reqwest does not take
/// here; reqwest then reads the environment itself, as it does without this.
fn proxies(variable: &dyn Fn(&str) -> Option<String>) -> Vec<reqwest::Proxy> {
    // A web server sets it for a program it starts, with HTTP_PROXY from the
    // request: reqwest then uses no proxy.
    if variable("REQUEST_METHOD").is_some() {
        return Vec::new();
    }
    let first = |names: [&str; 2]| {
        names
            .into_iter()
            .find_map(variable)
            .map(|value| value.trim().to_string())
            .unwrap_or_default()
    };
    let all = first(["ALL_PROXY", "all_proxy"]);
    let direct = format!("{LOOPBACK},{}", first(["NO_PROXY", "no_proxy"]));
    let mut found = Vec::new();
    for (names, secure) in [
        (["HTTP_PROXY", "http_proxy"], false),
        (["HTTPS_PROXY", "https_proxy"], true),
    ] {
        let own = first(names);
        let address = if own.is_empty() { &all } else { &own };
        if address.is_empty() {
            continue;
        }
        let proxy = if secure {
            reqwest::Proxy::https(address.as_str())
        } else {
            reqwest::Proxy::http(address.as_str())
        };
        let Ok(proxy) = proxy else {
            return Vec::new();
        };
        found.push(proxy.no_proxy(reqwest::NoProxy::from_string(&direct)));
    }
    found
}

/// What to do when a server's certificate is refused.
pub const CERTIFICATE_HINT: &str = "If a private certificate authority issued the server's certificate, install that CA in the system trust store, or set SSL_CERT_FILE to a PEM file that holds it.";

/// The causes under a failed request, joined by ": ", for example
/// `client error (Connect): invalid peer certificate: UnknownIssuer`; empty
/// when there is none. reqwest's own message, which names the URL, is left
/// out.
pub fn causes(error: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut next = std::error::Error::source(error);
    while let Some(cause) = next {
        let text = cause.to_string();
        if !text.is_empty() && parts.last() != Some(&text) {
            parts.push(text);
        }
        next = cause.source();
    }
    parts.join(": ")
}

/// Whether an error's text says that the server's certificate was refused.
pub fn certificate_refused(text: &str) -> bool {
    text.contains("invalid peer certificate") || text.contains("UnknownIssuer")
}

/// `text`, followed by [`CERTIFICATE_HINT`] when the server's certificate
/// was refused.
pub fn with_hint(text: String) -> String {
    if certificate_refused(&text) {
        format!("{}. {CERTIFICATE_HINT}", text.trim_end_matches('.'))
    } else {
        text
    }
}

/// A failed request for people: reqwest's message, whose URL keeps no
/// credentials, query or fragment, then the [`causes`], with
/// [`CERTIFICATE_HINT`] when the server's certificate was refused.
pub fn describe(mut error: reqwest::Error) -> String {
    if let Some(url) = error.url_mut() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.set_query(None);
        url.set_fragment(None);
    }
    let mut text = error.to_string();
    let causes = causes(&error);
    if !causes.is_empty() {
        text = format!("{text}: {causes}");
    }
    with_hint(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_follows_a_refused_certificate_only() {
        let refused = with_hint(
            "error sending request: client error (Connect): invalid peer certificate: UnknownIssuer"
                .into(),
        );
        assert!(refused.ends_with(&format!("UnknownIssuer. {CERTIFICATE_HINT}")));
        let refused_connection = "error sending request: client error (Connect): tcp connect error: Connection refused (os error 111)";
        assert_eq!(with_hint(refused_connection.into()), refused_connection);
    }

    #[test]
    fn a_client_builds_with_the_system_roots_and_the_bundled_roots() {
        assert!(client(|builder| builder).is_ok());
        assert!(blocking_client(|builder| builder).is_ok());
    }
}

#[cfg(test)]
mod proxy_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Duration,
    };

    /// A server that answers `said` to every request; its address.
    fn answering(said: &'static str) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buffer[..n]),
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{said}",
                    said.len()
                );
            }
        });
        address
    }

    #[test]
    fn a_request_to_this_computer_goes_through_no_proxy() {
        let (server, proxy) = (answering("server"), answering("proxy"));
        let port = server.port();
        let ask = |variables: &[(&str, String)], url: &str| {
            let variable = |name: &str| {
                variables
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, value)| value.clone())
            };
            let found = proxies(&variable);
            assert_eq!(found.is_empty(), variables.is_empty());
            // Without a proxy of ours, none at all: this test's own
            // environment may name one.
            let builder = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20));
            let client = found
                .into_iter()
                .fold(builder, |builder, proxy| builder.proxy(proxy))
                .build()
                .unwrap();
            client.get(url).send().and_then(|answer| answer.text()).ok()
        };
        let named = format!("http://{proxy}");
        for variables in [
            vec![("HTTP_PROXY", named.clone())],
            vec![("http_proxy", named.clone())],
            // Written without a scheme, as curl takes it too.
            vec![("ALL_PROXY", proxy.to_string())],
            vec![
                ("ALL_PROXY", named.clone()),
                ("NO_PROXY", "direct.invalid".to_string()),
            ],
        ] {
            for host in ["127.0.0.1", "localhost"] {
                assert_eq!(
                    ask(&variables, &format!("http://{host}:{port}/")).as_deref(),
                    Some("server"),
                    "{variables:?}: {host}"
                );
            }
            assert_eq!(
                ask(&variables, "http://elsewhere.invalid/").as_deref(),
                Some("proxy"),
                "{variables:?}"
            );
        }
        // The user's own exceptions hold as before.
        let excepted = vec![
            ("HTTP_PROXY", named.clone()),
            ("no_proxy", "elsewhere.invalid".to_string()),
        ];
        assert_eq!(ask(&excepted, "http://elsewhere.invalid/"), None);
        assert_eq!(
            ask(&[], &format!("http://127.0.0.1:{port}/")).as_deref(),
            Some("server")
        );
        let started_by_a_web_server = |name: &str| match name {
            "REQUEST_METHOD" => Some("GET".to_string()),
            "HTTP_PROXY" => Some(named.clone()),
            _ => None,
        };
        assert!(proxies(&started_by_a_web_server).is_empty());
    }
}
