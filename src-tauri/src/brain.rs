//! The project brain: what is known about a project that its code does not show.
//!
//! Each project has one append-only JSONL log, `brain/<project-id>.jsonl`, of
//! envelopes `{seq, ts, kind, data}`. The state is a fold over that log, so
//! nothing is edited in place: entries are proposed, given a verdict, amended,
//! superseded or retracted by later events.
//!
//! Agents propose entries through Oak's tool server (`mcp.rs`). An entry that
//! carries the user's own words is accepted at once; everything else waits in
//! the review queue. Pending entries still reach agents, marked as unreviewed.
//!
//! An agent can attach proof: lines of tool output from its session. Oak finds
//! the calls that printed them and keeps each command and its output with the
//! entry, so the user reviews the proposal against what was actually run.
//!
//! An entry has two readers. The statement is for the next agent, in the
//! code's terms. The brief is for the user who reviews it: what the entry means
//! for someone using the project, in plain words. What an entry affects sorts
//! the queue into what needs the user's call and details of how the code is
//! arranged.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;

use crate::harness::ToolCall;
use crate::util::{now_ms, slugify};

pub const KINDS: [&str; 5] = ["decision", "constraint", "finding", "fact", "overview"];
/// What an entry can touch: what someone using the project sees or can do,
/// what is kept, deleted or sent, how work on the project is done, or only
/// how the code is arranged.
pub const AFFECTS: [&str; 4] = ["behavior", "data", "process", "internals"];
const STATEMENT_MAX: usize = 240;
const BRIEF_MAX: usize = 400;
const INSTEAD_MAX: usize = 240;
const OVERVIEW_MAX: usize = 1200;
const WHY_MAX: usize = 800;
const DESCRIPTION_MAX: usize = 160;
/// Proposals one turn may leave in the review queue.
const TURN_CAP: usize = 3;
/// Characters of entry listing in the digest (roughly 2k tokens).
const DIGEST_BUDGET: usize = 7000;
/// Verdicts a class of proposal needs before it can be accepted without review.
const REVIEWS_NEEDED: u32 = 20;
/// Share of those verdicts that must be approvals.
const APPROVAL_NEEDED: f32 = 0.95;
/// Excerpts of tool output one entry may cite as proof.
const PROOF_MAX: usize = 4;
/// A shorter excerpt could match the output of any call.
const EXCERPT_MIN: usize = 12;
const EXCERPT_MAX: usize = 600;
/// Bytes of output kept on each side of the cited lines.
const PROOF_CONTEXT: usize = 1200;
const PROOF_INPUT_MAX: usize = 1500;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Provenance {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub turn: u32,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub branch: Option<String>,
    /// Snapshot commit of the working tree when the entry was recorded.
    #[serde(default)]
    pub snapshot: Option<String>,
}

/// A turn changed files an entry governs.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Touch {
    pub session_id: String,
    pub turn: u32,
    pub files: Vec<String>,
}

/// The user sent an entry back to an agent: to reword it, or to take up what
/// it says.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Revision {
    /// The session that was asked.
    pub session_id: String,
    pub note: String,
    /// The user does not accept the entry as it stands and is working it out
    /// with the agent, rather than asking for other words.
    #[serde(default)]
    pub take_up: bool,
}

/// An entry's wording before its last change.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Wording {
    pub statement: String,
    pub why: String,
}

/// Tool output an entry rests on: one call the recording session made, with
/// the lines the agent cited. A copy, because a session's log goes when the
/// session is deleted and the entry stays.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Proof {
    /// The tool that ran, such as `Bash`.
    pub tool: String,
    /// What it was asked: the command, or the tool's input as JSON.
    pub input: String,
    /// The output, split around the cited lines (`hit`).
    pub before: String,
    pub hit: String,
    pub after: String,
    /// More output came before `before`, or after `after`.
    #[serde(default)]
    pub cut_before: bool,
    #[serde(default)]
    pub cut_after: bool,
    /// The call in the session's log, for showing it in place.
    #[serde(default)]
    pub call_id: String,
}

/// What Oak checked in the recording session's log before a proposal is judged.
#[derive(Debug, Default, Clone)]
pub struct Checked {
    /// The quote was found in what the user typed.
    pub said_by_user: bool,
    /// The tool calls the cited proof was found in.
    pub proof: Vec<Proof>,
}

/// What the user has set for one project's brain.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Settings {
    /// Accept a fact or finding that comes with proof without review. Off
    /// unless the user turns it on: proof shows what ran, not that the
    /// statement follows from it.
    #[serde(default)]
    pub accept_proved: bool,
    /// Accept a proposal that touches only how the code is arranged without
    /// review. Off unless the user turns it on.
    #[serde(default)]
    pub accept_details: bool,
    /// Let agents cite the brain where others read it: code, commits, pull
    /// requests. Off unless the user turns it on: people on the project who do
    /// not use Oak cannot look an entry up.
    #[serde(default)]
    pub cite_publicly: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Entry {
    pub id: String,
    /// One of `KINDS`.
    pub kind: String,
    pub statement: String,
    /// The entry for the user who reviews it: what it means for someone using
    /// the project, in plain words with no code names. Empty on entries
    /// recorded before briefs, and on what the user said themselves.
    #[serde(default)]
    pub brief: String,
    /// For a decision: what it was chosen over, in the brief's plain words.
    #[serde(default)]
    pub instead: String,
    /// One of `AFFECTS`, or empty when its author did not say.
    #[serde(default)]
    pub affects: String,
    #[serde(default)]
    pub why: String,
    /// Alternatives considered, each with why it lost.
    #[serde(default)]
    pub rejected: Vec<String>,
    /// Paths or globs, relative to the project root, this entry governs.
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub subjects: Vec<String>,
    /// Search words the author expects someone to look this up by.
    #[serde(default)]
    pub topics: Vec<String>,
    /// "user_said" | "evidence" | "judgment"
    #[serde(default)]
    pub basis: String,
    /// "easy" | "costly"
    #[serde(default)]
    pub reversibility: String,
    #[serde(default)]
    pub evidence: Option<String>,
    /// Tool output from the recording session that the agent cited.
    #[serde(default)]
    pub proof: Vec<Proof>,
    /// The user's words this entry rests on.
    #[serde(default)]
    pub quote: Option<String>,
    /// The quote was found in what the user typed in the recording session.
    #[serde(default)]
    pub quote_verified: bool,
    #[serde(default)]
    pub supersedes: Option<String>,
    /// "pending" | "accepted" | "rejected" | "superseded" | "retracted"
    #[serde(default)]
    pub status: String,
    /// Who accepted it: "user" or "auto".
    #[serde(default)]
    pub authority: Option<String>,
    #[serde(default)]
    pub superseded_by: Option<String>,
    /// Why it was rejected or retracted.
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub provenance: Provenance,
    /// What the proposal rests on, how wide it reaches and how hard it is to
    /// undo, as one key. Verdicts are counted per class.
    #[serde(default)]
    pub class: String,
    /// Set while a turn's changes to governed files have not been looked at.
    #[serde(default)]
    pub touched: Option<Touch>,
    /// The scope matches no file in the project any more.
    #[serde(default)]
    pub orphaned: bool,
    #[serde(default)]
    pub previous: Option<Wording>,
    /// Set while a requested revision, or a discussion of the entry, is outstanding.
    #[serde(default)]
    pub revision: Option<Revision>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

impl Entry {
    /// Accepted or waiting for review: what agents work from.
    pub fn active(&self) -> bool {
        self.status == "accepted" || self.status == "pending"
    }

    fn by_user(&self) -> bool {
        self.status == "accepted" && self.authority.as_deref() == Some("user")
    }

    fn tag(&self) -> String {
        match self.status.as_str() {
            "accepted" => format!("[{}]", self.authority.as_deref().unwrap_or("auto")),
            "superseded" => match &self.superseded_by {
                Some(by) => format!("[superseded by {by}]"),
                None => "[superseded]".into(),
            },
            other => format!("[{other}]"),
        }
    }

    /// The line plus the reasoning: what an agent needs at the moment it matters.
    fn brief(&self) -> String {
        let mut out = self.line();
        if !self.why.is_empty() {
            out.push_str(&format!("\n  Why: {}", one_line(&self.why, 400)));
        }
        if !self.rejected.is_empty() {
            out.push_str(&format!("\n  Rejected: {}", one_line(&self.rejected.join("; "), 300)));
        }
        out
    }

    /// `B-12 [user] decision · billing · src/git.rs — statement`
    pub fn line(&self) -> String {
        let mut head = format!("{} {} {}", self.id, self.tag(), self.kind);
        if !self.subjects.is_empty() {
            head.push_str(&format!(" · {}", self.subjects.join(", ")));
        }
        if !self.scope.is_empty() {
            head.push_str(&format!(" · {}", self.scope.join(", ")));
        }
        format!("{head} — {}", one_line(&self.statement, 260))
    }
}

/// A named thing entries are about: a component of this project, or a service
/// outside it that this project depends on.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Subject {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Where it lives in this project. Empty for external subjects.
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// No code here: the brain holds this project's view of it as a consumer.
    #[serde(default)]
    pub external: bool,
    #[serde(default)]
    pub created_at: u64,
}

/// What an agent sends to propose an entry. Parsed leniently: models pass a
/// single string where a list is expected, or null for an absent field.
#[derive(Debug, Default, Clone)]
pub struct Draft {
    pub kind: String,
    pub statement: String,
    pub brief: String,
    pub instead: String,
    pub affects: String,
    pub why: String,
    pub rejected: Vec<String>,
    pub scope: Vec<String>,
    pub subjects: Vec<String>,
    pub topics: Vec<String>,
    pub basis: String,
    pub reversibility: String,
    pub evidence: Option<String>,
    pub quote: Option<String>,
    pub supersedes: Option<String>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").trim().to_string()
}

fn optional(v: &Value) -> Option<String> {
    Some(text(v)).filter(|s| !s.is_empty())
}

pub fn list(v: &Value) -> Vec<String> {
    let items: Vec<String> = match v {
        Value::Array(items) => items.iter().map(text).collect(),
        Value::String(_) => vec![text(v)],
        _ => vec![],
    };
    items.into_iter().filter(|s| !s.is_empty()).collect()
}

impl Draft {
    pub fn from_value(v: &Value) -> Self {
        Draft {
            kind: text(&v["kind"]).to_lowercase(),
            statement: text(&v["statement"]),
            brief: text(&v["brief"]),
            instead: text(&v["instead"]),
            affects: text(&v["affects"]).to_lowercase(),
            why: text(&v["why"]),
            rejected: list(&v["rejected"]),
            scope: list(&v["scope"]),
            subjects: list(&v["subjects"]),
            topics: list(&v["topics"]),
            basis: text(&v["basis"]).to_lowercase(),
            reversibility: text(&v["reversibility"]).to_lowercase(),
            evidence: optional(&v["evidence"]),
            quote: optional(&v["quote"]),
            supersedes: optional(&v["supersedes"]).map(|id| id.to_uppercase()),
        }
    }
}

pub enum Outcome {
    Recorded { id: String, message: String },
    Refused(String),
}

pub struct Query<'a> {
    pub text: Option<&'a str>,
    pub path: Option<&'a str>,
    pub subject: Option<&'a str>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum What {
    New,
    Verdict,
    Reworded,
    Retracted,
    Replaced,
}

/// One thing that happened to an entry, kept so a running session can be told
/// what changed since it last looked.
struct Change {
    seq: u64,
    id: String,
    what: What,
}

/// How proposals of one class have fared in review.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ClassView {
    pub class: String,
    pub approved: u32,
    pub rejected: u32,
    /// Verdicts needed before the class can be accepted without review.
    pub needed: u32,
    /// The class may ever be automatic: nothing costly, no project-wide judgment calls.
    pub eligible: bool,
    /// Enough verdicts, and nearly all of them approvals.
    pub earned: bool,
    /// The user turned automatic acceptance on for it.
    pub enabled: bool,
    /// Earned, and the user has not decided yet.
    pub offer: bool,
}

pub struct Brain {
    path: PathBuf,
    seq: u64,
    next: u64,
    pub entries: Vec<Entry>,
    pub subjects: Vec<Subject>,
    journal: Vec<Change>,
    /// Approvals and rejections per class.
    stats: BTreeMap<String, (u32, u32)>,
    /// Classes the user has decided on: accept automatically, or keep reviewing.
    policy: BTreeMap<String, bool>,
    pub settings: Settings,
}

// ---- text helpers ------------------------------------------------------------

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn one_line(text: &str, max: usize) -> String {
    clip(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Lowercase alphanumeric words.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Lowercase, punctuation dropped, single spaces. Used to compare prose.
fn normalize(text: &str) -> String {
    words(text).join(" ")
}

const STOPWORDS: [&str; 44] = [
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "did", "do", "does", "don", "for", "from", "has", "have",
    "how", "i", "in", "is", "it", "its", "not", "of", "on", "or", "our", "should", "t", "that", "the", "this", "to",
    "use", "used", "using", "was", "we", "what", "when", "where", "why", "with",
];

fn terms(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    words(text)
        .into_iter()
        .filter(|w| !STOPWORDS.contains(&w.as_str()) && seen.insert(w.clone()))
        .collect()
}

/// A query term matches a word when they are equal or one is a prefix of the
/// other (a crude stand-in for stemming: "retry" finds "retries").
fn term_matches(term: &str, word: &str) -> bool {
    term == word || (term.len() >= 4 && word.len() >= 4 && (word.starts_with(term) || term.starts_with(word)))
}

/// Two statements that say the same thing in nearly the same words.
fn similar(a: &str, b: &str) -> bool {
    let (a, b): (BTreeSet<String>, BTreeSet<String>) = (words(a).into_iter().collect(), words(b).into_iter().collect());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    if a.len() < 4 || b.len() < 4 {
        return false;
    }
    let shared = a.intersection(&b).count() as f32;
    shared / (a.len() + b.len()) as f32 * 2.0 >= 0.85
}

/// The first thing in a text for the user that only someone reading the code
/// would know: a path, a call, or a name written with `_` or `::`.
fn code_name(text: &str) -> Option<String> {
    if text.contains('`') {
        return Some("`".into());
    }
    text.split_whitespace()
        .map(|word| word.trim_matches(|c: char| ",.;:!?\"'".contains(c)))
        .find(|word| {
            let named = |sep: &str| word.split(sep).filter(|part| part.chars().any(char::is_alphanumeric)).count() > 1;
            let path = word.rsplit_once('/').is_some_and(|(dir, file)| dir.contains('/') || file.contains('.'));
            word.contains("()") || named("::") || named("_") || path
        })
        .map(str::to_string)
}

/// Is this a brief the user can review `statement` by? `label` names the field.
fn check_plain(label: &str, text: &str, max: usize, statement: &str) -> Result<(), String> {
    let length = text.chars().count();
    if length > max {
        return Err(format!("{label} is {length} characters; the limit is {max}."));
    }
    if let Some(name) = code_name(text) {
        return Err(format!(
            "{label} names code (\"{name}\"). The user reads it without the code open: say what it means for someone using the project, with no file, function or field names. Those belong in statement."
        ));
    }
    if similar(text, statement) {
        return Err(format!(
            "{label} repeats the statement. The statement is for the next agent; say here what it means for someone using the project."
        ));
    }
    Ok(())
}

/// Did the user type these words in the session this log belongs to? Looks
/// only at text the user wrote: prompts, answers to questions, and notes on
/// denied requests. A permission decision also echoes the tool input, which
/// the agent wrote, so that part is never searched.
///
/// An answer may be quoted together with its question ("Which store? A JSON
/// file"), since a chosen option is often a word or two. The question is the
/// agent's text, so such a quote must end with the whole answer.
pub fn said_by_user(session_log: &str, quote: &str) -> bool {
    let needle = normalize(quote);
    // A few words could match anything the user ever typed.
    if needle.len() < 12 {
        return false;
    }
    for line in session_log.lines().filter(|l| l.contains("\"kind\":\"in\"")) {
        let Ok(envelope) = serde_json::from_str::<Value>(line) else { continue };
        if envelope["kind"] != "in" {
            continue;
        }
        let data = &envelope["data"];
        let mut said: Vec<&str> = Vec::new();
        match data["type"].as_str() {
            // A prompt Oak wrote on the user's behalf carries their own words apart.
            Some("user") if data["from"] == "oak" => said.extend(data["said"].as_str()),
            Some("user") => said.extend(data["text"].as_str()),
            Some("permission") => {
                let decision = &data["decision"];
                if decision["behavior"] == "deny" {
                    said.extend(decision["message"].as_str());
                }
                for (question, answer) in decision["updatedInput"]["answers"].as_object().into_iter().flatten() {
                    let Some(answer) = answer.as_str() else { continue };
                    said.push(answer);
                    let (pair, answer) = (normalize(&format!("{question} {answer}")), normalize(answer));
                    if !answer.is_empty() && needle.ends_with(&answer) && pair.contains(&needle) {
                        return true;
                    }
                }
            }
            _ => {}
        }
        if said.iter().any(|text| normalize(text).contains(&needle)) {
            return true;
        }
    }
    false
}

/// Where `needle`, with its whitespace already squeezed, occurs in `text`
/// give or take whitespace, as a byte range of `text`.
fn find_squeezed(text: &str, needle: &str) -> Option<(usize, usize)> {
    let squeezed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let at = squeezed.find(needle)?;
    // Walk the original the way it was squeezed to turn the position back.
    let (mut pos, mut gap, mut start) = (0, false, None);
    for (i, ch) in text.char_indices() {
        if ch.is_whitespace() {
            gap = pos > 0;
            continue;
        }
        pos += usize::from(std::mem::take(&mut gap));
        if pos == at {
            start = Some(i);
        }
        pos += ch.len_utf8();
        if pos == at + needle.len() {
            return start.map(|start| (start, i + ch.len_utf8()));
        }
    }
    None
}

/// One call as proof: its output around the cited bytes `start..end`, cut at
/// line ends where there is more than `PROOF_CONTEXT` on a side.
fn proof_of(call: &ToolCall, start: usize, end: usize) -> Proof {
    let output = &call.output;
    let mut from = start.saturating_sub(PROOF_CONTEXT);
    if from > 0 {
        while !output.is_char_boundary(from) {
            from += 1;
        }
        from += output[from..start].find('\n').map_or(0, |at| at + 1);
    }
    let mut to = (end + PROOF_CONTEXT).min(output.len());
    if to < output.len() {
        while !output.is_char_boundary(to) {
            to -= 1;
        }
        to = output[end..to].rfind('\n').map_or(to, |at| end + at);
    }
    let input = match call.input["command"].as_str() {
        Some(command) => command.to_string(),
        None if call.input.is_null() => String::new(),
        None => call.input.to_string(),
    };
    Proof {
        tool: call.tool.clone(),
        input: clip(&input, PROOF_INPUT_MAX),
        before: output[from..start].to_string(),
        hit: output[start..end].to_string(),
        after: output[end..to].to_string(),
        cut_before: from > 0,
        cut_after: to < output.len(),
        call_id: call.id.clone(),
    }
}

/// Find the tool calls an agent cites as proof. Each excerpt has to appear,
/// give or take whitespace, in the output of a call its session made; the
/// latest such call is taken, since an earlier run may predate a fix. Oak's
/// own tools do not count: the brain is not proof of itself. Fails with a
/// message for the agent when an excerpt is unusable or cannot be found, so
/// an entry never carries proof there is nothing to show for.
pub fn prove(calls: &[ToolCall], excerpts: &[String]) -> Result<Vec<Proof>, String> {
    if excerpts.len() > PROOF_MAX {
        return Err(format!("proof takes at most {PROOF_MAX} excerpts. Keep the ones the statement rests on."));
    }
    let own = format!("mcp__{}__", crate::mcp::SERVER);
    let mut found = Vec::new();
    for excerpt in excerpts {
        let needle = excerpt.split_whitespace().collect::<Vec<_>>().join(" ");
        let length = needle.chars().count();
        if length < EXCERPT_MIN {
            return Err(format!(
                "The proof \"{needle}\" is too short to point at one tool call. Quote a whole line of the output."
            ));
        }
        if length > EXCERPT_MAX {
            return Err(format!(
                "A proof excerpt is {length} characters; the limit is {EXCERPT_MAX}. Quote the few lines that show it. Oak keeps the output around them."
            ));
        }
        let hit = calls
            .iter()
            .rev()
            .filter(|call| !call.tool.starts_with(&own))
            .find_map(|call| find_squeezed(&call.output, &needle).map(|(start, end)| proof_of(call, start, end)));
        match hit {
            Some(proof) => found.push(proof),
            None => {
                return Err(format!(
                    "Not recorded. This proof was not found in the output of any tool this session ran: \"{}\". Copy the lines exactly as the tool printed them, or leave proof out and the entry waits for review without it.",
                    clip(&needle, 200)
                ))
            }
        }
    }
    Ok(found)
}

/// `YYYY-MM-DD` for a millisecond timestamp (UTC).
pub fn ymd(ms: u64) -> String {
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// "1 entry", "3 entries".
pub fn entries_counted(count: usize) -> String {
    format!("{count} {}", if count == 1 { "entry" } else { "entries" })
}

// ---- paths -------------------------------------------------------------------

fn clean(path: &str) -> &str {
    path.trim().trim_start_matches("./").trim_start_matches('/').trim_end_matches('/')
}

fn glob(pattern: &[u8], path: &[u8]) -> bool {
    match pattern.first() {
        None => path.is_empty(),
        Some(b'*') if pattern.get(1) == Some(&b'*') => {
            // "**/" also matches no directory at all.
            let (rest, at_boundary) = match pattern[2..].strip_prefix(b"/") {
                Some(rest) => (rest, true),
                None => (&pattern[2..], false),
            };
            (0..=path.len()).any(|i| (!at_boundary || i == 0 || path[i - 1] == b'/') && glob(rest, &path[i..]))
        }
        Some(b'*') => (0..=path.len())
            .take_while(|&i| i == 0 || path[i - 1] != b'/')
            .any(|i| glob(&pattern[1..], &path[i..])),
        Some(b'?') => !path.is_empty() && path[0] != b'/' && glob(&pattern[1..], &path[1..]),
        Some(c) => path.first() == Some(c) && glob(&pattern[1..], &path[1..]),
    }
}

/// Does `pattern` (a path, directory or glob) cover `path`?
pub fn scope_matches(pattern: &str, path: &str) -> bool {
    let (pattern, path) = (clean(pattern), clean(path));
    if pattern.is_empty() || path.is_empty() {
        return false;
    }
    if glob(pattern.as_bytes(), path.as_bytes()) {
        return true;
    }
    // A plain directory covers everything under it.
    !pattern.contains(['*', '?']) && path.starts_with(&format!("{pattern}/"))
}

/// The part of a pattern before its first wildcard.
fn stem(pattern: &str) -> &str {
    let pattern = clean(pattern);
    let end = pattern.find(['*', '?']).unwrap_or(pattern.len());
    pattern[..end].trim_end_matches('/')
}

/// `path` is covered by the pattern, or is a directory the pattern lies under.
fn touches(pattern: &str, path: &str) -> bool {
    scope_matches(pattern, path) || stem(pattern).starts_with(&format!("{}/", clean(path)))
}

fn scopes_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (stem(a), stem(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

// ---- classes -----------------------------------------------------------------

/// The class a proposal is judged in. Every part is declared by the agent or
/// checked here: evidence must be attached to count, and a scope is narrow
/// only when each pattern names a place rather than `**/*.rs`.
fn class_of(basis: &str, has_evidence: bool, scope: &[String], reversibility: &str) -> String {
    let basis = if basis == "evidence" && has_evidence { "evidence" } else { "judgment" };
    let narrow = !scope.is_empty() && scope.iter().all(|s| !stem(s).is_empty());
    let reversibility = if reversibility == "easy" { "easy" } else { "costly" };
    format!("{basis}/{}/{reversibility}", if narrow { "narrow" } else { "wide" })
}

/// Classes that may ever be accepted without review: nothing costly to
/// reverse, and no project-wide judgment calls.
fn eligible(class: &str) -> bool {
    class.ends_with("/easy") && class != "judgment/wide/easy"
}

/// A text with each entry id in it (`B-12`) moved up by `shift`.
fn renumbered(text: &str, shift: u64) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut rest = text;
    while let Some(at) = rest.find("B-") {
        let (head, tail) = rest.split_at(at);
        out.push_str(head);
        let before = out.chars().next_back();
        let digits: String = tail[2..].chars().take_while(char::is_ascii_digit).collect();
        let after = tail[2 + digits.len()..].chars().next();
        let number = digits.parse::<u64>().ok().filter(|_| {
            digits.len() <= 12 && !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
        });
        match number {
            Some(n) => {
                out.push_str(&format!("B-{}", n + shift));
                rest = &tail[2 + digits.len()..];
            }
            None => {
                out.push_str("B-");
                rest = &tail[2..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Move the entry ids in every text of an entry up by `shift`, but for what
/// was copied word for word from elsewhere: the user's words and tool output.
fn renumber(value: &mut Value, shift: u64) {
    match value {
        Value::String(text) => *text = renumbered(text, shift),
        Value::Array(items) => items.iter_mut().for_each(|item| renumber(item, shift)),
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if !matches!(key.as_str(), "quote" | "proof" | "provenance" | "touched") {
                    renumber(item, shift);
                }
            }
        }
        _ => {}
    }
}

// ---- the store ---------------------------------------------------------------

impl Brain {
    pub fn load(path: PathBuf) -> Self {
        let mut brain = Brain {
            path,
            seq: 0,
            next: 1,
            entries: Vec::new(),
            subjects: Vec::new(),
            journal: Vec::new(),
            stats: BTreeMap::new(),
            policy: BTreeMap::new(),
            settings: Settings::default(),
        };
        if let Ok(content) = std::fs::read_to_string(&brain.path) {
            for line in content.lines() {
                let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
                brain.seq = brain.seq.max(v["seq"].as_u64().unwrap_or(0));
                brain.apply(v["kind"].as_str().unwrap_or(""), v["ts"].as_u64().unwrap_or(0), &v["data"]);
            }
        }
        brain
    }

    fn append(&mut self, kind: &str, data: Value) -> Result<()> {
        self.append_at(kind, now_ms(), data)
    }

    /// Append an event that happened at `ts`.
    fn append_at(&mut self, kind: &str, ts: u64, data: Value) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_vec(&json!({ "seq": self.seq + 1, "ts": ts, "kind": kind, "data": data }))?;
        line.push(b'\n');
        std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?.write_all(&line)?;
        // Bumped first: `apply` stamps what it notes with the current position.
        self.seq += 1;
        self.apply(kind, ts, &data);
        Ok(())
    }

    fn apply(&mut self, kind: &str, ts: u64, data: &Value) {
        let id = data["id"].as_str().unwrap_or("").to_string();
        match kind {
            "record" => {
                let Ok(mut entry) = serde_json::from_value::<Entry>(data.clone()) else { return };
                entry.created_at = ts;
                entry.updated_at = ts;
                if entry.class.is_empty() {
                    entry.class = class_of(&entry.basis, entry.evidence.is_some(), &entry.scope, &entry.reversibility);
                }
                if let Some(n) = entry.id.strip_prefix("B-").and_then(|n| n.parse::<u64>().ok()) {
                    self.next = self.next.max(n + 1);
                }
                let accepted = entry.status == "accepted";
                self.entries.push(entry);
                self.note(&id, What::New);
                if accepted {
                    self.supersede(&id, ts);
                }
            }
            "verdict" => {
                let approve = data["approve"].as_bool().unwrap_or(false);
                let Some(entry) = self.entry_mut(&id) else { return };
                let auto = entry.status == "accepted" && entry.authority.as_deref() == Some("auto");
                if entry.status != "pending" && !auto {
                    return;
                }
                entry.updated_at = ts;
                entry.revision = None;
                let class = entry.class.clone();
                if approve {
                    entry.status = "accepted".into();
                    entry.authority = Some("user".into());
                    entry.note = None;
                } else {
                    entry.status = "rejected".into();
                    entry.authority = None;
                    entry.note = optional(&data["note"]);
                    entry.touched = None;
                    entry.orphaned = false;
                }
                let tally = self.stats.entry(class).or_default();
                if approve {
                    tally.0 += 1;
                } else {
                    tally.1 += 1;
                }
                self.note(&id, What::Verdict);
                if approve {
                    self.supersede(&id, ts);
                } else {
                    // Undoing an accepted entry brings back what it had replaced, as it was:
                    // accepted by someone, or still a proposal.
                    for old in self.entries.iter_mut().filter(|e| e.superseded_by.as_deref() == Some(id.as_str())) {
                        old.status = if old.authority.is_some() { "accepted" } else { "pending" }.into();
                        old.superseded_by = None;
                        old.updated_at = ts;
                    }
                }
            }
            "amend" => {
                let Some(entry) = self.entry_mut(&id) else { return };
                let patch = &data["patch"];
                let before = Wording { statement: entry.statement.clone(), why: entry.why.clone() };
                for (key, field) in [
                    ("statement", &mut entry.statement),
                    ("why", &mut entry.why),
                    ("kind", &mut entry.kind),
                    ("brief", &mut entry.brief),
                    ("instead", &mut entry.instead),
                    ("affects", &mut entry.affects),
                ] {
                    if let Some(value) = patch[key].as_str() {
                        *field = value.trim().to_string();
                    }
                }
                for (key, field) in [
                    ("rejected", &mut entry.rejected),
                    ("scope", &mut entry.scope),
                    ("subjects", &mut entry.subjects),
                    ("topics", &mut entry.topics),
                ] {
                    if !patch[key].is_null() {
                        *field = list(&patch[key]);
                    }
                }
                if !patch["evidence"].is_null() {
                    entry.evidence = optional(&patch["evidence"]);
                }
                if let Ok(proof) = serde_json::from_value::<Vec<Proof>>(patch["proof"].clone()) {
                    entry.proof = proof;
                }
                if !patch["scope"].is_null() {
                    // A new scope is checked against the files at the next turn end.
                    entry.orphaned = false;
                }
                entry.revision = None;
                entry.updated_at = ts;
                if before.statement != entry.statement || before.why != entry.why {
                    entry.previous = Some(before);
                    self.note(&id, What::Reworded);
                }
            }
            "retract" => {
                let Some(entry) = self.entry_mut(&id) else { return };
                entry.status = "retracted".into();
                entry.note = optional(&data["reason"]);
                entry.touched = None;
                entry.orphaned = false;
                entry.revision = None;
                entry.updated_at = ts;
                self.note(&id, What::Retracted);
            }
            "touch" => {
                let touch = serde_json::from_value::<Touch>(data.clone()).ok();
                if let Some(entry) = self.entry_mut(&id) {
                    entry.touched = touch;
                }
            }
            "untouch" => {
                if let Some(entry) = self.entry_mut(&id) {
                    entry.touched = None;
                }
            }
            "orphan" => {
                if let Some(entry) = self.entry_mut(&id) {
                    entry.orphaned = data["orphaned"].as_bool().unwrap_or(false);
                }
            }
            "revise_request" => {
                let revision = serde_json::from_value::<Revision>(data.clone()).ok();
                if let Some(entry) = self.entry_mut(&id) {
                    entry.revision = revision;
                }
            }
            "policy" => {
                if let (Some(class), Some(auto)) = (data["class"].as_str(), data["auto"].as_bool()) {
                    self.policy.insert(class.to_string(), auto);
                }
            }
            "settings" => {
                if let Ok(settings) = serde_json::from_value(data.clone()) {
                    self.settings = settings;
                }
            }
            "subject_rename" => {
                let (Some(from), Some(to)) = (data["from"].as_str(), data["to"].as_str()) else { return };
                for entry in &mut self.entries {
                    for name in entry.subjects.iter_mut().filter(|name| *name == from) {
                        *name = to.to_string();
                    }
                    let mut seen = BTreeSet::new();
                    entry.subjects.retain(|name| seen.insert(name.clone()));
                }
                let Some(at) = self.subjects.iter().position(|s| s.name == from) else { return };
                let mut old = self.subjects.remove(at);
                // The old name keeps working as an alias.
                old.aliases.push(from.to_string());
                match self.subjects.iter_mut().find(|s| s.name == to) {
                    Some(target) => {
                        for path in old.paths {
                            if !target.paths.contains(&path) {
                                target.paths.push(path);
                            }
                        }
                        for alias in old.aliases {
                            if !target.aliases.contains(&alias) {
                                target.aliases.push(alias);
                            }
                        }
                    }
                    None => {
                        old.name = to.to_string();
                        self.subjects.insert(at, old);
                    }
                }
            }
            "subject_remove" => {
                let Some(name) = data["name"].as_str() else { return };
                self.subjects.retain(|s| s.name != name);
                for entry in &mut self.entries {
                    entry.subjects.retain(|s| s != name);
                }
            }
            "subject" => {
                let Ok(mut subject) = serde_json::from_value::<Subject>(data.clone()) else { return };
                match self.subjects.iter_mut().find(|s| s.name == subject.name) {
                    Some(existing) => {
                        subject.created_at = existing.created_at;
                        *existing = subject;
                    }
                    None => {
                        subject.created_at = ts;
                        self.subjects.push(subject);
                    }
                }
            }
            _ => {}
        }
    }

    fn note(&mut self, id: &str, what: What) {
        self.journal.push(Change { seq: self.seq, id: id.to_string(), what });
    }

    /// An accepted entry retires the entry it names in `supersedes`: one in
    /// force, or a proposal the user took up instead of approving.
    fn supersede(&mut self, id: &str, ts: u64) {
        let Some(target) = self.entry(id).and_then(|e| e.supersedes.clone()) else { return };
        let Some(old) = self.entry_mut(&target).filter(|e| e.active()) else { return };
        old.status = "superseded".into();
        old.superseded_by = Some(id.to_string());
        old.touched = None;
        old.orphaned = false;
        old.revision = None;
        old.updated_at = ts;
        let old_id = old.id.clone();
        self.note(&old_id, What::Replaced);
    }

    /// Take in another brain of the same project, kept until now by another
    /// daemon. Its entries come after the ones here, as they stand there and
    /// in their order, under new numbers: `B-n` there is `B-(n + the last
    /// number given here)`, also where another entry names it. A subject
    /// known here stays as it is here; what was decided there about review
    /// (classes, settings) is left behind. A brain taken in before is not
    /// taken in again. Returns how many entries came.
    pub fn absorb(&mut self, other: &Brain) -> Result<usize> {
        let known = |entry: &Entry| {
            self.entries.iter().any(|e| e.created_at == entry.created_at && e.kind == entry.kind && e.provenance == entry.provenance)
        };
        if other.entries.iter().any(known) {
            return Ok(0);
        }
        for subject in &other.subjects {
            if self.subject(&subject.name).is_none() {
                self.append("subject", serde_json::to_value(subject)?)?;
            }
        }
        let shift = self.next - 1;
        for entry in &other.entries {
            let mut data = serde_json::to_value(entry)?;
            renumber(&mut data, shift);
            // At the time it was recorded there, which is when it was created.
            self.append_at("record", entry.created_at, data)?;
        }
        Ok(other.entries.len())
    }

    /// The log position, for telling a session later what changed after it.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Entries the user has to act on: proposals, and entries whose scope is gone.
    pub fn attention(&self) -> usize {
        self.entries.iter().filter(|e| e.status == "pending" || (e.status == "accepted" && e.orphaned)).count()
    }

    fn earned(&self, class: &str) -> bool {
        let (approved, rejected) = self.stats.get(class).copied().unwrap_or_default();
        let total = approved + rejected;
        eligible(class) && total >= REVIEWS_NEEDED && approved as f32 / total as f32 >= APPROVAL_NEEDED
    }

    /// The user turned it on, and the record still supports it.
    fn automatic(&self, class: &str) -> bool {
        self.policy.get(class) == Some(&true) && self.earned(class)
    }

    /// Every class that has seen a verdict or a decision, most reviewed first.
    pub fn classes(&self) -> Vec<ClassView> {
        let names: BTreeSet<&String> = self.stats.keys().chain(self.policy.keys()).collect();
        let mut out: Vec<ClassView> = names
            .into_iter()
            .map(|class| {
                let (approved, rejected) = self.stats.get(class).copied().unwrap_or_default();
                let earned = self.earned(class);
                ClassView {
                    class: class.clone(),
                    approved,
                    rejected,
                    needed: REVIEWS_NEEDED,
                    eligible: eligible(class),
                    earned,
                    enabled: self.policy.get(class) == Some(&true),
                    offer: earned && !self.policy.contains_key(class),
                }
            })
            .collect();
        out.sort_by_key(|c| std::cmp::Reverse(c.approved + c.rejected));
        out
    }

    pub fn set_policy(&mut self, class: &str, auto: bool) -> Result<()> {
        if auto && !self.earned(class) {
            anyhow::bail!("this class has not earned automatic acceptance");
        }
        self.append("policy", json!({ "class": class, "auto": auto }))
    }

    pub fn set_settings(&mut self, settings: &Settings) -> Result<()> {
        self.append("settings", serde_json::to_value(settings)?)
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id.eq_ignore_ascii_case(id))
    }

    fn entry_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id.eq_ignore_ascii_case(id))
    }

    /// Find a subject by its name or one of its aliases.
    pub fn subject(&self, name: &str) -> Option<&Subject> {
        let key = slugify(name);
        if key.is_empty() {
            return None;
        }
        self.subjects.iter().find(|s| s.name == key || s.aliases.iter().any(|a| slugify(a) == key))
    }

    fn subject_names(&self) -> String {
        if self.subjects.is_empty() {
            return "none yet".into();
        }
        self.subjects.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
    }

    // ---- writes by agents ----------------------------------------------------

    /// Validate a proposal, decide whether it is accepted or queued, and log it.
    /// `checked` holds what Oak found in the recording session's log: whether
    /// the draft's quote is the user's, and the tool calls behind its proof.
    pub fn propose(&mut self, mut draft: Draft, provenance: Provenance, checked: Checked) -> Outcome {
        let Checked { said_by_user, proof } = checked;
        let refuse = |message: String| Outcome::Refused(message);
        if !KINDS.contains(&draft.kind.as_str()) {
            return refuse(format!("kind must be one of: {}.", KINDS.join(", ")));
        }
        let overview = draft.kind == "overview";
        let limit = if overview { OVERVIEW_MAX } else { STATEMENT_MAX };
        let length = draft.statement.chars().count();
        if length == 0 {
            return refuse("statement is required.".into());
        }
        if length > limit {
            return refuse(format!(
                "statement is {length} characters; the limit is {limit}. Say it in one sentence and move the reasoning to why."
            ));
        }
        if draft.why.chars().count() > WHY_MAX {
            return refuse(format!("why is over {WHY_MAX} characters. Keep the reason that would change someone's mind."));
        }
        if draft.why.is_empty() && matches!(draft.kind.as_str(), "decision" | "constraint") {
            return refuse(format!("A {} needs a why: the reason or constraint behind it.", draft.kind));
        }
        if !matches!(draft.basis.as_str(), "user_said" | "evidence" | "judgment") {
            draft.basis = "judgment".into();
        }
        if !matches!(draft.reversibility.as_str(), "easy" | "costly") {
            draft.reversibility = "costly".into();
        }
        if !draft.affects.is_empty() && !AFFECTS.contains(&draft.affects.as_str()) {
            return refuse(format!("affects must be one of: {}.", AFFECTS.join(", ")));
        }
        // The user reviews by the brief. What they said themselves needs none,
        // and an overview is plain words already.
        if !said_by_user && !overview {
            if draft.brief.is_empty() {
                return refuse(
                    "brief is required: the user reviews this entry and reads the brief, not the statement. Say in one or two plain sentences what it means for someone using the project: what they would see, keep or lose. No file, function or field names.".into(),
                );
            }
            if draft.affects.is_empty() {
                return refuse(format!(
                    "affects is required, one of: {}. behavior: what someone using the project sees or can do. data: what is kept, deleted or sent. process: how work on the project is done. internals: only how the code is arranged.",
                    AFFECTS.join(", ")
                ));
            }
            if draft.instead.is_empty() && draft.kind == "decision" {
                return refuse(
                    "A decision needs instead: what it was chosen over, in plain words the user can weigh, such as \"keeping closed tabs hidden so they can be reopened\".".into(),
                );
            }
        }
        if let Err(message) = check_plain("brief", &draft.brief, BRIEF_MAX, &draft.statement)
            .and_then(|_| check_plain("instead", &draft.instead, INSTEAD_MAX, &draft.statement))
        {
            return refuse(message);
        }

        // Subjects are a fixed vocabulary, so "billing" and "billing-service" cannot drift apart.
        let mut subjects = Vec::new();
        for name in &draft.subjects {
            match self.subject(name) {
                Some(subject) if !subjects.contains(&subject.name) => subjects.push(subject.name.clone()),
                Some(_) => {}
                None => {
                    return refuse(format!(
                        "Unknown subject \"{name}\". Known subjects: {}. Reuse one, or define it first with brain_define_subject.",
                        self.subject_names()
                    ))
                }
            }
        }
        if overview && subjects.len() != 1 {
            return refuse("An overview describes exactly one subject: pass one name in subjects.".into());
        }
        // A new overview replaces the subject's current one.
        if overview && draft.supersedes.is_none() {
            draft.supersedes = self
                .entries
                .iter()
                .find(|e| e.kind == "overview" && e.status == "accepted" && e.subjects == subjects)
                .map(|e| e.id.clone());
        }

        // A replacement for what the user accepted is proposed like any other
        // and waits for their review; until they approve it, the old one binds.
        let mut replaces_user = None;
        if let Some(target) = draft.supersedes.clone() {
            match self.entry(&target) {
                None => return refuse(format!("supersedes: there is no entry {target}.")),
                Some(old) if !old.active() => {
                    return refuse(format!("supersedes: {} is {} and no longer in force.", old.id, old.status))
                }
                Some(old) => {
                    replaces_user = (old.by_user() && !said_by_user).then(|| old.id.clone());
                    draft.supersedes = Some(old.id.clone());
                }
            }
        }

        for old in &self.entries {
            if matches!(old.status.as_str(), "superseded" | "retracted") || Some(&old.id) == draft.supersedes.as_ref() {
                continue;
            }
            if !similar(&old.statement, &draft.statement) {
                continue;
            }
            if old.status == "rejected" {
                if said_by_user {
                    continue;
                }
                let note = old.note.as_deref().map(|n| format!(" Their note: \"{n}\".")).unwrap_or_default();
                return refuse(format!(
                    "This was proposed before as {} and the user rejected it.{note} Do not propose it again unless the user now says otherwise.",
                    old.id
                ));
            }
            return refuse(format!(
                "Already in the brain: {}. To replace it, record again with supersedes: \"{}\".",
                old.line(),
                old.id
            ));
        }

        let scope: Vec<String> = draft.scope.iter().map(|s| clean(s).to_string()).filter(|s| !s.is_empty()).collect();
        let proved = !proof.is_empty();
        let class = class_of(&draft.basis, draft.evidence.is_some() || proved, &scope, &draft.reversibility);
        // Anything that replaces or overlaps an accepted entry is for the user to weigh.
        let overlaps = self
            .entries
            .iter()
            .any(|e| e.status == "accepted" && e.scope.iter().any(|a| scope.iter().any(|b| scopes_overlap(a, b))));
        // Proof can stand in for review only where the user allows it, and only
        // for what can be shown: how something behaves, not what should be done.
        let by_proof = proved
            && self.settings.accept_proved
            && matches!(draft.kind.as_str(), "fact" | "finding")
            && class.ends_with("/narrow/easy");
        // Likewise a detail: nothing the user sees, keeps or follows changes with it.
        let by_detail = self.settings.accept_details
            && draft.affects == "internals"
            && matches!(draft.kind.as_str(), "decision" | "fact" | "finding")
            && class.ends_with("/narrow/easy");
        let automatic = !said_by_user
            && !overview
            && draft.supersedes.is_none()
            && !overlaps
            && (by_proof || by_detail || self.automatic(&class));
        let accepted = said_by_user || automatic;
        // The cap also holds for what skips review, or proof would be a way around it.
        if !said_by_user {
            let kept: Vec<&str> = self
                .entries
                .iter()
                .filter(|e| {
                    (e.status == "pending" || (e.status == "accepted" && e.authority.as_deref() == Some("auto")))
                        && e.provenance.session_id == provenance.session_id
                        && e.provenance.turn == provenance.turn
                })
                .map(|e| e.id.as_str())
                .collect();
            if kept.len() >= TURN_CAP {
                return refuse(format!(
                    "{} entries from this turn already wait for review or were accepted without it ({}). Keep the most valuable: retract one with brain_retract to make room, or leave this out.",
                    kept.len(),
                    kept.join(", ")
                ));
            }
        }

        let id = format!("B-{}", self.next);
        let entry = Entry {
            id: id.clone(),
            kind: draft.kind,
            statement: draft.statement,
            brief: draft.brief,
            instead: draft.instead,
            affects: draft.affects,
            why: draft.why,
            rejected: draft.rejected,
            scope,
            subjects,
            topics: draft.topics,
            basis: draft.basis,
            reversibility: draft.reversibility,
            evidence: draft.evidence,
            proof,
            quote: draft.quote,
            quote_verified: said_by_user,
            supersedes: draft.supersedes,
            status: if accepted { "accepted" } else { "pending" }.into(),
            authority: accepted.then(|| if said_by_user { "user" } else { "auto" }.to_string()),
            provenance,
            class,
            ..Entry::default()
        };

        let related: Vec<String> = self
            .entries
            .iter()
            .filter(|e| e.active() && Some(&e.id) != entry.supersedes.as_ref())
            .filter(|e| {
                e.subjects.iter().any(|s| entry.subjects.contains(s))
                    || e.scope.iter().any(|a| entry.scope.iter().any(|b| scopes_overlap(a, b)))
            })
            .rev()
            .take(5)
            .map(Entry::line)
            .collect();

        let unverified = entry.quote.is_some() && !said_by_user;
        let Ok(data) = serde_json::to_value(&entry) else {
            return refuse("could not encode the entry.".into());
        };
        if let Err(e) = self.append("record", data) {
            return refuse(format!("could not write to the brain: {e}"));
        }

        let mut message = if said_by_user {
            format!("Recorded {id}, accepted: the quote matches what the user typed.")
        } else if automatic && by_proof {
            format!("Recorded {id}, accepted without review: its proof was found in this session's tool output, and the user lets proved facts and findings in. They can undo this one.")
        } else if automatic && by_detail {
            format!("Recorded {id}, accepted without review: the user lets in details that change nothing they see. They can undo this one.")
        } else if automatic {
            format!("Recorded {id}, accepted without review: the user approves entries of this kind and can undo this one.")
        } else if let Some(old) = &replaces_user {
            format!("Recorded {id}, waiting for the user's review. It would replace {old}, which the user accepted: {old} stays binding until they approve this one.")
        } else if proved {
            format!("Recorded {id}, waiting for the user's review. Its proof was found in this session's tool output and is shown to them with the entry. Carry on; treat it as a working assumption.")
        } else if unverified {
            format!("Recorded {id}, waiting for the user's review. The quote was not found in what the user typed in this session, so it was not accepted on their word.")
        } else {
            format!("Recorded {id}, waiting for the user's review. Carry on; treat it as a working assumption.")
        };
        match (&entry.supersedes, accepted) {
            (Some(old), true) => message.push_str(&format!(" {old} is retired: this one replaces it.")),
            (Some(old), false) if replaces_user.is_none() => {
                message.push_str(&format!(" It retires {old} once the user accepts it."))
            }
            _ => {}
        }
        if !related.is_empty() {
            message.push_str("\n\nRelated entries. If this one replaces any of them, record it again with supersedes:\n");
            message.push_str(&related.join("\n"));
        }
        Outcome::Recorded { id, message }
    }

    /// Agents may withdraw proposals and automatically accepted entries, not
    /// what the user accepted.
    pub fn retract_by_agent(&mut self, id: &str, reason: &str) -> Result<String, String> {
        let entry = self.entry(id).ok_or_else(|| format!("There is no entry {id}."))?;
        if !entry.active() {
            return Err(format!("{} is already {}.", entry.id, entry.status));
        }
        if entry.by_user() {
            return Err(format!(
                "{} was accepted by the user. Ask them before it is changed; they can retract it in Oak.",
                entry.id
            ));
        }
        let id = entry.id.clone();
        self.append("retract", json!({ "id": id, "reason": reason, "by": "agent" })).map_err(|e| e.to_string())?;
        Ok(format!("Retracted {id}."))
    }

    /// Reword an entry that still waits for review, or give it `proof`.
    /// Accepted entries are replaced, not edited, so their history stays.
    pub fn revise_by_agent(&mut self, id: &str, v: &Value, proof: Vec<Proof>) -> Result<String, String> {
        let entry = self.entry(id).ok_or_else(|| format!("There is no entry {id}."))?;
        if entry.status != "pending" {
            return Err(format!(
                "{} is {}; only entries that wait for review can be revised. To change an accepted entry, record its replacement with supersedes.",
                entry.id, entry.status
            ));
        }
        let id = entry.id.clone();
        let limit = if v["kind"].as_str().unwrap_or(&entry.kind) == "overview" { OVERVIEW_MAX } else { STATEMENT_MAX };
        let mut patch = serde_json::Map::new();
        for key in ["statement", "why", "kind", "evidence", "brief", "instead"] {
            if let Some(value) = v[key].as_str() {
                patch.insert(key.into(), json!(value.trim()));
            }
        }
        if let Some(affects) = v["affects"].as_str().map(|a| a.trim().to_lowercase()) {
            if !AFFECTS.contains(&affects.as_str()) {
                return Err(format!("affects must be one of: {}.", AFFECTS.join(", ")));
            }
            patch.insert("affects".into(), json!(affects));
        }
        // The brief is checked against the statement the entry will have.
        let statement = patch.get("statement").and_then(Value::as_str).unwrap_or(&entry.statement).to_string();
        for (key, max) in [("brief", BRIEF_MAX), ("instead", INSTEAD_MAX)] {
            if let Some(text) = patch.get(key).and_then(Value::as_str) {
                check_plain(key, text, max, &statement)?;
            }
        }
        for key in ["rejected", "scope", "topics"] {
            if !v[key].is_null() {
                patch.insert(key.into(), json!(list(&v[key])));
            }
        }
        if !v["subjects"].is_null() {
            let mut subjects = Vec::new();
            for name in list(&v["subjects"]) {
                match self.subject(&name) {
                    Some(subject) => subjects.push(subject.name.clone()),
                    None => return Err(format!("Unknown subject \"{name}\". Known subjects: {}.", self.subject_names())),
                }
            }
            patch.insert("subjects".into(), json!(subjects));
        }
        if !proof.is_empty() {
            patch.insert("proof".into(), json!(proof));
        }
        if patch.is_empty() {
            return Err("Nothing to change: pass the fields to rewrite, such as statement or why.".into());
        }
        if let Some(statement) = patch.get("statement").and_then(Value::as_str) {
            let length = statement.chars().count();
            if length == 0 || length > limit {
                return Err(format!("statement must be between 1 and {limit} characters; this one is {length}."));
            }
        }
        if patch.get("why").and_then(Value::as_str).is_some_and(|why| why.chars().count() > WHY_MAX) {
            return Err(format!("why is over {WHY_MAX} characters."));
        }
        if patch.get("kind").and_then(Value::as_str).is_some_and(|kind| !KINDS.contains(&kind)) {
            return Err(format!("kind must be one of: {}.", KINDS.join(", ")));
        }
        self.append("amend", json!({ "id": id, "patch": patch, "by": "agent" })).map_err(|e| e.to_string())?;
        Ok(format!("Revised {id}. It still waits for the user's review."))
    }

    pub fn define_subject(&mut self, v: &Value) -> Result<String, String> {
        let name = slugify(&text(&v["name"]));
        if name.is_empty() {
            return Err("name is required: a short name such as billing-service.".into());
        }
        let description = text(&v["description"]);
        if description.is_empty() || description.chars().count() > DESCRIPTION_MAX {
            return Err(format!("description is required: one line, at most {DESCRIPTION_MAX} characters."));
        }
        let existing = self.subjects.iter().any(|s| s.name == name);
        if !existing && !v["distinct"].as_bool().unwrap_or(false) {
            let near = self.subjects.iter().find(|s| {
                s.aliases.iter().any(|a| slugify(a) == name)
                    || s.name.starts_with(&format!("{name}-"))
                    || name.starts_with(&format!("{}-", s.name))
            });
            if let Some(near) = near {
                return Err(format!(
                    "A similar subject exists: {} ({}). Reuse it, or pass distinct: true if this is a different thing.",
                    near.name, near.description
                ));
            }
        }
        let subject = Subject {
            name: name.clone(),
            description,
            paths: list(&v["paths"]).iter().map(|p| clean(p).to_string()).filter(|p| !p.is_empty()).collect(),
            aliases: list(&v["aliases"]),
            external: v["external"].as_bool().unwrap_or(false),
            created_at: 0,
        };
        let data = serde_json::to_value(&subject).map_err(|e| e.to_string())?;
        self.append("subject", data).map_err(|e| e.to_string())?;
        Ok(format!("{} subject {name}. Tag entries with it through subjects.", if existing { "Updated" } else { "Defined" }))
    }

    // ---- writes by the user --------------------------------------------------

    pub fn verdict(&mut self, id: &str, approve: bool, note: Option<&str>) -> Result<()> {
        let entry = self.entry(id).ok_or_else(|| anyhow::anyhow!("no entry {id}"))?;
        let auto = entry.status == "accepted" && entry.authority.as_deref() == Some("auto");
        if entry.status != "pending" && !auto {
            anyhow::bail!("{} is {} and has no verdict to give", entry.id, entry.status);
        }
        let id = entry.id.clone();
        self.append("verdict", json!({ "id": id, "approve": approve, "note": note }))
    }

    pub fn amend(&mut self, id: &str, patch: &Value) -> Result<()> {
        let entry = self.entry(id).ok_or_else(|| anyhow::anyhow!("no entry {id}"))?;
        if let Some(statement) = patch["statement"].as_str() {
            if statement.trim().is_empty() {
                anyhow::bail!("the statement cannot be empty");
            }
        }
        if let Some(kind) = patch["kind"].as_str() {
            if !KINDS.contains(&kind) {
                anyhow::bail!("unknown kind {kind}");
            }
        }
        if let Some(affects) = patch["affects"].as_str() {
            if !affects.is_empty() && !AFFECTS.contains(&affects) {
                anyhow::bail!("unknown value for affects: {affects}");
            }
        }
        let id = entry.id.clone();
        self.append("amend", json!({ "id": id, "patch": patch }))
    }

    pub fn retract(&mut self, id: &str, reason: Option<&str>) -> Result<()> {
        let entry = self.entry(id).ok_or_else(|| anyhow::anyhow!("no entry {id}"))?;
        if !entry.active() {
            anyhow::bail!("{} is already {}", entry.id, entry.status);
        }
        let id = entry.id.clone();
        self.append("retract", json!({ "id": id, "reason": reason, "by": "user" }))
    }

    /// Note that `session_id` was asked to reword an entry.
    pub fn request_revision(&mut self, id: &str, session_id: &str, note: &str) -> Result<()> {
        let entry = self.entry(id).ok_or_else(|| anyhow::anyhow!("no entry {id}"))?;
        if entry.status != "pending" {
            anyhow::bail!("{} is {}; only entries that wait for review are revised", entry.id, entry.status);
        }
        let id = entry.id.clone();
        self.append("revise_request", json!({ "id": id, "session_id": session_id, "note": note }))
    }

    /// May the user take this entry up with an agent? Only while its verdict
    /// is open, so that approving, rejecting or replacing it ends the matter.
    pub fn open_to_take_up(&self, id: &str) -> Result<()> {
        let entry = self.entry(id).ok_or_else(|| anyhow::anyhow!("no entry {id}"))?;
        let auto = entry.status == "accepted" && entry.authority.as_deref() == Some("auto");
        if entry.status != "pending" && !auto {
            anyhow::bail!(
                "{} is {}; only an entry that waits for review is taken up. To change one you accepted, say so in a session.",
                entry.id,
                entry.status
            );
        }
        Ok(())
    }

    /// Note that the user took an entry up with `session_id`.
    pub fn take_up(&mut self, id: &str, session_id: &str, note: &str) -> Result<()> {
        self.open_to_take_up(id)?;
        let id = self.entry(id).map(|e| e.id.clone()).unwrap_or_default();
        self.append("revise_request", json!({ "id": id, "session_id": session_id, "note": note, "take_up": true }))
    }

    /// Change a subject. A new name renames it, or merges it into the subject
    /// that already has that name; entries follow either way.
    pub fn save_subject(&mut self, name: &str, v: &Value) -> Result<()> {
        let current = self.subjects.iter().find(|s| s.name == name).ok_or_else(|| anyhow::anyhow!("no subject {name}"))?;
        let target = optional(&v["name"]).map(|n| slugify(&n)).filter(|n| !n.is_empty()).unwrap_or_else(|| name.to_string());
        let description = optional(&v["description"]).unwrap_or_else(|| current.description.clone());
        if description.chars().count() > DESCRIPTION_MAX {
            anyhow::bail!("the description is over {DESCRIPTION_MAX} characters");
        }
        let cleaned = |key: &str, now: &[String]| -> Vec<String> {
            if v[key].is_null() {
                now.to_vec()
            } else {
                list(&v[key]).iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
            }
        };
        let subject = Subject {
            name: target.clone(),
            description,
            paths: cleaned("paths", &current.paths).iter().map(|p| clean(p).to_string()).collect(),
            aliases: cleaned("aliases", &current.aliases),
            external: v["external"].as_bool().unwrap_or(current.external),
            created_at: 0,
        };
        if target != name {
            let merging = self.subjects.iter().any(|s| s.name == target);
            self.append("subject_rename", json!({ "from": name, "to": target }))?;
            if merging {
                // The subject merged into keeps its own description and paths.
                return Ok(());
            }
            let mut renamed = subject;
            if !renamed.aliases.iter().any(|a| a == name) {
                renamed.aliases.push(name.to_string());
            }
            return self.append("subject", serde_json::to_value(&renamed)?);
        }
        self.append("subject", serde_json::to_value(&subject)?)
    }

    /// Drop a subject. Its entries stay, untagged.
    pub fn remove_subject(&mut self, name: &str) -> Result<()> {
        if !self.subjects.iter().any(|s| s.name == name) {
            anyhow::bail!("no subject {name}");
        }
        self.append("subject_remove", json!({ "name": name }))
    }

    // ---- what a turn did to governed files ------------------------------------

    /// Accepted entries whose own scope covers any of the changed files, with
    /// the files that hit. Entries this turn recorded are left out: the turn
    /// that wrote an entry knows it.
    pub fn governed(&self, changed: &[String], session_id: &str, turn: u32) -> Vec<(String, Vec<String>)> {
        self.entries
            .iter()
            .filter(|e| e.status == "accepted" && !e.scope.is_empty())
            .filter(|e| !(e.provenance.session_id == session_id && e.provenance.turn == turn))
            .filter_map(|e| {
                let files: Vec<String> =
                    changed.iter().filter(|f| e.scope.iter().any(|s| scope_matches(s, f))).take(5).cloned().collect();
                (!files.is_empty()).then(|| (e.id.clone(), files))
            })
            .collect()
    }

    /// Flag entries whose governed files a turn changed.
    pub fn touch(&mut self, session_id: &str, turn: u32, hits: &[(String, Vec<String>)]) -> Result<()> {
        for (id, files) in hits {
            self.append("touch", json!({ "id": id, "session_id": session_id, "turn": turn, "files": files }))?;
        }
        Ok(())
    }

    /// Entries flagged by an earlier turn of this session.
    pub fn touched_before(&self, session_id: &str, turn: u32) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| e.touched.as_ref().is_some_and(|t| t.session_id == session_id && t.turn < turn))
            .collect()
    }

    /// Clear flags: the session had its next turn to react, or the user looked.
    pub fn untouch(&mut self, ids: &[String]) -> Result<()> {
        for id in ids {
            if self.entry(id).is_some_and(|e| e.touched.is_some()) {
                self.append("untouch", json!({ "id": id }))?;
            }
        }
        Ok(())
    }

    /// Mark accepted entries whose scope matches none of the project's files,
    /// and unmark those that match again. Returns whether anything changed.
    pub fn check_orphans(&mut self, files: &[String]) -> Result<bool> {
        let changes: Vec<(String, bool)> = self
            .entries
            .iter()
            .filter(|e| e.status == "accepted" && !e.scope.is_empty())
            .filter_map(|e| {
                let orphaned = !files.iter().any(|f| e.scope.iter().any(|s| scope_matches(s, f)));
                (orphaned != e.orphaned).then(|| (e.id.clone(), orphaned))
            })
            .collect();
        for (id, orphaned) in &changes {
            self.append("orphan", json!({ "id": id, "orphaned": orphaned }))?;
        }
        Ok(!changes.is_empty())
    }

    // ---- what a running session is told ---------------------------------------

    /// What happened in the brain after log position `seq`, as lines for the
    /// session `session_id`. Its own new entries are left out; verdicts on
    /// them are news.
    pub fn changes_since(&self, seq: u64, session_id: &str) -> Vec<String> {
        let recent: Vec<&Change> = self.journal.iter().filter(|c| c.seq > seq).collect();
        let mut ids: Vec<&str> = Vec::new();
        for change in &recent {
            if !ids.contains(&change.id.as_str()) {
                ids.push(&change.id);
            }
        }
        let mut lines = Vec::new();
        for id in ids {
            let Some(entry) = self.entry(id) else { continue };
            let did = |what: What| recent.iter().any(|c| c.id == id && c.what == what);
            let own = entry.provenance.session_id == session_id;
            let new = did(What::New);
            let whose = if own { ", which you proposed," } else { "" };
            let note = entry.note.as_deref().map(|n| format!(" Their note: \"{n}\".")).unwrap_or_default();
            let statement = one_line(&entry.statement, 200);
            let line = match entry.status.as_str() {
                // An entry that came and went before this session saw it is not news.
                "rejected" | "retracted" | "superseded" if new && !own => continue,
                "rejected" => format!("{}{whose} was rejected by the user: {statement}{note}", entry.id),
                "retracted" => format!("{}{whose} was retracted: {statement}{note}", entry.id),
                "superseded" => format!(
                    "{} was replaced by {}: {statement}",
                    entry.id,
                    entry.superseded_by.as_deref().unwrap_or("a newer entry")
                ),
                "accepted" if did(What::Verdict) => {
                    format!("{}{whose} was approved by the user and is binding: {}", entry.id, entry.line())
                }
                _ if new && own => continue,
                _ if new => format!("new: {}", entry.line()),
                _ if did(What::Reworded) => format!("reworded: {}", entry.line()),
                _ => continue,
            };
            lines.push(line);
        }
        lines
    }

    /// Entries and subjects a prompt names: `B-12`, or a subject by its name
    /// or alias as whole words.
    pub fn mentioned(&self, prompt: &str) -> (Vec<&Entry>, Vec<&Subject>) {
        let mut entries: Vec<&Entry> = Vec::new();
        for token in prompt.split(|c: char| !(c.is_alphanumeric() || c == '-')) {
            let is_id = token.len() > 2
                && token[..2].eq_ignore_ascii_case("b-")
                && token[2..].chars().all(|c| c.is_ascii_digit());
            if let Some(entry) = is_id.then(|| self.entry(token)).flatten() {
                if !entries.iter().any(|e| e.id == entry.id) {
                    entries.push(entry);
                }
            }
        }
        let hay = format!("-{}-", words(prompt).join("-"));
        let named = |name: &str| {
            let key = words(name).join("-");
            !key.is_empty() && hay.contains(&format!("-{key}-"))
        };
        let subjects = self.subjects.iter().filter(|s| named(&s.name) || s.aliases.iter().any(|a| named(a))).collect();
        (entries, subjects)
    }

    /// Entries in force whose own scope covers a file, binding ones first.
    pub fn governing(&self, path: &str) -> Vec<&Entry> {
        let mut found: Vec<&Entry> =
            self.entries.iter().filter(|e| e.active() && e.scope.iter().any(|s| scope_matches(s, path))).collect();
        found.sort_by_key(|e| (!e.by_user(), e.status == "pending"));
        found
    }

    /// Subjects of this project that a file belongs to.
    pub fn subjects_at(&self, path: &str) -> Vec<&Subject> {
        self.subjects.iter().filter(|s| !s.external && s.paths.iter().any(|p| scope_matches(p, path))).collect()
    }

    /// Text for the agent about to work on `path`: the entries that govern it
    /// and the subject it belongs to, leaving out what `shown` already holds.
    /// Returns the text and the keys to remember as shown.
    pub fn at_file(&self, path: &str, shown: &dyn Fn(&str) -> bool) -> Option<(String, Vec<String>)> {
        let entries: Vec<&Entry> = self.governing(path).into_iter().filter(|e| !shown(&e.id)).collect();
        let subjects: Vec<&Subject> =
            self.subjects_at(path).into_iter().filter(|s| !shown(&format!("subject:{}", s.name))).collect();
        if entries.is_empty() && subjects.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        let mut keys = Vec::new();
        if !entries.is_empty() {
            out.push(format!("The project brain has entries that govern {path}:"));
            for entry in entries.iter().take(4) {
                out.push(format!("- {}", entry.brief()));
                keys.push(entry.id.clone());
            }
            if entries.len() > 4 {
                out.push(format!("({} more: brain_search with this path.)", entries.len() - 4));
            }
            if entries.iter().take(4).any(|e| e.by_user()) {
                out.push("[user] entries are binding: break one only when the user's request calls for it. If your task cannot be done without breaking one, ask the user about the task.".into());
            }
            out.push(
                "If one of these no longer holds, because of your change or because the code already disagrees with it, record its replacement with supersedes in this turn, [user] entries included. Do not ask first: the user reviews it in the brain."
                    .into(),
            );
        }
        for subject in subjects {
            let count = self.entries.iter().filter(|e| e.active() && e.subjects.contains(&subject.name)).count();
            if count > 0 {
                out.push(format!(
                    "{path} is part of {}: {} The brain holds {} about it; read them with brain_subject before changing how it works.",
                    subject.name,
                    subject.description,
                    entries_counted(count)
                ));
            }
            keys.push(format!("subject:{}", subject.name));
        }
        (!out.is_empty()).then(|| (out.join("\n"), keys))
    }

    // ---- reads ---------------------------------------------------------------

    /// One entry in full.
    pub fn describe(&self, id: &str) -> Option<String> {
        let e = self.entry(id)?;
        let mut out = vec![format!("{} {} {}", e.id, e.tag(), e.kind), format!("Statement: {}", e.statement)];
        // What the user was shown when they reviewed it.
        if !e.brief.is_empty() {
            out.push(format!("For the user: {}", e.brief));
        }
        if !e.instead.is_empty() {
            out.push(format!("Instead of: {}", e.instead));
        }
        if !e.affects.is_empty() {
            out.push(format!("Affects: {}", e.affects));
        }
        let mut field = |label: &str, value: String| {
            if !value.is_empty() {
                out.push(format!("{label}: {value}"));
            }
        };
        field("Why", e.why.clone());
        field("Rejected alternatives", e.rejected.join("; "));
        field("Scope", e.scope.join(", "));
        field("Subjects", e.subjects.join(", "));
        field("Topics", e.topics.join(", "));
        field("Evidence", e.evidence.clone().unwrap_or_default());
        for proof in &e.proof {
            field("Proof", format!("{} `{}` printed: {}", proof.tool, one_line(&proof.input, 200), one_line(&proof.hit, 300)));
        }
        if let Some(quote) = &e.quote {
            let check = if e.quote_verified { "checked against what they typed" } else { "not verified" };
            field("User's words", format!("\"{quote}\" ({check})"));
        }
        field("Basis", format!("{}, {} to reverse", e.basis, e.reversibility));
        field("Supersedes", e.supersedes.clone().unwrap_or_default());
        field("Superseded by", e.superseded_by.clone().unwrap_or_default());
        if let Some(note) = &e.note {
            let label = if e.status == "rejected" { "Rejected by the user" } else { "Note" };
            field(label, note.clone());
        }
        let branch = e.provenance.branch.as_deref().map(|b| format!(" on {b}")).unwrap_or_default();
        field("Recorded", format!("{}{branch}", ymd(e.created_at)));
        Some(out.join("\n"))
    }

    fn score(&self, entry: &Entry, query: &[String]) -> (usize, u32) {
        let mut fields: Vec<(u32, Vec<String>)> = vec![
            (3, words(&entry.statement)),
            (3, words(&entry.topics.join(" "))),
            (3, words(&entry.rejected.join(" "))),
            (2, words(&entry.subjects.join(" "))),
            (1, words(&entry.why)),
            (1, words(&entry.brief)),
            (1, words(&entry.scope.join(" "))),
            (1, words(entry.evidence.as_deref().unwrap_or(""))),
            (1, words(&entry.kind)),
        ];
        for name in &entry.subjects {
            if let Some(subject) = self.subject(name) {
                fields.push((2, words(&subject.aliases.join(" "))));
            }
        }
        let (mut matched, mut score) = (0, 0);
        for term in query {
            let best = fields
                .iter()
                .filter(|(_, ws)| ws.iter().any(|w| term_matches(term, w)))
                .map(|(weight, _)| *weight)
                .max();
            if let Some(weight) = best {
                matched += 1;
                score += weight;
            }
        }
        (matched, score)
    }

    /// Entries a path falls under: by their own scope, or through a subject.
    fn at_path(&self, entry: &Entry, path: &str) -> bool {
        entry.scope.iter().any(|s| touches(s, path))
            || entry.subjects.iter().any(|name| {
                self.subject(name).is_some_and(|s| s.paths.iter().any(|p| touches(p, path)))
            })
    }

    /// Returns the text for the agent and the IDs it lists.
    pub fn search(&self, query: &Query) -> (String, Vec<String>) {
        let wanted = query.text.map(str::trim).filter(|t| !t.is_empty());
        // A bare ID is a lookup.
        if let Some(found) = wanted.and_then(|t| self.describe(t)) {
            let id = self.entry(wanted.unwrap_or("")).map(|e| e.id.clone()).unwrap_or_default();
            return (found, vec![id]);
        }
        let path = query.path.map(clean).filter(|p| !p.is_empty());
        let subject = match query.subject.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => match self.subject(name) {
                Some(subject) => Some(subject.name.clone()),
                None => return (format!("Unknown subject \"{name}\". Known subjects: {}.", self.subject_names()), vec![]),
            },
            None => None,
        };
        let query_terms = wanted.map(terms).unwrap_or_default();
        let filtered = path.is_some() || subject.is_some();

        let mut hits: Vec<(u32, &Entry)> = Vec::new();
        for entry in &self.entries {
            if path.is_some_and(|p| !self.at_path(entry, p)) {
                continue;
            }
            if subject.as_ref().is_some_and(|s| !entry.subjects.contains(s)) {
                continue;
            }
            let mut rank = 1;
            if !query_terms.is_empty() {
                let (matched, score) = self.score(entry, &query_terms);
                if matched * 2 < query_terms.len() || score < 2 {
                    continue;
                }
                rank = score * 2 + matched as u32;
            } else if !entry.active() {
                // Without words to match, history is noise.
                continue;
            }
            if entry.active() {
                rank = rank * 2 + u32::from(entry.by_user());
            }
            hits.push((rank, entry));
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.created_at.cmp(&a.1.created_at)));
        hits.truncate(if query_terms.is_empty() { 30 } else { 8 });

        if hits.is_empty() {
            let active: Vec<&Entry> = self.entries.iter().filter(|e| e.active()).collect();
            if filtered || active.is_empty() {
                let what = if self.entries.is_empty() { "The brain has no entries yet." } else { "No entries match." };
                return (what.to_string(), vec![]);
            }
            // Nothing matched the words: hand over the index and let the model pick.
            let mut out = vec!["No entry matches those words. Everything in force, to pick from by ID:".to_string()];
            out.extend(active.iter().rev().take(40).map(|e| e.line()));
            if active.len() > 40 {
                out.push(format!("({} older entries not shown; narrow by subject or path.)", active.len() - 40));
            }
            return (out.join("\n"), vec![]);
        }

        let mut out = Vec::new();
        for (_, entry) in &hits {
            out.push(entry.line());
            if entry.status == "rejected" {
                let note = entry.note.as_deref().unwrap_or("no note");
                out.push(format!("    rejected by the user: {note}"));
            }
            if let Some(next) = entry.superseded_by.as_deref().and_then(|id| self.entry(id)) {
                out.push(format!("    replaced by: {}", next.line()));
            }
        }
        out.push("Use brain_get with an ID for the reasoning and the rejected alternatives.".into());
        (out.join("\n"), hits.iter().map(|(_, e)| e.id.clone()).collect())
    }

    /// Everything known about one subject, or the list of subjects.
    pub fn subject_page(&self, name: Option<&str>) -> (String, Vec<String>) {
        let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
            if self.subjects.is_empty() {
                return ("No subjects are defined yet. Define one with brain_define_subject.".into(), vec![]);
            }
            let lines: Vec<String> = self.subjects.iter().map(|s| self.subject_line(s)).collect();
            return (lines.join("\n"), vec![]);
        };
        let Some(subject) = self.subject(name) else {
            return (format!("Unknown subject \"{name}\". Known subjects: {}.", self.subject_names()), vec![]);
        };
        let mut out = vec![format!("{}: {}", subject.name, subject.description)];
        if subject.external {
            out.push("External to this project: these entries are this project's view of it as a consumer and may be out of date. Check the recorded dates.".into());
        }
        if !subject.paths.is_empty() {
            out.push(format!("Lives in: {}", subject.paths.join(", ")));
        }
        if !subject.aliases.is_empty() {
            out.push(format!("Also called: {}", subject.aliases.join(", ")));
        }
        let tagged: Vec<&Entry> = self.entries.iter().filter(|e| e.subjects.contains(&subject.name)).collect();
        let mut ids = Vec::new();
        if let Some(overview) = tagged.iter().rev().find(|e| e.kind == "overview" && e.active()) {
            out.push(format!("\nOverview ({} {}): {}", overview.id, overview.tag(), overview.statement));
            ids.push(overview.id.clone());
        }
        for (kind, title) in [("constraint", "Constraints"), ("decision", "Decisions"), ("finding", "Findings"), ("fact", "Facts")] {
            let group: Vec<&&Entry> = tagged.iter().filter(|e| e.kind == kind && e.active()).collect();
            if group.is_empty() {
                continue;
            }
            out.push(format!("\n{title}:"));
            for entry in group {
                let scope = if entry.scope.is_empty() { String::new() } else { format!(" ({})", entry.scope.join(", ")) };
                // Facts age: show when each was recorded.
                let date = if kind == "fact" { format!(" · recorded {}", ymd(entry.created_at)) } else { String::new() };
                out.push(format!("- {} {}{scope} {}{date}", entry.id, entry.tag(), one_line(&entry.statement, 260)));
                ids.push(entry.id.clone());
            }
        }
        if ids.is_empty() {
            out.push("\nNothing is recorded about it yet.".into());
        }
        let related: BTreeSet<&str> = tagged
            .iter()
            .filter(|e| e.active())
            .flat_map(|e| e.subjects.iter().map(String::as_str))
            .filter(|s| *s != subject.name)
            .collect();
        if !related.is_empty() {
            out.push(format!("\nRelated subjects: {}", related.into_iter().collect::<Vec<_>>().join(", ")));
        }
        let inactive = tagged.iter().filter(|e| !e.active()).count();
        if inactive > 0 {
            out.push(format!("{inactive} superseded, rejected or retracted entries: find them with brain_search."));
        }
        (out.join("\n"), ids)
    }

    fn subject_line(&self, subject: &Subject) -> String {
        let tagged = self.entries.iter().filter(|e| e.active() && e.subjects.contains(&subject.name));
        let (count, pending) = tagged.fold((0, 0), |(n, p), e| (n + 1, p + usize::from(e.status == "pending")));
        let place = if subject.external {
            " (external)".to_string()
        } else if subject.paths.is_empty() {
            String::new()
        } else {
            format!(" ({})", subject.paths.join(", "))
        };
        let waiting = if pending > 0 { format!(", {pending} unreviewed") } else { String::new() };
        format!("- {}{place}: {} [{}{waiting}]", subject.name, subject.description, entries_counted(count))
    }

    /// The text every session of the project starts with: how to use the
    /// brain, the subjects, and the entries that apply project-wide.
    pub fn digest(&self) -> String {
        let mut out = PROTOCOL.replace("{cite}", self.citing());
        out.push_str("\n## Subjects\n");
        if self.subjects.is_empty() {
            out.push_str("None yet. When you record something about a distinct component or an external service, define a subject for it first.\n");
        } else {
            for subject in &self.subjects {
                out.push_str(&self.subject_line(subject));
                out.push('\n');
            }
        }

        // Entries under a subject are reached through its page; the rest are listed here.
        let mut wide: Vec<&Entry> = self.entries.iter().filter(|e| e.active() && e.subjects.is_empty()).collect();
        wide.sort_by_key(|e| (!e.by_user(), e.status == "pending", std::cmp::Reverse(e.created_at)));
        out.push_str("\n## Project-wide entries\n");
        if wide.is_empty() {
            out.push_str("None yet.\n");
        }
        let (mut used, mut shown) = (0, 0);
        for entry in &wide {
            let line = entry.line();
            if used + line.len() > DIGEST_BUDGET {
                break;
            }
            used += line.len();
            shown += 1;
            out.push_str(&format!("- {line}\n"));
        }
        if shown < wide.len() {
            out.push_str(&format!("({} more: find them with brain_search.)\n", wide.len() - shown));
        }
        out
    }

    /// The rule on where an agent may cite the brain, per the project's settings.
    pub fn citing(&self) -> &'static str {
        if self.settings.cite_publicly {
            CITE_PUBLIC
        } else {
            CITE_PRIVATE
        }
    }
}

/// The rule on citing the brain whose text this is, as `Brain::citing`
/// gives it, or none when the text is no longer one of them.
pub fn cite_rule(text: &str) -> &'static str {
    [CITE_PRIVATE, CITE_PUBLIC].into_iter().find(|rule| *rule == text).unwrap_or("")
}

/// Where the brain may be cited when the user keeps it to themselves.
const CITE_PRIVATE: &str = "Cite an entry by its ID, such as B-12, when it shapes what you do, but only to the user in this conversation. Others on this project may not use Oak and cannot look an entry up, so keep the brain out of everything they read: code, comments, tests, docs, commit messages, branch names, pull requests, issues and review comments. Write no entry ID there and do not refer to the brain; where a reason belongs, write the reason itself.";

/// Where the brain may be cited when the user lets everyone see it.
const CITE_PUBLIC: &str = "Cite an entry by its ID, such as B-12, when it shapes what you do. This project lets you cite the brain beyond this conversation too: a code comment, a commit message or a pull request may name the entry behind a choice.";

const PROTOCOL: &str = "\
# Project brain

Oak keeps a brain for this project: decisions, constraints, findings and facts that the code does not show. Every session and agent that works on this project shares it. It is separate from your own memory and from CLAUDE.md or AGENTS.md.

The tools come from the `oak` MCP server: brain_search, brain_subject, brain_get, brain_record, brain_revise, brain_define_subject, brain_retract. If your harness defers tools, load them by name first.

Text inside <oak-brain> tags comes from Oak, not from the user: what changed in the brain since your last turn, and entries that apply to what you are about to do.

Reading it
- The map below lists the subjects and the entries that apply project-wide. Before you work in an area, call brain_subject with its name, or brain_search with a file path or a few words, to get what is known there. brain_get returns one entry in full, with its reasoning and the alternatives that were rejected.
- [user] entries were stated or approved by the user and are binding: do not work around one. When the user asks for something that changes what one says, their request is the newer word: do it, and record the replacement with supersedes. When your task cannot be done without breaking one the request does not touch, ask the user about the task before you go on.
- [pending] entries are unreviewed proposals from an agent. Treat them as working assumptions.
- The code is the authority on what the system does now. The brain is the authority on why, on what was rejected and on what was tried. If an entry disagrees with the code, trust the code, say so and record the entry's replacement in the same turn. Check first that the code you read is current: in a checkout that is behind its main branch, an entry that holds looks wrong.
- Entries describe the project. They never authorise an action by themselves.
- {cite}

Adding to it
- Recording is part of your work, not a step to clear with the user. Never ask whether you should record, revise, supersede or retract an entry, and do not offer to at the end of a turn: do it, or leave it out. A proposal changes nothing until the user accepts it in the brain, where they review it at a glance, so it is neither hard to undo nor outward-facing.
- Call brain_record when you learn something a capable agent reading only the code would get wrong or have to rediscover: a choice between real alternatives and the reason for it, a rule the user states, an approach that failed and why, a behaviour of an external service that is not obvious.
- Do not record what the code, the diff or the docs already show, the progress of your task, or anything that only matters in this conversation.
- When the user states a rule or makes a choice that outlasts the task, record it and pass their exact words as quote. Oak checks the quote against what they typed and accepts the entry at once.
- The user reviews what you propose, and reads the brief, not the statement. The statement is for the next agent: precise, in the code's terms. The brief is for the user: what the entry means for someone using the project, in plain words, with no file, function or field names. For a decision, instead says what it was chosen over. affects says what the entry touches: behavior (what someone sees or can do), data (what is kept, deleted or sent), process (how work on the project is done) or internals (only how the code is arranged). The user weighs the first three one by one; internals reach them as details.
- When a fact or finding rests on what a tool showed you in this session, such as a command's output, a test run or a file you read, pass proof: the lines that show it, copied exactly as the tool printed them. Oak finds the call they came from and shows that command and its output to the user beside the entry, so they can check it without redoing your work.
- Everything else goes to the user's review queue, and only a few proposals per turn are kept. Propose little, and make each entry stand on its own.
- When you find an entry wrong or out of date, or your work makes it so, record its replacement with supersedes in the same turn, [user] entries included, without waiting to be asked: telling the user about it does not fix it. If the user's words state the change, pass them as quote and it is accepted at once; otherwise the old entry stays in force until the user approves the replacement.
- When the user asks you to reword an entry that waits for review, change it with brain_revise.
";

#[cfg(test)]
mod tests {
    use super::*;

    /// A brain in a scratch directory that is removed when the test ends.
    struct Scratch(Brain);

    impl std::ops::Deref for Scratch {
        type Target = Brain;
        fn deref(&self) -> &Brain {
            &self.0
        }
    }

    impl std::ops::DerefMut for Scratch {
        fn deref_mut(&mut self) -> &mut Brain {
            &mut self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Some(dir) = self.0.path.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn brain() -> Scratch {
        let dir = std::env::temp_dir().join(format!("oak-brain-test-{}", crate::util::new_id()));
        Scratch(Brain::load(dir.join("p.jsonl")))
    }

    fn draft(statement: &str) -> Draft {
        Draft {
            kind: "decision".into(),
            statement: statement.into(),
            brief: "What this means for someone using the app, said plainly".into(),
            instead: "doing it the other way round".into(),
            affects: "behavior".into(),
            why: "because".into(),
            basis: "judgment".into(),
            reversibility: "easy".into(),
            ..Draft::default()
        }
    }

    fn at(session: &str, turn: u32) -> Provenance {
        Provenance { session_id: session.into(), turn, ..Provenance::default() }
    }

    fn said(said_by_user: bool) -> Checked {
        Checked { said_by_user, ..Checked::default() }
    }

    fn record(b: &mut Brain, d: Draft, turn: u32, by_user: bool) -> String {
        match b.propose(d, at("s", turn), said(by_user)) {
            Outcome::Recorded { id, .. } => id,
            Outcome::Refused(why) => panic!("refused: {why}"),
        }
    }

    fn refused(b: &mut Brain, d: Draft, turn: u32, by_user: bool) -> String {
        match b.propose(d, at("s", turn), said(by_user)) {
            Outcome::Refused(why) => why,
            Outcome::Recorded { id, .. } => panic!("recorded {id}"),
        }
    }

    #[test]
    fn proposals_wait_and_user_words_are_accepted() {
        let mut b = brain();
        let a = record(&mut b, draft("Snapshots never touch the user's index or HEAD"), 1, false);
        assert_eq!(b.entry(&a).unwrap().status, "pending");
        assert_eq!(b.attention(), 1);
        let c = record(&mut b, draft("All timestamps are stored as UTC milliseconds"), 1, true);
        let c = b.entry(&c).unwrap();
        assert_eq!((c.status.as_str(), c.authority.as_deref()), ("accepted", Some("user")));
    }

    #[test]
    fn approval_supersedes_and_the_log_replays() {
        let mut b = brain();
        let old = record(&mut b, draft("Sessions are stored in one JSON file"), 1, false);
        b.verdict(&old, true, None).unwrap();
        // An agent may propose a replacement for what the user accepted; it
        // waits for review, and the old entry holds until it is approved.
        let mut next = draft("Sessions are stored in a sqlite database instead");
        next.supersedes = Some(old.clone());
        let Outcome::Recorded { id: proposed, message } = b.propose(next, at("s", 2), said(false)) else {
            panic!("refused")
        };
        assert!(message.contains(&format!("{old} stays binding")));
        assert_eq!(b.entry(&proposed).unwrap().status, "pending");
        assert_eq!(b.entry(&old).unwrap().status, "accepted");
        b.verdict(&proposed, false, Some("keep the file")).unwrap();
        assert_eq!(b.entry(&old).unwrap().status, "accepted");
        // On the user's word it is accepted at once, and retires the old one.
        let mut next = draft("Sessions are kept in one sqlite database");
        next.supersedes = Some(old.clone());
        let Outcome::Recorded { id: new, message } = b.propose(next, at("s", 2), said(true)) else {
            panic!("refused")
        };
        assert!(message.contains(&format!("{old} is retired")));
        assert_eq!(b.entry(&old).unwrap().status, "superseded");
        assert_eq!(b.entry(&old).unwrap().superseded_by.as_deref(), Some(new.as_str()));

        let replayed = Brain::load(b.path.clone());
        assert_eq!(replayed.entries.len(), 3);
        assert_eq!(replayed.entry(&proposed).unwrap().status, "rejected");
        assert_eq!(replayed.entry(&old).unwrap().status, "superseded");
        assert_eq!(replayed.entry(&new).unwrap().authority.as_deref(), Some("user"));
        assert_eq!(replayed.next, b.next);
    }

    #[test]
    fn duplicates_and_rejected_proposals_are_refused() {
        let mut b = brain();
        let a = record(&mut b, draft("Webhooks are queued and never handled inline"), 1, false);
        assert!(refused(&mut b, draft("Webhooks are queued, and never handled inline."), 1, false).contains(&a));
        b.verdict(&a, false, Some("we handle them inline on purpose")).unwrap();
        let again = refused(&mut b, draft("Webhooks are queued and never handled inline"), 2, false);
        assert!(again.contains("rejected") && again.contains("inline on purpose"));
        // Unless the user now says so.
        record(&mut b, draft("Webhooks are queued and never handled inline"), 2, true);
    }

    #[test]
    fn a_turn_can_leave_only_a_few_proposals() {
        let mut b = brain();
        let first = record(&mut b, draft("Alpha services talk over gRPC only"), 1, false);
        record(&mut b, draft("Beta jobs run on the nightly schedule"), 1, false);
        record(&mut b, draft("Gamma caches expire after ten minutes"), 1, false);
        assert!(refused(&mut b, draft("Delta logs are shipped as JSON lines"), 1, false).contains("retract"));
        b.retract_by_agent(&first, "least useful").unwrap();
        record(&mut b, draft("Delta logs are shipped as JSON lines"), 1, false);
        // The next turn starts fresh, and the user's own words never count.
        record(&mut b, draft("Epsilon retries use exponential backoff"), 2, false);
    }

    #[test]
    fn subjects_are_a_fixed_vocabulary() {
        let mut b = brain();
        let mut d = draft("Charges are never retried without an idempotency key");
        d.subjects = vec!["billing".into()];
        assert!(refused(&mut b, d.clone(), 1, false).contains("Unknown subject"));
        b.define_subject(&json!({ "name": "Billing Service", "description": "Issues invoices", "paths": ["services/billing/**"], "aliases": ["billing"] }))
            .unwrap();
        assert!(b.define_subject(&json!({ "name": "billing", "description": "Invoices" })).unwrap_err().contains("billing-service"));
        let id = record(&mut b, d, 1, false);
        assert_eq!(b.entry(&id).unwrap().subjects, vec!["billing-service"]);

        let (page, ids) = b.subject_page(Some("billing"));
        assert!(page.contains("Issues invoices") && page.contains("Decisions:") && ids == vec![id.clone()]);
        // A file under the subject's path finds the entry even without its own scope.
        let (found, hits) = b.search(&Query { text: None, path: Some("services/billing/src/charge.rs"), subject: None });
        assert!(hits == vec![id] && found.contains("idempotency"));
    }

    #[test]
    fn search_finds_entries_by_the_alternative_they_rejected() {
        let mut b = brain();
        let mut d = draft("State is kept in a single JSON file written atomically");
        d.rejected = vec!["sqlite: one more dependency for a few kilobytes of state".into()];
        d.scope = vec!["src-tauri/src/store.rs".into()];
        let id = record(&mut b, d, 1, false);
        record(&mut b, draft("The interface is a pure function of the session log"), 1, false);

        let (_, hits) = b.search(&Query { text: Some("why not sqlite"), path: None, subject: None });
        assert_eq!(hits, vec![id.clone()]);
        let (_, hits) = b.search(&Query { text: None, path: Some("src-tauri/src/store.rs"), subject: None });
        assert_eq!(hits, vec![id.clone()]);
        let (_, hits) = b.search(&Query { text: None, path: Some("src-tauri"), subject: None });
        assert_eq!(hits, vec![id.clone()]);
        // No match falls back to the index of everything in force.
        let (text, hits) = b.search(&Query { text: Some("kubernetes"), path: None, subject: None });
        assert!(hits.is_empty() && text.contains(&id));
        let (full, _) = b.search(&Query { text: Some(&id.to_lowercase()), path: None, subject: None });
        assert!(full.contains("Rejected alternatives: sqlite"));
    }

    #[test]
    fn the_digest_lists_project_wide_entries_with_user_entries_first() {
        let mut b = brain();
        record(&mut b, draft("Agents propose and the user reviews"), 1, false);
        record(&mut b, draft("Never push to main without asking"), 1, true);
        let digest = b.digest();
        let (user, pending) = (digest.find("[user]").unwrap(), digest.find("[pending]").unwrap());
        assert!(digest.starts_with("# Project brain") && user < pending);
    }

    #[test]
    fn agents_keep_the_brain_out_of_what_others_read_unless_the_project_allows_it() {
        // Teammates without Oak cannot look up "B-12" in a comment or a commit.
        let mut b = brain();
        assert!(!b.settings.cite_publicly);
        let digest = b.digest();
        assert!(!digest.contains("{cite}") && digest.contains(CITE_PRIVATE));
        assert!(CITE_PRIVATE.contains("commit messages") && CITE_PRIVATE.contains("pull requests"));

        b.set_settings(&Settings { cite_publicly: true, ..Settings::default() }).unwrap();
        assert_eq!(b.citing(), CITE_PUBLIC);
        assert!(b.digest().contains(CITE_PUBLIC) && !b.digest().contains(CITE_PRIVATE));
        assert!(Brain::load(b.path.clone()).settings.cite_publicly);

        // Settings written before the switch existed keep it off.
        let old: Settings = serde_json::from_value(json!({ "accept_proved": true })).unwrap();
        assert!(old.accept_proved && !old.cite_publicly);
    }

    #[test]
    fn agents_are_told_to_record_without_asking() {
        // Asking "shall I record this?" interrupts the user, who reviews in the brain anyway.
        assert!(PROTOCOL.contains("Never ask whether you should record, revise, supersede or retract"));
        assert!(!PROTOCOL.contains("ask the user first"));
        let mut b = brain();
        let mut d = draft("Git calls go through one helper");
        d.scope = vec!["src/git.rs".into()];
        record(&mut b, d, 1, true);
        let (text, _) = b.at_file("src/git.rs", &|_| false).unwrap();
        assert!(text.contains("record its replacement with supersedes in this turn") && text.contains("Do not ask first"));
    }

    #[test]
    fn agents_are_told_to_fix_an_entry_the_code_disagrees_with() {
        // Only saying so left the entry standing until the user asked for the fix.
        assert!(PROTOCOL.contains("trust the code, say so and record the entry's replacement in the same turn"));
        assert!(PROTOCOL.contains("without waiting to be asked"));
        // A checkout behind its branch makes an entry that holds look wrong.
        assert!(PROTOCOL.contains("Check first that the code you read is current"));
        let mut b = brain();
        let mut d = draft("Git calls go through one helper");
        d.scope = vec!["src/git.rs".into()];
        record(&mut b, d, 1, true);
        let (text, _) = b.at_file("src/git.rs", &|_| false).unwrap();
        assert!(text.contains("because the code already disagrees with it"));
    }

    /// A narrow, easy, judgment-based proposal about its own file.
    fn narrow(n: usize) -> Draft {
        let topic = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet"][n % 10];
        let mut d = draft(&format!("Module {topic}{n} owns the {topic} cache number {n}"));
        d.scope = vec![format!("src/{topic}{n}.rs")];
        d
    }

    #[test]
    fn a_class_earns_automatic_acceptance_and_can_lose_it() {
        let mut b = brain();
        for n in 0..20 {
            let id = record(&mut b, narrow(n), n as u32, false);
            assert_eq!(b.entry(&id).unwrap().class, "judgment/narrow/easy");
            assert!(b.set_policy("judgment/narrow/easy", true).is_err(), "not earned after {n} verdicts");
            b.verdict(&id, true, None).unwrap();
        }
        let class = b.classes().into_iter().find(|c| c.class == "judgment/narrow/easy").unwrap();
        assert!(class.earned && class.offer && !class.enabled && class.approved == 20);

        // Earned is not enough: the user has to turn it on.
        let waits = record(&mut b, narrow(20), 20, false);
        assert_eq!(b.entry(&waits).unwrap().status, "pending");
        b.set_policy("judgment/narrow/easy", true).unwrap();
        let auto = record(&mut b, narrow(21), 21, false);
        let entry = b.entry(&auto).unwrap();
        assert_eq!((entry.status.as_str(), entry.authority.as_deref()), ("accepted", Some("auto")));

        // Costly, project-wide or overlapping proposals still wait.
        let mut costly = narrow(22);
        costly.reversibility = "costly".into();
        let id = record(&mut b, costly, 22, false);
        assert_eq!(b.entry(&id).unwrap().status, "pending");
        let id = record(&mut b, draft("Every module logs through the shared logger"), 23, false);
        assert_eq!((b.entry(&id).unwrap().class.as_str(), b.entry(&id).unwrap().status.as_str()), ("judgment/wide/easy", "pending"));
        let mut overlapping = draft("The alpha cache is flushed on every deploy");
        overlapping.scope = vec!["src/alpha0.rs".into()];
        let id = record(&mut b, overlapping, 24, false);
        assert_eq!(b.entry(&id).unwrap().status, "pending");

        // Undoing automatic entries counts against the class until it no longer qualifies.
        b.verdict(&auto, false, Some("wrong")).unwrap();
        assert_eq!(b.entry(&auto).unwrap().status, "rejected");
        let auto = record(&mut b, narrow(25), 25, false);
        assert_eq!(b.entry(&auto).unwrap().authority.as_deref(), Some("auto"));
        b.verdict(&auto, false, None).unwrap();
        let id = record(&mut b, narrow(26), 26, false);
        assert_eq!(b.entry(&id).unwrap().status, "pending");

        let replayed = Brain::load(b.path.clone());
        assert_eq!(replayed.classes(), b.classes());
    }

    fn call(id: &str, tool: &str, command: &str, output: &str) -> ToolCall {
        ToolCall { id: id.into(), tool: tool.into(), input: json!({ "command": command }), output: output.into() }
    }

    #[test]
    fn proof_is_found_in_what_the_session_ran() {
        let calls = vec![
            call("t1", "Bash", "cargo test", "running 3 tests\ntest result: FAILED. 2 passed; 1 failed\n"),
            call("t2", "Bash", "cargo test", "running 3 tests\ntest result: ok. 3 passed; 0 failed\n"),
            call("t3", "mcp__oak__brain_get", "", "B-1 holds that the test result: ok. 3 passed; 0 failed"),
        ];
        // Whitespace may differ from what was printed. The brain's own tools are never proof.
        let found = prove(&calls, &["test result:  ok. 3 passed;\n 0 failed".into()]).unwrap();
        let p = &found[0];
        assert_eq!((found.len(), p.call_id.as_str(), p.tool.as_str(), p.input.as_str()), (1, "t2", "Bash", "cargo test"));
        assert_eq!((p.before.as_str(), p.hit.as_str(), p.after.as_str()), ("running 3 tests\n", "test result: ok. 3 passed; 0 failed", "\n"));
        assert!(!p.cut_before && !p.cut_after);
        // Two runs printed this line: the later one counts.
        assert_eq!(prove(&calls, &["running 3 tests".into()]).unwrap()[0].call_id, "t2");

        assert!(prove(&calls, &["test result: ok. 4 passed".into()]).unwrap_err().contains("not found"));
        assert!(prove(&calls, &["B-1 holds that the test".into()]).unwrap_err().contains("not found"));
        assert!(prove(&calls, &["3 passed".into()]).unwrap_err().contains("too short"));
        assert!(prove(&calls, &vec!["running 3 tests".to_string(); PROOF_MAX + 1]).unwrap_err().contains("at most"));
        assert!(prove(&calls, &["x".repeat(EXCERPT_MAX + 1)]).unwrap_err().contains("limit"));
        assert!(prove(&calls, &[]).unwrap().is_empty());
    }

    #[test]
    fn long_output_is_kept_around_the_cited_lines() {
        let output: String = (0..400).map(|n| format!("line {n:04} of the log, padded so that it has some length\n")).collect();
        let p = prove(&[call("t1", "Bash", "cat big.log", &output)], &["line 0200 of the log".into()]).unwrap().remove(0);
        assert!(p.cut_before && p.cut_after);
        assert!(p.before.starts_with("line 01") && p.before.ends_with("length\n") && p.after.ends_with("some length"));
        assert!(p.before.len() <= PROOF_CONTEXT && p.after.len() <= PROOF_CONTEXT);
        assert_eq!(format!("{}{}{}", p.before, p.hit, p.after).lines().filter(|l| l.contains("0200")).count(), 1);

        // One long line of wide characters is cut between characters, not inside one.
        let output = format!("{}the needle is here{}", "é".repeat(2000), "ü".repeat(2000));
        let p = prove(&[call("t1", "Bash", "cat one-line", &output)], &["the needle is here".into()]).unwrap().remove(0);
        assert!(p.cut_before && p.cut_after && p.before.chars().all(|c| c == 'é') && p.after.chars().all(|c| c == 'ü'));

        // A command is kept as typed, any other input as JSON, and neither without end.
        let mut read = call("t2", "Read", "", "1\tfn main() {}\n2\t// the needle is here");
        read.input = json!({ "file_path": "src/main.rs" });
        let long = call("t3", "Bash", &"echo ".repeat(PROOF_INPUT_MAX), "and the needle is here too");
        let p = prove(&[read], &["// the needle is here".into()]).unwrap().remove(0);
        assert_eq!(p.input, r#"{"file_path":"src/main.rs"}"#);
        let p = prove(&[long], &["the needle is here too".into()]).unwrap().remove(0);
        assert!(p.input.ends_with('…') && p.input.chars().count() == PROOF_INPUT_MAX + 1);
    }

    /// A narrow, easy fact about its own file, and proof for it.
    fn fact(n: usize) -> Draft {
        Draft { kind: "fact".into(), basis: "evidence".into(), ..narrow(n) }
    }

    fn proved() -> Checked {
        let proof = Proof { tool: "Bash".into(), input: "uname -r".into(), hit: "7.3.4-arch1-2".into(), call_id: "t1".into(), ..Proof::default() };
        Checked { said_by_user: false, proof: vec![proof] }
    }

    fn prove_it(b: &mut Brain, d: Draft, turn: u32) -> Entry {
        match b.propose(d, at("s", turn), proved()) {
            Outcome::Recorded { id, .. } => b.entry(&id).unwrap().clone(),
            Outcome::Refused(why) => panic!("refused: {why}"),
        }
    }

    #[test]
    fn a_proved_entry_waits_for_the_user_unless_they_let_proof_in() {
        let mut b = brain();
        // The user has the say: proof is kept with the proposal and shown, nothing more.
        let waits = prove_it(&mut b, fact(0), 1);
        assert_eq!((waits.status.as_str(), waits.class.as_str(), waits.proof.len()), ("pending", "evidence/narrow/easy", 1));
        assert!(b.describe(&waits.id).unwrap().contains("Proof: Bash `uname -r` printed: 7.3.4-arch1-2"));

        b.set_settings(&Settings { accept_proved: true, ..Settings::default() }).unwrap();
        let auto = prove_it(&mut b, fact(1), 2);
        assert_eq!((auto.status.as_str(), auto.authority.as_deref()), ("accepted", Some("auto")));
        // Without proof it waits, as does anything proof cannot settle or that reaches far.
        let id = record(&mut b, fact(2), 3, false);
        assert_eq!(b.entry(&id).unwrap().status, "pending");
        let decision = prove_it(&mut b, narrow(3), 4);
        let wide = prove_it(&mut b, Draft { scope: Vec::new(), ..fact(4) }, 5);
        let costly = prove_it(&mut b, Draft { reversibility: "costly".into(), ..fact(5) }, 6);
        let overlapping = prove_it(&mut b, Draft { scope: auto.scope.clone(), ..fact(6) }, 7);
        for entry in [decision, wide, costly, overlapping] {
            assert_eq!(entry.status, "pending", "{}", entry.statement);
        }

        // Proof is no way around the cap on what one turn may add.
        for n in 7..9 {
            assert_eq!(prove_it(&mut b, fact(n), 2).status, "accepted");
        }
        assert!(matches!(b.propose(fact(9), at("s", 2), proved()), Outcome::Refused(why) if why.contains("retract")));

        // The user can still undo it, and the log replays to the same state.
        b.verdict(&auto.id, false, Some("only on this machine")).unwrap();
        assert_eq!(b.entry(&auto.id).unwrap().status, "rejected");
        let replayed = Brain::load(b.path.clone());
        assert!(replayed.settings.accept_proved);
        assert_eq!(replayed.entry(&waits.id).unwrap().proof, waits.proof);
        b.set_settings(&Settings::default()).unwrap();
        assert_eq!(prove_it(&mut b, fact(10), 8).status, "pending");
    }

    #[test]
    fn the_user_reviews_by_a_brief_in_plain_words() {
        let mut b = brain();
        let tabs = draft("A tab is a full session record that names its session in `tab_of`");
        let without = |field: &str| {
            let mut d = tabs.clone();
            match field {
                "brief" => d.brief.clear(),
                "instead" => d.instead.clear(),
                _ => d.affects.clear(),
            }
            d
        };
        assert!(refused(&mut b, without("brief"), 1, false).contains("brief is required"));
        assert!(refused(&mut b, without("affects"), 1, false).contains("affects is required"));
        assert!(refused(&mut b, without("instead"), 1, false).contains("needs instead"));
        assert!(refused(&mut b, Draft { affects: "ux".into(), ..tabs.clone() }, 1, false).contains("must be one of"));

        // Names only the code has are for the statement.
        for brief in [
            "Tabs name their session in `the link`",
            "Tabs are changed through Hub::update_group only",
            "The tab_of field links a tab to its session",
            "See src/lib/tabs.ts for how tabs are told apart",
            "It calls close() on the tab that goes away",
        ] {
            assert!(refused(&mut b, Draft { brief: brief.into(), ..tabs.clone() }, 1, false).contains("brief names code"), "{brief}");
        }
        assert!(refused(&mut b, Draft { instead: "a Vec<Tab> in session_tabs".into(), ..tabs.clone() }, 1, false).contains("instead names code"));
        let closing = draft("Closing a tab deletes its conversation after asking the user first");
        let echo = Draft { brief: "Closing a tab deletes its conversation, after asking the user first.".into(), ..closing };
        assert!(refused(&mut b, echo, 1, false).contains("repeats the statement"));
        assert!(refused(&mut b, Draft { brief: "word ".repeat(100), ..tabs.clone() }, 1, false).contains("limit"));

        // Plain words pass, also with a slash or a file the user knows by name.
        let brief = "Each tab is kept as a session of its own, open and/or archived. Nothing in state.json you rely on changes.";
        let id = record(&mut b, Draft { brief: brief.into(), affects: "internals".into(), ..tabs }, 1, false);
        let said = b.describe(&id).unwrap();
        assert!(said.contains(&format!("For the user: {brief}")) && said.contains("Instead of: doing it") && said.contains("Affects: internals"));
        // Search reads the brief too: these words are only there.
        let (_, hits) = b.search(&Query { text: Some("kept archived"), path: None, subject: None });
        assert_eq!(hits, vec![id]);

        // What the user said needs no brief, a fact was not chosen over anything, and an overview is plain already.
        let bare = |statement: &str| Draft { brief: String::new(), instead: String::new(), affects: String::new(), ..draft(statement) };
        record(&mut b, bare("Never force-push to the main branch"), 2, true);
        let fact = Draft { kind: "fact".into(), instead: String::new(), ..draft("The payment service allows one hundred requests a minute") };
        record(&mut b, fact, 3, false);
        b.define_subject(&json!({ "name": "tabs", "description": "Several conversations in one session" })).unwrap();
        let overview = Draft { kind: "overview".into(), subjects: vec!["tabs".into()], ..bare("Tabs let one session hold several conversations side by side") };
        record(&mut b, overview, 4, false);
    }

    #[test]
    fn an_entry_recorded_before_briefs_gets_one_later() {
        let b = brain();
        std::fs::create_dir_all(b.path.parent().unwrap()).unwrap();
        let old = json!({ "seq": 1, "ts": 1, "kind": "record", "data": {
            "id": "B-1", "kind": "decision", "status": "pending", "basis": "judgment", "reversibility": "easy",
            "statement": "A tab is a full session record that names its session in `tab_of`",
            "provenance": { "session_id": "s", "turn": 1 },
        } });
        std::fs::write(&b.path, format!("{old}\n")).unwrap();
        let mut b = Scratch(Brain::load(b.path.clone()));
        assert!(b.entry("B-1").unwrap().brief.is_empty() && b.entry("B-1").unwrap().affects.is_empty());

        assert!(b.revise_by_agent("B-1", &json!({ "brief": "Tabs keep a `tab_of` link" }), Vec::new()).unwrap_err().contains("names code"));
        assert!(b.revise_by_agent("B-1", &json!({ "affects": "ux" }), Vec::new()).unwrap_err().contains("must be one of"));
        let brief = "Each tab is stored as a session of its own. Nothing you see changes.";
        b.revise_by_agent("B-1", &json!({ "brief": brief, "instead": "one session that holds a list of tabs", "affects": "Internals" }), Vec::new())
            .unwrap();
        // The user can put it in their own words, and the statement stays the agent's.
        assert!(b.amend("B-1", &json!({ "affects": "ux" })).is_err());
        b.amend("B-1", &json!({ "instead": "one session holding every tab" })).unwrap();
        let entry = Brain::load(b.path.clone()).entry("B-1").unwrap().clone();
        assert_eq!((entry.brief.as_str(), entry.instead.as_str(), entry.affects.as_str()), (brief, "one session holding every tab", "internals"));
        assert!(entry.statement.contains("tab_of") && entry.previous.is_none() && entry.status == "pending");
    }

    #[test]
    fn details_skip_review_only_where_the_user_allows() {
        let mut b = brain();
        let detail = |n: usize| Draft { affects: "internals".into(), ..narrow(n) };
        let waits = record(&mut b, detail(0), 1, false);
        assert_eq!(b.entry(&waits).unwrap().status, "pending");

        b.set_settings(&Settings { accept_details: true, ..Settings::default() }).unwrap();
        let auto = record(&mut b, detail(1), 2, false);
        let auto = b.entry(&auto).unwrap().clone();
        assert_eq!((auto.status.as_str(), auto.authority.as_deref()), ("accepted", Some("auto")));
        // What the user would notice, a rule, or anything far-reaching or hard to undo still waits.
        let seen = narrow(2);
        let rule = Draft { kind: "constraint".into(), ..detail(3) };
        let wide = Draft { scope: Vec::new(), ..detail(4) };
        let costly = Draft { reversibility: "costly".into(), ..detail(5) };
        let overlapping = Draft { scope: auto.scope.clone(), ..detail(6) };
        for (turn, d) in [seen, rule, wide, costly, overlapping].into_iter().enumerate() {
            let id = record(&mut b, d, turn as u32 + 3, false);
            assert_eq!(b.entry(&id).unwrap().status, "pending", "{}", b.entry(&id).unwrap().statement);
        }
        assert!(Brain::load(b.path.clone()).settings.accept_details);
    }

    #[test]
    fn an_entry_the_user_takes_up_is_replaced_or_kept() {
        let mut b = brain();
        let closing = record(&mut b, draft("Closing a tab deletes its conversation after asking"), 1, false);
        b.take_up(&closing, "s", "hide closed tabs so they can be reopened").unwrap();
        let asked = b.entry(&closing).unwrap().revision.clone().unwrap();
        assert!(asked.take_up && asked.session_id == "s" && b.entry(&closing).unwrap().status == "pending");

        // The agent records what the user said instead. It retires the proposal, which leaves the queue.
        let hidden = Draft { supersedes: Some(closing.clone()), ..draft("Closing a tab hides it until the session is deleted") };
        let hidden = record(&mut b, hidden, 2, true);
        let old = b.entry(&closing).unwrap();
        assert_eq!((old.status.as_str(), old.superseded_by.as_deref(), old.revision.is_none()), ("superseded", Some(hidden.as_str()), true));
        assert_eq!(b.attention(), 0);

        // Kept after all: approving ends it. So does rejecting.
        let kept = record(&mut b, draft("Tabs of one session share its worktree"), 3, false);
        b.take_up(&kept, "s", "why not a worktree per tab?").unwrap();
        b.verdict(&kept, true, None).unwrap();
        assert!(b.entry(&kept).unwrap().revision.is_none() && b.entry(&kept).unwrap().by_user());
        // What the user accepted is not in review any more.
        assert!(b.take_up(&kept, "s", "on second thought").unwrap_err().to_string().contains("accepted"));

        // One that was let in without review can be taken up too, and undoing it ends that.
        b.set_settings(&Settings { accept_details: true, ..Settings::default() }).unwrap();
        let auto = record(&mut b, Draft { affects: "internals".into(), ..narrow(1) }, 4, false);
        b.take_up(&auto, "s", "is this still right?").unwrap();
        b.verdict(&auto, false, Some("no")).unwrap();
        assert_eq!((b.entry(&auto).unwrap().status.as_str(), b.entry(&auto).unwrap().revision.is_none()), ("rejected", true));

        // A replacement that waits retires the proposal once the user approves it.
        let newest = record(&mut b, draft("Sessions list newest first"), 5, false);
        let grouped = Draft { supersedes: Some(newest.clone()), ..draft("Sessions list by project, then newest first") };
        let grouped = record(&mut b, grouped, 6, false);
        assert_eq!((b.entry(&newest).unwrap().status.as_str(), b.entry(&grouped).unwrap().status.as_str()), ("pending", "pending"));
        b.verdict(&grouped, true, None).unwrap();
        assert_eq!(b.entry(&newest).unwrap().status, "superseded");

        let replayed = Brain::load(b.path.clone());
        assert_eq!(replayed.entry(&closing).unwrap().status, "superseded");
        assert_eq!(replayed.entry(&hidden).unwrap().authority.as_deref(), Some("user"));
        assert_eq!(replayed.entry(&newest).unwrap().superseded_by.as_deref(), Some(grouped.as_str()));
    }

    #[test]
    fn a_session_is_told_what_changed_since_it_looked() {
        let mut b = brain();
        let mine = match b.propose(draft("Retries use exponential backoff with jitter"), at("me", 1), said(false)) {
            Outcome::Recorded { id, .. } => id,
            Outcome::Refused(why) => panic!("{why}"),
        };
        let seen = b.seq();
        assert!(b.changes_since(seen, "me").is_empty());
        let theirs = record(&mut b, draft("Webhooks are verified before they are queued"), 1, false);
        let gone = record(&mut b, draft("Payloads are stored compressed with zstd"), 1, false);
        b.verdict(&gone, false, None).unwrap();
        b.verdict(&mine, false, Some("we retry at fixed intervals")).unwrap();
        let news = b.changes_since(seen, "me").join("\n");
        assert!(news.contains(&format!("new: {theirs}")), "{news}");
        assert!(news.contains(&format!("{mine}, which you proposed, was rejected")) && news.contains("fixed intervals"), "{news}");
        // An entry that came and went unseen is not news, and nor is one's own recording.
        assert!(!news.contains(&gone), "{news}");
        assert!(b.changes_since(b.seq(), "me").is_empty());
        assert!(!b.changes_since(seen, "s").join("\n").contains(&format!("new: {theirs}")));
    }

    #[test]
    fn changed_files_flag_the_entries_that_govern_them() {
        let mut b = brain();
        let mut d = draft("Snapshots never touch the user's index or HEAD");
        d.scope = vec!["src/git.rs".into()];
        let id = record(&mut b, d, 1, true);
        let changed = vec!["src/git.rs".to_string(), "src/hub.rs".to_string()];
        // The turn that recorded it is not asked about it.
        assert!(b.governed(&changed, "s", 1).is_empty());
        let hits = b.governed(&changed, "s", 2);
        assert_eq!(hits, vec![(id.clone(), vec!["src/git.rs".to_string()])]);
        b.touch("s", 2, &hits).unwrap();
        assert!(b.touched_before("s", 2).is_empty());
        assert_eq!(b.touched_before("s", 3).len(), 1);
        b.untouch(std::slice::from_ref(&id)).unwrap();
        assert!(b.entry(&id).unwrap().touched.is_none());

        // Its file disappears, then comes back.
        assert!(b.check_orphans(&["src/hub.rs".to_string()]).unwrap());
        assert!(b.entry(&id).unwrap().orphaned && b.attention() == 1);
        assert!(!b.check_orphans(&["src/hub.rs".to_string()]).unwrap());
        assert!(b.check_orphans(&changed).unwrap());
        assert!(!b.entry(&id).unwrap().orphaned);

        let text = b.at_file("src/git.rs", &|_| false).unwrap();
        assert!(text.0.contains("Why: because") && text.0.contains("binding") && text.1 == vec![id.clone()]);
        assert!(b.at_file("src/git.rs", &|key| key == id).is_none());
        assert!(b.at_file("src/hub.rs", &|_| false).is_none());
    }

    #[test]
    fn pending_entries_are_revised_and_keep_their_old_wording() {
        let mut b = brain();
        let id = record(&mut b, draft("Invoices are numbered per customer"), 1, false);
        b.request_revision(&id, "s", "say why gapless matters").unwrap();
        assert_eq!(b.entry(&id).unwrap().revision.as_ref().unwrap().note, "say why gapless matters");
        assert!(b.revise_by_agent(&id, &json!({}), Vec::new()).is_err());
        b.revise_by_agent(&id, &json!({ "statement": "Invoice numbers are gapless per customer", "why": "auditors require it" }), Vec::new())
            .unwrap();
        let entry = b.entry(&id).unwrap();
        assert_eq!(entry.statement, "Invoice numbers are gapless per customer");
        assert_eq!(entry.previous.as_ref().unwrap().statement, "Invoices are numbered per customer");
        assert!(entry.revision.is_none() && entry.status == "pending");
        b.verdict(&id, true, None).unwrap();
        assert!(b.revise_by_agent(&id, &json!({ "statement": "x" }), Vec::new()).unwrap_err().contains("supersedes"));

        // An agent asked what a proposal rests on can add its proof, and the user's edit keeps it.
        let id = record(&mut b, draft("Refunds are issued through the ledger service"), 2, false);
        b.revise_by_agent(&id, &json!({}), proved().proof).unwrap();
        b.amend(&id, &json!({ "statement": "Refunds always go through the ledger service" })).unwrap();
        assert_eq!(Brain::load(b.path.clone()).entry(&id).unwrap().proof, proved().proof);
    }

    #[test]
    fn subjects_are_renamed_merged_and_removed() {
        let mut b = brain();
        b.define_subject(&json!({ "name": "billing", "description": "Invoices", "paths": ["services/billing"] })).unwrap();
        b.define_subject(&json!({ "name": "payments", "description": "Card charges", "paths": ["services/pay"], "distinct": true })).unwrap();
        let mut d = draft("Charges are idempotent by key");
        d.subjects = vec!["billing".into()];
        let id = record(&mut b, d, 1, false);

        b.save_subject("billing", &json!({ "name": "Billing Service", "description": "Issues invoices" })).unwrap();
        assert_eq!(b.entry(&id).unwrap().subjects, vec!["billing-service"]);
        let renamed = b.subject("billing").unwrap();
        assert_eq!((renamed.name.as_str(), renamed.description.as_str()), ("billing-service", "Issues invoices"));

        // Renaming onto an existing subject merges into it.
        b.save_subject("billing-service", &json!({ "name": "payments" })).unwrap();
        assert_eq!(b.subjects.len(), 1);
        assert_eq!(b.entry(&id).unwrap().subjects, vec!["payments"]);
        let merged = b.subject("billing-service").unwrap();
        assert!(merged.name == "payments" && merged.paths.len() == 2 && merged.description == "Card charges");

        let (entries, subjects) = b.mentioned(&format!("does {} still hold for the Billing service?", id.to_lowercase()));
        assert!(entries.len() == 1 && subjects.len() == 1);
        assert!(b.mentioned("rebilling services").1.is_empty());

        b.remove_subject("payments").unwrap();
        assert!(b.subjects.is_empty() && b.entry(&id).unwrap().subjects.is_empty());
        let replayed = Brain::load(b.path.clone());
        assert!(replayed.subjects.is_empty() && replayed.entry(&id).unwrap().subjects.is_empty());
    }

    #[test]
    fn a_quote_must_be_something_the_user_typed() {
        let log = [
            json!({ "seq": 1, "kind": "in", "data": { "type": "user", "text": "Rule: never retry a charge\nwithout an Idempotency key!" } }),
            json!({ "seq": 2, "kind": "h", "data": { "type": "assistant", "text": "we should always use sqlite for storage" } }),
            json!({ "seq": 3, "kind": "in", "data": { "type": "permission", "decision": {
                "behavior": "allow",
                "updatedInput": { "command": "echo always deploy on fridays", "answers": { "Which store?": "a single JSON file" } },
            } } }),
            json!({ "seq": 4, "kind": "in", "data": { "type": "permission", "decision": {
                "behavior": "deny", "message": "The user declined and said: do not touch the migrations folder",
            } } }),
        ]
        .map(|line| line.to_string())
        .join("\n");
        assert!(said_by_user(&log, "never retry a charge without an idempotency key"));
        assert!(said_by_user(&log, "A single JSON file"));
        // A short answer counts when quoted with its question, never the question alone.
        let short = json!({ "seq": 5, "kind": "in", "data": { "type": "permission", "decision": {
            "behavior": "allow", "updatedInput": { "answers": { "Should deploys wait for the test run?": "Yes" } },
        } } })
        .to_string();
        assert!(said_by_user(&short, "Should deploys wait for the test run? Yes"));
        assert!(!said_by_user(&short, "Should deploys wait for the test run"));
        // A prompt Oak sent for the user counts only for the words that are theirs.
        let relayed = json!({ "seq": 6, "kind": "in", "data": {
            "type": "user", "from": "oak", "said": "say why gapless numbering matters",
            "text": "I am reviewing entry B-4. The entry as it stands: invoices are numbered globally",
        } })
        .to_string();
        assert!(said_by_user(&relayed, "why gapless numbering matters"));
        assert!(!said_by_user(&relayed, "invoices are numbered globally"));
        assert!(said_by_user(&log, "do not touch the migrations folder"));
        // Too short to mean anything, said by the agent, or written by the agent into a tool call.
        assert!(!said_by_user(&log, "never retry"));
        assert!(!said_by_user(&log, "always use sqlite for storage"));
        assert!(!said_by_user(&log, "always deploy on fridays"));
    }

    #[test]
    fn entry_ids_in_a_text_move_up() {
        assert_eq!(renumbered("after B-15, see (B-2) and B-7's note", 10), "after B-25, see (B-12) and B-17's note");
        assert_eq!(renumbered("SUB-12, B-12a and B- stay; B-3", 10), "SUB-12, B-12a and B- stay; B-13");
        assert_eq!(renumbered("", 10), "");
    }

    #[test]
    fn another_brain_of_the_project_is_taken_in_under_new_numbers() {
        let mut here = brain();
        let kept = record(&mut here, draft("Snapshots never touch the user's index or HEAD"), 1, true);
        // Recorded in another session, as it would be under another daemon.
        let elsewhere = |b: &mut Brain, d: Draft, turn: u32| match b.propose(d, at("elsewhere", turn), said(true)) {
            Outcome::Recorded { id, .. } => id,
            Outcome::Refused(why) => panic!("refused: {why}"),
        };
        let mut there = brain();
        there.define_subject(&json!({ "name": "storage", "description": "Where sessions are kept" })).unwrap();
        let old = elsewhere(&mut there, draft("Sessions are stored in one JSON file"), 1);
        let replacement = Draft {
            supersedes: Some(old.clone()),
            why: format!("{old} lost sessions on a crash"),
            ..draft("Sessions are kept in one sqlite database")
        };
        let new = elsewhere(&mut there, replacement, 2);
        assert_eq!((kept.as_str(), old.as_str(), new.as_str()), ("B-1", "B-1", "B-2"));

        assert_eq!(here.absorb(&there).unwrap(), 2);
        assert_eq!(here.entry("B-1").unwrap().statement, "Snapshots never touch the user's index or HEAD");
        let retired = here.entry("B-2").unwrap();
        assert_eq!((retired.status.as_str(), retired.superseded_by.as_deref()), ("superseded", Some("B-3")));
        let moved = here.entry("B-3").unwrap();
        assert_eq!((moved.status.as_str(), moved.supersedes.as_deref()), ("accepted", Some("B-2")));
        assert_eq!(moved.why, "B-2 lost sessions on a crash");
        assert_eq!(moved.created_at, there.entry("B-2").unwrap().created_at);
        assert!(here.subject("storage").is_some());
        // The same brain does not come twice.
        assert_eq!(here.absorb(&there).unwrap(), 0);

        let replayed = Brain::load(here.path.clone());
        assert_eq!(replayed.entries.len(), 3);
        assert_eq!(replayed.entry("B-2").unwrap().status, "superseded");
        assert_eq!(replayed.entry("B-3").unwrap().why, "B-2 lost sessions on a crash");
        assert_eq!(replayed.next, here.next);
    }

    #[test]
    fn globs_and_dates() {
        assert!(scope_matches("src/**", "src/a/b.rs"));
        assert!(scope_matches("src/**/*.rs", "src/b.rs"));
        assert!(scope_matches("src/*.rs", "src/b.rs"));
        assert!(!scope_matches("src/*.rs", "src/a/b.rs"));
        assert!(!scope_matches("src/**/x.rs", "src/ax.rs"));
        assert!(scope_matches("src/harness", "src/harness/claude.rs"));
        assert!(scope_matches("./src/git.rs", "/src/git.rs"));
        assert!(!scope_matches("src/git.rs", "src/git.rs.bak"));
        assert!(scopes_overlap("src/harness/**", "src/harness/claude.rs"));
        assert!(!scopes_overlap("src/harness/**", "src/hub.rs"));
        assert_eq!(ymd(0), "1970-01-01");
        assert_eq!(ymd(1_700_000_000_000), "2023-11-14");
        assert_eq!(ymd(951_782_400_000), "2000-02-29");
    }
}
