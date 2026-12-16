//! Artifacts and scratch files: what an agent made besides the project's code.
//!
//! An artifact stands on its own, such as a plan, a report or a screenshot.
//! Agents write these to scratch directories and worktrees that do not last,
//! so Oak keeps its own copy of each under `artifacts/<session>/` and logs
//! where it came from. The same file written again becomes a new version of
//! the same artifact.
//!
//! A scratch file is the opposite: a script or an output the agent wrote to a
//! temp directory to get something done. Oak keeps no copy. It notes the path
//! and lists the file for as long as it exists.
//!
//! A harness adapter says what was made (`Made`); the session's `Shelf`
//! decides which of the two it is, if either:
//!   - a plan the agent puts to the user is an artifact,
//!   - so is a picture a tool hands back to the agent (a screenshot it looks at),
//!   - so is a document or picture the agent writes, unless it changed one
//!     that was already in the project,
//!   - any other file it writes in a temp directory is a scratch file.
//!
//! Other files written inside the project are the work itself, which the
//! changes panel shows. The harness's own files (settings, memory, plan
//! drafts, task output) never count.

use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::util::new_id;

/// Larger files are left where they are.
const MAX_BYTES: u64 = 25 * 1024 * 1024;

/// File types that read as a document or a picture rather than as code.
const PRESENTABLE: [&str; 18] = [
    "md", "markdown", "mdx", "html", "htm", "pdf", "csv", "tsv", "svg", "png", "jpg", "jpeg", "gif", "webp", "mmd",
    "puml", "drawio", "excalidraw",
];

/// How far a file's time may be from an event's and still belong to it: file
/// systems stamp with a coarser clock than Oak's. The window before a command
/// is kept narrow, or a file written just ahead of it would count as its doing.
const SLACK_MS: u64 = 2000;
const SLACK_BEFORE_MS: u64 = 100;

/// Paths looked at per shell command, and files listed per session.
const MAX_PATHS: usize = 200;
const MAX_LISTED: usize = 300;

/// How a file came to hold what it holds now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrote {
    /// The file did not exist before.
    Created,
    /// All of an existing file was written over.
    Replaced,
    /// Part of an existing file was changed.
    Edited,
}

/// Something a harness event says the agent made.
#[derive(Debug, Clone, PartialEq)]
pub enum Made {
    /// A plan put to the user, as Markdown.
    Plan { text: String },
    /// A file the agent wrote. `content` is what the event says it holds now,
    /// when it says. The file on disk is preferred while it is fresh.
    File { path: String, wrote: Wrote, content: Option<String> },
    /// A picture a tool returned. `path` is the file it shows, when there is
    /// one; `data` is base64 and may be empty when only the path is known.
    Image { path: Option<String>, media_type: String, data: String, tool: String },
    /// A shell command ran from `since` to `until` (ms). `paths` are the files
    /// its text names; the ones that changed in that time are its doing.
    Shell { paths: Vec<String>, since: u64, until: u64 },
}

/// What a file the agent wrote is to Oak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// An artifact: Oak keeps a copy.
    Keep,
    /// A scratch file: listed while it exists.
    Scratch,
    Ignore,
}

/// Where a session works, which decides what counts there.
#[derive(Debug, Default, Clone)]
pub struct Rules {
    /// The session's project. Files written here are the work itself.
    pub roots: Vec<PathBuf>,
    /// Where harnesses keep their own files.
    pub private: Vec<PathBuf>,
    /// The machine's temp directories.
    pub temp: Vec<PathBuf>,
    /// A harness's own corner of a temp directory. Only a `scratchpad` in it is the agent's.
    pub harness_temp: Vec<PathBuf>,
    /// The session runs on a host: its paths are not on this disk, so what is
    /// kept is what the harness reported, and scratch files are not listed.
    pub remote: bool,
}

fn has(path: &Path, name: &str) -> bool {
    path.components().any(|c| c == Component::Normal(name.as_ref()))
}

impl Rules {
    /// What a file the agent wrote is, going by where it is and what it is.
    pub fn judge(&self, path: &Path, wrote: Wrote) -> Verdict {
        if !path.is_absolute() || has(path, ".git") || self.private.iter().any(|dir| path.starts_with(dir)) {
            return Verdict::Ignore;
        }
        if self.roots.iter().any(|root| path.starts_with(root)) {
            // Only a new document is more than the work itself.
            return if wrote == Wrote::Created && presentable(path) { Verdict::Keep } else { Verdict::Ignore };
        }
        if self.harness_temp.iter().any(|dir| path.starts_with(dir)) && !has(path, "scratchpad") {
            return Verdict::Ignore;
        }
        // Changing part of a document that is not an artifact yet does not make it one.
        if wrote != Wrote::Edited && presentable(path) {
            return Verdict::Keep;
        }
        if self.temp.iter().any(|dir| path.starts_with(dir)) {
            Verdict::Scratch
        } else {
            Verdict::Ignore
        }
    }

    /// A directory of temp files that is the agent's own, not the temp directory everything shares.
    fn scratch_dir(&self, dir: &Path) -> bool {
        let under = |dirs: &[PathBuf]| dirs.iter().any(|d| dir.starts_with(d));
        let shared = self.temp.iter().any(|temp| dir == temp);
        let harness_own = under(&self.harness_temp) && !has(dir, "scratchpad");
        under(&self.temp) && !shared && !harness_own && !under(&self.roots)
    }
}

/// The temp directories of this machine, under each name a tool may report them by.
pub fn temp_roots() -> Vec<PathBuf> {
    let mut roots = vec![std::env::temp_dir(), "/tmp".into(), "/var/tmp".into(), "/dev/shm".into()];
    // Where one of them is a link (as /tmp is on macOS), its target counts too.
    let real: Vec<PathBuf> = roots.iter().filter_map(|root| std::fs::canonicalize(root).ok()).collect();
    roots.extend(real);
    roots.sort();
    roots.dedup();
    roots
}

/// The absolute paths a shell command names outright. A path built from a
/// variable, a substitution or a pattern is left out: only the shell knows
/// what it becomes.
pub fn shell_paths(command: &str) -> Vec<String> {
    const ENDS: &str = " \t\r\n'\"`;|&<>()$*?[]{}\\,";
    const BEFORE: &str = " \t\r\n'\"=<>(:,";
    let text: Vec<char> = command.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < text.len() && out.len() < MAX_PATHS {
        let starts = text[i] == '/' && (i == 0 || BEFORE.contains(text[i - 1]));
        if !starts {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < text.len() && !ENDS.contains(text[end]) {
            end += 1;
        }
        // Running into one of these, it is only the start of a path.
        let partial = matches!(text.get(end), Some('$' | '*' | '?' | '[' | '{' | '`' | '\\'));
        let path: String = text[i..end].iter().collect();
        let path = path.trim_end_matches(['.', ':']);
        if !partial && path.len() > 1 && !path.starts_with("//") && !path.ends_with('/') && !out.iter().any(|p| p == path) {
            out.push(path.to_string());
        }
        i = end.max(i + 1);
    }
    out
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn presentable(path: &Path) -> bool {
    PRESENTABLE.contains(&extension(path).as_str())
}

fn mime_of(path: &Path) -> Option<&'static str> {
    Some(match extension(path).as_str() {
        "md" | "markdown" | "mdx" => "text/markdown",
        "html" | "htm" => "text/html",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        _ => return None,
    })
}

fn extension_of(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => "bin",
    }
}

/// "plan" is set by the caller; the rest is a picture or a document.
fn kind_of(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        "picture"
    } else {
        "document"
    }
}

fn clip(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut out: String = text.chars().take(120).collect();
    if text.chars().count() > 120 {
        out.push('…');
    }
    Some(out)
}

/// The first Markdown heading.
fn heading(text: &str) -> Option<String> {
    let mut fenced = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("```") {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            return clip(line.trim_start_matches('#'));
        }
    }
    None
}

/// What an HTML page calls itself.
fn html_title(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let open = lower.find("<title")?;
    let start = open + lower[open..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    clip(text.get(start..end)?)
}

fn title_of(mime: &str, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    match mime {
        "text/markdown" => heading(text),
        "text/html" => html_title(text),
        _ => None,
    }
}

/// A file name that is safe inside Oak's own directory.
fn safe_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '-' })
        .collect();
    out = out.trim_matches(['-', '.']).to_string();
    if out.len() > 80 {
        out = out[out.len() - 80..].to_string();
    }
    if out.is_empty() {
        out = "artifact".into();
    }
    out
}

fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// Size and time of last change (ms) of a regular file.
fn stat(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    Some((meta.len(), modified))
}

/// A scratch file that is on disk right now.
#[derive(Serialize, Debug, PartialEq)]
pub struct ScratchFile {
    pub path: String,
    pub bytes: u64,
    /// When it last changed, in ms.
    pub modified: u64,
    /// A tool call named it. The others were found beside one that was.
    pub named: bool,
}

/// The newest version of an artifact the shelf holds.
struct Held {
    id: String,
    version: u32,
    /// Relative to the shelf's directory.
    file: String,
}

/// One version of an artifact, ready to store.
struct Found {
    /// What makes a later one the same artifact. None for one-offs.
    key: Option<String>,
    kind: &'static str,
    name: String,
    mime: String,
    /// Where the agent put it.
    path: Option<String>,
    title: Option<String>,
    bytes: Vec<u8>,
}

/// What a session made: its artifacts on disk, and the scratch files it has seen.
pub struct Shelf {
    dir: PathBuf,
    held: HashMap<String, Held>,
    /// Scratch files a tool call named, whether or not they still exist.
    scratch: BTreeSet<String>,
}

/// What makes two versions the same artifact: the file they were written to.
/// A session has one plan, which each new plan replaces.
fn key_of(kind: &str, path: Option<&str>) -> Option<String> {
    match (kind, path) {
        ("plan", _) => Some("plan".into()),
        (_, Some(path)) => Some(path.to_string()),
        _ => None,
    }
}

impl Shelf {
    pub fn new(dir: PathBuf) -> Self {
        Shelf { dir, held: HashMap::new(), scratch: BTreeSet::new() }
    }

    /// Take in one of the shelf's own events from the session log, so it
    /// knows what it holds and has seen after a restart.
    pub fn note(&mut self, data: &Value) {
        if data["type"] == "scratch" {
            self.scratch.extend(data["path"].as_str().map(str::to_string));
            return;
        }
        let (Some("artifact"), Some(id), Some(file)) = (data["type"].as_str(), data["id"].as_str(), data["file"].as_str())
        else {
            return;
        };
        let Some(key) = key_of(data["kind"].as_str().unwrap_or(""), data["path"].as_str()) else { return };
        let version = data["version"].as_u64().unwrap_or(1) as u32;
        if self.held.get(&key).is_some_and(|held| held.version >= version) {
            return;
        }
        self.held.insert(key, Held { id: id.to_string(), version, file: file.to_string() });
    }

    /// Take in what was made. An artifact is stored, unless it is the version
    /// already held, and a scratch file is noted. Returns the log events that
    /// say so. `live` is false when reading an old log, where a file on disk
    /// may have changed since.
    pub fn take(&mut self, made: Made, rules: &Rules, live: bool) -> Vec<Value> {
        match made {
            Made::Plan { text } => {
                let found = Found {
                    key: key_of("plan", None),
                    kind: "plan",
                    name: "plan.md".into(),
                    mime: "text/markdown".into(),
                    path: None,
                    title: heading(&text).or_else(|| Some("Plan".into())),
                    bytes: text.into_bytes(),
                };
                self.store(found).into_iter().collect()
            }
            Made::File { path, wrote, content } => self.file(path, wrote, content, rules, live).into_iter().collect(),
            Made::Image { path, media_type, data, tool } => {
                let found = self.picture(path, media_type, data, tool, live && !rules.remote);
                found.and_then(|found| self.store(found)).into_iter().collect()
            }
            // Telling what a command changed takes the files themselves.
            Made::Shell { .. } if rules.remote => Vec::new(),
            Made::Shell { paths, since, until } => {
                let low = since.saturating_sub(SLACK_BEFORE_MS);
                let changed = |path: &String| stat(Path::new(path)).is_some_and(|(_, at)| low <= at && at <= until + SLACK_MS);
                let paths: Vec<String> = paths.into_iter().filter(changed).collect();
                // A file last changed while the command ran still holds what the
                // command left, also when the log is old. Whether the command made
                // it or wrote over it cannot be told, which matters inside the project.
                paths.into_iter().filter_map(|path| self.file(path, Wrote::Replaced, None, rules, true)).collect()
            }
        }
    }

    /// Oak's own copies are not artifacts again when an agent reads or changes one.
    fn own(&self, path: &str) -> bool {
        self.dir.parent().is_some_and(|shelves| Path::new(path).starts_with(shelves))
    }

    /// A file the agent wrote: a new version of an artifact, a scratch file, or neither.
    /// `fresh` says the file on disk is still what the event left.
    fn file(&mut self, path: String, wrote: Wrote, content: Option<String>, rules: &Rules, fresh: bool) -> Option<Value> {
        if self.own(&path) {
            return None;
        }
        let at = Path::new(&path);
        // Once a file is an artifact, every later change to it is a new version.
        let verdict = if self.held.contains_key(&path) { Verdict::Keep } else { rules.judge(at, wrote) };
        match verdict {
            Verdict::Ignore => None,
            Verdict::Scratch => {
                self.scratch.insert(path.clone());
                Some(json!({ "type": "scratch", "path": path }))
            }
            Verdict::Keep => {
                // The file is the truth while the event is fresh: a hook may have
                // reformatted it. An old log only has what the event said.
                let on_disk = if fresh && !rules.remote { read_capped(at) } else { None };
                let bytes = on_disk.or_else(|| content.map(String::into_bytes))?;
                let mime = mime_of(at).unwrap_or("text/plain");
                let name = at.file_name()?.to_string_lossy().into_owned();
                let title = title_of(mime, &bytes);
                self.store(Found { key: Some(path.clone()), kind: kind_of(mime), name, mime: mime.into(), title, path: Some(path), bytes })
            }
        }
    }

    fn picture(&self, path: Option<String>, media_type: String, data: String, tool: String, live: bool) -> Option<Found> {
        if path.as_deref().is_some_and(|path| self.own(path)) {
            return None;
        }
        let at = path.as_deref().map(Path::new);
        // The file itself is the full picture; what the tool hands the model is often scaled down.
        let original = at.filter(|_| live).and_then(read_capped);
        let (bytes, mime) = match original {
            Some(bytes) => (bytes, at.and_then(mime_of).map(str::to_string).unwrap_or(media_type)),
            None => (base64::engine::general_purpose::STANDARD.decode(data.trim()).ok()?, media_type),
        };
        let name = match at.and_then(|p| p.file_name()) {
            Some(name) => name.to_string_lossy().into_owned(),
            None => format!("{}.{}", safe_name(&tool), extension_of(&mime)),
        };
        Some(Found { key: path.clone(), kind: kind_of(&mime), name, mime, path, title: None, bytes })
    }

    /// Store one version, unless it is what the shelf already holds. Returns its log event.
    fn store(&mut self, found: Found) -> Option<Value> {
        if found.bytes.is_empty() || found.bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let held = found.key.as_ref().and_then(|key| self.held.get(key));
        if let Some(held) = held {
            if std::fs::read(self.dir.join(&held.file)).is_ok_and(|old| old == found.bytes) {
                return None;
            }
        }
        let (id, version) = match held {
            Some(held) => (held.id.clone(), held.version + 1),
            None => (new_id()[..8].to_string(), 1),
        };
        let file = format!("{id}/v{version}-{}", safe_name(&found.name));
        let target = self.dir.join(&file);
        std::fs::create_dir_all(target.parent()?).ok()?;
        std::fs::write(&target, &found.bytes).ok()?;
        if let Some(key) = found.key {
            self.held.insert(key, Held { id: id.clone(), version, file: file.clone() });
        }
        Some(json!({
            "type": "artifact",
            "id": id,
            "version": version,
            "kind": found.kind,
            "name": found.name,
            "title": found.title,
            "mime": found.mime,
            "path": found.path,
            "file": file,
            "bytes": found.bytes.len(),
        }))
    }

    /// The agent's own temp directories: where it put a scratch file or an artifact.
    fn scratch_dirs(&self, rules: &Rules) -> BTreeSet<PathBuf> {
        let written = self.scratch.iter().chain(self.held.keys());
        let dirs = written.filter_map(|path| Path::new(path).parent()).filter(|dir| rules.scratch_dir(dir));
        dirs.map(Path::to_path_buf).collect()
    }

    /// The scratch files that exist right now, newest first: the ones a tool
    /// call named, and what else was written beside them since `since` (ms),
    /// which is how files made by a script or under a shell variable turn up.
    /// A file that was deleted is simply no longer among them.
    pub fn scratch_files(&self, rules: &Rules, since: u64) -> Vec<ScratchFile> {
        let mut out: Vec<ScratchFile> = Vec::new();
        if rules.remote {
            return out;
        }
        for path in &self.scratch {
            if let Some((bytes, modified)) = stat(Path::new(path)) {
                out.push(ScratchFile { path: path.clone(), bytes, modified, named: true });
            }
        }
        for dir in self.scratch_dirs(rules) {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten().take(MAX_LISTED) {
                let path = entry.path().to_string_lossy().into_owned();
                let hidden = entry.file_name().to_string_lossy().starts_with('.');
                // An artifact has its own place in the panel.
                if hidden || self.scratch.contains(&path) || self.held.contains_key(&path) {
                    continue;
                }
                match stat(&entry.path()) {
                    Some((bytes, modified)) if modified + SLACK_MS >= since => {
                        out.push(ScratchFile { path, bytes, modified, named: false })
                    }
                    _ => {}
                }
            }
        }
        out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
        out.truncate(MAX_LISTED);
        out
    }

    /// Whether `path` is one of this session's scratch files, named or found beside one.
    pub fn is_scratch(&self, rules: &Rules, path: &str) -> bool {
        self.scratch.contains(path)
            || Path::new(path).parent().is_some_and(|dir| self.scratch_dirs(rules).contains(dir)) && !self.held.contains_key(path)
    }
}

/// The stored file an artifact event names, if the name stays inside `dir`.
pub fn stored(dir: &Path, file: &str) -> Option<PathBuf> {
    let relative = Path::new(file);
    let plain = relative.components().all(|c| matches!(c, Component::Normal(_)));
    (plain && !file.is_empty()).then(|| dir.join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now_ms;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oak-artifacts-{name}-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rules() -> Rules {
        Rules {
            roots: vec![PathBuf::from("/work/app")],
            private: vec![PathBuf::from("/home/me/.claude")],
            temp: vec![PathBuf::from("/tmp"), std::env::temp_dir()],
            harness_temp: vec![PathBuf::from("/tmp/claude-1000")],
            remote: false,
        }
    }

    /// The one event a take is expected to give.
    fn one(mut events: Vec<Value>) -> Value {
        assert_eq!(events.len(), 1, "{events:?}");
        events.remove(0)
    }

    #[test]
    fn where_a_file_is_and_what_it_is_decide_what_oak_does_with_it() {
        let r = rules();
        let judge = |path: &str, wrote| r.judge(Path::new(path), wrote);
        // A document or picture the agent writes is an artifact wherever it is.
        assert_eq!(judge("/tmp/flows.html", Wrote::Created), Verdict::Keep);
        assert_eq!(judge("/home/me/Documents/report.md", Wrote::Replaced), Verdict::Keep);
        assert_eq!(judge("/home/me/notes/todo.md", Wrote::Edited), Verdict::Ignore);
        // Anything else in a temp directory is a scratch file, also when only part of it changed.
        assert_eq!(judge("/tmp/check.py", Wrote::Created), Verdict::Scratch);
        assert_eq!(judge("/tmp/run/out.json", Wrote::Edited), Verdict::Scratch);
        assert_eq!(judge("/tmp/notes.md", Wrote::Edited), Verdict::Scratch);
        assert_eq!(judge("/etc/hosts", Wrote::Replaced), Verdict::Ignore);
        assert_eq!(judge("/home/me/bin/tool.sh", Wrote::Created), Verdict::Ignore);
        // Inside the project, code is the work itself; a new document is an artifact.
        assert_eq!(judge("/work/app/src/main.rs", Wrote::Created), Verdict::Ignore);
        assert_eq!(judge("/work/app/docs/design.md", Wrote::Created), Verdict::Keep);
        assert_eq!(judge("/work/app/README.md", Wrote::Replaced), Verdict::Ignore);
        // The harness's own files and git's never count, except what the agent puts in its scratchpad.
        assert_eq!(judge("/home/me/.claude/plans/a.md", Wrote::Created), Verdict::Ignore);
        assert_eq!(judge("/tmp/repo/.git/description", Wrote::Created), Verdict::Ignore);
        assert_eq!(judge("/tmp/claude-1000/-work-app/s1/tasks/b1.output", Wrote::Replaced), Verdict::Ignore);
        assert_eq!(judge("/tmp/claude-1000/-work-app/s1/scratchpad/try.py", Wrote::Created), Verdict::Scratch);
        assert_eq!(judge("notes.md", Wrote::Created), Verdict::Ignore);
    }

    #[test]
    fn a_file_written_again_is_a_new_version() {
        let dir = scratch("versions");
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let write = |text: &str, wrote| Made::File {
            path: "/tmp/flows.html".into(),
            wrote,
            content: Some(text.into()),
        };
        // Read as an old log would be, so whatever is at that path on this machine stays out of it.
        let first = one(shelf.take(write("<title>Flows</title>one", Wrote::Created), &rules(), false));
        assert_eq!(first["version"], 1);
        assert_eq!(first["kind"], "document");
        assert_eq!(first["title"], "Flows");
        assert_eq!(first["path"], "/tmp/flows.html");
        // The same content again is not a version.
        assert!(shelf.take(write("<title>Flows</title>one", Wrote::Replaced), &rules(), false).is_empty());
        let second = one(shelf.take(write("<title>Flows</title>two", Wrote::Replaced), &rules(), false));
        assert_eq!(second["id"], first["id"]);
        assert_eq!(second["version"], 2);
        // Both versions stay on disk.
        let read = |event: &Value| std::fs::read_to_string(stored(&dir.join("artifacts/s1"), event["file"].as_str().unwrap()).unwrap()).unwrap();
        assert!(read(&first).ends_with("one"));
        assert!(read(&second).ends_with("two"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_edit_only_counts_on_a_file_that_is_already_an_artifact() {
        let dir = scratch("edits");
        let home = PathBuf::from("/home/me/notes");
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let edit = |content: &str| Made::File {
            path: home.join("report.md").to_string_lossy().into_owned(),
            wrote: Wrote::Edited,
            content: Some(content.into()),
        };
        assert!(shelf.take(edit("# Report\nfirst"), &rules(), false).is_empty());
        let made = Made::File { path: "/home/me/notes/report.md".into(), wrote: Wrote::Created, content: Some("# Report\nfirst".into()) };
        assert_eq!(one(shelf.take(made, &rules(), false))["title"], "Report");
        assert_eq!(one(shelf.take(edit("# Report\nsecond"), &rules(), false))["version"], 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_file_on_disk_wins_while_the_event_is_fresh() {
        let dir = scratch("fresh");
        let source = dir.join("report.md");
        let path = source.to_string_lossy().into_owned();
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let read = |event: &Value| std::fs::read_to_string(stored(&dir.join("artifacts/s1"), event["file"].as_str().unwrap()).unwrap()).unwrap();
        let wrote = |content: &str| Made::File { path: path.clone(), wrote: Wrote::Created, content: Some(content.into()) };
        // A hook reformatted the file after the tool wrote it.
        std::fs::write(&source, "# Report\n\nformatted").unwrap();
        assert_eq!(read(&one(shelf.take(wrote("# Report\nraw"), &rules(), true))), "# Report\n\nformatted");
        // An old log has only what the event says, and the file may have moved on since.
        assert_eq!(read(&one(shelf.take(wrote("# Report\nthen"), &rules(), false))), "# Report\nthen");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_on_a_host_keeps_what_the_harness_reported() {
        let dir = scratch("remote");
        // A file at the same path on this machine is not the host's.
        let source = dir.join("report.md");
        std::fs::write(&source, "# Here\n\nlocal").unwrap();
        let shot = dir.join("shot.png");
        std::fs::write(&shot, b"local picture").unwrap();
        let path = source.to_string_lossy().into_owned();
        let remote = Rules { remote: true, ..rules() };
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let read = |event: &Value| std::fs::read(stored(&dir.join("artifacts/s1"), event["file"].as_str().unwrap()).unwrap()).unwrap();
        let wrote = Made::File { path: path.clone(), wrote: Wrote::Created, content: Some("# There".into()) };
        assert_eq!(read(&one(shelf.take(wrote, &remote, true))), b"# There");
        let picture = Made::Image {
            path: Some(shot.to_string_lossy().into_owned()),
            media_type: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"host picture"),
            tool: "Read".into(),
        };
        assert_eq!(read(&one(shelf.take(picture, &remote, true))), b"host picture");
        let ran = Made::Shell { paths: vec![path.clone()], since: 0, until: u64::MAX / 2 };
        assert!(shelf.take(ran, &remote, true).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_shelf_picks_up_where_the_log_left_off() {
        let dir = scratch("restart");
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let plan = |text: &str| Made::Plan { text: text.into() };
        let first = one(shelf.take(plan("# Add search\n1. index"), &rules(), true));
        assert_eq!((first["kind"].as_str(), first["title"].as_str()), (Some("plan"), Some("Add search")));
        let noted = one(shelf.take(Made::File { path: "/tmp/check.py".into(), wrote: Wrote::Created, content: None }, &rules(), true));
        let mut again = Shelf::new(dir.join("artifacts/s1"));
        again.note(&first);
        again.note(&noted);
        assert!(again.take(plan("# Add search\n1. index"), &rules(), true).is_empty());
        let second = one(again.take(plan("# Add search\n1. index\n2. rank"), &rules(), true));
        assert_eq!((second["id"].clone(), second["version"].clone()), (first["id"].clone(), json!(2)));
        assert!(again.is_scratch(&rules(), "/tmp/check.py"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_picture_is_kept_from_its_file_or_from_what_the_tool_returned() {
        let dir = scratch("pictures");
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let shot = dir.join("shot.png");
        std::fs::write(&shot, b"full-size").unwrap();
        let image = |path: Option<&Path>| Made::Image {
            path: path.map(|p| p.to_string_lossy().into_owned()),
            media_type: "image/jpeg".into(),
            data: "c21hbGw=".into(),
            tool: "mcp__browser__screenshot".into(),
        };
        let read = |event: &Value| std::fs::read(stored(&dir.join("artifacts/s1"), event["file"].as_str().unwrap()).unwrap()).unwrap();
        let live = one(shelf.take(image(Some(&shot)), &rules(), true));
        assert_eq!((live["kind"].as_str(), live["mime"].as_str(), live["name"].as_str()), (Some("picture"), Some("image/png"), Some("shot.png")));
        assert_eq!(read(&live), b"full-size");
        // Without a file there is only what the tool returned, and nothing to tie a later one to.
        let loose = one(shelf.take(image(None), &rules(), true));
        assert_eq!(loose["name"], "mcp__browser__screenshot.jpg");
        assert_eq!(read(&loose), b"small");
        assert_ne!(one(shelf.take(image(None), &rules(), true))["id"], loose["id"]);
        // Looking at one of Oak's own copies does not make another.
        let copy = stored(&dir.join("artifacts/s1"), live["file"].as_str().unwrap()).unwrap();
        assert!(shelf.take(image(Some(&copy)), &rules(), true).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scratch_files_are_listed_only_while_they_exist() {
        let dir = scratch("scratch");
        let started = now_ms();
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let script = run.join("check.py");
        std::fs::write(&script, "print(1)").unwrap();
        let path = script.to_string_lossy().into_owned();
        let event = one(shelf.take(Made::File { path: path.clone(), wrote: Wrote::Created, content: None }, &rules(), true));
        assert_eq!(event, json!({ "type": "scratch", "path": path }));
        // Nothing is copied.
        assert!(!dir.join("artifacts").exists());
        // What a script left beside it turns up too, but not what was there before the session or is hidden.
        std::fs::write(run.join("out.json"), "{}").unwrap();
        std::fs::write(run.join(".lock"), "").unwrap();
        let names = |shelf: &Shelf, since: u64| -> Vec<(String, bool)> {
            let files = shelf.scratch_files(&rules(), since);
            let mut names: Vec<_> = files.iter().map(|f| (f.path.rsplit('/').next().unwrap().to_string(), f.named)).collect();
            names.sort();
            names
        };
        assert_eq!(names(&shelf, started), [("check.py".to_string(), true), ("out.json".to_string(), false)]);
        assert_eq!(names(&shelf, started + 60 * 60 * 1000), [("check.py".to_string(), true)]);
        assert!(shelf.is_scratch(&rules(), &run.join("out.json").to_string_lossy()));
        assert!(!shelf.is_scratch(&rules(), "/etc/passwd"));
        assert!(!shelf.is_scratch(&rules(), &dir.join("other/x.py").to_string_lossy()));
        // Deleted, it is gone from the list without anyone telling Oak.
        std::fs::remove_file(&script).unwrap();
        assert_eq!(names(&shelf, started), [("out.json".to_string(), false)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_command_made_the_files_it_names_that_changed_while_it_ran() {
        let dir = scratch("shell");
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let old = dir.join("old.py");
        let script = dir.join("drive.mjs");
        let shot = dir.join("shot.png");
        for file in [&old, &script, &shot] {
            std::fs::write(file, "x").unwrap();
        }
        let now = now_ms();
        let name = |p: &Path| p.to_string_lossy().into_owned();
        let ran = |since: u64, until: u64| Made::Shell {
            paths: vec![name(&old), name(&script), name(&shot), name(&dir.join("never-made.txt"))],
            since,
            until,
        };
        // A command from an hour ago only read these, and so does one that starts half a second from now.
        assert!(shelf.take(ran(now - 3_600_000, now - 3_500_000), &rules(), true).is_empty());
        assert!(shelf.take(ran(now + 500, now + 5000), &rules(), true).is_empty());
        // This one wrote them: the picture is kept, the script is a scratch file.
        let events = shelf.take(ran(now - 1000, now + 1000), &rules(), true);
        let kinds: Vec<_> = events.iter().map(|e| (e["type"].as_str().unwrap(), e["path"].as_str().unwrap().rsplit('/').next().unwrap())).collect();
        assert_eq!(kinds, [("scratch", "old.py"), ("scratch", "drive.mjs"), ("artifact", "shot.png")]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_paths_a_command_spells_out_are_read_from_it() {
        let paths = |command: &str| shell_paths(command);
        assert_eq!(paths("cat > /tmp/a.py <<'EOF'\nprint(open('/etc/hosts').read())\nEOF"), ["/tmp/a.py", "/etc/hosts"]);
        assert_eq!(paths("chrome --screenshot=/tmp/x/shot.png >/tmp/x/log.txt 2>&1"), ["/tmp/x/shot.png", "/tmp/x/log.txt"]);
        // Built by the shell: a variable, a substitution, a pattern, a template.
        assert!(paths("node \"$T/drive.mjs\" > $T/out.json; ls /tmp/shots/*.png /tmp/run-$(date +%s).log").is_empty());
        // Not files: a directory, a URL, a relative path, a regular expression.
        assert_eq!(paths("cd /tmp/x/ && curl https://example.com/a/b.html && sed 's/a/b/' ./c.txt"), Vec::<String>::new());
        assert_eq!(paths("wc -l /tmp/a.py /tmp/a.py; echo done: /tmp/b.txt."), ["/tmp/a.py", "/tmp/b.txt"]);
    }

    #[test]
    fn stored_files_stay_inside_the_shelf() {
        let dir = Path::new("/data/artifacts/s1");
        assert_eq!(stored(dir, "ab12/v1-plan.md"), Some(dir.join("ab12/v1-plan.md")));
        assert_eq!(stored(dir, "../s2/ab12/v1-plan.md"), None);
        assert_eq!(stored(dir, "/etc/passwd"), None);
        assert_eq!(stored(dir, ""), None);
    }

    #[test]
    fn titles_come_from_the_document() {
        assert_eq!(heading("intro\n```\n# not this\n```\n## Real one\n").as_deref(), Some("Real one"));
        assert_eq!(html_title("<html><head><TITLE lang=en> Flows </TITLE>").as_deref(), Some("Flows"));
        assert_eq!(html_title("<p>no title</p>"), None);
        assert_eq!(safe_name("my report (final).md"), "my-report--final-.md");
    }
}
