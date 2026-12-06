//! Development driver (never shipped): Codex's verdict on Nomo's hooks for a Codex home, and the content
//! hash (with its wall and CPU time) of any plugin folders, for the NOM-290 read-only check against a real
//! `config.toml`. Reads only; never writes the Codex home.
//!
//! `cargo run --release --example codex_trust -- <codex home> [<plugin folder>…]`

use std::io::Write as _;
use std::path::Path;
use std::time::Instant;

use nomo::agents::codex::trust::{check, plugin_content_hash};

/// User + system CPU of this process so far, from `getrusage` through `ps` (no `unsafe` here).
fn cpu_ms() -> Option<f64> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "time=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let (min, sec) = text.trim().split_once(':')?;
    Some((min.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?) * 1000.0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = std::io::stdout();
    let Some(home) = args.first() else {
        let _ = writeln!(
            std::io::stderr(),
            "usage: codex_trust <codex home> [<plugin folder>…]"
        );
        std::process::exit(2);
    };
    let started = Instant::now();
    let verdict = check(Path::new(home));
    let _ = writeln!(
        out,
        "verdict: {} ({:.1} ms)",
        verdict.as_str(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    for root in args.iter().skip(1) {
        let cpu0 = cpu_ms();
        let t0 = Instant::now();
        let hash = plugin_content_hash(Path::new(root));
        let wall = t0.elapsed().as_secs_f64() * 1000.0;
        let cpu = cpu_ms().zip(cpu0).map(|(b, a)| b - a);
        let _ = writeln!(
            out,
            "{root}: {} ({wall:.1} ms wall, cpu ≈ {} ms)",
            hash.unwrap_or_else(|e| format!("error: {e}")),
            cpu.map_or("?".to_owned(), |c| format!("{c:.0}"))
        );
    }
}
