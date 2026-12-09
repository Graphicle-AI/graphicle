//! TEMPORARY diagnostics (remove before the final run): how deep a nested
//! file of each family (and each compound nesting) extracts on a
//! live-watch / worker thread (`graphicle::par::spawn_parse_thread`,
//! 32 MiB) in this debug build, with the depth limit off in the probe
//! children. The parent fails on purpose to print its table.
use graphicle::api::{ExtractOptions, extract};
use std::process::Command;
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[path = "support/deep_nesting.rs"]
mod deep;
use deep::{COMPOUND, FAMILIES, Spec, depth_of, nested, steps_within};

const EXTRA: &[Spec] = &[
    ("deep.json", "", "[", "1", "]", "\n"),
    ("deep.tf", "x = ", "(", "1", ")", "\n"),
];

fn spec(kind: &str, i: usize) -> Spec {
    match kind {
        "f" => FAMILIES[i],
        "e" => EXTRA[i],
        _ => COMPOUND[i],
    }
}

#[test]
fn zz_diag_probe_child() {
    let Ok(arg) = std::env::var("GCI_DIAG_PROBE") else {
        return;
    };
    let parts: Vec<&str> = arg.split(':').collect();
    let s = spec(parts[0], parts[1].parse().unwrap());
    let steps: usize = parts[2].parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join(s.0);
    std::fs::write(&path, nested(&s, steps)).unwrap();
    let r = root.clone();
    let out = graphicle::par::spawn_parse_thread("probe", move || {
        extract(
            &[path],
            &ExtractOptions {
                root: Some(r.clone()),
                cache_root: Some(r.join("graphicle-out")),
                use_cache: false,
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap()
    })
    .unwrap()
    .join()
    .unwrap();
    let nodes = out["nodes"].as_array().map_or(0, Vec::len);
    println!(
        "PROBE_OK depth={} nodes={nodes} failed={}",
        graphicle::extractors::base::diag_tree_depth::deepest(),
        out["failed_sources"]
    );
}

#[test]
fn zz_diag_probe_parent() {
    if std::env::var("GCI_DIAG_PROBE").is_ok() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let started = Instant::now();
    let mut table = String::from("spec target steps | last_ok | first_fail\n");
    let mut all: Vec<(&str, usize, Spec)> = vec![];
    // Measured in run 796941705809335: brackets and Rust/Go compounds pass
    // 2,000; JavaScript compounds overflow there. Now the compounds the
    // JavaScript/TypeScript and Python walkers take, finer.
    for (i, s) in COMPOUND.iter().enumerate() {
        if [".js", ".ts", ".py"].iter().any(|e| s.0.ends_with(e)) {
            all.push(("c", i, *s));
        }
    }
    let _ = (FAMILIES, EXTRA);
    // Compound first: they are the open question.
    all.sort_by_key(|(k, _, _)| *k != "c");
    'specs: for (kind, i, s) in all {
        let mut last_ok = String::from("-");
        let mut fail = String::from("-");
        for target in [600usize, 800, 1000, 1200, 1400, 1600, 1800, 2000] {
            if started.elapsed() > Duration::from_secs(2400) {
                table.push_str("(time budget reached)\n");
                break 'specs;
            }
            let steps = if kind == "c" {
                steps_within(&s, target)
            } else {
                target
            };
            let per = if kind == "c" {
                format!(" per_step={:.2}", depth_of(&s, steps) as f64 / steps as f64)
            } else {
                String::new()
            };
            let t = Instant::now();
            let mut child = Command::new(&exe)
                .args([
                    "zz_diag_probe_child",
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("GCI_DIAG_PROBE", format!("{kind}:{i}:{steps}"))
                .env("GCI_DIAG_TREE_DEPTH", "probe")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut timed_out = false;
            while child.try_wait().unwrap().is_none() {
                if t.elapsed() > Duration::from_secs(180) {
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
                .find(|l| l.contains("PROBE_OK"))
                .unwrap_or("")
                .to_string();
            if out.status.success() && !line.is_empty() && !timed_out {
                last_ok = format!(
                    "target={target} steps={steps}{per} {line} ({:.1}s)",
                    t.elapsed().as_secs_f64()
                );
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let tail: String = stderr
                    .lines()
                    .filter(|l| l.contains("overflow") || l.contains("panicked"))
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" | ");
                fail = format!(
                    "target={target} steps={steps}{per} status={:?} timed_out={timed_out} {tail}",
                    out.status.code()
                );
                break;
            }
        }
        table.push_str(&format!("{} | {last_ok} | {fail}\n", s.0));
    }
    panic!(
        "STACK PROBE ({:.0}s)\n{table}",
        started.elapsed().as_secs_f64()
    );
}
