//! The session records the helper last parsed, each reused only while its file is the same version
//! ([`ParsedFiles`]; NOM-246). Reconcile, the sweep and the Antigravity settle tick share one, owned by the
//! helper's state and pruned to each sweep's listing.

use std::path::Path;
use std::rc::Rc;

use crate::base::parsed_files::ParsedFiles;
use crate::session::record::Record;

use super::sweep::RECORD_READ_LIMIT;

/// The parsed records by file name in `sessions/`. BOUND: [`RecordCache::retain_listed`] keeps only the
/// names the latest sweep listed; between two sweeps it holds at most one entry per file in the folder.
#[derive(Debug, Default)]
pub struct RecordCache {
    files: ParsedFiles<Rc<Record>>,
}

impl RecordCache {
    /// The record in `dir/name` exactly as [`Record::parse`] of a fresh read would give it: `None` when
    /// absent, unreadable, oversized, a link, or not a JSON object.
    pub fn read(&mut self, dir: &Path, name: &str) -> Option<Rc<Record>> {
        self.files.read(dir, name, RECORD_READ_LIMIT, |text| {
            Record::parse(text).map(Rc::new)
        })
    }

    /// Every `*.json` record in `dir` with its file stem, in `readdir` order (`readAllRecordEntries`):
    /// corrupt, half-written or unreadable files are skipped; no folder is no records.
    pub fn read_all(&mut self, dir: &Path) -> Vec<(String, Rc<Record>)> {
        let names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            // Exactly `.json`, case and all, as TypeScript's `endsWith(".json")`.
            .filter(|name| name.strip_suffix(".json").is_some())
            .collect();
        names
            .into_iter()
            .filter_map(|mut name| {
                let record = self.read(dir, &name)?;
                name.truncate(name.len() - ".json".len());
                Some((name, record))
            })
            .collect()
    }

    /// Drop every entry whose file the latest listing did not show.
    pub fn retain_listed(&mut self, names: &[String]) {
        self.files.retain_listed(names);
    }
}

#[cfg(test)]
// Unix only for now: records are owner-checked state files, not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn read_all_keeps_stems_of_json_records_only() {
        let dir = TestDir::new("rc-all");
        let rec = r#"{"pid":1,"ts":1}"#;
        std::fs::write(dir.path().join("a.json"), rec).unwrap();
        std::fs::write(dir.path().join("bad.json"), "{not json").unwrap();
        std::fs::write(dir.path().join("a.json.1.2.tmp"), rec).unwrap();
        std::fs::write(dir.path().join("a.hold"), rec).unwrap();
        let mut cache = RecordCache::default();
        let all: Vec<String> = cache
            .read_all(dir.path())
            .into_iter()
            .map(|(stem, _)| stem)
            .collect();
        assert_eq!(all, vec!["a".to_owned()]);
        assert_eq!(
            cache.read(dir.path(), "a.json").as_deref(),
            Record::parse(rec).as_ref()
        );
    }
}
