//! Harness adapters. A harness is an agent CLI that Oak keeps alive as a child
//! process and talks to over stdio. Oak never calls a model API itself: the
//! harness owns the conversation, tools, permissions and slash commands.
//!
//! An adapter does two things: build the command line, and translate between
//! the harness's wire protocol and the few lifecycle signals Oak needs
//! (turn boundaries, permission prompts, session id). Raw events are forwarded
//! to the UI untouched, where a per-kind reducer renders them.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::artifacts::Made;
use crate::remote::Machine;
use crate::store::Client;

pub mod claude;
pub mod codex;

/// How a harness reaches Oak's own tools.
pub enum McpServer {
    /// A stdio process the harness starts (`oak mcp`), which relays to the app.
    Process { command: String, args: Vec<String> },
    /// The harness's own stdio channel: it hands each JSON-RPC message to Oak
    /// (`Signal::Tools`). For a harness on a host, where there is no `oak` to start.
    InBand,
}

pub struct SpawnSpec<'a> {
    pub client: &'a Client,
    pub cwd: &'a str,
    pub resume: Option<&'a str>,
    pub model: Option<&'a str>,
    pub permission_mode: Option<&'a str>,
    pub effort: Option<&'a str>,
    /// Text added to the harness's system prompt: the project brain.
    pub context: Option<&'a str>,
    pub mcp: Option<&'a McpServer>,
}

/// A point in a turn where the harness lets Oak add context for the model.
#[derive(Debug)]
pub enum Moment {
    /// The user's prompt is about to reach the model.
    Prompt(String),
    /// A tool is about to read or change this file.
    File(String),
    /// The user answered a question or approved a plan; holds the tool's name.
    Answered(String),
}

/// One limit of an account's plan, and how much of it is used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// "five_hour", "seven_day", or "model:<name>" for one model's share of the week.
    pub key: String,
    /// The model the limit is for, when it is one model's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Percent used. Runs past 100 when the harness lets use go over.
    pub used: f64,
    /// When the limit starts over, in ms.
    pub resets_at: Option<u64>,
}

/// What an account has been billed for its use in the running month: all of
/// its use when the organization pays by use, else what went past its plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spend {
    /// The amount so far, in the currency's main unit.
    pub used: f64,
    /// The most the account may spend in the month. None when no cap is set.
    pub limit: Option<f64>,
    /// ISO 4217 code, in capitals.
    pub currency: String,
}

/// What an account has used of its plan, as its harness reports it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// The plan as the harness names it ("max", "plus"). None for an account billed by use.
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    /// None when the account is not billed for use, or the harness does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<Spend>,
    /// When the harness last reported, in ms.
    pub at: u64,
}

/// Reset times this close are the same period: the harness reports one
/// period's end with a few seconds of difference from one source to the next.
const SAME_PERIOD_MS: u64 = 5 * 60 * 1000;

impl Usage {
    /// Take in a newer report. A whole one replaces what was known. A partial
    /// one holds only the limits a response happened to carry: those are
    /// updated and the rest stand.
    pub fn merge(&mut self, new: Usage, whole: bool) {
        if whole {
            *self = new;
            return;
        }
        self.at = new.at;
        if new.plan.is_some() {
            self.plan = new.plan;
        }
        if new.spend.is_some() {
            self.spend = new.spend;
        }
        for mut window in new.windows {
            match self.windows.iter_mut().find(|w| w.key == window.key) {
                Some(known) => {
                    // Partial reports are rounded differently from whole ones, so
                    // within one period a lower figure is the same use, not less of it.
                    let same_period = matches!(
                        (known.resets_at, window.resets_at),
                        (Some(a), Some(b)) if a.abs_diff(b) < SAME_PERIOD_MS
                    );
                    if same_period && known.used > window.used {
                        window.used = known.used;
                    }
                    *known = window;
                }
                None => self.windows.push(window),
            }
        }
    }
}

#[derive(Debug)]
pub enum Signal {
    /// The harness's own conversation id (used to resume later).
    SessionId(String),
    TurnStart,
    /// The turn is over. `failed` when the harness says it ended in an error
    /// or was stopped, rather than finishing its work.
    TurnEnd { failed: bool },
    /// The harness is blocked until the user answers this request.
    Permission { id: String },
    PermissionCancelled { id: String },
    /// Static capabilities: slash commands, models, account.
    Info(Value),
    /// What the session is running with now. Unset fields are unchanged.
    Mode { model: Option<String>, permission_mode: Option<String>, effort: Option<String> },
    /// Number of background tasks still running inside the harness.
    Background(usize),
    /// Something to write straight back to the harness.
    Reply(Value),
    /// The harness passes a JSON-RPC `message` to Oak's tool server. Answered
    /// with `Harness::tools_reply`, also when the message needs no answer.
    Tools { request: Value, message: Value },
    /// The harness waits for context to add at this moment. Answered with
    /// `Harness::context_reply`, also when there is nothing to add.
    /// `tool_use` is the tool call the moment belongs to, when it has one.
    Ask { request: Value, moment: Moment, tool_use: Option<String> },
    /// The agent made something that may be worth keeping as an artifact.
    /// `tool_use` is the tool call that made it.
    Made { made: Made, tool_use: Option<String> },
    /// What the account has used of its plan. Not `whole` when the harness
    /// only said where some limits stand.
    Usage { usage: Usage, whole: bool },
    /// What the session has cost so far by the harness's own count, in
    /// dollars at list prices. It runs on from one process to the next.
    Cost(f64),
    /// A tool call says what stage of the work the agent is in (`stage::of_call`).
    Doing(&'static str),
    /// The harness left out part of the folder's setup, `held`, because the
    /// user has not told it they trust the folder. `directory` is the folder
    /// it keeps that trust for, when it names one.
    Untrusted { directory: Option<String>, held: String },
    /// The harness answered a request made for the interface (`Harness::mcp`),
    /// or refused it and said why.
    Answer { id: String, answer: Result<Value, String> },
}

/// What the interface asks about a session's MCP servers.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum McpAction {
    /// How each of them stands.
    List,
    /// Connect again to one that failed or dropped.
    Reconnect { server: String },
    /// Turn one on or off for the session.
    Toggle { server: String, enabled: bool },
}

/// One MCP server of a session, as its harness reports it. How it is
/// configured stays with the harness: that can hold tokens.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpServerState {
    pub name: String,
    /// "connected", "failed", "needs-auth", "pending" or "disabled".
    pub status: String,
    /// Why it is not connected, when the harness says.
    pub error: Option<String>,
    /// Where it is configured: "project", "user", "local", "claudeai" and so on.
    pub scope: Option<String>,
    /// How it is reached: "stdio", "http", "sse".
    pub transport: Option<String>,
    /// Its tools by name, while it is connected.
    pub tools: Vec<String>,
}

/// What a request that waits for the user asks of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ask {
    /// Leave to run a tool.
    Permission,
    /// Approve a plan before the agent starts on it.
    Plan,
    /// Answer the agent's question.
    Question,
}

impl Ask {
    pub fn as_str(self) -> &'static str {
        match self {
            Ask::Permission => "permission",
            Ask::Plan => "plan",
            Ask::Question => "question",
        }
    }
}

pub struct Parsed {
    /// Write the event to the session log.
    pub persist: bool,
    /// Send the event to the UI.
    pub forward: bool,
    pub signals: Vec<Signal>,
}

pub trait Harness: Send + Sync {
    fn command(&mut self, spec: &SpawnSpec) -> Result<Command>;
    /// Messages to send right after the process starts.
    fn on_start(&mut self) -> Vec<Value>;
    /// Messages that deliver a prompt. May be empty when the adapter has to
    /// wait for the harness first; it then sends the prompt itself via `Reply`.
    fn user_message(&mut self, text: &str) -> Vec<Value>;
    /// Messages that put more of the user's words into the turn that is
    /// running, so the agent takes them up before it is done. A harness that
    /// takes a prompt sent mid-turn into the running turn by itself needs
    /// nothing else.
    fn steer(&mut self, text: &str) -> Vec<Value> {
        self.user_message(text)
    }
    /// None when there is nothing to interrupt.
    fn interrupt(&mut self) -> Option<Value>;
    /// Answer a pending permission `request` with the UI's `decision`.
    fn permission_response(&mut self, request: &Value, decision: &Value) -> Value;
    /// What a pending `request` asks of the user.
    fn ask(&self, _request: &Value) -> Ask {
        Ask::Permission
    }
    fn set_model(&mut self, model: &str) -> Option<Value>;
    fn set_permission_mode(&mut self, mode: &str) -> Option<Value>;
    fn set_effort(&mut self, effort: &str) -> Option<Value>;
    /// A request that makes the harness report what it is running with, for
    /// harnesses that settle the effort themselves after a model switch.
    fn refresh(&mut self) -> Option<Value> {
        None
    }
    /// A request that makes the harness report where the account's plan
    /// limits stand, for harnesses that only tell the whole of it when asked.
    fn usage(&mut self) -> Option<Value> {
        None
    }
    fn parse(&mut self, event: &Value) -> Parsed;
    /// What the adapter knows of its running process (request ids, requests
    /// still unanswered, tool calls under way), so that an Oak attaching to
    /// the process again after a restart carries on where the last one was.
    fn save(&self) -> Value {
        Value::Null
    }
    /// Take up what `save` gave, for a process attached to again.
    fn restore(&mut self, _saved: &Value) {}
    /// Answer an `Ask` with text for the model, or with nothing to add.
    fn context_reply(&mut self, _request: &Value, _context: Option<&str>) -> Option<Value> {
        None
    }
    /// True when the harness cannot ask for context when a prompt arrives, so
    /// Oak has to put it in front of the prompt itself.
    fn inline_context(&self) -> bool {
        false
    }
    /// True when Oak can serve its tools over the harness's own channel (`McpServer::InBand`).
    fn tools_in_band(&self) -> bool {
        false
    }
    /// Answer a `Signal::Tools` request with the tool server's JSON-RPC reply,
    /// None when the message was a notification.
    fn tools_reply(&mut self, _request: &Value, _reply: Option<Value>) -> Option<Value> {
        None
    }
    /// Read a line the harness wrote beside its protocol, on its stderr. Oak
    /// may hear the last of them again when it attaches to the harness anew.
    fn heard(&mut self, _line: &str) -> Vec<Signal> {
        Vec::new()
    }
    /// A request about the session's MCP servers, with the id its answer
    /// comes back under (`Signal::Answer`). None when the harness has none.
    fn mcp(&mut self, _action: &McpAction) -> Option<(String, Value)> {
        None
    }
    /// The servers in the answer to `McpAction::List`, Oak's own left out.
    fn mcp_servers(&self, _answer: &Value) -> Vec<McpServerState> {
        Vec::new()
    }
}

/// A one-off question for a harness, asked outside any conversation.
pub struct Question<'a> {
    pub client: &'a Client,
    /// Where the client's harness is installed.
    pub machine: &'a Machine,
    /// Somewhere neutral to run in, also used for scratch files. On the client's machine.
    pub dir: &'a Path,
    pub system: &'a str,
    pub prompt: &'a str,
    /// JSON Schema the answer must match.
    pub schema: &'a Value,
}

/// Reads the answer to a question once its command has exited, given its stdout.
pub type Answer = Box<dyn FnOnce(&str) -> Option<Value> + Send>;

/// How to run a question: the command, what to write to its stdin, and how to
/// read the answer.
pub struct Asking {
    pub command: Command,
    pub stdin: String,
    pub answer: Answer,
}

/// Ask the client's harness one question and get JSON back. Uses a small,
/// fast model with no tools; nothing is added to any conversation.
pub async fn ask(question: &Question<'_>) -> Result<Value> {
    let asking = match question.client.kind.as_str() {
        "claude" => claude::ask(question)?,
        // Codex reads the schema from a file and writes the answer to one.
        "codex" if question.machine.is_remote() => bail!("codex on a host cannot be asked"),
        "codex" => codex::ask(question)?,
        other => bail!("no adapter for harness kind \"{other}\""),
    };
    run(asking, question.machine, question.dir).await
}

/// Have the client's harness record that the user trusts `directory`, the
/// folder it keeps trust for where a session works in `cwd`. Only after the
/// user said so when asked about that folder. True when the harness has it
/// on record now; false when it keeps none for the folder, as Claude Code
/// does for a home directory.
pub async fn trust(client: &Client, machine: &Machine, cwd: &Path, directory: &str) -> Result<bool> {
    let asking = match client.kind.as_str() {
        "claude" => claude::trust(client, directory)?,
        other => bail!("{other} keeps no record of trusted folders"),
    };
    Ok(run(asking, machine, cwd).await? == Value::Bool(true))
}

/// Run a harness once, outside any conversation, in `dir` on `machine`, and
/// read its answer.
async fn run(asking: Asking, machine: &Machine, dir: &Path) -> Result<Value> {
    let Asking { mut command, stdin, answer } = asking;
    command.current_dir(dir);
    // On a host the question waits its turn on the connection, like a git call.
    let _turn = match machine {
        Machine::Remote(remote) => remote.turn().await,
        Machine::Local => None,
    };
    if let Machine::Remote(remote) = machine {
        remote.connect().await?;
        command = remote.wrap(&command);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().context("failed to start the harness")?;
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(stdin.as_bytes()).await.ok();
    }
    let out = tokio::time::timeout(Duration::from_secs(40), child.wait_with_output())
        .await
        .map_err(|_| anyhow!("the harness took too long to answer"))??;
    answer(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| anyhow!("the harness gave no usable answer"))
}

/// Something the agent made, with the tool call that made it.
pub type Spotted = (Made, Option<String>);

/// Tells what one harness event made, given the event and when it happened
/// (ms). It keeps state between events, since a tool's result does not repeat
/// what the call was.
pub type SpotFn = Box<dyn FnMut(&Value, u64) -> Vec<Spotted> + Send>;

/// Reads one kind of harness's events for what the agent made, paired with
/// the tool call that made it. Used on logs written before Oak kept artifacts;
/// a running harness reports the same through `Signal::Made`.
pub fn spotter(kind: &str) -> SpotFn {
    match kind {
        "codex" => {
            let mut spotter = codex::Spotter::default();
            Box::new(move |event, at| spotter.spot(event, at))
        }
        _ => {
            let mut spotter = claude::Spotter::default();
            Box::new(move |event, at| spotter.spot(event, at))
        }
    }
}

/// A tool call read back from a session log: what was asked and what came back.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ToolCall {
    /// The harness's id for the call, which the UI knows it by too.
    pub id: String,
    pub tool: String,
    pub input: Value,
    /// The text of the result. Empty while the call has none.
    pub output: String,
}

/// The text of a tool result: a string, or a list of content blocks.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// Every tool call in a session log, oldest first.
pub fn tool_calls(log: &str) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    for line in log.lines().filter(|l| l.contains("\"kind\":\"h\"")) {
        let Ok(envelope) = serde_json::from_str::<Value>(line) else { continue };
        if envelope["kind"] != "h" {
            continue;
        }
        let event = &envelope["data"];
        // Claude Code's events carry a type; Codex speaks JSON-RPC.
        if event["type"].is_string() {
            claude::tool_calls(event, &mut calls);
        } else {
            codex::tool_calls(event, &mut calls);
        }
    }
    calls
}

pub fn create(kind: &str) -> Result<Box<dyn Harness>> {
    match kind {
        "claude" => Ok(Box::new(claude::Claude::default())),
        "codex" => Ok(Box::new(codex::Codex::default())),
        other => bail!("no adapter for harness kind \"{other}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_partial_usage_report_updates_the_limits_it_names() {
        const WEEK_ENDS: u64 = 1_796_036_400_000;
        let window = |key: &str, used: f64, resets_at: u64| Window { key: key.into(), model: None, used, resets_at: Some(resets_at) };
        let fable = Window { key: "model:Fable".into(), model: Some("Fable".into()), used: 66.0, resets_at: Some(WEEK_ENDS) };
        let mut known = Usage::default();
        known.merge(Usage { plan: Some("max".into()), windows: vec![window("seven_day", 36.0, WEEK_ENDS + 576), fable.clone()], spend: None, at: 1 }, true);

        // The same week rounded another way is not less use; a limit that just started is new.
        let partial = Usage { plan: None, windows: vec![window("seven_day", 35.0, WEEK_ENDS), window("five_hour", 2.0, 5000)], spend: None, at: 2 };
        known.merge(partial, false);
        assert_eq!((known.plan.as_deref(), known.at), (Some("max"), 2));
        assert_eq!(known.windows, [window("seven_day", 36.0, WEEK_ENDS), fable.clone(), window("five_hour", 2.0, 5000)]);

        // It moves up within the week, and starts over when the next week begins.
        known.merge(Usage { plan: None, windows: vec![window("seven_day", 37.5, WEEK_ENDS)], spend: None, at: 3 }, false);
        assert_eq!(known.windows[0], window("seven_day", 37.5, WEEK_ENDS));
        let next_week = WEEK_ENDS + 7 * 86_400_000;
        known.merge(Usage { plan: None, windows: vec![window("seven_day", 1.0, next_week)], spend: None, at: 4 }, false);
        assert_eq!(known.windows[0], window("seven_day", 1.0, next_week));

        // What the account was billed stands until a report names it again.
        let spend = |used: f64| Some(Spend { used, limit: Some(500.0), currency: "USD".into() });
        known.merge(Usage { plan: None, windows: vec![], spend: spend(271.4), at: 4 }, false);
        known.merge(Usage { plan: None, windows: vec![window("seven_day", 1.5, next_week)], spend: None, at: 4 }, false);
        assert_eq!(known.spend, spend(271.4));

        // A whole report is what stands, lower figures and missing limits included.
        known.merge(Usage { plan: Some("pro".into()), windows: vec![window("seven_day", 0.5, next_week)], spend: None, at: 5 }, true);
        assert_eq!(known, Usage { plan: Some("pro".into()), windows: vec![window("seven_day", 0.5, next_week)], spend: None, at: 5 });
    }

    #[test]
    fn tool_calls_are_read_back_from_a_log_of_either_harness() {
        let line = |kind: &str, data: Value| json!({ "session_id": "s", "seq": 1, "ts": 0, "kind": kind, "data": data }).to_string();
        let asked = json!({ "type": "assistant", "message": { "content": [
            { "type": "text", "text": "Checking the kernel." },
            { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "uname -r" } },
            { "type": "tool_use", "id": "toolu_2", "name": "Read", "input": { "file_path": "src/main.rs" } },
        ] } });
        let item = |item: Value| json!({ "method": "item/completed", "params": { "item": item } });
        let log = [
            line("in", json!({ "type": "user", "text": "which kernel is this?" })),
            line("h", asked.clone()),
            // The same message can be logged twice.
            line("h", asked),
            line("h", json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "7.3.4-arch1-2" }] } })),
            line("h", json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_2", "content": [
                { "type": "text", "text": "1\tfn main() {}" },
                { "type": "image", "source": { "type": "base64", "data": "" } },
                { "type": "text", "text": "2\t" },
            ] }] } })),
            line("h", json!({ "type": "user", "message": { "content": "a prompt, not a result" } })),
            line("h", item(json!({ "type": "commandExecution", "id": "call_1", "command": "/bin/bash -lc ls", "aggregatedOutput": "Cargo.toml\n" }))),
            line("h", item(json!({ "type": "mcpToolCall", "id": "call_2", "server": "oak", "tool": "brain_get", "arguments": { "id": "B-1" },
                "result": { "content": [{ "type": "text", "text": "B-1 [user] fact" }] } }))),
            line("h", item(json!({ "type": "agentMessage", "id": "msg_1", "text": "done" }))),
            line("h", json!({ "method": "item/started", "params": { "item": { "type": "commandExecution", "id": "call_3", "command": "ls" } } })),
        ]
        .join("\n");
        let calls = tool_calls(&log);
        let seen: Vec<(&str, &str, &str)> = calls.iter().map(|c| (c.id.as_str(), c.tool.as_str(), c.output.as_str())).collect();
        assert_eq!(
            seen,
            vec![
                ("toolu_1", "Bash", "7.3.4-arch1-2"),
                ("toolu_2", "Read", "1\tfn main() {}\n2\t"),
                ("call_1", "Bash", "Cargo.toml\n"),
                ("call_2", "mcp__oak__brain_get", "B-1 [user] fact"),
            ]
        );
        assert_eq!((&calls[0].input["command"], &calls[2].input["command"], &calls[3].input["id"]), (&json!("uname -r"), &json!("/bin/bash -lc ls"), &json!("B-1")));
    }
}
