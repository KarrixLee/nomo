//! The KERN_PROCARGS2 parser next to the engine's one unsafe call: never panics, and every argument it
//! returns lies inside the input, after the argc word, and holds no NUL (so nothing past the argv region,
//! such as the environment, can be returned as if it were an argument).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some(args) = nomo::base::procs::macos_argv::parse_procargs2(data) else { return };
    let start = data.as_ptr() as usize;
    let declared = i32::from_ne_bytes(data[..4].try_into().unwrap());
    assert_eq!(args.len(), usize::try_from(declared).unwrap());
    let mut last_end = start + 4;
    for arg in &args {
        let at = arg.as_ptr() as usize;
        assert!(at >= last_end && at + arg.len() < start + data.len(), "argument outside the argv region");
        assert!(!arg.contains(&0));
        assert_eq!(data[at - start + arg.len()], 0, "every argument is NUL-terminated in the input");
        last_end = at + arg.len() + 1;
    }
});
