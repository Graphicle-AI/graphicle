//! A server whose request slots are all taken still answers its health check.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_busy_server_still_answers_its_health_check() {
    struct Stop(std::process::Child);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    crate::child_env::home(&mut command, dir.path())
        .current_dir(dir.path())
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["serve", "--port", "0"])
        .env("GRAPHICLE_HTTP_MAX_CONCURRENT", "16")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut server = Stop(crate::fork_guard::spawn(&mut command).unwrap());
    let mut stderr = BufReader::new(server.0.stderr.take().unwrap());
    let mut address = None;
    let mut line = String::new();
    while address.is_none() && stderr.read_line(&mut line).unwrap() > 0 {
        address = line
            .trim()
            .strip_prefix("Graphicle is ready at http://")
            .map(str::to_owned);
        line.clear();
    }
    let address = address.expect("serve printed its address");
    let ask = |head: &str| {
        let mut stream = TcpStream::connect(&address).unwrap();
        stream
            .write_all(format!("{head}\r\nHost: {address}\r\n").as_bytes())
            .unwrap();
        stream
    };
    let answer = |path: &str| {
        let mut stream = ask(&format!("GET {path} HTTP/1.1"));
        stream.write_all(b"Connection: close\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    };
    // Sixteen requests whose bodies never arrive hold every slot.
    let _held: Vec<TcpStream> = (0..16)
        .map(|_| {
            let mut stream = ask("POST /api/workspaces HTTP/1.1");
            stream
                .write_all(b"Content-Type: application/json\r\nContent-Length: 100\r\n\r\n")
                .unwrap();
            stream
        })
        .collect();
    let began = Instant::now();
    loop {
        let reply = answer("/");
        if reply.starts_with("HTTP/1.1 503") {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(60), "{reply}");
    }
    let reply = answer("/health");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
}
