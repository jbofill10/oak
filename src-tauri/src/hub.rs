//! The session hub: owns harness processes, turn bookkeeping and event logs.
//!
//! Every session has an append-only JSONL log of envelopes
//! `{seq, ts, kind, data}` where `kind` is
//!   "h"   – a raw harness event,
//!   "in"  – something the user sent (prompt, permission decision, interrupt),
//!   "oak" – an Oak lifecycle event (turn_start, turn_end, process).
//! The UI rebuilds a session purely from this log, so a session reads the same
//! live, after a restart, or after the harness process was put to sleep.
//!
//! A harness runs under a keeper (`keeper.rs`), not as Oak's child, so it
//! outlives Oak. Oak notes in `runs/<conversation>.json` how far into the
//! harness's output it has acted and what it needs to carry on, and the next
//! Oak attaches to the harness again from there (`reattach_all`).
//!
//! A session can hold several conversations, its tabs. Each is a session
//! record with a log, a harness process and a status of its own, so nearly
//! everything here works on one conversation and takes its id. What the tabs
//! share (where they work, the session's title, whether it is archived) is
//! kept the same on every record by `update_group`.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use crate::artifacts::{self, Made, Rules, ScratchFile, Shelf};
use crate::brain::{self, Brain, Checked, Draft, Outcome, Proof, Provenance, Query};
use crate::git;
use crate::handover;
use crate::harness::{self, Ask, Harness, McpAction, McpServer, Moment, Signal, SpawnSpec, Usage};
use crate::joining;
use crate::keeper::{self, Said};
use crate::mcp;
use crate::namer;
use crate::queue::{self, Queue, Queued};
use crate::remote::{self, Lease, Machine, Remote};
use crate::store::{clients_from, Client, Data, FirstPrompt, Host, Project, Session, Settings, Store, Worktree};
use crate::summary;
use crate::touched::Touched;
use crate::trust::{Standing, Trust};
use crate::util::{new_id, now_ms, prompt_subject, slugify, title_from};

/// Where the last reported plan usage of every client is kept, in the data directory.
const USAGE_FILE: &str = "client-usage.json";

/// How long to leave an account alone after asking where its plan limits
/// stand. Every ask makes the harness call its provider's usage endpoint,
/// which starts refusing when called often; the harness then goes without it
/// for minutes, in its own usage screen too.
const USAGE_EVERY_MS: u64 = 60_000;

/// How long what was seen of a project on a host stands before it is looked at again.
const HOST_LOOK_MS: u64 = 30_000;

/// Where Oak notes, per conversation, the harness it runs under a keeper, in the data directory.
const RUNS: &str = "runs";

/// How long a keeper has to say whether it runs once Oak attaches to it.
const ATTACH_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a harness has to say how its MCP servers stand, and how long to
/// change one: a server that is connected to again may take its time to answer.
const MCP_LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
const MCP_CHANGE_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// What was last seen of a project on a host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostLook {
    /// The host answered.
    pub reachable: bool,
    pub exists: bool,
    pub is_git: bool,
    pub branch: Option<String>,
    at: u64,
}

/// Where the hub sends what the interface hears about, by event name: the
/// window's events in the app, every connected client's in the daemon.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub struct Hub {
    emit: Emit,
    /// The hosts whose sessions are being handed to a daemon of their own
    /// (`handover.rs`): none of their harnesses starts meanwhile.
    ceding: Mutex<HashSet<String>>,
    /// Oak is quitting: the harnesses carry on under their keepers, and an
    /// attachment that ends now says nothing about them.
    detaching: AtomicBool,
    pub store: Mutex<Store>,
    lives: Mutex<HashMap<String, Arc<Live>>>,
    statuses: Mutex<HashMap<String, Status>>,
    pids: Mutex<HashMap<String, u32>>,
    /// Last known capabilities per client (slash commands, models).
    pub client_info: Mutex<HashMap<String, Value>>,
    /// What each client's account has used of its plan, as last reported.
    pub client_usage: Mutex<HashMap<String, Usage>>,
    /// When each client's harness was last asked where its plan limits stand, in ms.
    usage_asked: Mutex<HashMap<String, u64>>,
    data_dir: PathBuf,
    /// Project brains, loaded on first use.
    brains: Mutex<HashMap<String, Brain>>,
    /// Where Oak's tool server listens, once it does.
    socket: Mutex<Option<PathBuf>>,
    /// This binary, which harnesses run again as `oak mcp`. Resolved at startup:
    /// once the file is replaced by an update, the OS reports the old path as deleted.
    exe: Option<PathBuf>,
    /// Held while a session gets its worktree. Its tabs share it, so two of
    /// them prompted at once must not each create one.
    worktrees: AsyncMutex<()>,
    /// The connection to each host, shared by everything that runs there.
    remotes: Mutex<HashMap<String, Arc<Remote>>>,
    /// What each conversation's turns changed, as far as its log was read.
    touched: Mutex<HashMap<String, Touched>>,
    /// What was last seen of each project on a host.
    host_looks: Mutex<HashMap<String, HostLook>>,
}

struct Live {
    id: String,
    inner: AsyncMutex<Inner>,
}

#[derive(Default)]
struct Inner {
    loaded: bool,
    seq: u64,
    log: Option<tokio::fs::File>,
    proc: Option<Proc>,
    /// The keeper the harness runs under, attached to or not.
    run: Option<Kept>,
    /// Bumped per spawned process so late events from a dead one are ignored.
    generation: u64,
    stopping: bool,
    /// A first prompt is waiting while the session's worktree is created.
    preparing: bool,
    turn: Option<Turn>,
    /// Oak interrupted the turn that is running.
    interrupted: bool,
    /// What the user queued, as the log has it.
    queue: Queue,
    /// The queued message to send once the running turn has stopped, in
    /// place of the rest of it.
    skip_to: Option<String>,
    /// What a harness said before it ended, while no Oak was attached, is
    /// being read. It takes no more prompts, so the queue does not go on.
    reading_ended: bool,
    pending: BTreeMap<String, Value>,
    /// Tool calls of the harness that are being answered: what it asked has
    /// been read, and the answer is not written yet.
    answering: usize,
    background: usize,
    /// The stage of the work the last placeable tool call of the latest turn was in.
    doing: Option<&'static str>,
    info: Option<Value>,
    /// The running process was started with the project brain.
    brain_on: bool,
    /// Brain log position the process has been told about.
    brain_seen: u64,
    /// Entries and subjects already put in front of the process, so each is pushed once.
    brain_shown: HashSet<String>,
    /// The rule on citing the brain the process was last given.
    brain_cite: &'static str,
    /// The session's artifacts, once its log is loaded.
    shelf: Option<Shelf>,
    /// What counts as an artifact where the session works. Worked out when first needed.
    rules: Option<Rules>,
    /// Where the question of trusting the folder stands, as the log has it.
    trust: Trust,
    /// The running process started before the folder was trusted, and does
    /// not see that it is now: it is started again once it is idle.
    restart: bool,
    /// Who waits for the harness to answer a request, by the request's id.
    answers: HashMap<String, oneshot::Sender<Result<Value, String>>>,
}

/// Something the brain told a session without being asked.
struct Note {
    text: String,
    /// The entries and subjects it showed: entry IDs and `subject:<name>`.
    refs: Vec<String>,
}

impl Note {
    /// The text as the model gets it.
    fn delivered(&self) -> String {
        format!("<oak-brain>\n{}\n</oak-brain>", self.text)
    }
}

/// The attachment to a harness: its input, and the process that carries it.
struct Proc {
    /// None once the harness has ended.
    stdin: Option<ChildStdin>,
    harness: Box<dyn Harness>,
}

/// A harness under a keeper, and how far into what it said Oak has acted.
struct Kept {
    run: keeper::Run,
    /// The client kind, whose adapter reads it.
    kind: String,
    /// Bytes of its output acted on.
    offset: u64,
    /// Where that is noted (`Checkpoint`).
    note: PathBuf,
}

/// What the next Oak needs to carry on with a harness that outlived this
/// one: where it runs, how far into its output this one acted, and what it
/// knew then. Written whenever that changes.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Checkpoint {
    /// The run's directory on the machine the session works on.
    dir: String,
    kind: String,
    offset: u64,
    /// The adapter's own state (`Harness::save`).
    harness: Value,
    pending: BTreeMap<String, Value>,
    background: usize,
    doing: Option<String>,
    turn: Option<Turn>,
    brain_on: bool,
    brain_seen: u64,
    brain_shown: Vec<String>,
    brain_cite: String,
    /// The process is to start again once idle (`Inner::restart`).
    restart: bool,
}

/// Why Oak could not attach to a keeper: how the attach command ended, and what it said.
struct Unattached {
    code: Option<i32>,
    said: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct Turn {
    n: u32,
    pre: Option<String>,
    started_at: u64,
}

#[derive(Serialize, Clone, Debug)]
pub struct Status {
    pub session_id: String,
    pub process: bool,
    /// "offline" | "idle" | "running" | "awaiting"
    pub state: String,
    pub turn: Option<u32>,
    pub pending: Vec<String>,
    /// What the pending requests ask of the user, the most pressing first:
    /// "question", "plan" or "permission". None while nothing waits.
    pub ask: Option<&'static str>,
    pub background: usize,
    /// What the latest turn was doing by its tool calls: "dev", "test",
    /// "review", "pr", "merge" or "build". Kept after the turn ends.
    pub doing: Option<&'static str>,
    /// How many messages wait in the queue.
    pub queued: usize,
    /// The queue is paused: nothing goes out when a turn ends.
    pub held: bool,
}

#[derive(Deserialize, Debug)]
pub struct NewWorktree {
    /// Left out, the model names the branch and picks its base once the
    /// first prompt says what the work is.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Deserialize, Debug)]
pub struct NewSession {
    pub project_id: String,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// Create a fresh worktree for this session.
    #[serde(default)]
    pub worktree: Option<NewWorktree>,
    /// Run in an existing worktree of the project's repository.
    #[serde(default)]
    pub existing_worktree: Option<String>,
    /// A discovery session: run in the project's repository directory itself,
    /// with no worktree.
    #[serde(default)]
    pub discovery: bool,
    /// A one-shot session: always on a new worktree, so only in a git
    /// project that is not a Home. The caller sends its first prompt.
    #[serde(default)]
    pub oneshot: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
}

/// Where a new session works.
#[derive(Debug, PartialEq)]
enum Place<'a> {
    /// An existing worktree of the project's repository.
    Existing(&'a str),
    /// A worktree made now, on this branch off this base.
    Branch(&'a str, Option<&'a str>),
    /// A worktree made at the first prompt, on a branch the model names from it.
    Pending,
    /// The project directory: a Home, or a directory git does not track.
    Project,
    /// The repository directory itself, as a discovery session.
    Discovery,
}

impl NewSession {
    /// Where the session asked for works, in a project that is a git
    /// repository or not, and a Home or not.
    fn place(&self, is_git: bool, home: bool) -> Result<Place<'_>> {
        let asked = [self.discovery, self.worktree.is_some(), self.existing_worktree.is_some()];
        if asked.iter().filter(|&&a| a).count() > 1 {
            bail!("a session works in one place: a new worktree, an existing one, or the repository itself");
        }
        if self.oneshot && (self.discovery || self.existing_worktree.is_some()) {
            bail!("a one-shot session works on a new worktree");
        }
        if self.oneshot && (!is_git || home) {
            bail!("a one-shot session needs a git repository to make its worktree in");
        }
        if let Some(path) = &self.existing_worktree {
            return Ok(Place::Existing(path));
        }
        if let Some(wt) = &self.worktree {
            if !is_git {
                bail!("worktrees need a git repository");
            }
            return Ok(match wt.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                Some(branch) => Place::Branch(branch, wt.base.as_deref()),
                None => Place::Pending,
            });
        }
        // A session is a worktree of its project, unless it is a discovery
        // session. Home sessions work where the project is, and so does a
        // directory git does not track, which has no worktrees to give.
        Ok(match (is_git && !home, self.discovery) {
            (true, true) => Place::Discovery,
            (true, false) => Place::Pending,
            (false, _) => Place::Project,
        })
    }
}

/// Prompts short enough to be their own title are not worth a model call.
fn wants_model_title(subject: &str) -> bool {
    subject.split_whitespace().count() > 5 || subject.chars().count() > 40
}

/// How the permission dock words a denial that carries a note.
const DENIAL_NOTE: &str = "The user declined and said:";

const NUDGE_DENIED: &str = "If the user's note states a rule or a preference that outlasts this task, record it with brain_record and pass their words as quote, so it is accepted at once. If it only matters here, do not record it.";
const NUDGE_ANSWERED: &str = "The user just answered your question. If an answer settles something that outlasts this task, such as a rule, a preference or a choice between alternatives, record it with brain_record. Pass the question and their answer together as quote (\"<question> <answer>\") so it is accepted at once. If it only matters for this task, do not record it.";
const NUDGE_PLAN: &str = "The user approved your plan. If the plan rests on a choice between real alternatives that outlasts this task, propose that choice with brain_record. It will wait for their review.";

/// What Oak says for the user who takes an entry up. It settles two things a
/// bare note would leave open: whether to act or to answer, and how the
/// outcome gets back into the brain.
fn take_up_prompt(id: &str, whose: &str, note: &str, described: &str) -> String {
    format!(
        "I am reviewing brain entry {id}{whose} and do not accept it as it stands.\n\nMy note: {note}\n\nThe entry as it stands:\n{described}\n\nTake this up with me here. If my note says what I want instead, make that change in the project, then record the entry that replaces this one with brain_record: pass supersedes: \"{id}\" and my words as quote, so it is accepted at once and this one is retired. If my note asks a question or leaves the choice open, answer with the options and what each would cost, and change nothing until I decide. If we end up keeping the entry as it is, tell me and I will approve it."
    )
}

/// The tool calls in a session's log that printed the lines an agent cites as
/// proof, or a message for the agent when one cannot be found.
fn cited_proof(log: &str, cited: &[String]) -> Result<Vec<Proof>, String> {
    if cited.is_empty() {
        return Ok(Vec::new());
    }
    brain::prove(&harness::tool_calls(log), cited)
}

/// The log line for something the brain told a session. The session's trace
/// reads it; the conversation does not show it.
fn note_event(moment: &Moment, note: &Note, tool_use: Option<&str>) -> Value {
    let mut data = json!({ "type": "brain", "text": note.text, "refs": note.refs });
    match moment {
        Moment::Prompt(_) => data["moment"] = json!("prompt"),
        Moment::File(path) => {
            data["moment"] = json!("file");
            data["path"] = json!(path);
        }
        Moment::Answered(tool) => {
            data["moment"] = json!("answered");
            data["tool"] = json!(tool);
        }
    }
    if let Some(id) = tool_use {
        data["tool_use_id"] = json!(id);
    }
    data
}

/// Reads a log written before Oak kept artifacts and keeps what it still
/// holds: plans, files as their writes and edits reported them, and pictures
/// as tools returned them. Scratch files are noted by their path. Each is
/// logged with the turn and time it was made in.
struct Recovery {
    rules: Rules,
    spot: harness::SpotFn,
    turn: u64,
    /// Artifact and scratch events to add to the log.
    found: Vec<Value>,
}

impl Recovery {
    fn new(kind: &str, rules: Rules) -> Self {
        Recovery { rules, spot: harness::spotter(kind), turn: 0, found: Vec::new() }
    }

    fn read(&mut self, envelope: &Value, shelf: &mut Shelf) {
        let data = &envelope["data"];
        if envelope["kind"] == "oak" && data["type"] == "turn_start" {
            self.turn = data["turn"].as_u64().unwrap_or(self.turn);
        }
        if envelope["kind"] != "h" {
            return;
        }
        for (made, tool_use) in (self.spot)(data, envelope["ts"].as_u64().unwrap_or(0)) {
            for mut found in shelf.take(made, &self.rules, false) {
                found["turn"] = json!(self.turn);
                found["at"] = envelope["ts"].clone();
                if let Some(tool_use) = &tool_use {
                    found["tool_use_id"] = json!(tool_use);
                }
                self.found.push(found);
            }
        }
    }
}

/// The queued message `item`, while it is still queued.
fn queued(inner: &Inner, item: &str) -> Result<Queued> {
    inner.queue.get(item).cloned().ok_or_else(|| anyhow!("that message is no longer queued"))
}

/// What a project's brain is found by when the project is added again: its
/// directory, and on a host the host's id with it.
fn brain_key(project: &Project) -> String {
    match &project.host_id {
        Some(host) => format!("{host}:{}", project.path),
        None => project.path.clone(),
    }
}

fn ref_name(session_id: &str) -> String {
    format!("refs/oak/{session_id}")
}

/// Signal one process: an attachment, never a harness.
#[cfg(unix)]
fn signal_pid(pid: u32, sig: i32) {
    if pid > 1 {
        // SAFETY: kill has no memory preconditions; a pid that has gone is an error it reports.
        unsafe {
            libc::kill(pid as i32, sig);
        }
    }
}

#[cfg(not(unix))]
fn signal_pid(_pid: u32, _sig: i32) {}

/// Start an attachment to a keeper and read its first line, which says
/// whether the keeper still runs. Gives the process, its output after that
/// line, and the answer.
async fn attach(mut cmd: Command) -> Result<(Child, BufReader<ChildStdout>, bool), Unattached> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its own group, so that a Ctrl-C meant for Oak in a terminal does not end it.
    #[cfg(unix)]
    cmd.process_group(0);
    // If Oak dies without cleaning up (crash, SIGKILL), the attachment goes
    // with it; the harness does not. macOS has no such signal: there the
    // attachment sees its input close.
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| Unattached { code: None, said: e.to_string() })?;
    let Some(stdout) = child.stdout.take() else {
        return Err(Unattached { code: None, said: "no output".into() });
    };
    let mut stdout = BufReader::new(stdout);
    let mut first = String::new();
    let header = match tokio::time::timeout(ATTACH_WAIT, stdout.read_line(&mut first)).await {
        Ok(Ok(n)) if n > 0 => keeper::said(first.trim_end()),
        _ => None,
    };
    if let Some(Said::Attached { running }) = header {
        return Ok((child, stdout, running));
    }
    let _ = child.start_kill();
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), stderr.read_to_string(&mut said)).await;
    }
    let code = child.wait().await.ok().and_then(|s| s.code());
    let said = said.trim().lines().last().unwrap_or("the keeper did not answer").to_string();
    Err(Unattached { code, said })
}

impl Hub {
    pub fn new(emit: Emit, store: Store) -> Arc<Self> {
        let mut info = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(store.dir.join("client-info.json")) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, Value>>(&text) {
                info = map;
            }
        }
        // Kept across restarts: no harness runs to ask until a session wakes.
        let usage = std::fs::read_to_string(store.dir.join(USAGE_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<HashMap<String, Usage>>(&text).ok())
            .unwrap_or_default();
        // A hand-over an app stopped in the middle of is still under way.
        let ceding: HashSet<String> = store.data.hosts.iter().filter(|h| h.ceding).map(|h| h.id.clone()).collect();
        Arc::new(Hub {
            emit,
            ceding: Mutex::new(ceding),
            detaching: AtomicBool::new(false),
            data_dir: store.dir.clone(),
            brains: Mutex::new(HashMap::new()),
            socket: Mutex::new(None),
            exe: std::env::current_exe().ok(),
            worktrees: AsyncMutex::new(()),
            store: Mutex::new(store),
            lives: Mutex::new(HashMap::new()),
            statuses: Mutex::new(HashMap::new()),
            pids: Mutex::new(HashMap::new()),
            client_info: Mutex::new(info),
            client_usage: Mutex::new(usage),
            usage_asked: Mutex::new(HashMap::new()),
            remotes: Mutex::new(HashMap::new()),
            touched: Mutex::new(HashMap::new()),
            host_looks: Mutex::new(HashMap::new()),
        })
    }

    fn live(&self, id: &str) -> Arc<Live> {
        let mut lives = self.lives.lock().unwrap();
        lives
            .entry(id.to_string())
            .or_insert_with(|| Arc::new(Live { id: id.to_string(), inner: AsyncMutex::new(Inner::default()) }))
            .clone()
    }

    /// Tell the interface something.
    fn send_event(&self, event: &str, payload: Value) {
        (self.emit)(event, payload);
    }

    pub fn emit_state(&self) {
        self.send_event("oak:state", Value::Null);
    }

    /// Bring the window to the front, where there is one to bring.
    pub fn show_window(&self) {
        self.send_event("oak:show", Value::Null);
    }

    pub fn statuses(&self) -> HashMap<String, Status> {
        self.statuses.lock().unwrap().clone()
    }

    fn status_of(&self, id: &str, inner: &Inner) -> Status {
        let process = inner.proc.is_some();
        let state = if !process {
            if inner.preparing {
                "running"
            } else {
                "offline"
            }
        } else if !inner.pending.is_empty() {
            "awaiting"
        } else if inner.turn.is_some() {
            "running"
        } else {
            "idle"
        };
        Status {
            session_id: id.to_string(),
            process,
            state: state.to_string(),
            turn: inner.turn.as_ref().map(|t| t.n),
            pending: inner.pending.keys().cloned().collect(),
            ask: inner
                .proc
                .as_ref()
                .and_then(|p| inner.pending.values().map(|request| p.harness.ask(request)).max())
                .map(Ask::as_str),
            background: inner.background,
            doing: inner.doing,
            queued: inner.queue.items.len(),
            held: inner.queue.held,
        }
    }

    fn emit_status(&self, id: &str, inner: &Inner) {
        let status = self.status_of(id, inner);
        self.statuses.lock().unwrap().insert(id.to_string(), status.clone());
        self.send_event("oak:status", serde_json::to_value(&status).unwrap_or_default());
    }

    async fn ensure_loaded(&self, id: &str, inner: &mut Inner) -> Result<()> {
        if inner.loaded {
            return Ok(());
        }
        let (path, shelf_dir) = {
            let store = self.store.lock().unwrap();
            (store.log_path(id), store.artifacts_path(id))
        };
        let mut seq = 0;
        let mut shelf = Shelf::new(shelf_dir);
        // A session older than artifacts gets them from what its log still holds.
        let mut recovery = match self.session(id) {
            Ok(session) if !session.artifacts_scanned => {
                let kind = self.store.lock().unwrap().client(&session.client_id).map(|c| c.kind.clone());
                Some(Recovery::new(&kind.unwrap_or_default(), self.artifact_rules(id).await))
            }
            _ => None,
        };
        let unread = recovery.is_some();
        if let Ok(content) = tokio::fs::read_to_string(&path).await {
            // The shelf's events in a log that still counts as unread mean an
            // earlier read was cut short after logging them. Reading it again
            // would keep everything twice.
            let is_shelved = |line: &str| {
                (line.contains("\"artifact\"") || line.contains("\"scratch\""))
                    && serde_json::from_str::<Value>(line)
                        .is_ok_and(|v| v["kind"] == "oak" && matches!(v["data"]["type"].as_str(), Some("artifact" | "scratch")))
            };
            if recovery.is_some() && content.lines().any(is_shelved) {
                recovery = None;
            }
            for line in content.lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    seq = seq.max(v["seq"].as_u64().unwrap_or(0));
                    if v["kind"] == "oak" {
                        shelf.note(&v["data"]);
                    }
                    inner.queue.note(v["kind"].as_str().unwrap_or_default(), &v["data"]);
                    inner.trust.note(v["kind"].as_str().unwrap_or_default(), &v["data"]);
                    if let Some(recovery) = recovery.as_mut() {
                        recovery.read(&v, &mut shelf);
                    }
                }
            }
        }
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .with_context(|| format!("cannot open session log {}", path.display()))?;
        inner.seq = seq;
        inner.log = Some(file);
        inner.shelf = Some(shelf);
        inner.loaded = true;
        for data in recovery.map(|r| r.found).unwrap_or_default() {
            self.record(id, inner, "oak", data, true).await;
        }
        if unread {
            self.update_session(id, |s| {
                s.artifacts_scanned = true;
                true
            });
        }
        Ok(())
    }

    /// What counts as an artifact or a scratch file for this session: where
    /// its project is, where its harness keeps private files, and where temp
    /// files go.
    async fn artifact_rules(&self, id: &str) -> Rules {
        let Ok(machine) = self.session_machine(id) else { return Rules::default() };
        let mut rules = match &machine {
            Machine::Local => {
                let home = crate::util::home_dir();
                let temp = artifacts::temp_roots();
                // Claude Code keeps task output and a scratchpad per session under a directory named for the user.
                #[cfg(unix)]
                let harness_temp = temp.iter().map(|dir| dir.join(format!("claude-{}", unsafe { libc::getuid() }))).collect();
                #[cfg(not(unix))]
                let harness_temp = Vec::new();
                Rules { roots: Vec::new(), private: vec![home.join(".claude"), home.join(".codex")], temp, harness_temp, remote: false }
            }
            Machine::Remote(_) => {
                let (home, uid) = self.session_host(id).map(|h| (PathBuf::from(h.home), h.uid)).unwrap_or_default();
                let temp: Vec<PathBuf> = ["/tmp", "/var/tmp", "/dev/shm"].into_iter().map(PathBuf::from).collect();
                let harness_temp = uid.map(|uid| temp.iter().map(|dir| dir.join(format!("claude-{uid}"))).collect()).unwrap_or_default();
                Rules { roots: Vec::new(), private: vec![home.join(".claude"), home.join(".codex")], temp, harness_temp, remote: true }
            }
        };
        let cwd = {
            let store = self.store.lock().unwrap();
            let Some(session) = store.session(id) else { return rules };
            rules.roots.push(PathBuf::from(&session.cwd));
            rules.roots.extend(session.worktree.as_ref().map(|w| PathBuf::from(&w.path)));
            rules.roots.extend(store.project(&session.project_id).map(|p| PathBuf::from(&p.path)));
            if let Some(client) = store.client(&session.client_id) {
                for key in ["CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
                    rules.private.extend(client.env.get(key).map(PathBuf::from));
                }
            }
            PathBuf::from(&session.cwd)
        };
        // A project may be a directory inside a larger repository.
        rules.roots.extend(git::repo_root(&machine, &cwd).await.map(PathBuf::from));
        rules
    }

    /// Keep what the agent made if it is an artifact, note it if it is a
    /// scratch file, and log where it came from.
    async fn keep_artifact(&self, id: &str, inner: &mut Inner, made: Made, tool_use: Option<String>) {
        if inner.rules.is_none() {
            inner.rules = Some(self.artifact_rules(id).await);
        }
        let (Some(shelf), Some(rules)) = (inner.shelf.as_mut(), inner.rules.as_ref()) else { return };
        let events = shelf.take(made, rules, true);
        if events.is_empty() {
            return;
        }
        let turn = match &inner.turn {
            Some(turn) => turn.n,
            None => self.session(id).map(|s| s.turn_count).unwrap_or(0),
        };
        for mut data in events {
            data["turn"] = json!(turn);
            if let Some(tool_use) = &tool_use {
                data["tool_use_id"] = json!(tool_use);
            }
            self.record(id, inner, "oak", data, true).await;
        }
    }

    /// The session's scratch files that exist right now.
    pub async fn scratch_files(&self, id: &str) -> Result<Vec<ScratchFile>> {
        let since = self.session(id)?.created_at;
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        if inner.rules.is_none() {
            inner.rules = Some(self.artifact_rules(id).await);
        }
        match (inner.shelf.as_ref(), inner.rules.as_ref()) {
            (Some(shelf), Some(rules)) => Ok(shelf.scratch_files(rules, since)),
            _ => Ok(Vec::new()),
        }
    }

    /// One of the session's scratch files, as the file it is on disk.
    pub async fn scratch_file(&self, id: &str, path: &str) -> Result<PathBuf> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        if inner.rules.is_none() {
            inner.rules = Some(self.artifact_rules(id).await);
        }
        let known = match (inner.shelf.as_ref(), inner.rules.as_ref()) {
            (Some(shelf), Some(rules)) => shelf.is_scratch(rules, path),
            _ => false,
        };
        if !known {
            bail!("not a scratch file of this session");
        }
        if self.session_machine(id)?.is_remote() {
            bail!("this file is on another machine");
        }
        let path = PathBuf::from(path);
        if !path.is_file() {
            bail!("this file is gone");
        }
        Ok(path)
    }

    /// Log (optionally) and broadcast one envelope.
    async fn record(&self, id: &str, inner: &mut Inner, kind: &str, data: Value, persist: bool) {
        let seq = if persist {
            // The queue is what the log says it is, read back the same way at load.
            inner.queue.note(kind, &data);
            inner.trust.note(kind, &data);
            inner.seq += 1;
            inner.seq
        } else {
            0
        };
        let envelope = json!({ "session_id": id, "seq": seq, "ts": now_ms(), "kind": kind, "data": data });
        if persist {
            if let Some(log) = inner.log.as_mut() {
                if let Ok(mut line) = serde_json::to_vec(&envelope) {
                    line.push(b'\n');
                    let _ = log.write_all(&line).await;
                }
            }
        }
        self.send_event("oak:event", envelope);
    }

    async fn write(&self, inner: &mut Inner, msg: &Value) -> Result<()> {
        let proc = inner.proc.as_mut().ok_or_else(|| anyhow!("session is not running"))?;
        let stdin = proc.stdin.as_mut().ok_or_else(|| anyhow!("the harness has ended"))?;
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        stdin.write_all(&line).await.context("harness stdin closed")?;
        stdin.flush().await.ok();
        // A request the adapter made, or a request it answered, is part of what the next Oak needs.
        self.checkpoint(inner);
        Ok(())
    }

    fn session(&self, id: &str) -> Result<Session> {
        self.store
            .lock()
            .unwrap()
            .session(id)
            .cloned()
            .ok_or_else(|| anyhow!("session not found"))
    }

    fn update_session(&self, id: &str, f: impl FnOnce(&mut Session) -> bool) {
        let mut store = self.store.lock().unwrap();
        let changed = store.session_mut(id).map(f).unwrap_or(false);
        if changed {
            let _ = store.save();
            drop(store);
            self.emit_state();
        }
    }

    /// Change what a session's tabs share (its title, where it works, whether
    /// it is archived) on every one of them. `id` may be any of the tabs.
    fn update_group(&self, id: &str, f: impl Fn(&mut Session) -> bool) {
        let mut store = self.store.lock().unwrap();
        let Some(root) = store.session(id).map(|s| s.root().to_string()) else { return };
        let mut changed = false;
        for session in store.data.sessions.iter_mut().filter(|s| s.root() == root) {
            changed |= f(session);
        }
        if changed {
            let _ = store.save();
            drop(store);
            self.emit_state();
        }
    }

    /// The ids of a session's conversations, in tab order. `id` may be any of them.
    fn group_ids(&self, id: &str) -> Vec<String> {
        self.store.lock().unwrap().group(id).iter().map(|s| s.id.clone()).collect()
    }

    // ---------------------------------------------------------------- process

    async fn spawn(self: &Arc<Self>, live: &Arc<Live>, inner: &mut Inner) -> Result<()> {
        let id = live.id.as_str();
        self.check_held(id)?;
        // A harness that kept working while no Oak was attached is attached
        // to again, not started a second time on the same conversation.
        if let Some(checkpoint) = self.read_checkpoint(id) {
            if self.reattach(live, inner, checkpoint).await? {
                return Ok(());
            }
        }
        let (session, client) = {
            let store = self.store.lock().unwrap();
            let session = store.session(id).cloned().ok_or_else(|| anyhow!("session not found"))?;
            let client = store
                .client(&session.client_id)
                .cloned()
                .ok_or_else(|| anyhow!("client \"{}\" no longer exists", session.client_id))?;
            (session, client)
        };
        let machine = self.machine(&session.project_id)?;
        if let Machine::Remote(remote) = &machine {
            remote.connect().await?;
        }
        machine.need_dir(Path::new(&session.cwd), "working directory").await?;
        let mut harness = harness::create(&client.kind)?;
        // The brain reaches a session as text in its system prompt plus a tool
        // server. Without the server there is no way to use it, so skip both.
        let server = self.brain_server(id, &machine, harness.tools_in_band());
        let context = server.as_ref().map(|_| {
            let (digest, seq, cite) = self.with_brain(&session.project_id, |b| (b.digest(), b.seq(), b.citing()));
            inner.brain_seen = seq;
            inner.brain_cite = cite;
            digest
        });
        inner.brain_on = server.is_some();
        inner.brain_shown.clear();
        // The session may have moved into its worktree since the last process.
        inner.rules = None;
        let cmd = harness.command(&SpawnSpec {
            client: &client,
            cwd: &session.cwd,
            resume: session.harness_session_id.as_deref(),
            model: session.model.as_deref(),
            permission_mode: session.permission_mode.as_deref(),
            effort: session.effort.as_deref(),
            context: context.as_deref(),
            mcp: server.as_ref(),
        })?;
        // It runs under a keeper, in the session's place on its machine, so that it outlives Oak.
        let dir = self.work_dir(&session.project_id)?.join(RUNS).join(id);
        let run = keeper::Run::new(machine.clone(), &dir);
        // On a host the attachment stays, so it takes a place on the host's connections.
        let place = machine.hold().await?;
        let (mut child, stdout, _) = attach(run.launch(&cmd, place.as_ref())).await.map_err(|failed| match &machine {
            Machine::Local => anyhow!("failed to start \"{}\": {}", client.command, failed.said),
            Machine::Remote(remote) => anyhow!("failed to start the harness on {}: {}", remote.destination(), failed.said),
        })?;
        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take();
        let start = harness.on_start();
        inner.generation += 1;
        inner.answering = 0;
        inner.stopping = false;
        inner.restart = false;
        inner.proc = Some(Proc { stdin, harness });
        inner.run = Some(Kept { run, kind: client.kind.clone(), offset: 0, note: self.checkpoint_path(id) });
        self.pids.lock().unwrap().insert(id.to_string(), pid);
        for msg in start {
            self.write(inner, &msg).await?;
        }
        // A harness asks where the plan limits stand as it starts.
        self.usage_asked.lock().unwrap().insert(client.id.clone(), now_ms());
        self.spawn_readers(live.clone(), inner.generation, child, stdout, 0, place);
        let data = json!({
            "type": "process",
            "state": "started",
            "resumed": session.harness_session_id.is_some(),
        });
        self.record(id, inner, "oak", data, true).await;
        if let Some(digest) = context {
            let data = json!({ "type": "brain", "moment": "start", "text": digest, "refs": [] });
            self.record(id, inner, "oak", data, true).await;
        }
        self.emit_status(id, inner);
        Ok(())
    }

    /// Read what the harness says through its attachment until it ends.
    /// `place` is the attachment's on its host's connections, given back then.
    fn spawn_readers(
        self: &Arc<Self>,
        live: Arc<Live>,
        generation: u64,
        mut child: Child,
        mut reader: BufReader<ChildStdout>,
        mut offset: u64,
        place: Option<Lease>,
    ) {
        let stderr = child.stderr.take();
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = stderr {
            let tail = tail.clone();
            let (hub, live) = (self.clone(), live.clone());
            crate::util::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    hub.on_said(&live, generation, &line).await;
                    let mut t = tail.lock().unwrap();
                    if t.len() >= 40 {
                        t.pop_front();
                    }
                    t.push_back(line);
                }
            });
        }
        let hub = self.clone();
        crate::util::spawn(async move {
            let mut ended = None;
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buf);
                        let line = text.trim();
                        if let Some(Said::Exited(code)) = keeper::said(line) {
                            // The harness is done: let go of its keeper, which then ends the attachment.
                            ended = Some(code);
                            hub.close_input(&live, generation).await;
                            continue;
                        }
                        offset += n as u64;
                        if !line.is_empty() {
                            hub.on_line(&live, generation, line, offset).await;
                        }
                    }
                }
            }
            let code = child.wait().await.ok().and_then(|s| s.code());
            // Before attaching again, which takes a place anew.
            drop(place);
            let stderr = tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
            hub.on_detach(&live, generation, ended, code, stderr).await;
        });
    }

    /// Close the harness's input once it has ended, so that its attachment ends too.
    async fn close_input(&self, live: &Arc<Live>, generation: u64) {
        let mut inner = live.inner.lock().await;
        if inner.generation == generation {
            if let Some(proc) = inner.proc.as_mut() {
                proc.stdin = None;
            }
        }
    }

    /// Take in a line the harness wrote beside its protocol. Most say
    /// nothing Oak acts on; they are kept for when the harness ends badly.
    async fn on_said(&self, live: &Arc<Live>, generation: u64, line: &str) {
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        if inner.generation != generation {
            return;
        }
        let Some(proc) = inner.proc.as_mut() else { return };
        for signal in proc.harness.heard(line) {
            if let Signal::Untrusted { directory, held } = signal {
                self.untrusted(&live.id, inner, directory, held).await;
            }
        }
    }

    /// The harness held `held` back for want of trust in the folder: ask the
    /// user about it in the conversation, once for all it holds back.
    async fn untrusted(&self, id: &str, inner: &mut Inner, directory: Option<String>, held: String) {
        // A process started before the folder was trusted says what held then.
        if inner.restart {
            return;
        }
        let directory = directory.or_else(|| inner.trust.directory.clone()).or_else(|| self.session(id).ok().map(|s| s.cwd));
        if let Some(asked) = inner.trust.report(directory.as_deref(), &held) {
            self.record(id, inner, "oak", asked, true).await;
            self.checkpoint(inner);
        }
    }

    async fn on_line(self: &Arc<Self>, live: &Arc<Live>, generation: u64, line: &str, offset: u64) {
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        if inner.generation != generation {
            return;
        }
        self.take_line(live, generation, inner, line, offset).await;
    }

    /// Act on one line of the harness that ends at byte `offset` of its
    /// output, and note how far Oak got. A line Oak is cut off in the middle
    /// of is acted on again by the next Oak, rather than not at all.
    async fn take_line(self: &Arc<Self>, live: &Arc<Live>, generation: u64, inner: &mut Inner, line: &str, offset: u64) {
        let acted = self.handle_line(live, generation, inner, line).await;
        if let Some(kept) = inner.run.as_mut() {
            kept.offset = offset;
        }
        if acted {
            self.checkpoint(inner);
        }
    }

    /// Act on one line of the harness. True when it was logged or changed something.
    async fn handle_line(self: &Arc<Self>, live: &Arc<Live>, generation: u64, inner: &mut Inner, line: &str) -> bool {
        let id = live.id.as_str();
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            self.record(id, inner, "oak", json!({ "type": "stdout", "text": line }), false).await;
            return false;
        };
        let Some(proc) = inner.proc.as_mut() else { return false };
        let parsed = proc.harness.parse(&event);
        // Worth noting for the next Oak: it was logged, or it changed something.
        let acted = parsed.persist || !parsed.signals.is_empty();

        // A turn opens before its first event is logged and closes after its last.
        if parsed.signals.iter().any(|s| matches!(s, Signal::TurnStart)) && inner.turn.is_none() {
            self.open_turn(id, inner, false).await;
        }
        let mut status_changed = false;
        for signal in &parsed.signals {
            if let Signal::Permission { id: request_id } = signal {
                inner.pending.insert(request_id.clone(), event.clone());
                status_changed = true;
            }
        }
        if parsed.forward {
            self.record(id, inner, "h", event, parsed.persist).await;
        }
        for signal in parsed.signals {
            match signal {
                Signal::TurnStart | Signal::Permission { .. } => {}
                Signal::SessionId(harness_id) => {
                    self.update_session(id, |s| {
                        let changed = s.harness_session_id.as_deref() != Some(harness_id.as_str());
                        s.harness_session_id = Some(harness_id);
                        changed
                    });
                }
                Signal::TurnEnd { failed } => {
                    self.close_turn(id, inner, false).await;
                    status_changed = true;
                    // The turn moved the limits.
                    self.ask_usage(id, inner).await;
                    self.after_turn(id, inner, failed).await;
                    // What it was waiting to start again for can be done now, unless the queue went on.
                    if inner.restart {
                        self.restart_later(id);
                    }
                }
                Signal::PermissionCancelled { id: request_id } => {
                    inner.pending.remove(&request_id);
                    status_changed = true;
                }
                Signal::Info(info) => {
                    inner.info = Some(info.clone());
                    let client_id = self.session(id).map(|s| s.client_id).unwrap_or_default();
                    let snapshot = {
                        let mut map = self.client_info.lock().unwrap();
                        map.insert(client_id.clone(), info.clone());
                        serde_json::to_vec(&*map).ok()
                    };
                    if let Some(bytes) = snapshot {
                        let path = self.store.lock().unwrap().dir.join("client-info.json");
                        let _ = tokio::fs::write(path, bytes).await;
                    }
                    self.send_event("oak:info", json!({ "session_id": id, "client_id": client_id, "info": info }));
                }
                Signal::Mode { model, permission_mode, effort } => {
                    self.update_session(id, |s| {
                        let mut changed = false;
                        if effort.is_some() && s.effort_applied != effort {
                            s.effort_applied = effort;
                            changed = true;
                        }
                        if let Some(m) = model {
                            if s.model.as_deref() != Some(m.as_str()) {
                                s.model = Some(m);
                                changed = true;
                            }
                        }
                        if let Some(m) = permission_mode {
                            if s.permission_mode.as_deref() != Some(m.as_str()) {
                                s.permission_mode = Some(m);
                                changed = true;
                            }
                        }
                        changed
                    });
                }
                Signal::Background(n) => {
                    if inner.background != n {
                        inner.background = n;
                        status_changed = true;
                    }
                }
                Signal::Doing(stage) => {
                    if inner.doing != Some(stage) {
                        inner.doing = Some(stage);
                        status_changed = true;
                    }
                }
                Signal::Reply(msg) => {
                    let _ = self.write(inner, &msg).await;
                }
                Signal::Tools { request, message } => {
                    inner.answering += 1;
                    self.answer_tools(live, generation, request, message);
                }
                Signal::Ask { request, moment, tool_use } => {
                    // Always answered: the harness waits on it.
                    let note = match self.session(id) {
                        Ok(session) => self.brain_moment(&session, inner, &moment),
                        Err(_) => None,
                    };
                    let context = note.as_ref().map(Note::delivered);
                    let reply = inner.proc.as_mut().and_then(|p| p.harness.context_reply(&request, context.as_deref()));
                    if let Some(msg) = reply {
                        let _ = self.write(inner, &msg).await;
                    }
                    if let Some(note) = note {
                        self.record(id, inner, "oak", note_event(&moment, &note, tool_use.as_deref()), true).await;
                    }
                }
                Signal::Made { made, tool_use } => self.keep_artifact(id, inner, made, tool_use).await,
                Signal::Untrusted { directory, held } => self.untrusted(id, inner, directory, held).await,
                // Whoever asked may have given up waiting.
                Signal::Answer { id: request_id, answer } => {
                    if let Some(waiting) = inner.answers.remove(&request_id) {
                        let _ = waiting.send(answer);
                    }
                }
                // Shown while the turn runs and not logged: its result says what it cost.
                Signal::Cost(total) => {
                    self.record(id, inner, "oak", json!({ "type": "cost", "total_usd": total }), false).await;
                }
                Signal::Usage { usage, whole } => {
                    // The limits are the account's, so every session of the client shows them.
                    let client_id = self.session(id).map(|s| s.client_id).unwrap_or_default();
                    let (known, snapshot) = {
                        let mut map = self.client_usage.lock().unwrap();
                        let known = map.entry(client_id.clone()).or_default();
                        known.merge(usage, whole);
                        (known.clone(), serde_json::to_vec(&*map).ok())
                    };
                    if let Some(bytes) = snapshot {
                        let _ = tokio::fs::write(self.data_dir.join(USAGE_FILE), bytes).await;
                    }
                    self.send_event("oak:usage", json!({ "client_id": client_id, "usage": known }));
                    // Some limits moved and the harness said which; the rest it tells when asked.
                    if !whole {
                        self.ask_usage(id, inner).await;
                    }
                }
            }
        }
        if status_changed {
            self.emit_status(id, inner);
        }
        acted
    }

    /// Answer a message the harness passed to Oak's tool server over its own
    /// channel. A tool call can take a while (it may read the session log or
    /// ask git on a host), so it is answered off the loop that reads the
    /// harness, which stays free for its other events.
    fn answer_tools(self: &Arc<Self>, live: &Arc<Live>, generation: u64, request: Value, message: Value) {
        let hub = self.clone();
        let live = live.clone();
        crate::util::spawn(async move {
            let reply = mcp::answer(&hub, &live.id, &message).await;
            let mut guard = live.inner.lock().await;
            let inner = &mut *guard;
            if inner.generation != generation {
                return;
            }
            inner.answering = inner.answering.saturating_sub(1);
            if let Some(msg) = inner.proc.as_mut().and_then(|p| p.harness.tools_reply(&request, reply)) {
                let _ = hub.write(inner, &msg).await;
            }
        });
    }

    /// Ask the session's harness where its account's plan limits stand, unless
    /// a session of the same client asked a moment ago.
    async fn ask_usage(&self, id: &str, inner: &mut Inner) {
        let Ok(session) = self.session(id) else { return };
        let now = now_ms();
        let recently = |at: &u64| now.saturating_sub(*at) < USAGE_EVERY_MS;
        if self.usage_asked.lock().unwrap().get(&session.client_id).is_some_and(recently) {
            return;
        }
        let Some(request) = inner.proc.as_mut().and_then(|p| p.harness.usage()) else { return };
        self.usage_asked.lock().unwrap().insert(session.client_id, now);
        let _ = self.write(inner, &request).await;
    }

    /// The attachment to a harness ended. `ended` is the harness's exit code
    /// when its keeper said how it ended, `code` the attachment's own.
    async fn on_detach(self: &Arc<Self>, live: &Arc<Live>, generation: u64, ended: Option<i32>, code: Option<i32>, stderr: String) {
        let id = live.id.as_str();
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        if inner.generation != generation {
            return;
        }
        // Oak is quitting: the harness carries on, and the next Oak attaches to it again.
        if self.detaching.load(Ordering::SeqCst) {
            return;
        }
        let gone = ended.is_some() || matches!(code, Some(keeper::NO_RUN | keeper::GONE));
        if gone || inner.stopping {
            self.finish(id, inner, ended, stderr).await;
            return;
        }
        // Only the attachment went, such as the connection to a host: the
        // harness is still there. Attach again in a moment.
        self.checkpoint(inner);
        inner.proc = None;
        inner.pending.clear();
        inner.answers.clear();
        inner.background = 0;
        inner.turn = None;
        self.pids.lock().unwrap().remove(id);
        self.emit_status(id, inner);
        self.reattach_later(id);
    }

    /// The harness has ended, with `code` when its keeper could say: log it,
    /// and clear away its run.
    async fn finish(&self, id: &str, inner: &mut Inner, code: Option<i32>, stderr: String) {
        inner.proc = None;
        inner.pending.clear();
        // Nobody answers them now, and the next process starts with what holds then.
        inner.answers.clear();
        inner.restart = false;
        inner.background = 0;
        self.pids.lock().unwrap().remove(id);
        let mid_turn = inner.turn.is_some();
        if mid_turn {
            self.close_turn(id, inner, true).await;
        }
        inner.interrupted = false;
        inner.skip_to = None;
        // The turn the queue waited on went away with the harness. What comes
        // next is the user's call, not something to start on its own.
        if mid_turn && !inner.queue.items.is_empty() && !inner.queue.held {
            self.record(id, inner, "oak", json!({ "type": "queue_hold", "held": true, "why": "exited" }), true).await;
        }
        let expected = inner.stopping || code == Some(0);
        inner.stopping = false;
        // Resuming a conversation the harness has since deleted fails at startup.
        // Drop the stale id so the next prompt starts a fresh conversation.
        let lost = !expected && stderr.contains("No conversation found");
        if lost {
            self.update_session(id, |s| s.harness_session_id.take().is_some());
        }
        let data = json!({
            "type": "process",
            "state": "exited",
            "code": code,
            "expected": expected,
            "lost": lost,
            "stderr": if expected { String::new() } else { stderr },
        });
        self.record(id, inner, "oak", data, true).await;
        if let Some(kept) = inner.run.take() {
            let _ = std::fs::remove_file(&kept.note);
            crate::util::spawn(async move { kept.run.remove().await });
        }
        self.emit_status(id, inner);
    }

    // ------------------------------------------------------------- keepers

    fn checkpoint_path(&self, id: &str) -> PathBuf {
        self.data_dir.join(RUNS).join(format!("{id}.json"))
    }

    fn read_checkpoint(&self, id: &str) -> Option<Checkpoint> {
        let text = std::fs::read_to_string(self.checkpoint_path(id)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Note what the next Oak needs to carry on with this harness: how far
    /// into its output this one acted, and what it knew then. Written whole,
    /// through a rename, so that a crash leaves the last one standing.
    fn checkpoint(&self, inner: &Inner) {
        let (Some(kept), Some(proc)) = (inner.run.as_ref(), inner.proc.as_ref()) else { return };
        let checkpoint = Checkpoint {
            dir: kept.run.dir.clone(),
            kind: kept.kind.clone(),
            offset: kept.offset,
            harness: proc.harness.save(),
            pending: inner.pending.clone(),
            background: inner.background,
            doing: inner.doing.map(str::to_string),
            turn: inner.turn.clone(),
            brain_on: inner.brain_on,
            brain_seen: inner.brain_seen,
            brain_shown: inner.brain_shown.iter().cloned().collect(),
            brain_cite: inner.brain_cite.to_string(),
            restart: inner.restart,
        };
        let Ok(bytes) = serde_json::to_vec(&checkpoint) else { return };
        let tmp = kept.note.with_extension("json.tmp");
        if let Some(dir) = kept.note.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &kept.note);
        }
    }

    /// The keeper a checkpoint names, on the session's machine.
    fn kept(&self, id: &str, checkpoint: &Checkpoint) -> Result<Kept> {
        let machine = self.session_machine(id)?;
        Ok(Kept {
            run: keeper::Run { machine, dir: checkpoint.dir.clone() },
            kind: checkpoint.kind.clone(),
            offset: checkpoint.offset,
            note: self.checkpoint_path(id),
        })
    }

    /// Attach again to the harness a checkpoint names, and carry on from it.
    /// True when the harness is still working; false when it ended while no
    /// Oak was attached, in which case what it said meanwhile has been read
    /// to its end and its run cleared away.
    async fn reattach(self: &Arc<Self>, live: &Arc<Live>, inner: &mut Inner, checkpoint: Checkpoint) -> Result<bool> {
        let id = live.id.as_str();
        let kept = self.kept(id, &checkpoint)?;
        let place = kept.run.machine.hold().await?;
        let found = match attach(kept.run.attach(checkpoint.offset, place.as_ref())).await {
            Ok(found) => Some(found),
            // Its run is gone, and with it whatever it said last.
            Err(failed) if failed.code == Some(keeper::NO_RUN) => None,
            Err(failed) => bail!("cannot reach the harness: {}", failed.said),
        };
        let mut harness = harness::create(&checkpoint.kind)?;
        harness.restore(&checkpoint.harness);
        let (mut child, stdout, running) = match found {
            Some((child, stdout, running)) => (Some(child), Some(stdout), running),
            None => (None, None, false),
        };
        let pid = child.as_ref().and_then(|c| c.id()).unwrap_or(0);
        // A stop asked for while no Oak was attached still stands: the end it brings is expected.
        inner.generation += 1;
        inner.answering = 0;
        inner.proc = Some(Proc { stdin: child.as_mut().and_then(|c| c.stdin.take()), harness });
        inner.run = Some(kept);
        inner.pending = checkpoint.pending;
        inner.background = checkpoint.background;
        inner.doing = checkpoint.doing.as_deref().and_then(crate::stage::named);
        inner.turn = checkpoint.turn;
        inner.brain_on = checkpoint.brain_on;
        inner.brain_seen = checkpoint.brain_seen;
        inner.brain_shown = checkpoint.brain_shown.into_iter().collect();
        inner.brain_cite = brain::cite_rule(&checkpoint.brain_cite);
        inner.restart = checkpoint.restart;
        inner.rules = None;
        let generation = inner.generation;
        let (mut child, mut reader) = match (running, child, stdout) {
            (true, Some(child), Some(stdout)) => {
                self.pids.lock().unwrap().insert(id.to_string(), pid);
                // Worth a word in the conversation when it was in the middle of something.
                if inner.turn.is_some() {
                    self.record(id, inner, "oak", json!({ "type": "process", "state": "attached" }), true).await;
                }
                self.emit_status(id, inner);
                self.spawn_readers(live.clone(), generation, child, stdout, checkpoint.offset, place);
                return Ok(true);
            }
            (_, child, stdout) => (child, stdout),
        };
        // It ended while no Oak was attached: read what it said meanwhile, to its end.
        let mut ended = None;
        let mut stderr = String::new();
        inner.reading_ended = true;
        if let Some(reader) = reader.as_mut() {
            let mut offset = checkpoint.offset;
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buf);
                        let line = text.trim();
                        if let Some(Said::Exited(code)) = keeper::said(line) {
                            ended = Some(code);
                            continue;
                        }
                        offset += n as u64;
                        if !line.is_empty() {
                            self.take_line(live, generation, inner, line, offset).await;
                        }
                    }
                }
            }
        }
        inner.reading_ended = false;
        if let Some(child) = child.as_mut() {
            if let Some(mut err) = child.stderr.take() {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(5), err.read_to_string(&mut stderr)).await;
            }
            let _ = child.wait().await;
        }
        self.finish(id, inner, ended, stderr).await;
        Ok(false)
    }

    /// Attach again to a conversation's harness, if one outlived the last Oak
    /// and this one is not attached to it yet.
    async fn reattach_now(self: &Arc<Self>, id: &str) -> Result<()> {
        // Its host's own daemon is taking it over, and may be attached to it by now.
        if self.read_checkpoint(id).is_none() || self.held_host(id).is_some() {
            return Ok(());
        }
        self.reach(id).await?;
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        if inner.proc.is_some() || self.held_host(id).is_some() {
            return Ok(());
        }
        let Some(checkpoint) = self.read_checkpoint(id) else { return Ok(()) };
        self.ensure_loaded(id, inner).await?;
        self.reattach(&live, inner, checkpoint).await.map(|_| ())
    }

    /// Try to attach again until it works, waiting longer each time, for as
    /// long as the harness is there to attach to and Oak is not.
    fn reattach_later(self: &Arc<Self>, id: &str) {
        let hub = self.clone();
        let id = id.to_string();
        crate::util::spawn(async move {
            let mut wait = 2;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                if hub.detaching.load(Ordering::SeqCst) || hub.read_checkpoint(&id).is_none() {
                    return;
                }
                match hub.reattach_now(&id).await {
                    Ok(()) => return,
                    Err(_) => wait = (wait * 2).min(60),
                }
            }
        });
    }

    /// Attach again to every harness that outlived the last Oak. Called once
    /// the hub runs. One of a conversation that no longer exists is stopped.
    pub fn reattach_all(self: &Arc<Self>) {
        for id in self.kept_ids() {
            if self.session(&id).is_err() {
                self.abandon(&id);
                continue;
            }
            let hub = self.clone();
            crate::util::spawn(async move {
                if hub.reattach_now(&id).await.is_err() {
                    hub.reattach_later(&id);
                }
            });
        }
    }

    /// Stop a harness no conversation will attach to again, and clear its run.
    /// Only one on this machine can be reached without its session.
    fn abandon(&self, id: &str) {
        let note = self.checkpoint_path(id);
        let checkpoint = self.read_checkpoint(id);
        let _ = std::fs::remove_file(&note);
        let Some(checkpoint) = checkpoint else { return };
        if !Path::new(&checkpoint.dir).is_dir() {
            return;
        }
        let run = keeper::Run { machine: Machine::Local, dir: checkpoint.dir };
        crate::util::spawn(async move {
            let _ = run.signal("TERM").await;
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            let _ = run.signal("KILL").await;
            run.remove().await;
        });
    }

    // ------------------------------------------------------------------ turns

    /// The branch a session's worktree started from, if it has one.
    pub fn session_base(&self, id: &str) -> Option<String> {
        self.store.lock().unwrap().session(id).and_then(|s| s.worktree.as_ref()?.base.clone())
    }

    /// Where snapshots for this session are taken, if it is in a git repo:
    /// the machine, the working directory, the private index and the last snapshot.
    async fn snapshot_target(&self, id: &str) -> Option<(Machine, PathBuf, PathBuf, Option<String>)> {
        let (cwd, last, home, project) = {
            let store = self.store.lock().unwrap();
            let s = store.session(id)?;
            // A host's Home is its home directory.
            let home = store.project(&s.project_id).filter(|p| p.home).map(|p| match p.host_id {
                Some(_) => PathBuf::from(&p.path),
                None => crate::util::home_dir(),
            });
            (PathBuf::from(&s.cwd), s.last_snapshot.clone(), home, s.project_id.clone())
        };
        // Never snapshot the home directory, even if it happens to be a repo.
        if home.is_some_and(|home| cwd == home) {
            return None;
        }
        let machine = self.machine(&project).ok()?;
        let index = self.work_dir(&project).ok()?.join("index").join(id);
        git::repo_root(&machine, &cwd).await?;
        Some((machine, cwd, index, last))
    }

    /// `fresh` takes a new snapshot (the user may have edited files since the
    /// last turn); otherwise the previous turn's end state is the baseline.
    async fn open_turn(&self, id: &str, inner: &mut Inner, fresh: bool) {
        let mut pre = None;
        if let Some((machine, cwd, index, last)) = self.snapshot_target(id).await {
            pre = match (fresh, last) {
                (false, Some(last)) => Some(last),
                (_, last) => git::snapshot(&machine, &cwd, &index, last.as_deref(), &ref_name(id)).await.ok(),
            };
        }
        let mut n = 0;
        {
            let mut store = self.store.lock().unwrap();
            if let Some(s) = store.session_mut(id) {
                s.turn_count += 1;
                n = s.turn_count;
                s.updated_at = now_ms();
                if pre.is_some() {
                    s.last_snapshot = pre.clone();
                }
            }
            let _ = store.save();
        }
        inner.turn = Some(Turn { n, pre: pre.clone(), started_at: now_ms() });
        inner.interrupted = false;
        // A new turn starts out doing nothing in particular.
        inner.doing = None;
        self.record(id, inner, "oak", json!({ "type": "turn_start", "turn": n, "snapshot": pre }), true)
            .await;
        self.checkpoint(inner);
        self.emit_status(id, inner);
        self.emit_state();
    }

    async fn close_turn(&self, id: &str, inner: &mut Inner, aborted: bool) {
        let Some(turn) = inner.turn.take() else { return };
        let mut post = None;
        let mut files = Value::Null;
        let mut changed: Vec<git::FileStat> = Vec::new();
        let mut tree: Option<(Machine, PathBuf, String)> = None;
        if let Some((machine, cwd, index, last)) = self.snapshot_target(id).await {
            let prev = turn.pre.clone().or(last);
            if let Ok(sha) = git::snapshot(&machine, &cwd, &index, prev.as_deref(), &ref_name(id)).await {
                if let Some(pre) = turn.pre.as_deref() {
                    files = if pre == sha {
                        json!([])
                    } else {
                        // What a merge or pull of the base brought in is not the turn's doing.
                        let came = git::came_in(&machine, &cwd, pre, &sha, self.session_base(id).as_deref()).await;
                        let exclude = came.map(|c| c.paths).unwrap_or_default();
                        match git::diff_files(&machine, &cwd, pre, &sha, None, &exclude).await {
                            Ok(list) => {
                                let value = json!(list);
                                changed = list;
                                value
                            }
                            Err(_) => Value::Null,
                        }
                    };
                }
                tree = Some((machine, cwd, sha.clone()));
                post = Some(sha);
            }
        }
        self.brain_after_turn(id, turn.n, &changed, tree).await;
        {
            let mut store = self.store.lock().unwrap();
            if let Some(s) = store.session_mut(id) {
                s.updated_at = now_ms();
                if post.is_some() {
                    s.last_snapshot = post.clone();
                }
            }
            let _ = store.save();
        }
        let data = json!({
            "type": "turn_end",
            "turn": turn.n,
            "from": turn.pre,
            "to": post,
            "files": files,
            "duration_ms": now_ms().saturating_sub(turn.started_at),
            "aborted": aborted,
        });
        self.record(id, inner, "oak", data, true).await;
        self.checkpoint(inner);
        self.emit_state();
    }

    // --------------------------------------------------------------- commands

    /// Start the harness process without sending anything.
    pub async fn start(self: &Arc<Self>, id: &str) -> Result<()> {
        self.check_held(id)?;
        self.reach(id).await?;
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        // A session waiting on its worktree has nowhere to run until the first prompt.
        if inner.proc.is_none() && !self.session(id)?.worktree_pending {
            self.spawn(&live, inner).await?;
        }
        Ok(())
    }

    pub async fn send(self: &Arc<Self>, id: &str, text: String) -> Result<()> {
        self.send_as(id, text, None).await
    }

    /// Deliver a prompt. `said` is set when Oak wrote the prompt for the user
    /// and holds the part that is the user's own words.
    async fn send_as(self: &Arc<Self>, id: &str, text: String, said: Option<String>) -> Result<()> {
        self.check_held(id)?;
        self.reach(id).await?;
        self.retire_stale(id).await;
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        self.ready(&live, inner, &text).await?;
        self.deliver(id, inner, text, said, None).await
    }

    /// Get a conversation ready for a prompt: bring it back from the archive
    /// and start its harness, first making the worktree it waits for, which
    /// the prompt `text` names.
    async fn ready(self: &Arc<Self>, live: &Arc<Live>, inner: &mut Inner, text: &str) -> Result<()> {
        let id = live.id.as_str();
        // A prompt in any of its tabs brings an archived session back, and a
        // prompt in a tab that was put away brings that tab back.
        self.update_group(id, |s| s.archived_at.take().is_some());
        self.update_session(id, |s| s.tab_archived_at.take().is_some());
        if inner.proc.is_none() {
            if self.session(id)?.worktree_pending {
                // Naming the branch takes a few seconds; show the prompt meanwhile.
                inner.preparing = true;
                self.emit_status(id, inner);
                self.record(id, inner, "oak", json!({ "type": "preparing", "text": text }), false).await;
                let made = {
                    // The first prompt in any tab creates the worktree for all of
                    // them. A tab prompted meanwhile waits here and finds it made.
                    let _making = self.worktrees.lock().await;
                    match self.session(id) {
                        Ok(session) if session.worktree_pending => {
                            // The prompt that names the branch names the session
                            // too, before a waiting tab's prompt can.
                            self.prepare_worktree(id, inner, text).await.map(|title| self.name_from(id, text, title))
                        }
                        Ok(_) => Ok(()),
                        Err(e) => Err(e),
                    }
                };
                let prepared = match made {
                    Ok(()) => self.spawn(live, inner).await,
                    Err(e) => Err(e),
                };
                inner.preparing = false;
                if let Err(e) = prepared {
                    self.record(id, inner, "oak", json!({ "type": "prepare_failed" }), false).await;
                    self.emit_status(id, inner);
                    return Err(e);
                }
            } else {
                self.spawn(live, inner).await?;
            }
        }
        Ok(())
    }

    /// Send a prompt to the conversation's running harness. One that comes
    /// while a turn runs steers that turn: the agent takes it up before it is
    /// done. `from_queue` is the queued message the prompt is, if it is one.
    async fn deliver(
        self: &Arc<Self>,
        id: &str,
        inner: &mut Inner,
        text: String,
        said: Option<String>,
        from_queue: Option<String>,
    ) -> Result<()> {
        let steer = inner.turn.is_some();
        if !steer {
            self.open_turn(id, inner, true).await;
        }
        // A harness that cannot ask for context gets the brain's news in front of the prompt.
        let inline = inner.brain_on && inner.proc.as_ref().is_some_and(|p| p.harness.inline_context());
        let moment = Moment::Prompt(text.clone());
        let note = match self.session(id) {
            Ok(session) if inline => self.brain_moment(&session, inner, &moment),
            _ => None,
        };
        let delivered = match &note {
            Some(note) => format!("{}\n\n{text}", note.delivered()),
            None => text.clone(),
        };
        let msgs = match inner.proc.as_mut() {
            Some(proc) if steer => proc.harness.steer(&delivered),
            Some(proc) => proc.harness.user_message(&delivered),
            None => bail!("session is not running"),
        };
        let mut sent = json!({ "type": "user", "text": text });
        if let Some(said) = said {
            sent["from"] = json!("oak");
            sent["said"] = json!(said);
        }
        if let Some(item) = from_queue {
            sent["queued"] = json!(item);
        }
        if steer {
            sent["steer"] = json!(true);
        }
        self.record(id, inner, "in", sent, true).await;
        // The first prompt that asks for something is what the conversation started from.
        let seq = inner.seq;
        self.update_session(id, |s| {
            if s.first_prompt.is_some() {
                return false;
            }
            s.first_prompt = FirstPrompt::of(&text, seq, now_ms());
            s.first_prompt.is_some()
        });
        if let Some(note) = &note {
            self.record(id, inner, "oak", note_event(&moment, note, None), true).await;
        }
        for msg in &msgs {
            self.write(inner, msg).await?;
        }
        self.name_from(id, &text, None);
        Ok(())
    }

    /// Let a real prompt name what has no name yet: the session, and this
    /// conversation as a tab. `given` is a title the model already wrote for
    /// the prompt; without one the prompt's own words do for now.
    fn name_from(self: &Arc<Self>, id: &str, prompt: &str, given: Option<String>) {
        let Some(subject) = prompt_subject(prompt) else { return };
        let (names_session, names_tab) = self.session(id).map(|s| (s.title_auto, s.tab_title.is_none())).unwrap_or_default();
        if !names_session && !names_tab {
            return;
        }
        let auto_title = self.store.lock().unwrap().data.settings.auto_title;
        // A title that came with the branch name is only used when the model may write titles.
        let given = given.filter(|_| auto_title);
        let provisional = given.is_none() && auto_title && wants_model_title(subject);
        let name = given.unwrap_or_else(|| title_from(subject));
        if names_session {
            self.update_group(id, |s| {
                s.title = name.clone();
                s.title_auto = false;
                true
            });
        }
        if names_tab {
            self.update_session(id, |s| {
                s.tab_title = Some(name.clone());
                true
            });
        }
        if provisional {
            self.title_later(id, prompt.to_string(), name);
        }
    }

    /// Ask the model for a better title without holding up the turn. The
    /// answer is dropped wherever the name changed in the meantime.
    fn title_later(self: &Arc<Self>, id: &str, prompt: String, provisional: String) {
        let Some((client, machine, scratch)) = self.asking(id) else { return };
        let hub = self.clone();
        let id = id.to_string();
        crate::util::spawn(async move {
            let Some(title) = namer::title(&client, &machine, &scratch, &prompt).await else { return };
            hub.update_group(&id, |s| {
                if s.title != provisional {
                    return false;
                }
                s.title = title.clone();
                true
            });
            hub.update_session(&id, |s| {
                if s.tab_title.as_deref() != Some(provisional.as_str()) {
                    return false;
                }
                s.tab_title = Some(title);
                true
            });
        });
    }

    /// Sum up one stretch of a conversation and log the summary, which the
    /// conversation itself never sees (experimental, see `summary`).
    pub async fn summarize(&self, id: &str, stretch: &str, turn: u32, digest: &str, messages: &[u64]) -> Result<()> {
        if !self.store.lock().unwrap().data.settings.summaries {
            bail!("summaries are turned off in Settings");
        }
        let (client, machine, scratch) = self.asking(id).ok_or_else(|| anyhow!("this session has no client to ask"))?;
        // The question takes seconds; the session goes on meanwhile.
        let parts = summary::summarize(&client, &machine, &scratch, digest, messages).await?;
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        let data = json!({ "type": "summary", "id": stretch, "turn": turn, "parts": parts });
        self.record(id, inner, "oak", data, true).await;
        Ok(())
    }

    /// Bring the checklist of one turn up to date and log it: the tasks the
    /// turn breaks into, ticked as the agent gets them done. Like a summary,
    /// the conversation never sees it. `stopped` says the turn is over, so
    /// this list is its last.
    pub async fn checklist(&self, id: &str, turn: u32, digest: &str, stopped: bool) -> Result<()> {
        if !self.store.lock().unwrap().data.settings.summaries {
            bail!("summaries are turned off in Settings");
        }
        let (client, machine, scratch) = self.asking(id).ok_or_else(|| anyhow!("this session has no client to ask"))?;
        let tasks = summary::checklist(&client, &machine, &scratch, digest, stopped).await?;
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        let data = json!({ "type": "checklist", "turn": turn, "tasks": tasks, "final": stopped });
        self.record(id, inner, "oak", data, true).await;
        Ok(())
    }

    /// The client that answers one-off questions for a session, the machine
    /// it is on, and a scratch directory for it there.
    fn asking(&self, id: &str) -> Option<(Client, Machine, PathBuf)> {
        let machine = self.session_machine(id).ok()?;
        let store = self.store.lock().unwrap();
        let session = store.session(id)?;
        let client = store.client(&session.client_id)?.clone();
        let scratch = match &machine {
            Machine::Local => {
                let scratch = store.dir.join("tmp");
                std::fs::create_dir_all(&scratch).ok()?;
                scratch
            }
            // A question asked there writes nothing, so the home directory does.
            Machine::Remote(_) => PathBuf::from(&store.host(store.project(&session.project_id)?.host_id.as_deref()?)?.home),
        };
        Some((client, machine, scratch))
    }

    /// Give a session that is waiting for one its worktree. The model names
    /// the branch and picks its base from the first prompt; Oak creates it.
    /// Returns the title the model suggested along the way. The caller holds
    /// `worktrees`.
    async fn prepare_worktree(&self, id: &str, inner: &mut Inner, prompt: &str) -> Result<Option<String>> {
        let (project, prefix) = {
            let store = self.store.lock().unwrap();
            let session = store.session(id).ok_or_else(|| anyhow!("session not found"))?;
            let project = store.project(&session.project_id).cloned().ok_or_else(|| anyhow!("project not found"))?;
            (project, store.data.settings.branch_prefix.clone())
        };
        let (client, machine, scratch) = self.asking(id).ok_or_else(|| anyhow!("this session's client no longer exists"))?;
        let repo = PathBuf::from(&project.path);
        if git::find_root(&machine, &repo).await?.is_none() {
            bail!("worktrees need a git repository");
        }
        let named = namer::branch(&client, &machine, &scratch, &repo, prompt, &prefix, &id[..4]).await;
        let (worktree, cwd) = self.add_worktree(&project, &named.branch, named.base.as_deref(), id).await?;
        let data = json!({
            "type": "worktree",
            "branch": worktree.branch,
            "base": worktree.base,
            "path": worktree.path,
            "by_model": named.by_model,
        });
        // Every tab of the session works there.
        self.update_group(id, |s| {
            s.cwd = cwd.clone();
            s.worktree = Some(worktree.clone());
            s.worktree_pending = false;
            true
        });
        self.record(id, inner, "oak", data, true).await;
        Ok(named.title)
    }

    /// Create a worktree for `project` on `branch` under Oak's data directory,
    /// or its counterpart on the project's host. Returns it with the directory
    /// the session should work in.
    async fn add_worktree(
        &self,
        project: &Project,
        branch: &str,
        base: Option<&str>,
        session_id: &str,
    ) -> Result<(Worktree, String)> {
        let machine = self.machine(&project.id)?;
        let work_dir = self.work_dir(&project.id)?;
        let project_path = PathBuf::from(&project.path);
        let root = git::find_root(&machine, &project_path)
            .await?
            .ok_or_else(|| anyhow!("worktrees need a git repository"))?;
        let root = PathBuf::from(root);
        let mut dir = work_dir
            .join("worktrees")
            .join(format!("{}-{}", slugify(&project.name), project.id))
            .join(slugify(branch));
        if machine.exists(&dir).await {
            dir.set_file_name(format!("{}-{}", slugify(branch), &session_id[..4]));
        }
        git::worktree_add(&machine, &root, &dir, branch, base).await?;
        // Keep the session in the same subdirectory the project points at.
        let sub = project_path.strip_prefix(&root).unwrap_or(Path::new(""));
        let target = if sub.as_os_str().is_empty() { dir.clone() } else { dir.join(sub) };
        let cwd = if machine.is_dir(&target).await { target } else { dir.clone() }.to_string_lossy().into_owned();
        let worktree = Worktree {
            path: dir.to_string_lossy().into_owned(),
            branch: branch.to_string(),
            base: base.map(str::to_string),
            managed: true,
        };
        Ok((worktree, cwd))
    }

    pub async fn interrupt(&self, id: &str) -> Result<()> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.interrupt_turn(id, inner).await
    }

    async fn interrupt_turn(&self, id: &str, inner: &mut Inner) -> Result<()> {
        let Some(msg) = inner.proc.as_mut().and_then(|proc| proc.harness.interrupt()) else {
            return Ok(());
        };
        self.write(inner, &msg).await?;
        // The queue waits for the user after a turn they stopped.
        if inner.turn.is_some() {
            inner.interrupted = true;
        }
        self.record(id, inner, "in", json!({ "type": "interrupt" }), true).await;
        Ok(())
    }

    /// Act on a conversation's queue (see `queue`).
    pub async fn queue(self: &Arc<Self>, id: &str, action: queue::Action) -> Result<()> {
        use queue::Action;
        if action.may_send() {
            self.check_held(id)?;
            self.reach(id).await?;
            // As for any prompt: a harness that outlived the last Oak is attached
            // to first, and an idle one that should not go on as it was started is replaced.
            self.retire_stale(id).await;
        }
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        let busy = inner.turn.is_some() || inner.preparing;
        match action {
            Action::Add { text } => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    bail!("there is nothing to queue");
                }
                if busy || !inner.queue.items.is_empty() {
                    let data = json!({ "type": "queue_add", "id": new_id(), "text": text });
                    self.record(id, inner, "in", data, true).await;
                } else {
                    // Nothing runs and nothing is ahead of it.
                    self.ready(&live, inner, &text).await?;
                    self.deliver(id, inner, text, None, None).await?;
                }
            }
            Action::Edit { item, text } => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    bail!("a queued message needs some text; remove it instead");
                }
                queued(inner, &item)?;
                self.record(id, inner, "in", json!({ "type": "queue_edit", "id": item, "text": text }), true).await;
            }
            Action::Remove { item } => {
                queued(inner, &item)?;
                self.record(id, inner, "in", json!({ "type": "queue_remove", "id": item }), true).await;
            }
            Action::Move { item, index } => {
                queued(inner, &item)?;
                self.record(id, inner, "in", json!({ "type": "queue_move", "id": item, "index": index }), true).await;
            }
            Action::Clear => {
                if !inner.queue.items.is_empty() {
                    self.record(id, inner, "in", json!({ "type": "queue_clear" }), true).await;
                }
            }
            Action::Steer { item } => {
                let next = queued(inner, &item)?;
                self.ready(&live, inner, &next.text).await?;
                self.deliver(id, inner, next.text, None, Some(next.id)).await?;
            }
            Action::Now { item } => {
                let next = queued(inner, &item)?;
                if busy {
                    // Sent once the turn has stopped, in place of the rest of it.
                    inner.skip_to = Some(next.id);
                    self.interrupt_turn(id, inner).await?;
                } else {
                    self.ready(&live, inner, &next.text).await?;
                    self.deliver(id, inner, next.text, None, Some(next.id)).await?;
                }
            }
            Action::Hold { held } => {
                if inner.queue.held != held && (!held || !inner.queue.items.is_empty()) {
                    self.record(id, inner, "in", json!({ "type": "queue_hold", "held": held }), true).await;
                }
                // Resumed with no turn to wait for, the next message goes now.
                if !held && !busy {
                    if let Some(next) = inner.queue.first().cloned() {
                        self.ready(&live, inner, &next.text).await?;
                        self.deliver(id, inner, next.text, None, Some(next.id)).await?;
                    }
                }
            }
        }
        self.emit_status(id, inner);
        Ok(())
    }

    /// What the queue does once a turn is over. The message the user asked
    /// to send in place of a stopped turn goes now. Otherwise the next one
    /// goes when the turn ended on its own; one that was stopped or failed
    /// pauses the queue.
    async fn after_turn(self: &Arc<Self>, id: &str, inner: &mut Inner, failed: bool) {
        let interrupted = std::mem::take(&mut inner.interrupted);
        let skip_to = inner.skip_to.take();
        // What is queued waits for the user, or for the next turn that ends.
        if inner.reading_ended {
            return;
        }
        let chosen = skip_to.and_then(|item| inner.queue.get(&item).cloned());
        let next = if chosen.is_some() {
            chosen
        } else if inner.queue.held || inner.queue.items.is_empty() {
            None
        } else if interrupted || failed {
            let why = if interrupted { "interrupted" } else { "failed" };
            self.record(id, inner, "oak", json!({ "type": "queue_hold", "held": true, "why": why }), true).await;
            None
        } else {
            inner.queue.first().cloned()
        };
        let Some(next) = next else { return };
        if let Err(e) = self.deliver(id, inner, next.text, None, Some(next.id)).await {
            let message = format!("The next queued message could not be sent: {e}");
            self.record(id, inner, "oak", json!({ "type": "error", "message": message }), true).await;
        }
    }

    pub async fn respond_permission(&self, id: &str, request_id: &str, decision: Value) -> Result<()> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        let request = inner
            .pending
            .remove(request_id)
            .ok_or_else(|| anyhow!("this request is no longer pending"))?;
        // A note on a denial is the user deciding something. The reminder goes
        // to the harness only: the log keeps the user's words as they were,
        // and the reminder as a line of its own.
        let mut delivered = decision.clone();
        let note = decision["message"].as_str().filter(|m| m.starts_with(DENIAL_NOTE));
        let nudge = match note {
            Some(note) if inner.brain_on && self.brain_enabled() && decision["behavior"] == "deny" => {
                let nudge = Note { text: NUDGE_DENIED.to_string(), refs: Vec::new() };
                delivered["message"] = json!(format!("{note}\n\n{}", nudge.delivered()));
                Some(nudge)
            }
            _ => None,
        };
        let msg = match inner.proc.as_mut() {
            Some(proc) => proc.harness.permission_response(&request, &delivered),
            None => bail!("session is not running"),
        };
        self.write(inner, &msg).await?;
        let data = json!({ "type": "permission", "request_id": request_id, "decision": decision });
        self.record(id, inner, "in", data, true).await;
        if let Some(nudge) = nudge {
            let data = json!({
                "type": "brain",
                "moment": "denied",
                "request_id": request_id,
                "text": nudge.text,
                "refs": nudge.refs,
            });
            self.record(id, inner, "oak", data, true).await;
        }
        self.emit_status(id, inner);
        Ok(())
    }

    pub async fn set_model(&self, id: &str, model: String) -> Result<()> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        // Switching model also switches to the effort preferred on it.
        let effort = self.preferred_effort(id, &model);
        let mut msgs = Vec::new();
        if let Some(proc) = inner.proc.as_mut() {
            msgs.extend(proc.harness.set_model(&model));
            if let Some(effort) = &effort {
                msgs.extend(proc.harness.set_effort(effort));
            }
            msgs.extend(proc.harness.refresh());
        }
        for msg in &msgs {
            self.write(inner, msg).await?;
        }
        self.update_session(id, |s| {
            s.model = Some(model);
            if effort.is_some() {
                s.effort = effort.clone();
                s.effort_applied = effort;
            }
            true
        });
        Ok(())
    }

    pub async fn set_effort(&self, id: &str, effort: String) -> Result<()> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        let mut msgs = Vec::new();
        if let Some(proc) = inner.proc.as_mut() {
            msgs.extend(proc.harness.set_effort(&effort));
            msgs.extend(proc.harness.refresh());
        }
        for msg in &msgs {
            self.write(inner, msg).await?;
        }
        self.update_session(id, |s| {
            s.effort = Some(effort.clone());
            s.effort_applied = Some(effort);
            true
        });
        Ok(())
    }

    /// The effort the user's settings ask for when this session runs `model`.
    fn preferred_effort(&self, id: &str, model: &str) -> Option<String> {
        let (client_id, defaults) = {
            let store = self.store.lock().unwrap();
            let client = store.client(&store.session(id)?.client_id)?;
            (client.id.clone(), store.data.settings.defaults_for(&client.kind))
        };
        let info = self.client_info.lock().unwrap();
        defaults.effort_for(Some(model), info.get(&client_id).map(|i| &i["models"]))
    }

    pub async fn set_permission_mode(&self, id: &str, mode: String) -> Result<()> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        let msg = inner.proc.as_mut().and_then(|p| p.harness.set_permission_mode(&mode));
        if let Some(msg) = msg {
            self.write(inner, &msg).await?;
        }
        self.update_session(id, |s| {
            s.permission_mode = Some(mode);
            true
        });
        Ok(())
    }

    /// Put the harness process to sleep. The conversation resumes on the next prompt.
    pub async fn stop(self: &Arc<Self>, id: &str) {
        let live = self.live(id);
        let (run, generation, attached) = {
            let mut inner = live.inner.lock().await;
            inner.stopping = true;
            let run = inner.run.as_ref().map(|k| k.run.clone());
            (run, inner.generation, inner.proc.is_some())
        };
        // One that outlived the last Oak and is not attached to yet.
        let run = run.or_else(|| self.read_checkpoint(id).and_then(|c| self.kept(id, &c).ok()).map(|k| k.run));
        let Some(run) = run else { return };
        let _ = run.signal("TERM").await;
        let hub = self.clone();
        crate::util::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            let still = {
                let inner = live.inner.lock().await;
                inner.generation == generation && (inner.proc.is_some() || !attached)
            };
            if still {
                let _ = run.signal("KILL").await;
            }
            // No attachment hears it end: say so here.
            if !attached {
                let mut guard = live.inner.lock().await;
                let inner = &mut *guard;
                if inner.generation != generation || inner.proc.is_some() {
                    return;
                }
                let Some(checkpoint) = hub.read_checkpoint(&live.id) else { return };
                if hub.ensure_loaded(&live.id, inner).await.is_err() {
                    return;
                }
                inner.run = hub.kept(&live.id, &checkpoint).ok();
                inner.turn = checkpoint.turn;
                hub.finish(&live.id, inner, None, String::new()).await;
            }
        });
    }

    /// Whether the conversation has a harness, attached to or not.
    fn has_run(&self, id: &str) -> bool {
        self.pids.lock().unwrap().contains_key(id) || self.checkpoint_path(id).exists()
    }

    /// Let go of every harness: each carries on under its keeper, and the
    /// next Oak attaches to it again. Called when the app or daemon exits.
    pub fn shutdown(&self) {
        self.detaching.store(true, Ordering::SeqCst);
        for (_, pid) in self.pids.lock().unwrap().drain() {
            signal_pid(pid, 15);
        }
    }

    /// The conversations that are working: in a turn, waiting on the user,
    /// getting their worktree, or with background tasks still running.
    pub fn working(&self) -> Vec<String> {
        let statuses = self.statuses.lock().unwrap();
        let mut ids: Vec<String> = statuses
            .values()
            .filter(|s| matches!(s.state.as_str(), "running" | "awaiting") || s.background > 0)
            .map(|s| s.session_id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// What to tell the user about the sessions `working` named.
    pub fn working_message(&self, ids: &[String]) -> String {
        let store = self.store.lock().unwrap();
        let mut titles: Vec<String> = ids
            .iter()
            .filter_map(|id| store.session(id))
            .map(|s| if s.title.trim().is_empty() { "a new session".to_string() } else { format!("\"{}\"", s.title.trim()) })
            .collect();
        titles.dedup();
        let more = titles.len().saturating_sub(3);
        titles.truncate(3);
        let mut list = titles.join(", ");
        if more > 0 {
            list.push_str(&format!(" and {more} more"));
        }
        format!("wait until every session is done working ({list} still {})", if ids.len() == 1 { "is" } else { "are" })
    }

    /// The conversations with a harness noted, attached to or not.
    fn kept_ids(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.data_dir.join(RUNS)) else { return Vec::new() };
        entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if path.extension().and_then(|x| x.to_str()) != Some("json") {
                    return None;
                }
                path.file_stem()?.to_str().map(str::to_string)
            })
            .collect()
    }

    /// Full event log plus live status, for (re)building a session view.
    pub async fn load(&self, id: &str) -> Result<Value> {
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        self.ensure_loaded(id, inner).await?;
        if let Some(log) = inner.log.as_mut() {
            let _ = log.flush().await;
        }
        let path = self.store.lock().unwrap().log_path(id);
        let log = tokio::fs::read_to_string(&path).await.unwrap_or_default();
        let info = match &inner.info {
            Some(info) => Some(info.clone()),
            None => {
                let client_id = self.session(id).map(|s| s.client_id).unwrap_or_default();
                self.client_info.lock().unwrap().get(&client_id).cloned()
            }
        };
        Ok(json!({
            "log": log,
            "status": self.status_of(id, inner),
            "info": info,
        }))
    }

    // ------------------------------------------------------------------ hosts

    /// The connection to a host, shared by everything that runs there.
    fn remote(&self, host_id: &str) -> Result<Arc<Remote>> {
        let destination = self
            .store
            .lock()
            .unwrap()
            .host(host_id)
            .map(|h| h.destination.clone())
            .ok_or_else(|| anyhow!("this host is no longer set up"))?;
        let mut remotes = self.remotes.lock().unwrap();
        if let Some(remote) = remotes.get(host_id).filter(|r| r.destination() == destination.trim()) {
            return Ok(remote.clone());
        }
        let remote = Arc::new(Remote::new(host_id, &destination, &self.data_dir));
        remotes.insert(host_id.to_string(), remote.clone());
        Ok(remote)
    }

    /// This machine, or the host `host_id` names.
    pub fn host_machine(&self, host_id: Option<&str>) -> Result<Machine> {
        match host_id {
            None => Ok(Machine::Local),
            Some(host) => Ok(Machine::Remote(self.remote(host)?)),
        }
    }

    /// The machine a project's sessions work on: this one, or the project's host.
    pub fn machine(&self, project_id: &str) -> Result<Machine> {
        let host = self.store.lock().unwrap().project(project_id).ok_or_else(|| anyhow!("project not found"))?.host_id.clone();
        match host {
            None => Ok(Machine::Local),
            Some(host) => Ok(Machine::Remote(self.remote(&host)?)),
        }
    }

    /// Connect to a session's host, if it is on one, before its conversation
    /// is locked: a host that is down then holds up nothing else, such as
    /// putting the session to sleep.
    async fn reach(&self, id: &str) -> Result<()> {
        if let Machine::Remote(remote) = self.session_machine(id)? {
            remote.connect().await?;
        }
        Ok(())
    }

    /// The machine a session works on, which is its project's.
    pub fn session_machine(&self, id: &str) -> Result<Machine> {
        let project = self.session(id)?.project_id;
        self.machine(&project)
    }

    /// The host a session works on, if it is not this machine.
    fn session_host(&self, id: &str) -> Option<Host> {
        let store = self.store.lock().unwrap();
        let project = store.project(&store.session(id)?.project_id)?;
        store.host(project.host_id.as_deref()?).cloned()
    }

    /// Where Oak keeps worktrees and snapshot indexes for a project's
    /// sessions: its data directory, or the same place on the project's host.
    fn work_dir(&self, project_id: &str) -> Result<PathBuf> {
        let store = self.store.lock().unwrap();
        let project = store.project(project_id).ok_or_else(|| anyhow!("project not found"))?;
        match &project.host_id {
            None => Ok(store.dir.clone()),
            Some(host) => {
                let host = store.host(host).ok_or_else(|| anyhow!("this host is no longer set up"))?;
                if host.home.is_empty() {
                    bail!("Oak does not know the home directory on {}", host.name);
                }
                Ok(remote::data_dir(&host.home))
            }
        }
    }

    /// Add a host, or change one, and find the harnesses installed there. A
    /// harness found that no client stands for yet becomes a client of the
    /// host. Fails, changing nothing, when the host cannot be reached.
    pub async fn save_host(&self, id: Option<&str>, name: &str, destination: &str) -> Result<Host> {
        let destination = destination.trim().to_string();
        let name = match name.trim() {
            "" => destination.clone(),
            name => name.to_string(),
        };
        if destination.is_empty() {
            bail!("say what ssh connects to, such as me@server or a name from ~/.ssh/config");
        }
        let existing = id.and_then(|id| self.store.lock().unwrap().host(id).cloned());
        let host_id = match &existing {
            Some(host) => host.id.clone(),
            None => {
                let base = slugify(&name);
                let taken = |id: &str| {
                    let store = self.store.lock().unwrap();
                    // What a host's daemon makes ids from is the host's id here, which
                    // must not read as another host's or as a client of this machine.
                    store.host(id).is_some()
                        || store.data.here.as_ref().is_some_and(|h| h.id == id)
                        || store.data.clients.iter().any(|c| c.id.starts_with(&format!("{id}-")))
                };
                // "local" names this machine in the interface.
                if base.is_empty() || base == "local" || taken(&base) { format!("host-{}", &new_id()[..6]) } else { base }
            }
        };
        // Probed before anything is saved, so a host that cannot be reached is not added.
        let remote = Arc::new(Remote::new(&host_id, &destination, &self.data_dir));
        let probe = remote.probe().await?;
        if probe.home.is_empty() {
            bail!("{destination} did not say where its home directory is");
        }
        let host = Host {
            id: host_id.clone(),
            name: name.clone(),
            destination: destination.clone(),
            home: probe.home.clone(),
            uid: probe.uid,
            created_at: existing.as_ref().map(|h| h.created_at).unwrap_or_else(now_ms),
            default_client_id: existing.as_ref().and_then(|h| h.default_client_id.clone()),
            daemon: existing.as_ref().is_some_and(|h| h.daemon),
            ceding: existing.as_ref().is_some_and(|h| h.ceding),
        };
        let host = {
            let mut store = self.store.lock().unwrap();
            // It may have been given its own daemon while it was being probed.
            let keeps_own = store.host(&host_id).is_some_and(|h| h.daemon);
            let ceding = store.host(&host_id).is_some_and(|h| h.ceding);
            let host = Host { daemon: keeps_own, ceding, ..host };
            let renamed = existing.as_ref().filter(|old| old.name != name).map(|old| format!(" on {}", old.name));
            for client in store.data.clients.iter_mut().filter(|c| c.host_id.as_deref() == Some(host_id.as_str())) {
                if let Some(base) = renamed.as_deref().and_then(|suffix| client.name.strip_suffix(suffix)) {
                    client.name = format!("{base} on {name}");
                }
            }
            // A host that keeps its own sessions keeps its clients and its Home too.
            if !keeps_own {
                for client in clients_from(Some(&host), probe.claude, &probe.configs, probe.codex) {
                    let known = store.data.clients.iter().any(|c| {
                        c.id == client.id || (c.host_id == client.host_id && c.kind == client.kind && c.env == client.env)
                    });
                    if !known {
                        store.data.clients.push(client);
                    }
                }
            }
            match store.data.hosts.iter_mut().find(|h| h.id == host_id) {
                // Its default client may have been picked while it was being probed.
                Some(known) => *known = Host { default_client_id: known.default_client_id.take(), ..host.clone() },
                None => store.data.hosts.push(host.clone()),
            }
            if !keeps_own {
                store.home_on(&host);
            }
            store.save()?;
            host
        };
        self.remotes.lock().unwrap().insert(host_id, remote);
        self.host_looks.lock().unwrap().clear();
        self.emit_state();
        Ok(host)
    }

    /// Remove a host and its clients. A host still holding projects stays.
    pub fn remove_host(&self, id: &str) -> Result<()> {
        {
            let mut store = self.store.lock().unwrap();
            let on_host = |p: &Project| p.host_id.as_deref() == Some(id);
            if store.data.projects.iter().any(|p| on_host(p) && !p.home) {
                bail!("this host still has projects: remove them first");
            }
            let home: Vec<String> = store.data.projects.iter().filter(|p| on_host(p)).map(|p| p.id.clone()).collect();
            if store.data.sessions.iter().any(|s| home.contains(&s.project_id)) {
                bail!("this host's Home still has sessions: delete them first");
            }
            // Its Home goes with it.
            store.data.projects.retain(|p| !on_host(p));
            let clients: Vec<String> =
                store.data.clients.iter().filter(|c| c.host_id.as_deref() == Some(id)).map(|c| c.id.clone()).collect();
            if store.data.sessions.iter().any(|s| clients.contains(&s.client_id)) {
                bail!("sessions still run on this host's clients");
            }
            store.data.clients.retain(|c| !clients.contains(&c.id));
            store.data.hosts.retain(|h| h.id != id);
            let default_ok = store.data.default_client_id.as_deref().is_some_and(|d| store.client(d).is_some());
            if !default_ok {
                store.data.default_client_id = store.data.clients.iter().find(|c| c.host_id.is_none()).map(|c| c.id.clone());
            }
            store.save()?;
        }
        self.remotes.lock().unwrap().remove(id);
        self.emit_state();
        Ok(())
    }

    /// What was last seen of a project on a host: whether the host answered,
    /// the directory is there, and which branch it is on. Answered at once
    /// from what was seen before, so the state never waits on the network;
    /// when that is older than `HOST_LOOK_MS` Oak looks again in the
    /// background, and sends the state anew if anything changed.
    pub fn host_look(self: &Arc<Self>, project: &Project) -> HostLook {
        let now = now_ms();
        let seen = self.host_looks.lock().unwrap().get(&project.id).cloned();
        if seen.as_ref().is_some_and(|look| now.saturating_sub(look.at) < HOST_LOOK_MS) {
            return seen.unwrap_or_default();
        }
        // Until the host answers, the project is taken to be as it was, or there.
        let mut pending = seen.clone().unwrap_or(HostLook { reachable: true, exists: true, ..Default::default() });
        pending.at = now;
        self.host_looks.lock().unwrap().insert(project.id.clone(), pending.clone());
        let hub = self.clone();
        let project = project.clone();
        let before = pending.clone();
        crate::util::spawn(async move {
            let pending = before;
            let Ok(Machine::Remote(remote)) = hub.machine(&project.id) else { return };
            let path = PathBuf::from(&project.path);
            let mut look = HostLook { at: now_ms(), ..Default::default() };
            if remote.connect().await.is_ok() {
                let machine = Machine::Remote(remote);
                // A connection that drops while looking says nothing of the
                // directory either: the project then stays as it was seen.
                let seen = match git::find_root(&machine, &path).await {
                    Ok(Some(_)) => Some((true, true)),
                    Ok(None) => machine.find_dir(&path).await.map(|exists| (exists, false)),
                    Err(_) => None,
                };
                match seen {
                    Some((exists, is_git)) => {
                        look.reachable = true;
                        look.exists = exists;
                        look.is_git = is_git;
                        look.branch = if is_git { git::current_branch(&machine, &path).await.or(pending.branch.clone()) } else { None };
                    }
                    None => look = HostLook { at: look.at, ..pending.clone() },
                }
            } else {
                // Unreachable says nothing of the directory.
                look.exists = true;
                look.is_git = pending.is_git;
                look.branch = pending.branch.clone();
            }
            let changed = HostLook { at: 0, ..look.clone() } != HostLook { at: 0, ..pending.clone() };
            hub.host_looks.lock().unwrap().insert(project.id.clone(), look);
            if changed {
                hub.emit_state();
            }
        });
        pending
    }

    // ----------------------------------------------------------- handing over

    /// The conversations of the projects on a host.
    fn host_conversations(&self, host: &str) -> Vec<String> {
        let store = self.store.lock().unwrap();
        let projects: Vec<&str> =
            store.data.projects.iter().filter(|p| p.host_id.as_deref() == Some(host)).map(|p| p.id.as_str()).collect();
        store.data.sessions.iter().filter(|s| projects.contains(&s.project_id.as_str())).map(|s| s.id.clone()).collect()
    }

    /// The host a conversation works on, while that host's sessions are being
    /// handed to its own daemon.
    fn held_host(&self, id: &str) -> Option<String> {
        let ceding = self.ceding.lock().unwrap();
        if ceding.is_empty() {
            return None;
        }
        let store = self.store.lock().unwrap();
        let host = store.project(&store.session(id)?.project_id)?.host_id.clone()?;
        ceding.contains(&host).then_some(host)
    }

    /// Fails while the conversation's host hands its sessions to its own daemon.
    fn check_held(&self, id: &str) -> Result<()> {
        if self.held_host(id).is_some() {
            bail!("this host's sessions are moving to its own daemon; try again in a moment");
        }
        Ok(())
    }

    /// Whether a call is about a host whose sessions are being handed to its
    /// own daemon: one of its sessions, projects or clients, or the host
    /// itself. What changes there now would not go along.
    pub fn held(&self, args: &Value) -> bool {
        let ceding = self.ceding.lock().unwrap().clone();
        if ceding.is_empty() {
            return false;
        }
        let store = self.store.lock().unwrap();
        let of_project = |id: &str| store.project(id).and_then(|p| p.host_id.clone());
        let mut hosts: Vec<Option<String>> = Vec::new();
        for key in ["id", "projectId"] {
            if let Some(id) = args[key].as_str() {
                hosts.push(store.session(id).and_then(|s| of_project(&s.project_id)));
                hosts.push(of_project(id));
                hosts.push(store.client(id).and_then(|c| c.host_id.clone()));
                hosts.push(store.host(id).map(|h| h.id.clone()));
            }
        }
        hosts.push(args["hostId"].as_str().map(str::to_string));
        hosts.push(args["req"]["project_id"].as_str().and_then(of_project));
        hosts.push(args["client"]["host_id"].as_str().map(str::to_string));
        hosts.into_iter().flatten().any(|host| ceding.contains(&host))
    }

    /// Let go of a conversation's harness without stopping it: note how far
    /// into what it said this daemon acted, and end the attachment. The
    /// harness carries on under its keeper, and whoever attaches next reads on
    /// from that note, as an Oak that was restarted does.
    async fn let_go(self: &Arc<Self>, id: &str) {
        let live = self.live(id);
        // A tool call it is waiting on is answered first: once this daemon has
        // read the call, nobody else will answer it.
        for _ in 0..100 {
            if live.inner.lock().await.answering == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let mut guard = live.inner.lock().await;
        let inner = &mut *guard;
        if inner.proc.is_none() {
            return;
        }
        if let Some(log) = inner.log.as_mut() {
            let _ = log.flush().await;
        }
        self.checkpoint(inner);
        // What this attachment still says is no longer acted on here: the next
        // one reads it again from the note. Its input closes with it, which
        // ends the attachment and leaves the harness be.
        inner.generation += 1;
        inner.answering = 0;
        inner.proc = None;
        inner.run = None;
        inner.pending.clear();
        inner.background = 0;
        inner.turn = None;
        self.pids.lock().unwrap().remove(id);
        self.emit_status(id, inner);
    }

    /// Get a host's sessions ready to be handed to a daemon of its own: this
    /// one lets go of their harnesses, which carry on, and attaches to none
    /// of them until `host_release` or `host_cede`. The host is marked in the
    /// state, so that the hold outlives this daemon.
    pub async fn host_hold(self: &Arc<Self>, host: &str) -> Result<()> {
        {
            let mut store = self.store.lock().unwrap();
            let known = store.data.hosts.iter_mut().find(|h| h.id == host).ok_or_else(|| anyhow!("this host is no longer set up"))?;
            if known.daemon {
                bail!("{} already keeps its own sessions", known.name);
            }
            if !known.ceding {
                known.ceding = true;
                store.save()?;
            }
        }
        self.ceding.lock().unwrap().insert(host.to_string());
        // A prompt that got past `check_held` just before has reached its harness by now.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        for id in self.host_conversations(host) {
            self.let_go(&id).await;
        }
        Ok(())
    }

    /// The hand-over did not happen: the host's sessions run from here
    /// again, and the harnesses that were let go of are attached to again.
    pub fn host_release(self: &Arc<Self>, host: &str) {
        {
            let mut store = self.store.lock().unwrap();
            let mut held = false;
            for known in store.data.hosts.iter_mut().filter(|h| h.id == host && h.ceding) {
                known.ceding = false;
                held = true;
            }
            if held {
                let _ = store.save();
            }
        }
        self.ceding.lock().unwrap().remove(host);
        for id in self.host_conversations(host).into_iter().filter(|id| self.has_run(id)) {
            let hub = self.clone();
            crate::util::spawn(async move {
                if hub.reattach_now(&id).await.is_err() {
                    hub.reattach_later(&id);
                }
            });
        }
        self.emit_state();
    }

    /// What this daemon keeps for a host, for that host's own daemon to take
    /// in (`handover.rs`): its part of the state, the files in the data
    /// directory that go with it (conversations, artifacts, brains, and the
    /// notes on harnesses that are running), which directory there each
    /// brain belongs to, and what the harnesses of its clients said of
    /// themselves.
    pub fn host_part(&self, host: &str) -> Result<Value> {
        let part = self.store.lock().unwrap().data.part_on(host).ok_or_else(|| anyhow!("this host is no longer set up"))?;
        let mut files: Vec<String> = Vec::new();
        let mut keep = |file: String, dir: bool| {
            let path = self.data_dir.join(&file);
            if (dir && path.is_dir()) || (!dir && path.is_file()) {
                files.push(file);
            }
        };
        for session in part.sessions.iter().filter(|s| joining::plain_name(&s.id)) {
            keep(format!("sessions/{}.jsonl", session.id), false);
            keep(format!("artifacts/{}", session.id), true);
            // How far this daemon got with a harness that is still running there.
            keep(format!("{RUNS}/{}.json", session.id), false);
        }
        // The brains of its projects, and of directories there that were projects once.
        let mut brains: Vec<String> = part.projects.iter().map(|p| p.id.clone()).collect();
        let mut brain_paths: BTreeMap<String, String> = BTreeMap::new();
        for (key, project) in self.brain_paths() {
            if let Some(path) = handover::brain_key_there(&key, host) {
                if !brains.contains(&project) {
                    brains.push(project.clone());
                }
                brain_paths.insert(path, project);
            }
        }
        for id in brains.iter().filter(|id| joining::plain_name(id)) {
            keep(format!("brain/{id}.jsonl"), false);
            keep(format!("brain/{id}.usage.jsonl"), false);
        }
        let ours = |id: &String| part.clients.iter().any(|c| &c.id == id);
        let client_info: HashMap<String, Value> =
            self.client_info.lock().unwrap().iter().filter(|&(id, _)| ours(id)).map(|(id, info)| (id.clone(), info.clone())).collect();
        let client_usage: HashMap<String, Usage> =
            self.client_usage.lock().unwrap().iter().filter(|&(id, _)| ours(id)).map(|(id, usage)| (id.clone(), usage.clone())).collect();
        Ok(json!({
            "state": part,
            "files": files,
            "brain_paths": brain_paths,
            "client_info": client_info,
            "client_usage": client_usage,
        }))
    }

    /// The host's own daemon has taken in what `host_part` listed: let go of
    /// it here. The host keeps its own sessions from now on (`Host::daemon`),
    /// and what this daemon had of them is set aside in `handed-over`, a copy
    /// nothing reads again.
    pub fn host_cede(&self, host: &str) -> Result<()> {
        let listed = self.host_part(host)?;
        let files: Vec<String> = serde_json::from_value(listed["files"].clone()).unwrap_or_default();
        let part: Data = serde_json::from_value(listed["state"].clone()).context("this host's part of the state cannot be read")?;
        let aside = self.data_dir.join(handover::ASIDE).join(format!("{}-{}", slugify(host), now_ms()));
        std::fs::create_dir_all(&aside).context("cannot set aside what was handed over")?;
        std::fs::write(aside.join("state.json"), serde_json::to_vec_pretty(&part)?).context("cannot set aside what was handed over")?;
        {
            let mut store = self.store.lock().unwrap();
            store.data.cede(host);
            store.save()?;
        }
        // From here on the sessions are the host's daemon's: what is left here is a copy.
        for session in &part.sessions {
            self.lives.lock().unwrap().remove(&session.id);
            self.statuses.lock().unwrap().remove(&session.id);
            self.pids.lock().unwrap().remove(&session.id);
            self.touched.lock().unwrap().remove(&session.id);
            let _ = std::fs::remove_file(self.checkpoint_path(&session.id));
        }
        for project in &part.projects {
            self.brains.lock().unwrap().remove(&project.id);
            self.host_looks.lock().unwrap().remove(&project.id);
        }
        for file in &files {
            let to = aside.join(file);
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::rename(self.data_dir.join(file), to);
        }
        let mut paths = self.brain_paths();
        let before = paths.len();
        paths.retain(|key, _| handover::brain_key_there(key, host).is_none());
        if paths.len() != before {
            if let Ok(bytes) = serde_json::to_vec_pretty(&paths) {
                let _ = std::fs::write(self.data_dir.join("brain").join("paths.json"), bytes);
            }
        }
        {
            let mut info = self.client_info.lock().unwrap();
            let mut usage = self.client_usage.lock().unwrap();
            for client in &part.clients {
                info.remove(&client.id);
                usage.remove(&client.id);
            }
            if let Ok(bytes) = serde_json::to_vec(&*info) {
                let _ = std::fs::write(self.data_dir.join("client-info.json"), bytes);
            }
            if let Ok(bytes) = serde_json::to_vec(&*usage) {
                let _ = std::fs::write(self.data_dir.join(USAGE_FILE), bytes);
            }
        }
        self.remotes.lock().unwrap().remove(host);
        self.ceding.lock().unwrap().remove(host);
        self.emit_state();
        Ok(())
    }

    // -------------------------------------------------------------- taking in

    /// Take in what a computer staged for this daemon in `.joining/<token>`
    /// of the data directory, which is what it kept for this daemon's host
    /// until now (`handover.rs`, `joining.rs`): its conversations and
    /// artifacts first, so that a session listed here always has its log,
    /// then its hosts, clients, projects and sessions, then its brains. A
    /// brain of a project that has one here is merged into it
    /// (`Brain::absorb`). Returns how much came.
    pub fn absorb(self: &Arc<Self>, token: &str) -> Result<Value> {
        if !token.chars().all(|c| c.is_ascii_alphanumeric()) || token.is_empty() {
            bail!("that is not what a computer staged for this daemon");
        }
        let staged = self.data_dir.join(joining::STAGING).join(token);
        let text = std::fs::read_to_string(staged.join("state.json")).context("what the computer hands over did not arrive")?;
        let other: Data = serde_json::from_str(&text).context("what the computer hands over cannot be read")?;

        let coming: Vec<String> = {
            let store = self.store.lock().unwrap();
            other.sessions.iter().map(|s| s.id.clone()).filter(|id| joining::plain_name(id) && store.session(id).is_none()).collect()
        };
        // Its harnesses that are running, which this daemon attaches to at the end.
        let running: Vec<String> = other
            .sessions
            .iter()
            .map(|s| s.id.clone())
            .filter(|id| joining::plain_name(id) && staged.join(RUNS).join(format!("{id}.json")).is_file())
            .collect();
        for id in &coming {
            joining::bring(&staged.join("artifacts").join(id), &self.data_dir.join("artifacts").join(id))?;
        }
        // A conversation that is here already, from a hand-over that got this
        // far before, may have gone on where it came from since.
        for id in other.sessions.iter().map(|s| &s.id).filter(|id| joining::plain_name(id)) {
            let log = format!("{id}.jsonl");
            if joining::bring_longer(&staged.join("sessions").join(&log), &self.data_dir.join("sessions").join(&log))? {
                // What was read of the one it replaces no longer stands.
                self.lives.lock().unwrap().remove(id);
                self.touched.lock().unwrap().remove(id);
            }
        }

        let done = {
            let mut store = self.store.lock().unwrap();
            let done = store.data.absorb(other);
            let hosts: Vec<Host> = store.data.hosts.iter().filter(|h| done.new_hosts.contains(&h.id)).cloned().collect();
            for host in &hosts {
                store.home_on(host);
            }
            store.save()?;
            done
        };

        // Brains, by the projects they are now. The lock is held from looking
        // for a brain here to having one, so that none is loaded in between.
        let brain_dir = self.data_dir.join("brain");
        let staged_brains = staged.join("brain");
        let mut brains_changed: Vec<String> = Vec::new();
        for (old, new) in done.projects.iter().filter(|(old, new)| joining::plain_name(old) && joining::plain_name(new)) {
            let from = staged_brains.join(format!("{old}.jsonl"));
            if !from.is_file() {
                continue;
            }
            let to = brain_dir.join(format!("{new}.jsonl"));
            let mut brains = self.brains.lock().unwrap();
            if to.exists() {
                let theirs = Brain::load(from);
                let ours = brains.entry(new.clone()).or_insert_with(|| Brain::load(to.clone()));
                if ours.absorb(&theirs)? > 0 {
                    brains_changed.push(new.clone());
                }
            } else {
                // No brain here: theirs is the project's brain from now on, as it is.
                brains.remove(new);
                joining::bring(&from, &to)?;
                joining::bring(&staged_brains.join(format!("{old}.usage.jsonl")), &brain_dir.join(format!("{new}.usage.jsonl")))?;
                brains_changed.push(new.clone());
            }
        }
        // Which directory each brain belongs to, also for the projects that
        // computer once had: one added again here finds its brain.
        let mut paths = self.brain_paths();
        let theirs: HashMap<String, String> = std::fs::read_to_string(staged_brains.join("paths.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        for (key, id) in theirs {
            let key = joining::brain_key_here(&key, &done.hosts);
            if done.projects.contains_key(&id) || paths.contains_key(&key) || !joining::plain_name(&id) {
                continue;
            }
            let known = self.store.lock().unwrap().project(&id).is_some();
            if !known && joining::bring(&staged_brains.join(format!("{id}.jsonl")), &brain_dir.join(format!("{id}.jsonl")))? {
                paths.insert(key, id);
            }
        }
        {
            let store = self.store.lock().unwrap();
            for id in done.projects.values() {
                if let Some(project) = store.project(id).filter(|_| brain_dir.join(format!("{id}.jsonl")).exists()) {
                    paths.insert(brain_key(project), id.clone());
                }
            }
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&paths) {
            let _ = std::fs::create_dir_all(&brain_dir);
            let _ = std::fs::write(brain_dir.join("paths.json"), bytes);
        }

        // What the harnesses of its clients said of themselves, for the clients new here.
        let read = |file: &str| std::fs::read_to_string(staged.join(file)).ok();
        if let Some(theirs) = read("client-info.json").and_then(|text| serde_json::from_str::<HashMap<String, Value>>(&text).ok()) {
            let mut known = self.client_info.lock().unwrap();
            for (old, new) in &done.clients {
                if let Some(info) = theirs.get(old) {
                    known.entry(new.clone()).or_insert_with(|| info.clone());
                }
            }
            if let Ok(bytes) = serde_json::to_vec(&*known) {
                let _ = std::fs::write(self.data_dir.join("client-info.json"), bytes);
            }
        }
        if let Some(theirs) = read(USAGE_FILE).and_then(|text| serde_json::from_str::<HashMap<String, Usage>>(&text).ok()) {
            let mut known = self.client_usage.lock().unwrap();
            for (old, new) in &done.clients {
                if let Some(usage) = theirs.get(old) {
                    known.entry(new.clone()).or_insert_with(|| usage.clone());
                }
            }
            if let Ok(bytes) = serde_json::to_vec(&*known) {
                let _ = std::fs::write(self.data_dir.join(USAGE_FILE), bytes);
            }
        }

        // The harnesses the computer let go of are this daemon's to look after
        // now: it attaches to each where the computer left off. One it has a
        // note of already is its own, from a hand-over that got this far before.
        for id in running {
            if self.has_run(&id) {
                continue;
            }
            // Each on its own: one that cannot be taken leaves the others attached to.
            if let Ok(true) = joining::bring(&staged.join(RUNS).join(format!("{id}.json")), &self.checkpoint_path(&id)) {
                let hub = self.clone();
                crate::util::spawn(async move {
                    if hub.reattach_now(&id).await.is_err() {
                        hub.reattach_later(&id);
                    }
                });
            }
        }
        let _ = std::fs::remove_dir_all(&staged);
        self.host_looks.lock().unwrap().clear();
        for id in &brains_changed {
            self.send_event("oak:brain", json!(id));
        }
        self.emit_state();
        Ok(json!({
            "sessions": done.sessions.len(),
            "projects": done.new_projects.len(),
            "hosts": done.new_hosts.len(),
            "brains": brains_changed.len(),
        }))
    }

    // ------------------------------------------------------ projects/sessions

    /// Add a directory as a project: on this machine, or on a host when
    /// `host_id` names one. A directory already added is returned as it is.
    pub async fn add_project(&self, path: &str, host_id: Option<&str>) -> Result<Project> {
        if let Some(host) = host_id.and_then(|id| self.store.lock().unwrap().host(id).cloned()).filter(|h| h.daemon) {
            bail!("{} keeps its own sessions: its projects are added through its daemon", host.name);
        }
        let machine = self.host_machine(host_id)?;
        let path = machine.canonical_dir(path).await?;
        let host_id = host_id.map(str::to_string);
        let mut store = self.store.lock().unwrap();
        if let Some(existing) = store.data.projects.iter().find(|p| p.path == path && p.host_id == host_id) {
            return Ok(existing.clone());
        }
        let name = Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let mut project = Project { id: String::new(), name, path, home: false, created_at: now_ms(), host_id, session_order: Vec::new() };
        // A directory that was a project before gets its old id back, and with it its brain.
        project.id = self
            .brain_paths()
            .remove(&brain_key(&project))
            .filter(|id| store.project(id).is_none())
            .unwrap_or_else(new_id);
        store.data.projects.push(project.clone());
        store.save()?;
        drop(store);
        self.emit_state();
        Ok(project)
    }

    pub async fn remove_project(self: &Arc<Self>, id: &str) -> Result<()> {
        let session_ids: Vec<String> = {
            let store = self.store.lock().unwrap();
            match store.project(id) {
                Some(p) if p.home => bail!("the Home project cannot be removed"),
                Some(_) => {}
                None => return Ok(()),
            }
            // Tabs go with their session.
            store.data.sessions.iter().filter(|s| s.project_id == id && s.tab_of.is_none()).map(|s| s.id.clone()).collect()
        };
        for sid in session_ids {
            self.delete_session(&sid, false).await?;
        }
        let mut store = self.store.lock().unwrap();
        store.data.projects.retain(|p| p.id != id);
        store.save()?;
        drop(store);
        self.emit_state();
        Ok(())
    }

    pub async fn create_session(&self, req: NewSession) -> Result<Session> {
        let (project, client, defaults) = {
            let store = self.store.lock().unwrap();
            let project = store.project(&req.project_id).cloned().ok_or_else(|| anyhow!("project not found"))?;
            // A session runs on its project's machine, so on a client installed there.
            let client = store.client_for(&project, req.client_id.as_deref()).cloned().ok_or_else(|| match &project.host_id {
                Some(_) => anyhow!("no client on this project's host: add one in Settings"),
                None => anyhow!("no client configured"),
            })?;
            let defaults = store.data.settings.defaults_for(&client.kind);
            (project, client, defaults)
        };
        let client_id = client.id.clone();
        let machine = self.machine(&project.id)?;
        let project_path = PathBuf::from(&project.path);
        if let Machine::Remote(remote) = &machine {
            remote.connect().await?;
        }
        machine.need_dir(&project_path, "project directory").await?;
        let id = new_id();
        let mut cwd = project.path.clone();
        let mut worktree = None;
        let mut worktree_pending = false;
        // A host that cannot be asked fails this: a connection that dropped
        // just now must not make the session work in the repository itself.
        let is_git = git::find_root(&machine, &project_path).await?.is_some();
        let place = req.place(is_git, project.home)?;
        match place {
            Place::Existing(path) => {
                let dir = PathBuf::from(path);
                if !machine.is_dir(&dir).await {
                    bail!("worktree no longer exists: {path}");
                }
                let branch = git::current_branch(&machine, &dir).await.unwrap_or_default();
                cwd = path.to_string();
                worktree = Some(Worktree { path: path.to_string(), branch, base: None, managed: false });
            }
            Place::Branch(branch, base) => {
                let (created, dir) = self.add_worktree(&project, branch, base, &id).await?;
                cwd = dir;
                worktree = Some(created);
            }
            // Named and created when the first prompt says what the work is.
            Place::Pending => worktree_pending = true,
            Place::Project | Place::Discovery => {}
        }
        let now = now_ms();
        let title = req.title.clone().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        // Anything the request leaves open starts from the user's defaults.
        let given = |value: &Option<String>| value.clone().filter(|v| !v.is_empty());
        let model = given(&req.model).or(defaults.model.clone());
        let effort = given(&req.effort).or_else(|| {
            let info = self.client_info.lock().unwrap();
            defaults.effort_for(model.as_deref(), info.get(&client_id).map(|i| &i["models"]))
        });
        let session = Session {
            id,
            project_id: project.id.clone(),
            client_id,
            title_auto: title.is_none(),
            title: title.unwrap_or_else(|| "New session".into()),
            cwd,
            worktree,
            worktree_pending,
            discovery: place == Place::Discovery,
            oneshot: req.oneshot,
            harness_session_id: None,
            model,
            permission_mode: given(&req.permission_mode).or(defaults.permission_mode.clone()),
            effort,
            effort_applied: None,
            created_at: now,
            updated_at: now,
            turn_count: 0,
            last_snapshot: None,
            archived_at: None,
            artifacts_scanned: true,
            tab_of: None,
            tab_title: None,
            tab_archived_at: None,
            first_prompt: None,
        };
        {
            let mut store = self.store.lock().unwrap();
            store.data.sessions.push(session.clone());
            store.save()?;
        }
        self.emit_state();
        Ok(session)
    }

    /// Open another conversation in a session: a tab that works where the
    /// session works, on the client given or else the session's own.
    pub fn create_tab(&self, session_id: &str, client_id: Option<String>) -> Result<Session> {
        let tab = {
            // Copied and added in one step, so a session that moves into its
            // worktree meanwhile takes the new tab along.
            let mut store = self.store.lock().unwrap();
            let root = store.group(session_id).first().cloned().cloned().ok_or_else(|| anyhow!("session not found"))?;
            let project = store.project(&root.project_id).ok_or_else(|| anyhow!("project not found"))?;
            // Every tab works where the session does, so on a client of that machine.
            let here = |id: &&str| store.client(id).is_some_and(|c| c.host_id == project.host_id);
            let wanted = client_id.as_deref().filter(here).unwrap_or(&root.client_id);
            let client = store.client_for(project, Some(wanted)).cloned().ok_or_else(|| anyhow!("no client configured"))?;
            let defaults = store.data.settings.defaults_for(&client.kind);
            let effort = {
                let info = self.client_info.lock().unwrap();
                defaults.effort_for(defaults.model.as_deref(), info.get(&client.id).map(|i| &i["models"]))
            };
            let now = now_ms();
            let tab = Session {
                id: new_id(),
                client_id: client.id,
                harness_session_id: None,
                model: defaults.model,
                permission_mode: defaults.permission_mode,
                effort,
                effort_applied: None,
                created_at: now,
                updated_at: now,
                turn_count: 0,
                last_snapshot: None,
                artifacts_scanned: true,
                tab_of: Some(root.id.clone()),
                tab_title: None,
                tab_archived_at: None,
                first_prompt: None,
                // The rest is the session's, and stays the same on all its tabs.
                ..root
            };
            store.data.sessions.push(tab.clone());
            store.save()?;
            tab
        };
        self.emit_state();
        Ok(tab)
    }

    /// Name a tab. The session keeps its own title.
    pub fn rename_tab(&self, id: &str, title: &str) {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        self.update_session(id, |s| {
            s.tab_title = Some(title);
            true
        });
    }

    /// Put one tab away, as archiving does a session: its harness process is
    /// put to sleep, and its log, artifacts and snapshots stay. It leaves the
    /// strip until it is unarchived or prompted. The session keeps at least
    /// one tab in use.
    pub async fn archive_tab(self: &Arc<Self>, id: &str) -> Result<()> {
        if self.session(id)?.tab_archived_at.is_some() {
            return Ok(());
        }
        if !self.store.lock().unwrap().can_leave(id) {
            bail!("this is the session's only open tab; archive the session instead");
        }
        if self.has_run(id) {
            self.stop(id).await;
        }
        self.update_session(id, |s| {
            s.tab_archived_at = Some(now_ms());
            true
        });
        Ok(())
    }

    /// Bring a tab that was put away back into its session's strip.
    pub fn unarchive_tab(&self, id: &str) -> Result<()> {
        self.session(id)?;
        self.update_session(id, |s| s.tab_archived_at.take().is_some());
        Ok(())
    }

    /// Delete one tab of a session: its conversation goes, with its log and
    /// artifacts. The session, its other tabs and its files stay. Returns the
    /// session's id, which changes when the tab deleted was its first.
    pub async fn delete_tab(self: &Arc<Self>, id: &str) -> Result<String> {
        let tab = self.session(id)?;
        // One that is already put away can always go; one in use only when another stays.
        if tab.tab_archived_at.is_none() && !self.store.lock().unwrap().can_leave(id) {
            bail!("this is the session's only open tab; delete the session instead");
        }
        self.forget(&tab).await;
        let root = {
            let mut store = self.store.lock().unwrap();
            let root = store.remove_session(id);
            store.save()?;
            root
        };
        self.emit_state();
        root.ok_or_else(|| anyhow!("session not found"))
    }

    pub fn save_settings(&self, mut settings: Settings) -> Result<Settings> {
        settings.normalize();
        {
            let mut store = self.store.lock().unwrap();
            store.data.settings = settings.clone();
            store.save()?;
        }
        self.emit_state();
        Ok(settings)
    }

    /// Keep the order the user dragged a project's sessions into in the sidebar.
    pub fn reorder_sessions(&self, project_id: &str, ids: &[String]) -> Result<()> {
        {
            let mut store = self.store.lock().unwrap();
            if !store.order_sessions(project_id, ids) {
                return Ok(());
            }
            store.save()?;
        }
        self.emit_state();
        Ok(())
    }

    pub fn rename_session(&self, id: &str, title: &str) {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        self.update_group(id, |s| {
            s.title = title.clone();
            s.title_auto = false;
            true
        });
    }

    /// Put a session away with all its tabs. Their harness processes are put
    /// to sleep; logs, artifacts and the worktree stay, and the next prompt in
    /// any tab brings the session back.
    pub async fn archive_session(self: &Arc<Self>, id: &str) -> Result<()> {
        self.session(id)?;
        for tab in self.group_ids(id) {
            if self.has_run(&tab) {
                self.stop(&tab).await;
            }
        }
        let now = now_ms();
        self.update_group(id, |s| {
            s.archived_at = Some(now);
            true
        });
        Ok(())
    }

    /// Take a session out of the archive. It counts as used now, so it is not
    /// archived again before it has had its days.
    pub fn unarchive_session(&self, id: &str) -> Result<()> {
        self.session(id)?;
        let now = now_ms();
        self.update_group(id, |s| {
            s.archived_at = None;
            s.updated_at = now;
            true
        });
        Ok(())
    }

    /// Archive every session that has gone too long without a turn. One with
    /// a tab that is working, waiting on the user or running background tasks
    /// is left alone.
    pub async fn archive_idle(self: &Arc<Self>) -> usize {
        let idle = self.store.lock().unwrap().idle_sessions(now_ms());
        let mut archived = 0;
        for id in idle {
            let tabs = self.group_ids(&id);
            let resting = {
                let statuses = self.statuses.lock().unwrap();
                tabs.iter().all(|tab| match statuses.get(tab) {
                    Some(status) => matches!(status.state.as_str(), "offline" | "idle") && status.background == 0,
                    None => true,
                })
            };
            if resting && self.archive_session(&id).await.is_ok() {
                archived += 1;
            }
        }
        archived
    }

    /// Check for idle sessions now and every hour from here on.
    pub fn watch_idle(self: &Arc<Self>) {
        let hub = self.clone();
        crate::util::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
            // After the machine slept, one check is enough.
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                hub.archive_idle().await;
            }
        });
    }

    /// The stored copy of one version of an artifact.
    pub fn artifact_file(&self, id: &str, file: &str) -> Result<PathBuf> {
        let dir = self.store.lock().unwrap().artifacts_path(id);
        let path = artifacts::stored(&dir, file).ok_or_else(|| anyhow!("not an artifact of this session"))?;
        if !path.is_file() {
            bail!("Oak no longer has this artifact");
        }
        Ok(path)
    }

    /// Stop a conversation and remove what Oak kept of it: its log, its
    /// artifacts and its snapshots. Its record and its files stay.
    async fn forget(&self, session: &Session) {
        let id = session.id.as_str();
        // Stop the process and make sure late events are ignored.
        let live = self.live(id);
        {
            let mut inner = live.inner.lock().await;
            inner.generation += 1;
            inner.stopping = true;
            // Its input closes, which ends the attachment; the harness is stopped below.
            inner.proc = None;
            let run = inner.run.take().map(|k| k.run);
            let run = run.or_else(|| self.read_checkpoint(id).and_then(|c| self.kept(id, &c).ok()).map(|k| k.run));
            let _ = std::fs::remove_file(self.checkpoint_path(id));
            if let Some(run) = run {
                crate::util::spawn(async move {
                    let _ = run.signal("TERM").await;
                    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                    let _ = run.signal("KILL").await;
                    run.remove().await;
                });
            }
            inner.pending.clear();
            inner.turn = None;
            inner.log = None;
        }
        self.pids.lock().unwrap().remove(id);
        self.lives.lock().unwrap().remove(id);
        self.statuses.lock().unwrap().remove(id);

        let (log, kept) = {
            let store = self.store.lock().unwrap();
            (store.log_path(id), store.artifacts_path(id))
        };
        let _ = tokio::fs::remove_file(log).await;
        let _ = tokio::fs::remove_dir_all(kept).await;
        // The snapshots live where the session worked.
        let Ok(machine) = self.machine(&session.project_id) else { return };
        if let Ok(work_dir) = self.work_dir(&session.project_id) {
            machine.remove_file(&work_dir.join("index").join(id)).await;
        }
        let cwd = PathBuf::from(&session.cwd);
        if machine.is_dir(&cwd).await {
            git::delete_ref(&machine, &cwd, &ref_name(id)).await;
        }
    }

    /// Delete a session with all its tabs. `id` may be any of them.
    pub async fn delete_session(self: &Arc<Self>, id: &str, remove_worktree: bool) -> Result<()> {
        let tabs: Vec<Session> = self.store.lock().unwrap().group(id).into_iter().cloned().collect();
        let Some(session) = tabs.first() else { return Ok(()) };
        for tab in &tabs {
            self.forget(tab).await;
        }
        let mut warning = None;
        if let Some(wt) = session.worktree.as_ref().filter(|w| w.managed && remove_worktree) {
            let wt_path = PathBuf::from(&wt.path);
            let machine = match self.machine(&session.project_id) {
                Ok(Machine::Remote(remote)) => remote.connect().await.map(|_| Machine::Remote(remote)),
                other => other,
            };
            match machine {
                Ok(machine) => {
                    if let Some(main) = git::main_worktree(&machine, &wt_path).await {
                        if let Err(e) = git::worktree_remove(&machine, &main, &wt_path, true).await {
                            warning = Some(e.to_string());
                        }
                    }
                }
                Err(e) => warning = Some(e.to_string()),
            }
        }
        {
            let mut store = self.store.lock().unwrap();
            store.data.sessions.retain(|s| !tabs.iter().any(|tab| tab.id == s.id));
            store.save()?;
        }
        self.emit_state();
        match warning {
            Some(w) => Err(anyhow!("session deleted, but the worktree could not be removed: {w}")),
            None => Ok(()),
        }
    }

    // ------------------------------------------------------------------ brain

    /// Start Oak's tool server. Sessions spawned before this run without the brain.
    pub fn serve_tools(self: &Arc<Self>) {
        *self.socket.lock().unwrap() = mcp::start(self, &self.data_dir);
    }

    /// Whether agents get the brain at all. Turned off in Settings, a harness
    /// starts without its digest, its tools and its hooks, and hears nothing
    /// from it during a turn. The brain itself stays as it is.
    fn brain_enabled(&self) -> bool {
        self.store.lock().unwrap().data.settings.brain
    }

    /// The tool server a session's harness gets the brain through, or None
    /// when it goes without the brain. On a host there is no `oak` to start:
    /// a harness that can (`in_band`) carries the tools over its own
    /// channel, and one that cannot goes without.
    fn brain_server(&self, session_id: &str, machine: &Machine, in_band: bool) -> Option<McpServer> {
        if !self.brain_enabled() {
            return None;
        }
        match machine {
            Machine::Local => self.tool_server(session_id),
            Machine::Remote(_) => in_band.then_some(McpServer::InBand),
        }
    }

    /// Before a prompt, put a harness to sleep that should not go on as it
    /// was started: one whose brain no longer matches the setting (started
    /// with the brain after it was turned off, or without it after it was
    /// turned on), or one started before its folder was trusted, which does
    /// not see that it is now. The prompt then starts a harness that resumes
    /// the conversation as it should run now. Only between turns: one at
    /// work keeps what it started with until it is done. One that is being
    /// put to sleep already, by the user or to start again, takes no prompt
    /// either: it is waited for, so the prompt goes to the harness that
    /// comes after it and not to one on its way out. True when one was put
    /// to sleep here.
    async fn retire_stale(self: &Arc<Self>, id: &str) -> bool {
        // One that outlived the last Oak is attached to first, to learn how it was started.
        if self.reattach_now(id).await.is_err() {
            return false;
        }
        let live = self.live(id);
        let (ending, run) = {
            let inner = live.inner.lock().await;
            let Some(proc) = inner.proc.as_ref() else { return false };
            if !inner.stopping {
                if inner.turn.is_some() || !inner.pending.is_empty() || inner.background > 0 {
                    return false;
                }
                let Ok(machine) = self.session_machine(id) else { return false };
                let brain_as_set = inner.brain_on == self.brain_server(id, &machine, proc.harness.tools_in_band()).is_some();
                if brain_as_set && !inner.restart {
                    return false;
                }
            }
            (inner.stopping, inner.run.as_ref().map(|kept| kept.run.clone()))
        };
        if !ending {
            self.stop(id).await;
        }
        // `stop` kills what is still there after 4 s, and its end takes a moment to be heard.
        for _ in 0..100 {
            if live.inner.lock().await.proc.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // The next harness starts in the same directory, so clear it away now
        // rather than leave it to the removal that ending started. Under the
        // conversation's lock, and not once that harness is there: a prompt
        // that came meanwhile may have started it.
        if let Some(run) = run {
            let inner = live.inner.lock().await;
            if inner.proc.is_none() {
                run.remove().await;
            }
        }
        !ending
    }

    /// Start a conversation's harness again if it is idle and should not go
    /// on as it was started, so that it is ready as it should run now. One at
    /// work is left alone: `retire_stale` takes it before its next prompt.
    async fn restart_idle(self: &Arc<Self>, id: &str) {
        if !self.retire_stale(id).await {
            return;
        }
        let Err(e) = self.start(id).await else { return };
        let live = self.live(id);
        let mut guard = live.inner.lock().await;
        let message = format!("The agent could not be started again: {e}");
        self.record(id, &mut guard, "oak", json!({ "type": "error", "message": message }), true).await;
    }

    /// `restart_idle`, off the loop that reads the harness.
    fn restart_later(self: &Arc<Self>, id: &str) {
        let (hub, id) = (self.clone(), id.to_string());
        crate::util::spawn(async move { hub.restart_idle(&id).await });
    }

    // ------------------------------------------------------------------ trust

    /// Take the user's answer to whether they trust the folder a conversation
    /// works in, which its harness held part of the setup back for. A yes is
    /// handed to the harness to record (`harness::trust`), which makes it
    /// hold for every session of that client there; the harnesses that
    /// started without it start again once idle.
    pub async fn answer_trust(self: &Arc<Self>, id: &str, trusted: bool) -> Result<()> {
        self.check_held(id)?;
        let live = self.live(id);
        let (client, cwd, directory) = {
            let mut guard = live.inner.lock().await;
            let inner = &mut *guard;
            self.ensure_loaded(id, inner).await?;
            if inner.trust.standing != Standing::Asked {
                bail!("nothing asks about trusting this folder any more");
            }
            let session = self.session(id)?;
            let client = self.store.lock().unwrap().client(&session.client_id).cloned();
            let client = client.ok_or_else(|| anyhow!("client \"{}\" no longer exists", session.client_id))?;
            let directory = inner.trust.directory.clone().unwrap_or_else(|| session.cwd.clone());
            let answer = json!({ "type": "trust_answer", "trusted": trusted, "directory": directory });
            self.record(id, inner, "in", answer, true).await;
            if !trusted {
                return Ok(());
            }
            (client, PathBuf::from(&session.cwd), directory)
        };
        // Not under the conversation's lock: the harness takes a moment to start.
        let refused = match self.have_trusted(id, &client, &cwd, &directory).await {
            Ok(true) => None,
            Ok(false) => Some(format!("{} keeps no record of trust for this folder.", client.name)),
            Err(e) => Some(format!("{e:#}")),
        };
        let Some(refused) = refused else {
            // It holds for every conversation of the client that was told the same.
            for other in self.loaded_of(&client.id) {
                self.trust_recorded(&other, &directory).await;
            }
            return Ok(());
        };
        let mut guard = live.inner.lock().await;
        let failed = json!({ "type": "trust_recorded", "directory": directory, "recorded": false, "error": refused });
        self.record(id, &mut guard, "oak", failed, true).await;
        Ok(())
    }

    /// Have a conversation's client record `directory` as trusted, on the
    /// machine the conversation works on.
    async fn have_trusted(&self, id: &str, client: &Client, cwd: &Path, directory: &str) -> Result<bool> {
        self.reach(id).await?;
        let machine = self.session_machine(id)?;
        harness::trust(client, &machine, cwd, directory).await
    }

    /// The loaded conversations that run on a client.
    fn loaded_of(&self, client_id: &str) -> Vec<String> {
        let ids: Vec<String> = self.lives.lock().unwrap().keys().cloned().collect();
        let store = self.store.lock().unwrap();
        ids.into_iter().filter(|id| store.session(id).is_some_and(|s| s.client_id == client_id)).collect()
    }

    /// The harness has `directory` on record as trusted: settle the question
    /// in a conversation that asks about it, and start its harness again,
    /// now if it is idle, else when its turn ends.
    async fn trust_recorded(self: &Arc<Self>, id: &str, directory: &str) {
        let live = self.live(id);
        let idle = {
            let mut guard = live.inner.lock().await;
            let inner = &mut *guard;
            if inner.trust.standing != Standing::Asked || inner.trust.directory.as_deref() != Some(directory) {
                return;
            }
            let running = inner.proc.is_some();
            let idle = running && !inner.stopping && inner.turn.is_none() && inner.pending.is_empty() && inner.background == 0;
            // Said with it, so the conversation reads when it takes effect.
            let restart = match (running, idle) {
                (false, _) => Value::Null,
                (true, true) => json!("now"),
                (true, false) => json!("later"),
            };
            let recorded = json!({ "type": "trust_recorded", "directory": directory, "recorded": true, "restart": restart });
            self.record(id, inner, "oak", recorded, true).await;
            inner.restart = running;
            self.checkpoint(inner);
            idle
        };
        if idle {
            self.restart_idle(id).await;
        }
    }

    // ------------------------------------------------------------ MCP servers

    /// How a conversation's MCP servers stand, after doing `action` to one of
    /// them. A harness that sleeps is started for it. What `action` came to,
    /// when it failed, is in `error`: the servers are worth showing either way.
    pub async fn mcp(self: &Arc<Self>, id: &str, action: McpAction) -> Result<Value> {
        self.check_held(id)?;
        self.reach(id).await?;
        let error = match action {
            McpAction::List => None,
            _ => self.ask_harness(id, &action, MCP_CHANGE_WAIT).await.err().map(|e| e.to_string()),
        };
        let answer = self.ask_harness(id, &McpAction::List, MCP_LIST_WAIT).await?;
        let live = self.live(id);
        let inner = live.inner.lock().await;
        let servers = inner.proc.as_ref().map(|p| p.harness.mcp_servers(&answer)).unwrap_or_default();
        Ok(json!({ "servers": servers, "error": error }))
    }

    /// Put a request about its MCP servers to a conversation's harness and
    /// wait for the answer.
    async fn ask_harness(self: &Arc<Self>, id: &str, action: &McpAction, wait: std::time::Duration) -> Result<Value> {
        let live = self.live(id);
        let (request, answer) = {
            let mut guard = live.inner.lock().await;
            let inner = &mut *guard;
            self.ensure_loaded(id, inner).await?;
            if inner.proc.is_none() {
                if self.session(id)?.worktree_pending {
                    bail!("this session starts with its first message");
                }
                self.spawn(&live, inner).await?;
            }
            let asked = inner.proc.as_mut().and_then(|p| p.harness.mcp(action));
            let Some((request, msg)) = asked else { bail!("this harness does not say how its MCP servers stand") };
            let (tell, answer) = oneshot::channel();
            inner.answers.insert(request.clone(), tell);
            if let Err(e) = self.write(inner, &msg).await {
                inner.answers.remove(&request);
                return Err(e);
            }
            (request, answer)
        };
        match tokio::time::timeout(wait, answer).await {
            Ok(Ok(Ok(body))) => Ok(body),
            Ok(Ok(Err(said))) => bail!("{said}"),
            Ok(Err(_)) => bail!("the harness stopped before it answered"),
            Err(_) => {
                live.inner.lock().await.answers.remove(&request);
                bail!("the harness took too long to answer")
            }
        }
    }

    /// How a harness starts the stdio half of the tool server for a session.
    fn tool_server(&self, session_id: &str) -> Option<McpServer> {
        let socket = self.socket.lock().unwrap().clone()?;
        let exe = self.exe.as_ref()?;
        Some(McpServer::Process {
            command: exe.to_string_lossy().into_owned(),
            args: vec![
                "mcp".into(),
                "--socket".into(),
                socket.to_string_lossy().into_owned(),
                "--session".into(),
                session_id.to_string(),
            ],
        })
    }

    fn with_brain<T>(&self, project_id: &str, f: impl FnOnce(&mut Brain) -> T) -> T {
        let mut brains = self.brains.lock().unwrap();
        let brain = brains.entry(project_id.to_string()).or_insert_with(|| {
            Brain::load(self.data_dir.join("brain").join(format!("{project_id}.jsonl")))
        });
        f(brain)
    }

    /// Which project id owns the brain for a directory. Lets a project that is
    /// removed and added again find its brain.
    fn brain_paths(&self) -> HashMap<String, String> {
        std::fs::read_to_string(self.data_dir.join("brain").join("paths.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn brain_changed(&self, project_id: &str) {
        let path = self.store.lock().unwrap().project(project_id).map(brain_key);
        if let Some(path) = path {
            let mut paths = self.brain_paths();
            if paths.get(&path).map(String::as_str) != Some(project_id) {
                paths.insert(path, project_id.to_string());
                if let Ok(bytes) = serde_json::to_vec_pretty(&paths) {
                    let _ = std::fs::write(self.data_dir.join("brain").join("paths.json"), bytes);
                }
            }
        }
        self.send_event("oak:brain", json!(project_id));
        self.emit_state();
    }

    /// Entries the user has to act on, per project.
    pub fn brain_pending(&self) -> HashMap<String, usize> {
        let ids: Vec<String> = self.store.lock().unwrap().data.projects.iter().map(|p| p.id.clone()).collect();
        ids.into_iter()
            .map(|id| {
                let pending = self.with_brain(&id, |b| b.attention());
                (id, pending)
            })
            .filter(|(_, pending)| *pending > 0)
            .collect()
    }

    pub fn brain_view(&self, project_id: &str) -> Value {
        self.with_brain(project_id, |b| {
            json!({ "entries": b.entries, "subjects": b.subjects, "classes": b.classes(), "settings": b.settings })
        })
    }

    pub fn brain_verdict(&self, project_id: &str, id: &str, approve: bool, note: Option<&str>) -> Result<()> {
        self.with_brain(project_id, |b| b.verdict(id, approve, note))?;
        self.brain_changed(project_id);
        Ok(())
    }

    pub fn brain_amend(&self, project_id: &str, id: &str, patch: &Value) -> Result<()> {
        self.with_brain(project_id, |b| b.amend(id, patch))?;
        self.brain_changed(project_id);
        Ok(())
    }

    pub fn brain_retract(&self, project_id: &str, id: &str, reason: Option<&str>) -> Result<()> {
        self.with_brain(project_id, |b| b.retract(id, reason))?;
        self.brain_changed(project_id);
        Ok(())
    }

    /// A path as entries hold it: relative to the project. Agents often pass
    /// absolute paths, from the project directory or from a worktree.
    fn relative(&self, session: &Session, path: &str) -> String {
        let mut roots = vec![session.cwd.clone()];
        roots.extend(session.worktree.as_ref().map(|w| w.path.clone()));
        roots.extend(self.store.lock().unwrap().project(&session.project_id).map(|p| p.path.clone()));
        let path = path.trim();
        for root in &roots {
            if path == root {
                return String::new();
            }
            if let Some(rest) = path.strip_prefix(&format!("{}/", root.trim_end_matches('/'))) {
                return rest.to_string();
            }
        }
        path.to_string()
    }

    /// What the brain has to say to a session at this moment, if anything.
    fn brain_moment(&self, session: &Session, inner: &mut Inner, moment: &Moment) -> Option<Note> {
        // A harness started with the brain may still be at work after it was turned off.
        if !inner.brain_on || !self.brain_enabled() {
            return None;
        }
        let nudge = |text: &str| Note { text: text.to_string(), refs: Vec::new() };
        Some(match moment {
            Moment::Prompt(prompt) => self.prompt_note(session, inner, prompt)?,
            Moment::File(path) => {
                let path = self.relative(session, path);
                let shown = &inner.brain_shown;
                let (text, refs) = self.with_brain(&session.project_id, |b| b.at_file(&path, &|key| shown.contains(key)))?;
                inner.brain_shown.extend(refs.iter().cloned());
                Note { text, refs }
            }
            Moment::Answered(tool) if tool == "ExitPlanMode" => nudge(NUDGE_PLAN),
            Moment::Answered(_) => nudge(NUDGE_ANSWERED),
        })
    }

    /// News for a session as its next prompt arrives: what changed in the
    /// brain since it last heard, entries whose files its last turn changed,
    /// and what the brain holds on things the prompt names.
    fn prompt_note(&self, session: &Session, inner: &mut Inner, prompt: &str) -> Option<Note> {
        // A slash command is not a turn of work. The news waits for the next prompt.
        if prompt.trim_start().starts_with('/') {
            return None;
        }
        let seen = inner.brain_seen;
        let shown = inner.brain_shown.clone();
        let paths: Vec<String> = prompt
            .split(|c: char| c.is_whitespace() || "`'\"()[]<>,".contains(c))
            .filter(|token| token.contains('/') && !token.contains("://"))
            .map(|token| self.relative(session, token.trim_end_matches(['.', ':', ';', '?', '!'])))
            .take(3)
            .collect();
        let told = inner.brain_cite;
        let (sections, keys, seq, cite) = self.with_brain(&session.project_id, |b| {
            let mut sections = Vec::new();
            let mut keys: Vec<String> = Vec::new();

            // The rule came with the system prompt; a change reaches a running process here.
            let cite = b.citing();
            if cite != told {
                sections.push(format!("The user changed where you may cite the project brain. From now on: {cite}"));
            }

            let changes = b.changes_since(seen, &session.id);
            if !changes.is_empty() {
                let mut lines: Vec<String> = changes.iter().take(12).map(|line| format!("- {line}")).collect();
                if changes.len() > 12 {
                    lines.push(format!("({} more: brain_search finds them.)", changes.len() - 12));
                }
                sections.push(format!("Changes in the project brain since your last turn:\n{}", lines.join("\n")));
            }

            // Entries the agent was shown before it edited need no second look.
            let touched: Vec<&brain::Entry> =
                b.touched_before(&session.id, session.turn_count).into_iter().filter(|e| !shown.contains(&e.id)).collect();
            if !touched.is_empty() {
                let lines: Vec<String> = touched
                    .iter()
                    .map(|e| {
                        let files = e.touched.as_ref().map(|t| t.files.join(", ")).unwrap_or_default();
                        format!("- {} (changed: {files})", e.line())
                    })
                    .collect();
                sections.push(format!(
                    "Your last turn changed files that these entries govern:\n{}\nIf your changes mean an entry no longer holds, record its replacement with supersedes now, without asking first: a replacement for a [user] entry waits for their review. If it still holds, carry on.",
                    lines.join("\n")
                ));
                keys.extend(touched.iter().map(|e| e.id.clone()));
            }

            let mut named = Vec::new();
            let (entries, subjects) = b.mentioned(prompt);
            for entry in entries.iter().filter(|e| !shown.contains(&e.id)).take(3) {
                named.extend(b.describe(&entry.id));
                keys.push(entry.id.clone());
            }
            for subject in subjects.iter().take(3) {
                let key = format!("subject:{}", subject.name);
                let count = b.entries.iter().filter(|e| e.active() && e.subjects.contains(&subject.name)).count();
                if count > 0 && !shown.contains(&key) {
                    named.push(format!(
                        "{}: {} The brain holds {} about it; read them with brain_subject.",
                        subject.name,
                        subject.description,
                        brain::entries_counted(count)
                    ));
                    keys.push(key);
                }
            }
            for path in &paths {
                let have = keys.clone();
                if let Some((text, more)) = b.at_file(path, &|key| shown.contains(key) || have.iter().any(|k| k == key)) {
                    named.push(text);
                    keys.extend(more);
                }
            }
            if !named.is_empty() {
                sections.push(format!("What the brain holds on what the prompt names:\n{}", named.join("\n\n")));
            }
            (sections, keys, b.seq(), cite)
        });
        inner.brain_seen = seq;
        inner.brain_cite = cite;
        inner.brain_shown.extend(keys.iter().cloned());
        (!sections.is_empty()).then(|| Note { text: sections.join("\n\n"), refs: keys })
    }

    /// After a turn: clear the flags its session had this turn to react to,
    /// flag the entries whose files it changed, and check which scopes still
    /// match a file. `tree` is the working directory and its snapshot.
    async fn brain_after_turn(&self, id: &str, turn: u32, changed: &[git::FileStat], tree: Option<(Machine, PathBuf, String)>) {
        let Ok(session) = self.session(id) else { return };
        let project = session.project_id.clone();
        // Git reports paths from the repository root; entries hold them from the project directory.
        let mut prefix = String::new();
        if let Some((machine, cwd, _)) = &tree {
            if let Some(root) = git::repo_root(machine, cwd).await {
                prefix = cwd.strip_prefix(&root).map(|p| p.to_string_lossy().trim_matches('/').to_string()).unwrap_or_default();
            }
        }
        let local = |path: &str| -> Option<String> {
            if prefix.is_empty() {
                Some(path.to_string())
            } else {
                path.strip_prefix(&format!("{prefix}/")).map(str::to_string)
            }
        };
        let paths: Vec<String> = changed
            .iter()
            .flat_map(|f| std::iter::once(f.path.as_str()).chain(f.old_path.as_deref()))
            .filter_map(local)
            .collect();
        let scoped = self.with_brain(&project, |b| b.entries.iter().any(|e| e.status == "accepted" && !e.scope.is_empty()));
        let files: Option<Vec<String>> = match &tree {
            Some((machine, cwd, sha)) if scoped => {
                git::tree_files(machine, cwd, sha).await.map(|all| all.iter().filter_map(|f| local(f)).collect())
            }
            _ => None,
        };
        let dirty = self.with_brain(&project, |b| {
            let stale: Vec<String> = b.touched_before(id, turn).iter().map(|e| e.id.clone()).collect();
            let hits = b.governed(&paths, id, turn);
            let mut dirty = !stale.is_empty() || !hits.is_empty();
            let _ = b.untouch(&stale);
            let _ = b.touch(id, turn, &hits);
            if let Some(files) = &files {
                dirty |= b.check_orphans(files).unwrap_or(false);
            }
            dirty
        });
        if dirty {
            self.brain_changed(&project);
        }
    }

    /// The session to send an entry back to: the one that proposed it, which
    /// still has the context, or a new one named `title` when that is gone.
    /// Returns its id and how a prompt there should refer to the entry.
    async fn session_to_ask(self: &Arc<Self>, project_id: &str, entry: &brain::Entry, title: String) -> Result<(String, &'static str)> {
        let (origin, client) = {
            let store = self.store.lock().unwrap();
            let origin = store.session(&entry.provenance.session_id).filter(|s| s.project_id == project_id).map(|s| s.id.clone());
            (origin, store.client(&entry.provenance.client_id).map(|c| c.id.clone()))
        };
        if let Some(session_id) = origin {
            return Ok((session_id, ", which you proposed,"));
        }
        let session = self
            .create_session(NewSession {
                project_id: project_id.to_string(),
                client_id: client,
                title: Some(title),
                worktree: None,
                existing_worktree: None,
                discovery: false,
                oneshot: false,
                model: None,
                permission_mode: None,
                effort: None,
            })
            .await?;
        Ok((session.id, ", which an earlier session proposed,"))
    }

    /// Take an entry up with the agent that proposed it: the user does not
    /// accept it as it stands, and their note says what they want instead or
    /// what they want to know. The note is the user's own words, so the agent
    /// can record what replaces the entry on them. Returns the session asked.
    pub async fn brain_take_up(self: &Arc<Self>, project_id: &str, id: &str, note: &str) -> Result<String> {
        let note = note.trim();
        if note.is_empty() {
            bail!("say what you want instead, or what you want to know");
        }
        // The agent settles it by recording what replaces the entry.
        if !self.brain_enabled() {
            bail!("the project brain is turned off in Settings, so no agent can record what replaces this entry");
        }
        let found = self.with_brain(project_id, |b| {
            b.open_to_take_up(id)?;
            let entry = b.entry(id).cloned().ok_or_else(|| anyhow!("no entry {id}"))?;
            let described = b.describe(id).unwrap_or_default();
            Ok::<_, anyhow::Error>((entry, described))
        });
        let (entry, described) = found?;
        let (session_id, whose) = self.session_to_ask(project_id, &entry, format!("Take up {}", entry.id)).await?;
        self.send_as(&session_id, take_up_prompt(&entry.id, whose, note, &described), Some(note.to_string())).await?;
        self.with_brain(project_id, |b| b.take_up(&entry.id, &session_id, note))?;
        self.brain_changed(project_id);
        Ok(session_id)
    }

    /// Ask the agent that proposed an entry to reword it, with the user's
    /// note. Goes into the proposing session, which still has the context; a
    /// new session does it when that one is gone. Returns the session asked.
    pub async fn brain_request_revision(self: &Arc<Self>, project_id: &str, id: &str, note: &str) -> Result<String> {
        let note = note.trim();
        if note.is_empty() {
            bail!("say what should change");
        }
        let found = self.with_brain(project_id, |b| {
            let entry = b.entry(id)?;
            Some((entry.clone(), b.describe(id)?))
        });
        let (entry, described) = found.ok_or_else(|| anyhow!("no entry {id}"))?;
        if entry.status != "pending" {
            bail!("{} is {}; only entries that wait for review are revised", entry.id, entry.status);
        }
        let (session_id, whose) = self.session_to_ask(project_id, &entry, format!("Revise {}", entry.id)).await?;
        let prompt = format!(
            "I am reviewing brain entry {id}{whose} and want it reworded.\n\nMy note: {note}\n\nThe entry as it stands:\n{described}\n\nRewrite it with brain_revise, keeping the same ID. If my note shows the entry is wrong, retract it with brain_retract instead and tell me why.",
            id = entry.id
        );
        self.send_as(&session_id, prompt, Some(note.to_string())).await?;
        self.with_brain(project_id, |b| b.request_revision(&entry.id, &session_id, note))?;
        self.brain_changed(project_id);
        Ok(session_id)
    }

    /// Turn automatic acceptance of a class of proposal on or off.
    pub fn brain_policy(&self, project_id: &str, class: &str, auto: bool) -> Result<()> {
        self.with_brain(project_id, |b| b.set_policy(class, auto))?;
        self.brain_changed(project_id);
        Ok(())
    }

    pub fn brain_settings(&self, project_id: &str, settings: &brain::Settings) -> Result<()> {
        self.with_brain(project_id, |b| b.set_settings(settings))?;
        self.brain_changed(project_id);
        Ok(())
    }

    pub fn brain_subject_save(&self, project_id: &str, name: &str, fields: &Value) -> Result<()> {
        self.with_brain(project_id, |b| b.save_subject(name, fields))?;
        self.brain_changed(project_id);
        Ok(())
    }

    pub fn brain_subject_remove(&self, project_id: &str, name: &str) -> Result<()> {
        self.with_brain(project_id, |b| b.remove_subject(name))?;
        self.brain_changed(project_id);
        Ok(())
    }

    /// The user looked at an entry whose files changed and it still holds.
    pub fn brain_dismiss(&self, project_id: &str, id: &str) -> Result<()> {
        self.with_brain(project_id, |b| b.untouch(&[id.to_string()]))?;
        self.brain_changed(project_id);
        Ok(())
    }

    async fn session_log(&self, session_id: &str) -> String {
        let path = self.store.lock().unwrap().log_path(session_id);
        tokio::fs::read_to_string(&path).await.unwrap_or_default()
    }

    /// What was asked of the brain and what it returned, kept so that entries
    /// nobody finds and questions nothing answers can be seen later.
    fn log_usage(&self, project_id: &str, session_id: &str, tool: &str, args: &Value, hits: &[String]) {
        use std::io::Write;
        let line = json!({ "ts": now_ms(), "session_id": session_id, "tool": tool, "args": args, "hits": hits });
        let path = self.data_dir.join("brain").join(format!("{project_id}.usage.jsonl"));
        let _ = std::fs::create_dir_all(self.data_dir.join("brain"));
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
    }

    /// Run one of Oak's tools for a session. Returns the text for the agent
    /// and whether the call failed.
    pub async fn brain_tool(&self, session_id: &str, name: &str, args: &Value) -> (String, bool) {
        let Ok(session) = self.session(session_id) else {
            return ("Oak does not know this session.".into(), true);
        };
        let project = session.project_id.clone();
        let relative = |path: &str| self.relative(&session, path);
        let arg = |key: &str| args[key].as_str().map(str::trim).filter(|s| !s.is_empty());

        match name {
            "brain_search" => {
                let path = arg("path").map(relative);
                let query = Query { text: arg("query"), path: path.as_deref(), subject: arg("subject") };
                let (text, hits) = self.with_brain(&project, |b| b.search(&query));
                self.log_usage(&project, session_id, name, args, &hits);
                (text, false)
            }
            "brain_subject" => {
                let (text, hits) = self.with_brain(&project, |b| b.subject_page(arg("name")));
                self.log_usage(&project, session_id, name, args, &hits);
                (text, false)
            }
            "brain_get" => {
                let Some(id) = arg("id") else { return ("id is required.".into(), true) };
                let found = self.with_brain(&project, |b| b.describe(id));
                self.log_usage(&project, session_id, name, args, &found.iter().map(|_| id.to_uppercase()).collect::<Vec<_>>());
                match found {
                    Some(text) => (text, false),
                    None => (format!("There is no entry {id}."), true),
                }
            }
            "brain_define_subject" => match self.with_brain(&project, |b| b.define_subject(args)) {
                Ok(message) => {
                    self.brain_changed(&project);
                    (message, false)
                }
                Err(message) => (message, true),
            },
            "brain_record" => {
                let mut draft = Draft::from_value(args);
                draft.scope = draft.scope.iter().map(|p| relative(p)).collect();
                let cited = brain::list(&args["proof"]);
                let log = if draft.quote.is_some() || !cited.is_empty() { self.session_log(session_id).await } else { String::new() };
                let proof = match cited_proof(&log, &cited) {
                    Ok(proof) => proof,
                    Err(message) => return (message, true),
                };
                let checked = Checked { said_by_user: draft.quote.as_deref().is_some_and(|quote| brain::said_by_user(&log, quote)), proof };
                let provenance = Provenance {
                    session_id: session_id.to_string(),
                    turn: session.turn_count,
                    client_id: session.client_id.clone(),
                    branch: match self.machine(&session.project_id) {
                        Ok(machine) => git::current_branch(&machine, Path::new(&session.cwd)).await,
                        Err(_) => None,
                    },
                    snapshot: session.last_snapshot.clone(),
                };
                match self.with_brain(&project, |b| b.propose(draft, provenance, checked)) {
                    Outcome::Recorded { id, message } => {
                        self.log_usage(&project, session_id, name, &Value::Null, &[id]);
                        self.brain_changed(&project);
                        (message, false)
                    }
                    Outcome::Refused(message) => (message, true),
                }
            }
            "brain_revise" => {
                let Some(id) = arg("id") else { return ("id is required.".into(), true) };
                let mut fields = args.clone();
                if !fields["scope"].is_null() {
                    fields["scope"] = json!(brain::list(&fields["scope"]).iter().map(|p| relative(p)).collect::<Vec<_>>());
                }
                let cited = brain::list(&args["proof"]);
                let log = if cited.is_empty() { String::new() } else { self.session_log(session_id).await };
                let proof = match cited_proof(&log, &cited) {
                    Ok(proof) => proof,
                    Err(message) => return (message, true),
                };
                match self.with_brain(&project, |b| b.revise_by_agent(id, &fields, proof)) {
                    Ok(message) => {
                        self.brain_changed(&project);
                        (message, false)
                    }
                    Err(message) => (message, true),
                }
            }
            "brain_retract" => {
                let Some(id) = arg("id") else { return ("id is required.".into(), true) };
                let reason = arg("reason").unwrap_or("");
                match self.with_brain(&project, |b| b.retract_by_agent(id, reason)) {
                    Ok(message) => {
                        self.brain_changed(&project);
                        (message, false)
                    }
                    Err(message) => (message, true),
                }
            }
            other => (format!("Oak has no tool named {other}."), true),
        }
    }

    /// The conversations of a session: the session and its tabs.
    pub fn conversations(&self, id: &str) -> Vec<String> {
        let store = self.store.lock().unwrap();
        store.data.sessions.iter().filter(|s| s.id == id || s.tab_of.as_deref() == Some(id)).map(|s| s.id.clone()).collect()
    }

    /// Files the turns of these conversations changed, from the repository
    /// root: those of the turns that ended, as their logs list them, and
    /// for a turn still running, what differs from the snapshot it started from.
    pub async fn touched(&self, ids: &[String]) -> HashSet<String> {
        let mut all = HashSet::new();
        for id in ids {
            let path = self.store.lock().unwrap().log_path(id);
            let mut touched = self.touched.lock().unwrap().get(id).cloned().unwrap_or_default();
            let Ok(touched) = tokio::task::spawn_blocking(move || {
                // No log yet: no turns either.
                let _ = touched.read(&path);
                touched
            })
            .await
            else {
                continue;
            };
            all.extend(touched.paths.iter().cloned());
            let open = touched.open.clone();
            self.touched.lock().unwrap().insert(id.clone(), touched);
            // A turn left open by a harness that is gone changes nothing more.
            let running = self.statuses.lock().unwrap().get(id).is_some_and(|s| s.turn.is_some());
            let Some(pre) = open.filter(|_| running) else { continue };
            if let Some((machine, cwd, ..)) = self.snapshot_target(id).await {
                if let Ok(Some(now)) = self.snapshot_now(id).await {
                    all.extend(git::changed_paths(&machine, &cwd, &pre, &now).await.unwrap_or_default());
                }
            }
        }
        all
    }

    /// Snapshot the working tree right now (used for "everything so far" diffs).
    pub async fn snapshot_now(&self, id: &str) -> Result<Option<String>> {
        let live = self.live(id);
        let _guard = live.inner.lock().await;
        let Some((machine, cwd, index, last)) = self.snapshot_target(id).await else {
            return Ok(None);
        };
        let sha = git::snapshot(&machine, &cwd, &index, last.as_deref(), &ref_name(id)).await?;
        Ok(Some(sha))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_logged_with_its_moment_and_tool_call() {
        let note = Note { text: "The project brain has entries that govern docs/a.txt:".into(), refs: vec!["B-1".into()] };
        assert_eq!(
            note_event(&Moment::File("/p/docs/a.txt".into()), &note, Some("toolu_1")),
            json!({
                "type": "brain",
                "moment": "file",
                "path": "/p/docs/a.txt",
                "tool_use_id": "toolu_1",
                "text": "The project brain has entries that govern docs/a.txt:",
                "refs": ["B-1"],
            })
        );
        // The prompt is the user's and has a log line of its own; the note does not repeat it.
        let with_prompt = note_event(&Moment::Prompt("fix the flaky test".into()), &note, None);
        assert_eq!(with_prompt["moment"], "prompt");
        assert!(!with_prompt.to_string().contains("flaky"));
        assert!(with_prompt.get("tool_use_id").is_none());
        assert_eq!(note_event(&Moment::Answered("ExitPlanMode".into()), &note, Some("toolu_2"))["tool"], "ExitPlanMode");
    }

    #[test]
    fn an_old_log_gives_up_its_artifacts() {
        let dir = std::env::temp_dir().join(format!("oak-recovery-{}", new_id()));
        let mut shelf = Shelf::new(dir.join("artifacts/s1"));
        let rules = Rules { roots: vec![PathBuf::from("/work/app")], temp: vec![PathBuf::from("/tmp")], ..Default::default() };
        let mut recovery = Recovery::new("claude", rules);
        let call = |id: &str, name: &str, input: Value| {
            json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } })
        };
        let result = |id: &str, content: Value, structured: Value| {
            json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": content }] },
                "tool_use_result": structured,
            })
        };
        let log = [
            json!({ "seq": 1, "ts": 10, "kind": "oak", "data": { "type": "turn_start", "turn": 3 } }),
            json!({ "seq": 2, "ts": 11, "kind": "h", "data": call("t1", "Write", json!({ "file_path": "/tmp/flows.html" })) }),
            json!({ "seq": 3, "ts": 12, "kind": "h", "data": result("t1", json!("ok"), json!({
                "type": "create", "filePath": "/tmp/flows.html", "content": "<title>Flows</title>",
            })) }),
            // Code written inside the project is not an artifact.
            json!({ "seq": 4, "ts": 13, "kind": "h", "data": call("t2", "Write", json!({ "file_path": "/work/app/a.rs" })) }),
            json!({ "seq": 5, "ts": 14, "kind": "h", "data": result("t2", json!("ok"), json!({
                "type": "create", "filePath": "/work/app/a.rs", "content": "fn main() {}",
            })) }),
            json!({ "seq": 6, "ts": 15, "kind": "oak", "data": { "type": "turn_start", "turn": 4 } }),
            json!({ "seq": 7, "ts": 16, "kind": "h", "data": call("t3", "Read", json!({ "file_path": "/tmp/gone/shot.png" })) }),
            json!({ "seq": 8, "ts": 17, "kind": "h", "data": result("t3", json!([
                { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "c2hvdA==" } },
            ]), json!({ "type": "image" })) }),
            // A script in a temp directory is a scratch file: its path is noted, nothing is kept.
            json!({ "seq": 9, "ts": 18, "kind": "h", "data": call("t4", "Write", json!({ "file_path": "/tmp/gone/check.py" })) }),
            json!({ "seq": 10, "ts": 19, "kind": "h", "data": result("t4", json!("ok"), json!({
                "type": "create", "filePath": "/tmp/gone/check.py", "content": "print(1)",
            })) }),
        ];
        for envelope in &log {
            recovery.read(envelope, &mut shelf);
        }
        let found: Vec<_> = recovery
            .found
            .iter()
            .map(|f| {
                let name = f["path"].as_str().unwrap().rsplit('/').next().unwrap();
                (f["type"].as_str().unwrap(), name, f["turn"].as_u64().unwrap(), f["at"].as_u64().unwrap(), f["tool_use_id"].as_str().unwrap())
            })
            .collect();
        assert_eq!(
            found,
            [("artifact", "flows.html", 3, 12, "t1"), ("artifact", "shot.png", 4, 17, "t3"), ("scratch", "check.py", 4, 19, "t4")]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_discovery_session_works_in_the_repository_itself() {
        let place = |asked: &Value, is_git, home| {
            let mut req = asked.clone();
            req["project_id"] = json!("p");
            let req: NewSession = serde_json::from_value(req).unwrap();
            req.place(is_git, home).map(|p| format!("{p:?}"))
        };
        let discovery = json!({ "discovery": true });
        // In a repository a session is a worktree unless it is a discovery session.
        assert_eq!(place(&json!({}), true, false).unwrap(), "Pending");
        assert_eq!(place(&discovery, true, false).unwrap(), "Discovery");
        // Where every session works in place anyway, it is not marked as one.
        assert_eq!(place(&discovery, false, false).unwrap(), "Project");
        assert_eq!(place(&discovery, true, true).unwrap(), "Project");
        assert_eq!(place(&json!({ "worktree": { "branch": " fix " } }), true, false).unwrap(), "Branch(\"fix\", None)");
        assert_eq!(place(&json!({ "existing_worktree": "/w/a" }), true, false).unwrap(), "Existing(\"/w/a\")");
        // It has no worktree to be given.
        assert!(place(&json!({ "discovery": true, "worktree": {} }), true, false).is_err());
        assert!(place(&json!({ "discovery": true, "existing_worktree": "/w/a" }), true, false).is_err());
        assert!(place(&json!({ "worktree": {} }), false, false).is_err());
    }

    #[test]
    fn a_one_shot_session_is_always_on_a_new_worktree() {
        let place = |asked: Value, is_git, home| {
            let mut req = asked;
            req["project_id"] = json!("p");
            req["oneshot"] = json!(true);
            let req: NewSession = serde_json::from_value(req).unwrap();
            req.place(is_git, home).map(|p| format!("{p:?}"))
        };
        assert_eq!(place(json!({}), true, false).unwrap(), "Pending");
        // Nowhere to make one: not a repository, or a Home.
        assert!(place(json!({}), false, false).is_err());
        assert!(place(json!({}), true, true).is_err());
        // Nor in place, or on a worktree that is already there.
        assert!(place(json!({ "discovery": true }), true, false).is_err());
        assert!(place(json!({ "existing_worktree": "/w/a" }), true, false).is_err());
    }

    #[test]
    fn the_model_gets_a_note_inside_the_brain_tag() {
        let note = Note { text: "B-1 was accepted.".into(), refs: Vec::new() };
        assert_eq!(note.delivered(), "<oak-brain>\nB-1 was accepted.\n</oak-brain>");
    }

    /// Speaks just enough of Claude Code's stream-json: each prompt is a
    /// turn, and a prompt that says `slow` takes three seconds over it. It
    /// notes the arguments of each start in a file beside it, one line each.
    const FAKE_CLAUDE: &str = r#"#!/bin/sh
{ printf '%s' "$*" | tr '\n' ' '; echo; } >>"$0.args"
n=0
while IFS= read -r line; do
  case $line in
    *'"type":"user"'*)
      n=$((n + 1))
      echo '{"type":"system","subtype":"init","session_id":"fake-conversation","model":"fake"}'
      case $line in *slow*) sleep 3 ;; esac
      printf '{"type":"assistant","message":{"content":[{"type":"text","text":"answer %s"}]}}\n' $n
      printf '{"type":"result","subtype":"success","result":"answer %s"}\n' $n
      ;;
  esac
done
"#;

    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..300 {
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("never happened: {what}");
    }

    /// A data directory under `tmp` with one project and the fake harness as its client.
    fn fake_store(tmp: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let (data, work, fake) = (tmp.join("data"), tmp.join("work"), tmp.join("fake-claude"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(&fake, FAKE_CLAUDE).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut store = Store::load(data.clone());
        store.data.clients = vec![Client {
            id: "fake".into(),
            name: "Fake".into(),
            kind: "claude".into(),
            command: fake.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
            host_id: None,
        }];
        store.data.default_client_id = Some("fake".into());
        store.data.projects.push(Project {
            id: "p".into(),
            name: "Work".into(),
            path: work.to_string_lossy().into_owned(),
            home: false,
            created_at: 0,
            host_id: None,
            session_order: Vec::new(),
        });
        store.data.settings.auto_title = false;
        store.save().unwrap();
        data
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_conversation_outlives_its_oak_and_carries_on_in_the_next() {
        let tmp = std::env::temp_dir().join(format!("oak-outlive-{}", new_id()));
        let data = fake_store(&tmp);
        let quiet: Emit = Arc::new(|_: &str, _: Value| {});

        let one = Hub::new(quiet.clone(), Store::load(data.clone()));
        let request = serde_json::from_value(json!({ "project_id": "p", "client_id": "fake" })).unwrap();
        let id = one.create_session(request).await.unwrap().id;
        let log_path = data.join("sessions").join(format!("{id}.jsonl"));
        let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
        one.send(&id, "slow".into()).await.unwrap();
        until("the turn starts", || log().contains("fake-conversation")).await;
        // The prompt it started from is kept on its record, with its place in the log.
        let first = one.session(&id).unwrap().first_prompt.expect("the first prompt is kept");
        let sent: Value = serde_json::from_str(log().lines().find(|l| l.contains("\"type\":\"user\"")).unwrap()).unwrap();
        assert_eq!((first.text.as_str(), sent["seq"].as_u64()), ("slow", Some(first.seq)));

        // Oak quits mid-turn. The harness finishes the turn with no one attached.
        one.shutdown();
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        assert!(!log().contains("answer 1") && !log().contains("turn_end"), "{}", log());
        assert!(data.join(RUNS).join(format!("{id}.json")).is_file());

        // The next Oak attaches to it again and hears how the turn went.
        let two = Hub::new(quiet, Store::load(data.clone()));
        two.reattach_all();
        until("the turn ends", || log().contains("turn_end")).await;
        let text = log();
        assert!(text.contains("answer 1") && text.contains("\"state\":\"attached\""), "{text}");
        assert!(!text.contains("\"aborted\":true") && !text.contains("\"state\":\"exited\""), "{text}");
        assert_eq!(text.matches("\"text\":\"answer 1\"").count(), 1, "heard once: {text}");

        // It is the same harness: the next prompt goes to it, not to a new one.
        two.send(&id, "again".into()).await.unwrap();
        until("the second answer", || log().contains("answer 2")).await;
        assert_eq!(log().matches("\"state\":\"started\"").count(), 1);
        // A later prompt, in another Oak, leaves what the conversation started from as it was.
        assert_eq!(two.session(&id).unwrap().first_prompt, Some(first));

        // Put to sleep, it ends as asked and leaves nothing behind.
        two.stop(&id).await;
        until("the harness exits", || log().contains("\"state\":\"exited\"")).await;
        assert!(log().contains("\"expected\":true"), "{}", log());
        until("its run is cleared away", || {
            !data.join(RUNS).join(format!("{id}.json")).exists() && !data.join(RUNS).join(&id).exists()
        })
        .await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn turning_the_brain_off_takes_it_from_the_next_prompt() {
        let tmp = std::env::temp_dir().join(format!("oak-brain-off-{}", new_id()));
        let data = fake_store(&tmp);
        let quiet: Emit = Arc::new(|_: &str, _: Value| {});
        let hub = Hub::new(quiet, Store::load(data.clone()));
        // A tool server to hand out; the fake never starts it.
        *hub.socket.lock().unwrap() = Some(tmp.join("oak.sock"));
        let request = serde_json::from_value(json!({ "project_id": "p", "client_id": "fake" })).unwrap();
        let id = hub.create_session(request).await.unwrap().id;
        let log_path = data.join("sessions").join(format!("{id}.jsonl"));
        let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
        let starts = || std::fs::read_to_string(tmp.join("fake-claude.args")).unwrap_or_default();
        let set_brain = |on: bool| {
            let mut settings = hub.store.lock().unwrap().data.settings.clone();
            settings.brain = on;
            hub.save_settings(settings).unwrap();
        };
        let turns = || log().matches("\"type\":\"turn_end\"").count();

        // On, the harness starts with the brain's digest and its tools.
        hub.send(&id, "one".into()).await.unwrap();
        until("the first turn ends", || turns() == 1).await;
        let first = starts();
        assert!(first.contains("--mcp-config=") && first.contains("--append-system-prompt"), "{first}");
        assert_eq!(log().matches("\"moment\":\"start\"").count(), 1);

        // Off, the next prompt goes to a new harness that has neither.
        set_brain(false);
        hub.send(&id, "two".into()).await.unwrap();
        until("the second turn ends", || turns() == 2).await;
        let lines: Vec<String> = starts().lines().map(str::to_string).collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(!lines[1].contains("--mcp-config") && !lines[1].contains("--append-system-prompt"), "{}", lines[1]);
        assert!(lines[1].contains("--resume fake-conversation"), "{}", lines[1]);
        let text = log();
        assert!(text.contains("\"expected\":true"), "{text}");
        assert_eq!(text.matches("\"moment\":\"start\"").count(), 1, "{text}");

        // One that already runs as the setting says is left alone.
        hub.send(&id, "three".into()).await.unwrap();
        until("the third turn ends", || turns() == 3).await;
        assert_eq!(starts().lines().count(), 2);

        // On again, the brain comes back with the next prompt.
        set_brain(true);
        hub.send(&id, "four".into()).await.unwrap();
        until("the fourth turn ends", || turns() == 4).await;
        let lines: Vec<String> = starts().lines().map(str::to_string).collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[2].contains("--mcp-config="), "{}", lines[2]);
        assert_eq!(log().matches("\"moment\":\"start\"").count(), 2);

        hub.stop(&id).await;
        until("its run is cleared away", || !data.join(RUNS).join(&id).exists()).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_prompt_sent_while_the_harness_is_put_to_sleep_goes_to_the_next_one() {
        let tmp = std::env::temp_dir().join(format!("oak-sleep-send-{}", new_id()));
        let data = fake_store(&tmp);
        let quiet: Emit = Arc::new(|_: &str, _: Value| {});
        let hub = Hub::new(quiet, Store::load(data.clone()));
        let request = serde_json::from_value(json!({ "project_id": "p", "client_id": "fake" })).unwrap();
        let id = hub.create_session(request).await.unwrap().id;
        let log_path = data.join("sessions").join(format!("{id}.jsonl"));
        let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
        let turns = || log().matches("\"type\":\"turn_end\"").count();
        let starts = || std::fs::read_to_string(tmp.join("fake-claude.args")).unwrap_or_default();

        hub.send(&id, "one".into()).await.unwrap();
        until("the first turn ends", || turns() == 1).await;
        // Put to sleep, and prompted before it is gone: the harness on its way out is not the one to ask.
        hub.stop(&id).await;
        hub.send(&id, "two".into()).await.unwrap();
        until("the second turn ends", || turns() == 2).await;
        let text = log();
        assert!(!text.contains("\"aborted\":true"), "{text}");
        assert_eq!(text.matches("\"state\":\"started\"").count(), 2, "{text}");
        let lines: Vec<String> = starts().lines().map(str::to_string).collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("--resume fake-conversation"), "{}", lines[1]);

        hub.stop(&id).await;
        until("its run is cleared away", || !data.join(RUNS).join(&id).exists()).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// As `FAKE_CLAUDE`, in a folder it keeps a record of trust for, in a
    /// file beside it. Started before the folder is trusted it says on stderr
    /// what it leaves out, as Claude Code words it, and its one MCP server
    /// fails. Started in safe mode it is the process that records the trust.
    const FAKE_WARY: &str = r#"#!/bin/sh
case " $* " in
  *' --safe-mode '*)
    IFS= read -r line
    : >"$0.trusted"
    echo '{"type":"control_response","response":{"subtype":"success","request_id":"oak-trust","response":{"workspace_trust_recorded":true}}}'
    exit 0
    ;;
esac
{ printf '%s' "$*" | tr '\n' ' '; echo; } >>"$0.args"
tracker=connected
if [ ! -e "$0.trusted" ]; then
  tracker=failed
  echo "Ignoring 1 permissions.allow entry from .claude/settings.json: this workspace has not been trusted. Run Claude Code interactively here once and accept the trust dialog, or set projects[\"$PWD\"].hasTrustDialogAccepted: true in /cfg/.claude.json." >&2
  echo "MCP server 'tracker': headersHelper not run — this workspace has no persisted trust; accept the trust dialog here once interactively, or set projects[\"$PWD\"].hasTrustDialogAccepted in /cfg/.claude.json." >&2
fi
while IFS= read -r line; do
  case $line in
    *'"subtype":"mcp_status"'*)
      id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"mcpServers":[{"name":"tracker","status":"%s","scope":"project","transport":"http"}]}}}\n' "$id" "$tracker"
      ;;
    *'"subtype":"mcp_reconnect"'*)
      id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      printf '{"type":"control_response","response":{"subtype":"error","request_id":"%s","error":"no token"}}\n' "$id"
      ;;
    *'"type":"user"'*)
      echo '{"type":"system","subtype":"init","session_id":"fake-conversation","model":"fake"}'
      echo '{"type":"assistant","message":{"content":[{"type":"text","text":"answer"}]}}'
      echo '{"type":"result","subtype":"success","result":"answer"}'
      ;;
  esac
done
"#;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_folder_the_harness_holds_back_for_is_asked_about_and_trusted_through_it() {
        let tmp = std::env::temp_dir().join(format!("oak-trust-{}", new_id()));
        let data = fake_store(&tmp);
        std::fs::write(tmp.join("fake-claude"), FAKE_WARY).unwrap();
        let quiet: Emit = Arc::new(|_: &str, _: Value| {});
        let hub = Hub::new(quiet, Store::load(data.clone()));
        let request = serde_json::from_value(json!({ "project_id": "p", "client_id": "fake" })).unwrap();
        let id = hub.create_session(request).await.unwrap().id;
        let log_path = data.join("sessions").join(format!("{id}.jsonl"));
        let log = || std::fs::read_to_string(&log_path).unwrap_or_default();
        let events = |of: &str| -> Vec<Value> {
            let lines = log();
            let all = lines.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
            all.filter(|e| e["data"]["type"] == of).map(|e| e["data"].clone()).collect()
        };
        let starts = || std::fs::read_to_string(tmp.join("fake-claude.args")).unwrap_or_default().lines().count();
        let tracker = |servers: Value| servers["servers"][0]["status"].as_str().unwrap_or_default().to_string();

        // Started where it has no word of trust, it says what it leaves out: one question for all of it.
        hub.start(&id).await.unwrap();
        until("the question", || events("trust_ask").len() == 2).await;
        let asked = events("trust_ask").pop().unwrap();
        let folder = asked["directory"].as_str().unwrap().to_string();
        assert!(folder.ends_with("/work"), "{asked}");
        assert_eq!(
            asked["held"],
            json!(["Ignoring 1 permissions.allow entry from .claude/settings.json", "MCP server 'tracker': headersHelper not run"])
        );
        // Its servers can be asked for, and the one that needed the folder's script is down.
        let before = hub.mcp(&id, McpAction::List).await.unwrap();
        assert_eq!((tracker(before.clone()), &before["error"]), ("failed".to_string(), &Value::Null));
        // Connecting to it again fails for the same want: that is said, beside the servers as they stand.
        let again = hub.mcp(&id, McpAction::Reconnect { server: "tracker".into() }).await.unwrap();
        assert_eq!((tracker(again.clone()), &again["error"]), ("failed".to_string(), &json!("no token")));

        // A yes is recorded by a process of the harness started for it, and the idle harness starts again.
        hub.answer_trust(&id, true).await.unwrap();
        assert!(tmp.join("fake-claude.trusted").is_file());
        until("it starts again", || starts() == 2 && log().matches("\"state\":\"started\"").count() == 2).await;
        assert_eq!(events("trust_answer"), [json!({ "type": "trust_answer", "trusted": true, "directory": folder })]);
        assert_eq!(events("trust_recorded"), [json!({ "type": "trust_recorded", "directory": folder, "recorded": true, "restart": "now" })]);
        assert!(log().contains("\"expected\":true"), "{}", log());
        // The one that started with the trust holds nothing back, so nothing is asked again.
        let after = hub.mcp(&id, McpAction::List).await.unwrap();
        assert_eq!(tracker(after), "connected");
        assert_eq!(events("trust_ask").len(), 2);
        // The question is settled: there is nothing left to answer.
        assert!(hub.answer_trust(&id, true).await.is_err());

        hub.stop(&id).await;
        until("its run is cleared away", || !data.join(RUNS).join(&id).exists()).await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
