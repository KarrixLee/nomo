//! The KERN_PROCARGS2 parser next to the engine's one unsafe call: never panics, and every argument it
//! returns lies inside the input, after the argc word, and holds no NUL (so nothing past the argv region,
//! such as the environment, can be returned as if it were an argument). argv[0] starts exactly at the
//! aligned offset after the exec path, every byte before it is NUL padding, and the arguments are
//! contiguous: the first argc strings from there, never one more (plan 5.6 D17).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some(args) = nomo::base::procs::macos_argv::parse_procargs2(data) else { return };
    let start = data.as_ptr() as usize;
    let declared = i32::from_ne_bytes(data[..4].try_into().unwrap());
    assert_eq!(args.len(), usize::try_from(declared).unwrap());
    let path_end = 4 + data[4..].iter().position(|b| *b == 0).unwrap();
    let argv_start = 4 + (path_end - 4 + 1).next_multiple_of(8);
    if !args.is_empty() {
        assert!(data[path_end..argv_start].iter().all(|b| *b == 0), "padding is all NUL");
    }
    let mut next = start + argv_start;
    for arg in &args {
        let at = arg.as_ptr() as usize;
        assert_eq!(at, next, "arguments are contiguous from the aligned offset");
        assert!(at + arg.len() < start + data.len(), "argument outside the input");
        assert!(!arg.contains(&0));
        assert_eq!(data[at - start + arg.len()], 0, "every argument is NUL-terminated in the input");
        next = at + arg.len() + 1;
    }
});
