//! A session record file: parse, read every accessor, rewrite, and the rewrite must parse again to the
//! same text (a record never changes on its second rewrite).
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::session::record::Record;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Some(record) = Record::parse(text) else { return };
    let _ = (record.pid(), record.ts(), record.op(), record.prio(), record.blob(), record.agent(), record.folder_pin());
    let _ = (record.done_pending(), record.update_pending(), record.last_env_ts(), record.origin());
    let Ok(once) = record.to_json() else { return };
    let again = Record::parse(&once).map(|r| r.to_json());
    assert_eq!(again.and_then(Result::ok).as_deref(), Some(once.as_str()), "a rewrite is not stable");
});
