//! TEMPORARY diagnostics (remove before the final run): how deep a nested
//! file each language family extracts without exhausting a thread's stack
//! (8 MiB, the main thread; 32 MiB, an extraction worker), in this debug
//! build, with the depth limit off in the probe children.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const FAMILIES: &[(&str, &str, &str, &str, &str, &str)] = &[
    ("deep.py", "x = ", "(", "1", ")", "\n"),
    ("deep.js", "const x = ", "(", "1", ")", ";\n"),
    ("deep.ts", "const x: number = ", "(", "1", ")", ";\n"),
    ("deep.c", "int x = ", "(", "1", ")", ";\n"),
    ("deep.cpp", "int x = ", "(", "1", ")", ";\n"),
    ("Deep.java", "class Deep { int x = ", "(", "1", ")", "; }\n"),
    ("Deep.cs", "class Deep { int x = ", "(", "1", ")", "; }\n"),
    ("deep.go", "package deep\n\nvar x = ", "(", "1", ")", "\n"),
    ("deep.rs", "fn deep() { let _x = ", "(", "1", ")", "; }\n"),
    ("deep.rb", "x = ", "(", "1", ")", "\n"),
    ("deep.php", "<?php\n$x = ", "(", "1", ")", ";\n"),
    ("deep.sh", "", "( ", "true", " )", "\n"),
    ("deep.swift", "let x = ", "(", "1", ")", "\n"),
    (
        "deep.scala",
        "object Deep { val x = ",
        "(",
        "1",
        ")",
        " }\n",
    ),
    ("deep.lua", "local x = ", "(", "1", ")", "\n"),
    ("deep.json", "", "[", "1", "]", "\n"),
    ("deep.tf", "x = ", "(", "1", ")", "\n"),
];

fn nested(spec: &(&str, &str, &str, &str, &str, &str), n: usize) -> String {
    let (_, before, open, inner, close, after) = *spec;
    format!(
        "{before}{}{inner}{}{after}",
        open.repeat(n),
        close.repeat(n)
    )
}

fn run(root: &Path, paths: &[PathBuf]) -> Value {
    extract(
        paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join("graphicle-out")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn zz_diag_probe_child() {
    let Ok(spec) = std::env::var("GCI_DIAG_PROBE") else {
        return;
    };
    let parts: Vec<usize> = spec.split(':').map(|p| p.parse().unwrap()).collect();
    let fam = FAMILIES[parts[0]];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join(fam.0);
    std::fs::write(&path, nested(&fam, parts[1])).unwrap();
    let r = root.clone();
    let out = std::thread::Builder::new()
        .stack_size(parts[2] << 20)
        .spawn(move || run(&r, &[path]))
        .unwrap()
        .join()
        .unwrap();
    let nodes = out["nodes"].as_array().map_or(0, Vec::len);
    println!(
        "PROBE_NODES {nodes} DEPTH {} FAILED {}",
        graphicle::extractors::base::diag_tree_depth::deepest(),
        out["failed_sources"]
    );
}

fn depths(mb: usize) -> Vec<usize> {
    if mb == 8 {
        vec![250, 500, 750, 1000, 1250, 1500, 1750, 2000]
    } else {
        vec![2000, 3000, 4000, 6000, 8000, 10000, 12000]
    }
}

#[test]
fn zz_diag_probe_parent() {
    if std::env::var("GCI_DIAG_PROBE").is_ok() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let started = Instant::now();
    let mut table = String::from("family stack_mib last_ok_n depth_at_last_ok first_fail\n");
    'families: for (i, fam) in FAMILIES.iter().enumerate() {
        for mb in [8usize, 32] {
            let (mut last_ok, mut depth_ok, mut fail) = (0usize, String::new(), String::from("-"));
            for n in depths(mb) {
                if started.elapsed() > Duration::from_secs(1500) {
                    table.push_str("(time budget reached)\n");
                    break 'families;
                }
                let t = Instant::now();
                let mut child = Command::new(&exe)
                    .args([
                        "zz_diag_probe_child",
                        "--exact",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env("GCI_DIAG_PROBE", format!("{i}:{n}:{mb}"))
                    .env("GCI_DIAG_TREE_DEPTH", "probe")
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut timed_out = false;
                while child.try_wait().unwrap().is_none() {
                    if t.elapsed() > Duration::from_secs(90) {
                        let _ = child.kill();
                        timed_out = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let out = child.wait_with_output().unwrap();
                let stdout = String::from_utf8_lossy(&out.stdout);
                let line = stdout
                    .lines()
                    .find(|l| l.contains("PROBE_NODES"))
                    .unwrap_or("")
                    .to_string();
                if out.status.success() && !line.is_empty() && !timed_out {
                    last_ok = n;
                    depth_ok = format!("{line} ({:.1}s)", t.elapsed().as_secs_f64());
                } else {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let tail: String = stderr
                        .lines()
                        .filter(|l| l.contains("overflow") || l.contains("panicked"))
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let head =
                        |t: &str| t.chars().take(300).collect::<String>().replace('\n', " / ");
                    fail = format!(
                        "n={n} status={:?} timed_out={timed_out} {tail} STDOUT[{}] STDERR[{}]",
                        out.status.code(),
                        head(&stdout),
                        head(&stderr)
                    );
                    break;
                }
            }
            table.push_str(&format!("{} {mb} {last_ok} [{depth_ok}] {fail}\n", fam.0));
        }
    }
    panic!(
        "TREE DEPTH PROBE ({:.0}s)\n{table}",
        started.elapsed().as_secs_f64()
    );
}
