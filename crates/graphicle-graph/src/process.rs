// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/extractors/fortran.py, graphify/llm.py
//! Native bounded subprocess execution for upstream command integrations.
use std::{
    io::{self, Read, Write},
    process::{Command, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

pub struct Output {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;

pub fn capture(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    capture_with_input(command, timeout, None)
}

pub fn capture_with_input(
    command: &mut Command,
    timeout: Duration,
    input: Option<Vec<u8>>,
) -> io::Result<Output> {
    capture_with_limit(command, timeout, input, DEFAULT_MAX_OUTPUT_BYTES)
}

pub fn capture_with_limit(
    command: &mut Command,
    timeout: Duration,
    input: Option<Vec<u8>>,
    max_bytes: usize,
) -> io::Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let writer = input.map(|bytes| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        std::thread::spawn(move || stdin.write_all(&bytes))
    });
    // Drain both pipes concurrently, including during the deadline wait,
    // capping each stream to `max_bytes` so noisy children cannot OOM us.
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let cap = (max_bytes as u64).saturating_add(1);
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(cap).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "subprocess stdout exceeded output byte limit",
            ));
        }
        Ok(bytes)
    });
    let err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.take(cap).read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "subprocess stderr exceeded output byte limit",
            ));
        }
        Ok(bytes)
    });
    let status = child.wait_timeout(timeout);
    if !matches!(status, Ok(Some(_))) {
        #[cfg(unix)]
        {
            // cpp can be a wrapper that spawns a compiler. Kill that command's
            // private process group so inherited output pipes cannot hang us.
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(child.id() as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    let stdout = out
        .join()
        .map_err(|_| io::Error::other("stdout reader panicked"))??;
    let stderr = err
        .join()
        .map_err(|_| io::Error::other("stderr reader panicked"))??;
    if let Some(writer) = writer {
        // communicate() tolerates a child closing stdin before consuming it.
        if let Err(error) = writer
            .join()
            .map_err(|_| io::Error::other("stdin writer panicked"))?
            && error.kind() != io::ErrorKind::BrokenPipe
            && matches!(status, Ok(Some(_)))
        {
            return Err(error);
        }
    }
    let Some(status) = status? else {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
    };
    Ok(Output {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[test]
    #[cfg(unix)]
    fn drains_both_streams_and_stops_timed_out_child() {
        let input = "stdin 😀 payload\n".repeat(20000).into_bytes();
        let echoed = capture_with_input(
            &mut Command::new("/bin/cat"),
            Duration::from_secs(5),
            Some(input.clone()),
        )
        .unwrap();
        assert!(echoed.success);
        assert_eq!(echoed.stdout, input);
        let result = capture(
            Command::new("/bin/sh").args([
                "-c",
                "i=0; while [ $i -lt 15000 ]; do echo out; echo err >&2; i=$((i+1)); done",
            ]),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(result.success);
        assert_eq!(result.stdout.len(), 60000);
        assert_eq!(result.stderr.len(), 60000);
        assert_eq!(
            capture(
                Command::new("/bin/sleep").arg("2"),
                Duration::from_millis(30)
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::TimedOut
        );
        let started = std::time::Instant::now();
        assert_eq!(
            capture(
                Command::new("/bin/sh").args(["-c", "sleep 10 & wait"]),
                Duration::from_millis(30)
            )
            .err()
            .unwrap()
            .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        let capped = capture_with_limit(
            Command::new("/bin/sh").args([
                "-c",
                "i=0; while [ $i -lt 500 ]; do echo 0123456789abcdef; i=$((i+1)); done",
            ]),
            Duration::from_secs(5),
            None,
            1024,
        );
        assert_eq!(capped.err().unwrap().kind(), io::ErrorKind::InvalidData);
    }
}
