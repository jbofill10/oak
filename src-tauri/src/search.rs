//! Text search across session logs.
//!
//! A log is mostly tool output, which is noise when looking for a
//! conversation. The index keeps what a person would remember instead: their
//! prompts, the assistant's prose, the commands it ran and the files it edited.
//! Logs only grow, so each one is read once and then topped up from where the
//! last read stopped.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Snippets returned per session; the rest are only counted.
const PER_SESSION: usize = 3;
/// Characters of context kept before and after a match.
const BEFORE: usize = 48;
const AFTER: usize = 132;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Role {
    User,
    Assistant,
    Command,
    File,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Command => "command",
            Role::File => "file",
        }
    }

    /// What someone searching is most likely after comes first.
    fn weight(self) -> u8 {
        match self {
            Role::User => 3,
            Role::Assistant => 2,
            Role::Command | Role::File => 1,
        }
    }
}

struct Entry {
    seq: u64,
    ts: u64,
    turn: u32,
    role: Role,
    /// The tool call a command or path belongs to.
    tool: Option<String>,
    text: String,
    lower: String,
}

#[derive(Default)]
struct Doc {
    /// Bytes of the log already read.
    offset: u64,
    turn: u32,
    entries: Vec<Entry>,
}

#[derive(Serialize, Debug)]
pub struct Hit {
    pub seq: u64,
    pub ts: u64,
    pub turn: u32,
    pub role: &'static str,
    pub tool: Option<String>,
    pub snippet: String,
}

#[derive(Serialize, Debug)]
pub struct SessionHits {
    pub session_id: String,
    pub total: usize,
    pub hits: Vec<Hit>,
}

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    ts: u64,
    #[serde(borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    data: &'a RawValue,
}

/// Enough of a harness event to tell whether the rest is worth parsing.
/// Tool results are most of a log and are skipped without being built.
#[derive(Deserialize)]
struct Peek<'a> {
    #[serde(borrow, default, rename = "type")]
    ty: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    method: Option<Cow<'a, str>>,
}

impl Doc {
    /// Read whatever the log gained since the last call.
    fn refresh(&mut self, path: &Path) {
        let Ok(mut file) = std::fs::File::open(path) else {
            *self = Doc::default();
            return;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            // Not the log that was read before.
            *self = Doc::default();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut buf = Vec::with_capacity((len - self.offset) as usize);
        if file.read_to_end(&mut buf).is_err() {
            return;
        }
        // A line still being written is left for the next pass.
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else { return };
        for line in buf[..end].split(|&b| b == b'\n') {
            if let Ok(line) = std::str::from_utf8(line) {
                self.ingest(line);
            }
        }
        self.offset += end as u64 + 1;
    }

    fn ingest(&mut self, line: &str) {
        let Ok(line) = serde_json::from_str::<Line>(line) else { return };
        let raw = line.data.get();
        let at = (line.seq, line.ts);
        match line.kind.as_ref() {
            "in" => {
                let Ok(d) = serde_json::from_str::<Value>(raw) else { return };
                if d["type"] == "user" {
                    self.add(at, Role::User, None, d["text"].as_str());
                }
            }
            "oak" => {
                let Ok(d) = serde_json::from_str::<Value>(raw) else { return };
                if d["type"] == "turn_start" {
                    self.turn = d["turn"].as_u64().unwrap_or(0) as u32;
                }
            }
            "h" => {
                let Ok(peek) = serde_json::from_str::<Peek>(raw) else { return };
                let claude = peek.ty.as_deref() == Some("assistant");
                let codex = peek.ty.is_none() && peek.method.as_deref() == Some("item/completed");
                if !claude && !codex {
                    return;
                }
                let Ok(d) = serde_json::from_str::<Value>(raw) else { return };
                if claude {
                    self.claude(at, &d);
                } else {
                    self.codex(at, &d);
                }
            }
            _ => {}
        }
    }

    fn claude(&mut self, at: (u64, u64), d: &Value) {
        // Subagent messages sit folded inside the call that started them, and
        // the output of a local slash command is not conversation.
        if !d["parent_tool_use_id"].is_null()
            || d.get("local_command_run").is_some()
            || d.get("local_command_source").is_some()
        {
            return;
        }
        let Some(blocks) = d["message"]["content"].as_array() else { return };
        for block in blocks {
            match block["type"].as_str() {
                Some("text") => self.add(at, Role::Assistant, None, block["text"].as_str()),
                Some("tool_use") => {
                    let id = block["id"].as_str();
                    let input = &block["input"];
                    match block["name"].as_str().unwrap_or("") {
                        "Bash" => self.add(at, Role::Command, id, input["command"].as_str()),
                        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                            let path = input["file_path"].as_str().or(input["notebook_path"].as_str());
                            self.add(at, Role::File, id, path);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn codex(&mut self, at: (u64, u64), d: &Value) {
        let item = &d["params"]["item"];
        let id = item["id"].as_str();
        match item["type"].as_str() {
            Some("agentMessage") => self.add(at, Role::Assistant, None, item["text"].as_str()),
            Some("commandExecution") => self.add(at, Role::Command, id, item["command"].as_str()),
            Some("fileChange") => {
                for change in item["changes"].as_array().into_iter().flatten() {
                    self.add(at, Role::File, id, change["path"].as_str());
                }
            }
            _ => {}
        }
    }

    fn add(&mut self, (seq, ts): (u64, u64), role: Role, tool: Option<&str>, text: Option<&str>) {
        // One line of text makes a snippet as it is, and lets a query match across line breaks.
        let text = text.unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return;
        }
        let lower = text.to_lowercase();
        self.entries.push(Entry { seq, ts, turn: self.turn, role, tool: tool.map(str::to_string), text, lower });
    }

    /// Entries that contain every term, best first.
    fn matches(&self, terms: &[String]) -> Vec<&Entry> {
        let mut seen = HashSet::new();
        let mut found: Vec<&Entry> = self
            .entries
            .iter()
            .rev()
            .filter(|e| terms.iter().all(|t| e.lower.contains(t.as_str())))
            // The same command or path tends to repeat; the latest stands for all of them.
            .filter(|e| matches!(e.role, Role::User | Role::Assistant) || seen.insert((e.role, e.lower.as_str())))
            .collect();
        // Stable, so the newest stays first among equals.
        found.sort_by_key(|e| std::cmp::Reverse(e.role.weight()));
        found
    }
}

fn snippet(entry: &Entry, terms: &[String]) -> String {
    let at = terms.iter().filter_map(|t| entry.lower.find(t.as_str())).min().unwrap_or(0);
    // Lowercasing can change a string's length, so count characters rather than bytes.
    let at = entry.lower[..at].chars().count();
    let total = entry.text.chars().count();
    let start = at.saturating_sub(BEFORE);
    let end = (at + AFTER).min(total);
    let mut out: String = entry.text.chars().skip(start).take(end - start).collect();
    if start > 0 {
        // Start on a whole word when one begins nearby.
        if let Some(space) = out.char_indices().take(16).find(|(_, c)| *c == ' ').map(|(i, _)| i) {
            out.drain(..=space);
        }
        out.insert(0, '…');
    }
    if end < total {
        out.push('…');
    }
    out
}

#[derive(Default)]
pub struct Index(Mutex<HashMap<String, Doc>>);

impl Index {
    /// Sessions whose conversation contains every word of `query`, in the
    /// order given. An empty query only brings the index up to date.
    pub fn search(&self, logs: &[(String, PathBuf)], query: &str) -> Vec<SessionHits> {
        let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
        let mut docs = self.0.lock().unwrap();
        docs.retain(|id, _| logs.iter().any(|(known, _)| known == id));
        let mut out = Vec::new();
        for (id, path) in logs {
            let doc = docs.entry(id.clone()).or_default();
            doc.refresh(path);
            if terms.is_empty() {
                continue;
            }
            let found = doc.matches(&terms);
            if found.is_empty() {
                continue;
            }
            out.push(SessionHits {
                session_id: id.clone(),
                total: found.len(),
                hits: found
                    .iter()
                    .take(PER_SESSION)
                    .map(|e| Hit {
                        seq: e.seq,
                        ts: e.ts,
                        turn: e.turn,
                        role: e.role.name(),
                        tool: e.tool.clone(),
                        snippet: snippet(e, &terms),
                    })
                    .collect(),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    struct Log(PathBuf, u64);

    impl Log {
        fn new() -> Self {
            Log(std::env::temp_dir().join(format!("oak-search-{}.jsonl", crate::util::new_id())), 0)
        }

        fn push(&mut self, kind: &str, data: Value) {
            self.1 += 1;
            let line = json!({ "session_id": "s", "seq": self.1, "ts": 1000 + self.1, "kind": kind, "data": data });
            self.raw(&format!("{line}\n"));
        }

        fn raw(&self, text: &str) {
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.0).unwrap();
            file.write_all(text.as_bytes()).unwrap();
        }

        fn search(&self, index: &Index, query: &str) -> Vec<SessionHits> {
            index.search(&[("s".to_string(), self.0.clone())], query)
        }
    }

    impl Drop for Log {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn assistant(blocks: Value) -> Value {
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": blocks } })
    }

    #[test]
    fn finds_prompts_prose_commands_and_files() {
        let mut log = Log::new();
        log.push("oak", json!({ "type": "turn_start", "turn": 1 }));
        log.push("in", json!({ "type": "user", "text": "Fix the flaky\nretry test" }));
        log.push(
            "h",
            assistant(json!([
                { "type": "text", "text": "The retry loop never resets its Backoff." },
                { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "cargo test retry" } },
                { "type": "tool_use", "id": "t2", "name": "Edit", "input": { "file_path": "/repo/src/retry.rs" } },
                { "type": "tool_use", "id": "t3", "name": "Read", "input": { "file_path": "/repo/src/unrelated.rs" } },
            ])),
        );
        // Tool output is not indexed.
        log.push("h", json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "content": "retry noise" }] } }));
        let index = Index::default();

        let hits = &log.search(&index, "RETRY")[0];
        assert_eq!(hits.total, 4);
        let roles: Vec<_> = hits.hits.iter().map(|h| h.role).collect();
        // Prompts, then prose, then tool calls with the latest first.
        assert_eq!(roles, ["user", "assistant", "file"]);
        assert_eq!(hits.hits[0].snippet, "Fix the flaky retry test");
        assert_eq!((hits.hits[0].seq, hits.hits[0].turn), (2, 1));
        assert_eq!(hits.hits[2].tool.as_deref(), Some("t2"));
        assert_eq!(log.search(&index, "cargo")[0].hits[0].tool.as_deref(), Some("t1"));

        // Every word has to be in the same message, in any order.
        assert_eq!(log.search(&index, "backoff retry")[0].hits[0].role, "assistant");
        assert!(log.search(&index, "backoff flaky").is_empty());
        assert!(log.search(&index, "unrelated").is_empty());
        assert!(log.search(&index, "noise").is_empty());
        assert!(log.search(&index, "  ").is_empty());
    }

    #[test]
    fn skips_subagents_and_local_commands_and_reads_codex() {
        let mut log = Log::new();
        log.push("h", json!({ "type": "assistant", "parent_tool_use_id": "t9", "message": { "content": [{ "type": "text", "text": "needle one" }] } }));
        log.push("h", json!({ "type": "assistant", "local_command_run": {}, "message": { "content": [{ "type": "text", "text": "needle two" }] } }));
        log.push("h", json!({ "method": "item/completed", "params": { "item": { "type": "agentMessage", "id": "a", "text": "needle three" } } }));
        log.push("h", json!({ "method": "item/completed", "params": { "item": { "type": "commandExecution", "id": "c", "command": "grep needle" } } }));
        log.push("h", json!({ "method": "item/started", "params": { "item": { "type": "agentMessage", "id": "b", "text": "needle four" } } }));
        let found = log.search(&Index::default(), "needle");
        let got: Vec<_> = found[0].hits.iter().map(|h| (h.role, h.snippet.as_str(), h.tool.as_deref())).collect();
        assert_eq!(got, [("assistant", "needle three", None), ("command", "grep needle", Some("c"))]);
    }

    #[test]
    fn picks_up_appended_lines_and_waits_for_whole_ones() {
        let mut log = Log::new();
        let index = Index::default();
        log.push("in", json!({ "type": "user", "text": "first prompt" }));
        assert_eq!(log.search(&index, "prompt")[0].total, 1);

        log.push("in", json!({ "type": "user", "text": "second prompt" }));
        let half = json!({ "session_id": "s", "seq": 3, "ts": 3, "kind": "in", "data": { "type": "user", "text": "third prompt" } }).to_string();
        log.raw(&half[..half.len() - 9]);
        let hits = &log.search(&index, "prompt")[0];
        assert_eq!(hits.total, 2);
        // The newest comes first.
        assert_eq!(hits.hits[0].snippet, "second prompt");

        log.raw(&format!("{}\n", &half[half.len() - 9..]));
        assert_eq!(log.search(&index, "prompt")[0].total, 3);

        // A session that is gone leaves the index with it.
        assert!(index.search(&[], "prompt").is_empty());
        assert!(index.0.lock().unwrap().is_empty());
    }

    #[test]
    fn repeats_collapse_and_snippets_window_long_text() {
        let mut log = Log::new();
        for _ in 0..3 {
            log.push("h", assistant(json!([{ "type": "tool_use", "id": "t", "name": "Write", "input": { "file_path": "/repo/a.rs" } }])));
        }
        let long = format!("{} İstanbul target word {}", "lorem ".repeat(40), "ipsum ".repeat(60));
        log.push("in", json!({ "type": "user", "text": long }));
        let index = Index::default();
        assert_eq!(log.search(&index, "a.rs")[0].total, 1);

        let hit = &log.search(&index, "target")[0].hits[0];
        assert!(hit.snippet.starts_with('…') && hit.snippet.ends_with('…'));
        assert!(hit.snippet.contains("İstanbul target word"));
        assert!(hit.snippet.chars().count() <= BEFORE + AFTER + 2);
    }
}
