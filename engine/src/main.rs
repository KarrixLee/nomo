//! `nomo`: the Nomo plugin engine. One binary; the first argument is the entry name
//! (docs/rust-engine-plan.md section 3.1). This file holds the dispatch and nothing else.

mod activity;
mod agents;
mod base;
mod cli;
mod codex_bridge;
mod commands;
mod crypto;
mod focus;
mod helper;
mod hold;
mod hook;
mod lan;
mod opencode_bridge;
mod outbox;
mod presence;
mod session;
mod wire;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let entry = args.next();
    std::process::exit(cli::run(entry.as_deref().and_then(|s| s.to_str()), args));
}
