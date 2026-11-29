//! `nomo`: the Nomo plugin engine. One binary; the first argument is the entry name
//! (docs/rust-engine-plan.md section 3.1). This file holds the dispatch and nothing else.

fn main() {
    let mut args = std::env::args_os().skip(1);
    let entry = args.next();
    std::process::exit(nomo::cli::run(
        entry.as_deref().and_then(|s| s.to_str()),
        args,
    ));
}
