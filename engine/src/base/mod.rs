//! Shared plumbing: paths, files, config, JSON and JS-string rules, tracing, versions, tier markers, processes,
//! and the programs the engine runs.

pub mod bounded;
pub mod clock;
pub mod config;
pub mod fsx;
pub mod json;
pub mod jsstr;
#[cfg(windows)]
pub mod no_inherit;
pub mod parsed_files;
pub mod paths;
pub mod places;
pub mod proc_exit;
pub mod procs;
pub mod program;
pub mod seams;
pub mod tier;
pub mod trace;
pub mod version;
pub mod watch;
