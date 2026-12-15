//! `nomo`: the Nomo plugin engine. One binary; the first argument is the entry name
//! (docs/rust-engine-plan.md section 3.1). This file holds the dispatch and nothing else.

fn main() {
    // Windows (NOM-328): no child of ours inherits the pipes our caller reads (`base::no_inherit`). First, while
    // this is the only thread, so no spawn anywhere can race it.
    #[cfg(windows)]
    nomo::base::no_inherit::keep_std_handles_from_children();
    let mut args = std::env::args_os().skip(1);
    let entry = args.next();
    std::process::exit(nomo::cli::run(
        entry.as_deref().and_then(|s| s.to_str()),
        args,
    ));
}
