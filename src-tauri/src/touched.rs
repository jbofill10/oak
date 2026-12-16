//! The files a conversation's own turns changed, read from its log.
//!
//! A discovery session works in a checkout it shares with the user and with
//! other sessions, so what the checkout holds is not all its doing. What its
//! turns changed is: each turn's end lists the files that differ between the
//! snapshots taken before and after it.

use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

/// What a conversation's turns changed, as far as its log has been read.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Touched {
    /// Bytes of the log read: up to the end of its last whole line.
    read: u64,
    /// Files changed by the turns that ended, from the repository root. A
    /// rename adds both of its paths.
    pub paths: BTreeSet<String>,
    /// The snapshot the turn still open started from.
    pub open: Option<String>,
}

impl Touched {
    /// Read what was added to the log at `path` since the last read. Logs
    /// run to many megabytes, so a log is read once and then only its tail.
    pub fn read(&mut self, path: &Path) -> std::io::Result<()> {
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() < self.read {
            // Not the log read before: start over.
            *self = Touched::default();
        }
        file.seek(SeekFrom::Start(self.read))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            // The end, or a line still being written.
            if n == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.read += n as u64;
            self.take(&line);
        }
    }

    fn take(&mut self, line: &[u8]) {
        // Nearly every line is the harness's; only Oak's turn events matter.
        if !std::str::from_utf8(line).is_ok_and(|l| l.contains("\"turn_")) {
            return;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line) else { return };
        if event["kind"] != "oak" {
            return;
        }
        let data = &event["data"];
        match data["type"].as_str() {
            Some("turn_start") => self.open = data["snapshot"].as_str().map(str::to_string),
            Some("turn_end") => {
                self.open = None;
                for file in data["files"].as_array().into_iter().flatten() {
                    for key in ["path", "old_path"] {
                        if let Some(path) = file[key].as_str() {
                            self.paths.insert(path.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn line(data: Value) -> String {
        format!("{}\n", serde_json::json!({ "session_id": "s", "seq": 1, "ts": 1, "kind": "oak", "data": data }))
    }

    #[test]
    fn the_turns_that_ended_name_their_files_and_an_open_one_its_snapshot() {
        let path = std::env::temp_dir().join(format!("oak-touched-{}.jsonl", crate::util::new_id()));
        let mut log = std::fs::File::create(&path).unwrap();
        write!(log, "{}", line(serde_json::json!({ "type": "turn_start", "turn": 1, "snapshot": "a" }))).unwrap();
        // A harness line that mentions a turn event is not one.
        writeln!(log, r#"{{"kind":"claude","data":{{"type":"turn_end","files":[{{"path":"nope"}}]}}}}"#).unwrap();
        let files = serde_json::json!([
            { "path": "src/a.rs", "old_path": null, "status": "modified" },
            { "path": "src/c.rs", "old_path": "src/b.rs", "status": "renamed" },
        ]);
        write!(log, "{}", line(serde_json::json!({ "type": "turn_end", "turn": 1, "from": "a", "to": "b", "files": files }))).unwrap();
        write!(log, "{}", line(serde_json::json!({ "type": "turn_start", "turn": 2, "snapshot": "b" }))).unwrap();
        log.flush().unwrap();

        let mut touched = Touched::default();
        touched.read(&path).unwrap();
        assert_eq!(touched.paths.iter().map(String::as_str).collect::<Vec<_>>(), ["src/a.rs", "src/b.rs", "src/c.rs"]);
        assert_eq!(touched.open.as_deref(), Some("b"));

        // A line still being written is left for the next read.
        let end = line(serde_json::json!({ "type": "turn_end", "turn": 2, "from": "b", "to": "c", "files": [{ "path": "d.rs" }] }));
        let (head, tail) = end.split_at(20);
        write!(log, "{head}").unwrap();
        log.flush().unwrap();
        touched.read(&path).unwrap();
        assert_eq!(touched.open.as_deref(), Some("b"));
        write!(log, "{tail}").unwrap();
        log.flush().unwrap();
        touched.read(&path).unwrap();
        assert!(touched.open.is_none());
        assert!(touched.paths.contains("d.rs"));

        // A turn without snapshots lists no files.
        write!(log, "{}", line(serde_json::json!({ "type": "turn_end", "turn": 3, "from": null, "to": null, "files": null }))).unwrap();
        log.flush().unwrap();
        touched.read(&path).unwrap();
        assert_eq!(touched.paths.len(), 4);

        // A shorter log is another one: it is read from the start.
        std::fs::write(&path, line(serde_json::json!({ "type": "turn_start", "turn": 1, "snapshot": "z" }))).unwrap();
        touched.read(&path).unwrap();
        assert!(touched.paths.is_empty());
        assert_eq!(touched.open.as_deref(), Some("z"));
        let _ = std::fs::remove_file(&path);
    }
}
