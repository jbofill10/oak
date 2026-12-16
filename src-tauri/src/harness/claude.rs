//! Claude Code adapter.
//!
//! Runs `claude -p` with stream-json on both stdin and stdout, the same
//! protocol the Agent SDK speaks. The process stays alive between turns, so
//! slash commands (`/goal`, `/compact`, skills), hooks, MCP servers, memory and
//! background tasks all behave as they do in the terminal.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tokio::process::Command;

use super::{
    result_text, Ask, Asking, Harness, McpAction, McpServer, McpServerState, Moment, Parsed, Question, Signal, SpawnSpec, Spend, Spotted, ToolCall, Usage,
    Window,
};
use crate::artifacts::{shell_paths, Made, Wrote};
use crate::mcp;
use crate::stage;
use crate::store::{program, Client};
use crate::util::{iso_ms, now_ms};

/// Variables a parent Claude Code session exports. They must not leak into
/// the sessions Oak starts when Oak itself was launched from one.
const SESSION_ENV: [&str; 12] = [
    "CLAUDECODE",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS",
];

const INIT_ID: &str = "oak-init";

/// Hook callbacks Oak registers so the brain can speak at the right moments.
const ON_PROMPT: &str = "oak-prompt";
const ON_FILE: &str = "oak-file";
const ON_ANSWER: &str = "oak-answer";
/// The model that answers one-off questions such as what to call a branch.
const ASK_MODEL: &str = "haiku";

/// Strip what a parent Claude Code session exports and apply the client's own environment.
fn client_env(cmd: &mut Command, client: &Client) {
    for key in SESSION_ENV {
        cmd.env_remove(key);
    }
    // The client decides the config directory; an inherited one would
    // silently point every client at the same account.
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    for (k, v) in &client.env {
        cmd.env(k, v);
    }
}

/// `claude -p` with structured output. Safe mode skips hooks, plugins, MCP
/// servers and CLAUDE.md, so the call is quick and does only what is asked.
pub fn ask(question: &Question) -> Result<Asking> {
    let bin = program(question.client)?;
    let mut command = Command::new(bin);
    command.args([
        "-p",
        "--safe-mode",
        "--model",
        ASK_MODEL,
        "--effort",
        "low",
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--output-format",
        "json",
        "--json-schema",
        &question.schema.to_string(),
        "--system-prompt",
        question.system,
    ]);
    client_env(&mut command, question.client);
    Ok(Asking {
        command,
        stdin: question.prompt.to_string(),
        answer: Box::new(|stdout| {
            let result = stdout.lines().rev().find_map(|line| serde_json::from_str::<Value>(line).ok())?;
            let answer = &result["structured_output"];
            if answer.is_object() {
                return Some(answer.clone());
            }
            serde_json::from_str(result["result"].as_str()?).ok()
        }),
    })
}

/// The id of the one request a process started by `trust` is sent.
const TRUST_ID: &str = "oak-trust";

/// `claude -p` started only to record that the user trusts `directory`. A
/// host that shows the trust dialog itself says so in `workspaceTrust` of a
/// process's first `initialize`, and Claude Code writes the record where its
/// own dialog would; a process that is already running takes no such word,
/// nor does it see a record made after it started. Safe mode keeps the
/// folder's hooks, plugins and MCP servers from running for this.
pub fn trust(client: &Client, directory: &str) -> Result<Asking> {
    let bin = program(client)?;
    let mut command = Command::new(bin);
    command.args([
        "-p",
        "--safe-mode",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    client_env(&mut command, client);
    let request = json!({
        "type": "control_request",
        "request_id": TRUST_ID,
        "request": { "subtype": "initialize", "workspaceTrust": { "accepted": true, "directory": directory } },
    });
    Ok(Asking {
        command,
        stdin: format!("{request}\n"),
        // An older harness answers without the field: it recorded nothing.
        answer: Box::new(|stdout| {
            let answered = |event: &Value| event["type"] == "control_response" && event["response"]["request_id"] == TRUST_ID;
            let answer = stdout.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()).find(answered)?;
            Some(json!(answer["response"]["response"]["workspace_trust_recorded"] == true))
        }),
    })
}

/// What Claude Code says on stderr when it leaves out part of a folder's
/// setup for want of trust, as the folder it keeps the trust for (when the
/// line names it) and what it left out. Two wordings, both from 2.1.332:
///   `Ignoring 1 permissions.allow entry from .claude/settings.json: this
///   workspace has not been trusted. Run … or set
///   projects["/repo"].hasTrustDialogAccepted: true in /home/me/.claude.json.`
///   `MCP server 'tracker': headersHelper not run — this workspace has no
///   persisted trust; accept … or set projects["/repo"].hasTrustDialogAccepted in …`
/// Started in a home directory, the second names no folder.
fn untrusted(line: &str) -> Option<(Option<String>, String)> {
    let at = ["this workspace has not been trusted", "this workspace has no persisted trust"].iter().find_map(|said| line.find(*said))?;
    let held = line[..at].trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ':' | ';' | ',' | '-' | '\u{2013}' | '\u{2014}'));
    if held.is_empty() {
        return None;
    }
    let directory = line.split_once("projects[\"").and_then(|(_, rest)| rest.split_once("\"].hasTrustDialogAccepted")).map(|(key, _)| key.to_string());
    Some((directory.filter(|d| !d.is_empty()), held.to_string()))
}

/// One row of the answer to `mcp_status`.
fn mcp_server(row: &Value) -> Option<McpServerState> {
    let text = |value: &Value| value.as_str().filter(|t| !t.is_empty()).map(str::to_string);
    Some(McpServerState {
        name: text(&row["name"])?,
        status: text(&row["status"]).unwrap_or_else(|| "pending".into()),
        error: text(&row["error"]),
        scope: text(&row["scope"]).or_else(|| text(&row["source"])),
        transport: text(&row["transport"]).or_else(|| text(&row["config"]["type"])),
        tools: row["tools"].as_array().into_iter().flatten().filter_map(|tool| text(&tool["name"])).collect(),
    })
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Claude {
    next_id: u64,
    /// The session has the project brain, so its hooks are registered.
    brain: bool,
    /// Oak serves its tools over this process's stdio (`McpServer::InBand`).
    tools_in_band: bool,
    /// Requests Oak makes for its own bookkeeping. Their answers, failures
    /// included, are not shown.
    quiet: HashSet<String>,
    /// Requests for the account's plan usage that still wait for an answer.
    asked_usage: HashSet<String>,
    /// The account has no plan limits, or the harness cannot say: stop asking.
    no_usage: bool,
    /// Requests for what the session has cost that still wait for an answer.
    asked_cost: HashSet<String>,
    /// Requests made for the interface that still wait for an answer, which
    /// goes back to whoever asked (`Signal::Answer`) and is not shown.
    asked: HashSet<String>,
    /// When the cost was last asked for, in ms.
    cost_asked_at: u64,
    /// The harness cannot say what the session has cost: stop asking.
    no_cost: bool,
    /// The harness last said it is compacting the conversation.
    compacting: bool,
    spotter: Spotter,
}

/// How long to wait before asking again what the session has cost. The count
/// moves with every response of the model, and a turn can hold hundreds.
const COST_EVERY_MS: u64 = 10_000;

/// The total in the harness's cost summary, which is text for a terminal:
/// the dollar amount on its first line about cost
/// (`Estimated cost:        $0.0004`).
fn cost_total(summary: &str) -> Option<f64> {
    let line = summary.lines().find(|l| l.to_ascii_lowercase().contains("cost") && l.contains('$'))?;
    let amount = &line[line.find('$')? + 1..];
    let digits: String = amount.chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | ',')).filter(|c| *c != ',').collect();
    digits.parse().ok()
}

/// A point in time the harness gives as epoch seconds, in ms.
fn seconds_ms(value: &Value) -> Option<u64> {
    value.as_f64().filter(|s| *s > 0.0).map(|s| (s * 1000.0) as u64)
}

/// Where the plan's limits stand, from the answer to `get_usage`.
fn plan_usage(body: &Value, at: u64) -> Usage {
    let limits = &body["rate_limits"];
    let mut windows: Vec<Window> = Vec::new();
    let mut add = |key: String, model: Option<&str>, limit: &Value| {
        // A limit the account has not started on is null.
        let Some(used) = limit["utilization"].as_f64() else { return };
        if windows.iter().any(|w| w.key == key) {
            return;
        }
        let resets_at = limit["resets_at"].as_str().and_then(iso_ms);
        windows.push(Window { key, model: model.map(str::to_string), used, resets_at });
    };
    add("five_hour".into(), None, &limits["five_hour"]);
    add("seven_day".into(), None, &limits["seven_day"]);
    for scoped in limits["model_scoped"].as_array().into_iter().flatten() {
        if let Some(name) = scoped["display_name"].as_str() {
            add(format!("model:{name}"), Some(name), scoped);
        }
    }
    // The same per-model limits, as older accounts report them.
    for (field, name) in [("seven_day_opus", "Opus"), ("seven_day_sonnet", "Sonnet")] {
        add(format!("model:{name}"), Some(name), &limits[field]);
    }
    let spend = month_spend(&limits["extra_usage"]);
    Usage { plan: body["subscription_type"].as_str().map(str::to_string), windows, spend, at }
}

/// What the account has been billed for use this month, from the
/// `extra_usage` of the answer to `get_usage`: the seat's spend and its cap
/// in an organization that pays by use, else what a subscription has used
/// past its plan. None while that billing is off.
fn month_spend(extra: &Value) -> Option<Spend> {
    if extra["is_enabled"] != true {
        return None;
    }
    let used = extra["used_credits"].as_f64()?;
    let currency = extra["currency"].as_str().unwrap_or("USD").to_ascii_uppercase();
    // Amounts are in the currency's smallest unit, which a few currencies do not divide into.
    let places = extra["decimal_places"].as_u64().unwrap_or(if matches!(currency.as_str(), "JPY" | "KRW" | "VND") { 0 } else { 2 });
    let unit = 10f64.powi(places.min(6) as i32);
    Some(Spend { used: used / unit, limit: extra["monthly_limit"].as_f64().map(|limit| limit / unit), currency })
}

/// Where the limits a response named stand, from a `rate_limit_event`. It
/// gives use as a fraction and names no plan and no per-model limit.
fn event_usage(info: &Value, at: u64) -> Option<Usage> {
    let reported = info["unifiedWindows"].as_object()?;
    let windows: Vec<Window> = ["five_hour", "seven_day"]
        .into_iter()
        .filter_map(|key| {
            let window = reported.get(key)?;
            // Tenths of a percent, as the harness's own status line rounds it.
            let used = (window["utilization"].as_f64()? * 1000.0).round() / 10.0;
            Some(Window { key: key.to_string(), model: None, used, resets_at: seconds_ms(&window["resetsAt"]) })
        })
        .collect();
    (!windows.is_empty()).then_some(Usage { plan: None, windows, spend: None, at })
}

/// What a file holds after an edit, worked out from the edit's own report:
/// the file as it was, and the text that was swapped. None when the report
/// does not carry all of that.
fn edited(result: &Value) -> Option<String> {
    let before = result["originalFile"].as_str()?;
    let (old, new) = (result["oldString"].as_str()?, result["newString"].as_str()?);
    if old.is_empty() || !before.contains(old) {
        return None;
    }
    Some(if result["replaceAll"].as_bool().unwrap_or(false) { before.replace(old, new) } else { before.replacen(old, new, 1) })
}

/// A tool call still waiting for its result.
#[derive(Serialize, Deserialize)]
struct Call {
    tool: String,
    /// The file it works on.
    path: Option<String>,
    /// The files a shell command names.
    names: Vec<String>,
    /// When it was made, in ms.
    at: u64,
}

/// Reads events for what the agent made: plans, files it wrote, pictures its
/// tools returned and what its shell commands left behind.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Spotter {
    calls: HashMap<String, Call>,
}

impl Spotter {
    /// `at` is when the event happened, in ms.
    pub fn spot(&mut self, event: &Value, at: u64) -> Vec<Spotted> {
        let mut out = Vec::new();
        let plan = |text: &Value| text.as_str().filter(|t| !t.trim().is_empty()).map(|t| Made::Plan { text: t.to_string() });
        match event["type"].as_str() {
            Some("assistant") => {
                for block in event["message"]["content"].as_array().into_iter().flatten() {
                    let (Some("tool_use"), Some(id), Some(name)) =
                        (block["type"].as_str(), block["id"].as_str(), block["name"].as_str())
                    else {
                        continue;
                    };
                    let input = &block["input"];
                    let path = input["file_path"].as_str().or(input["notebook_path"].as_str());
                    let names = match (name, input["command"].as_str()) {
                        ("Bash", Some(command)) => shell_paths(command),
                        _ => Vec::new(),
                    };
                    let call = Call { tool: name.to_string(), path: path.map(str::to_string), names, at };
                    self.calls.insert(id.to_string(), call);
                    if name == "ExitPlanMode" {
                        out.extend(plan(&input["plan"]).map(|made| (made, Some(id.to_string()))));
                    }
                }
            }
            // The plan reaches the user as a permission request, whatever they then answer.
            Some("control_request") => {
                let request = &event["request"];
                if request["subtype"] == "can_use_tool" && request["tool_name"] == "ExitPlanMode" {
                    let tool_use = request["tool_use_id"].as_str().map(str::to_string);
                    out.extend(plan(&request["input"]["plan"]).map(|made| (made, tool_use)));
                }
            }
            Some("user") => {
                let result = &event["tool_use_result"];
                for block in event["message"]["content"].as_array().into_iter().flatten() {
                    let (Some("tool_result"), Some(id)) = (block["type"].as_str(), block["tool_use_id"].as_str()) else {
                        continue;
                    };
                    let Some(Call { tool: name, path, names, at: since }) = self.calls.remove(id) else { continue };
                    let tool_use = Some(id.to_string());
                    // A command that failed may still have written files on its way.
                    if !names.is_empty() {
                        out.push((Made::Shell { paths: names, since, until: at }, tool_use.clone()));
                    }
                    if block["is_error"].as_bool().unwrap_or(false) {
                        continue;
                    }
                    let path = result["filePath"].as_str().map(str::to_string).or(path);
                    match (name.as_str(), &path) {
                        ("Write", Some(path)) => {
                            let wrote = if result["type"] == "create" { Wrote::Created } else { Wrote::Replaced };
                            let content = result["content"].as_str().map(str::to_string);
                            out.push((Made::File { path: path.clone(), wrote, content }, tool_use.clone()));
                        }
                        ("Edit" | "MultiEdit" | "NotebookEdit", Some(path)) => {
                            let made = Made::File { path: path.clone(), wrote: Wrote::Edited, content: edited(result) };
                            out.push((made, tool_use.clone()));
                        }
                        ("ExitPlanMode", _) => out.extend(plan(&result["plan"]).map(|made| (made, tool_use.clone()))),
                        _ => {}
                    }
                    for part in block["content"].as_array().into_iter().flatten() {
                        let source = &part["source"];
                        let (Some("image"), Some("base64"), Some(data)) =
                            (part["type"].as_str(), source["type"].as_str(), source["data"].as_str())
                        else {
                            continue;
                        };
                        let made = Made::Image {
                            // Only a read shows a file as it is; other tools' paths are something else.
                            path: path.clone().filter(|_| name == "Read"),
                            media_type: source["media_type"].as_str().unwrap_or("image/png").to_string(),
                            data: data.to_string(),
                            tool: name.clone(),
                        };
                        out.push((made, tool_use.clone()));
                    }
                }
            }
            _ => {}
        }
        out
    }
}

impl Claude {
    fn control(&mut self, request: Value) -> Value {
        self.next_id += 1;
        json!({
            "type": "control_request",
            "request_id": format!("oak-{}", self.next_id),
            "request": request,
        })
    }

    /// Ask what the session is running with. The effort is not part of the
    /// init event, and the harness may change it when the model changes.
    fn get_settings(&mut self) -> Value {
        let msg = self.control(json!({ "subtype": "get_settings" }));
        self.quiet.insert(format!("oak-{}", self.next_id));
        msg
    }

    /// Ask where the account's plan limits stand: the figures of `/usage`,
    /// without its scan of local transcripts. Detached, so a prompt sent
    /// right after does not wait for the answer.
    fn get_usage(&mut self) -> Value {
        let msg = self.control(json!({ "subtype": "get_usage", "skip_behaviors": true, "detached": true }));
        self.asked_usage.insert(format!("oak-{}", self.next_id));
        msg
    }

    /// Ask what the session has cost so far. The harness keeps the count
    /// itself, so unlike `get_usage` this calls nothing outside it.
    fn get_cost(&mut self) -> Value {
        let msg = self.control(json!({ "subtype": "get_session_cost" }));
        self.asked_cost.insert(format!("oak-{}", self.next_id));
        self.cost_asked_at = now_ms();
        msg
    }
}

/// The tool calls in one logged event. A call arrives in an `assistant`
/// message and its result in a later `user` message.
pub fn tool_calls(event: &Value, calls: &mut Vec<ToolCall>) {
    let blocks = event["message"]["content"].as_array().into_iter().flatten();
    match event["type"].as_str() {
        Some("assistant") => {
            for block in blocks.filter(|b| b["type"] == "tool_use") {
                let Some(id) = block["id"].as_str() else { continue };
                // A message can reach the log more than once.
                if calls.iter().rev().any(|c| c.id == id) {
                    continue;
                }
                calls.push(ToolCall {
                    id: id.to_string(),
                    tool: block["name"].as_str().unwrap_or_default().to_string(),
                    input: block["input"].clone(),
                    output: String::new(),
                });
            }
        }
        Some("user") => {
            for block in blocks.filter(|b| b["type"] == "tool_result") {
                let Some(id) = block["tool_use_id"].as_str() else { continue };
                if let Some(call) = calls.iter_mut().rev().find(|c| c.id == id) {
                    call.output = result_text(&block["content"]);
                }
            }
        }
        _ => {}
    }
}

/// Which moment one of Oak's hook callbacks stands for.
fn hook_moment(request: &Value) -> Option<Moment> {
    if request["subtype"] != "hook_callback" {
        return None;
    }
    let input = &request["input"];
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    match request["callback_id"].as_str()? {
        ON_PROMPT => Some(Moment::Prompt(text(&input["prompt"]))),
        ON_FILE => {
            let tool_input = &input["tool_input"];
            let path = tool_input["file_path"].as_str().or(tool_input["notebook_path"].as_str()).unwrap_or("");
            Some(Moment::File(path.to_string()))
        }
        ON_ANSWER => Some(Moment::Answered(text(&input["tool_name"]))),
        _ => None,
    }
}

impl Harness for Claude {
    fn command(&mut self, spec: &SpawnSpec) -> Result<Command> {
        let bin = program(spec.client)?;
        let mut cmd = Command::new(bin);
        cmd.current_dir(spec.cwd);
        cmd.args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
        ]);
        if let Some(context) = spec.context {
            cmd.args(["--append-system-prompt", context]);
        }
        self.brain = spec.mcp.is_some();
        self.tools_in_band = matches!(spec.mcp, Some(McpServer::InBand));
        if let Some(McpServer::Process { command, args }) = spec.mcp {
            // `--mcp-config` takes several values, so it must be followed by a flag: keep it `=`-joined.
            let config = json!({ "mcpServers": { mcp::SERVER: { "command": command, "args": args } } });
            cmd.arg(format!("--mcp-config={config}"));
        }
        if let Some(id) = spec.resume {
            cmd.args(["--resume", id]);
        }
        if let Some(model) = spec.model {
            cmd.args(["--model", model]);
        }
        if let Some(mode) = spec.permission_mode {
            cmd.args(["--permission-mode", mode]);
        }
        if let Some(effort) = spec.effort {
            cmd.args(["--effort", effort]);
        }
        cmd.args(&spec.client.args);
        client_env(&mut cmd, spec.client);
        Ok(cmd)
    }

    fn on_start(&mut self) -> Vec<Value> {
        let mut request = json!({ "subtype": "initialize" });
        if self.brain {
            // Hooks hosted over this same channel: the harness sends a
            // `hook_callback` request and waits for Oak's answer.
            request["hooks"] = json!({
                "UserPromptSubmit": [{ "hookCallbackIds": [ON_PROMPT] }],
                "PreToolUse": [{ "matcher": "Read|Edit|Write|MultiEdit|NotebookEdit", "hookCallbackIds": [ON_FILE] }],
                "PostToolUse": [{ "matcher": "AskUserQuestion|ExitPlanMode", "hookCallbackIds": [ON_ANSWER] }],
            });
        }
        if self.tools_in_band {
            // An SDK server: the harness hands every message for it to Oak as an `mcp_message` request.
            request["sdkMcpServers"] = json!([mcp::SERVER]);
        }
        let init = json!({ "type": "control_request", "request_id": INIT_ID, "request": request });
        // The cost a resumed session starts from is what a turn's own cost is counted against.
        vec![init, self.get_settings(), self.get_usage(), self.get_cost()]
    }

    fn context_reply(&mut self, request: &Value, context: Option<&str>) -> Option<Value> {
        let output = match context {
            Some(text) => json!({
                "hookSpecificOutput": {
                    "hookEventName": request["request"]["input"]["hook_event_name"],
                    "additionalContext": text,
                },
            }),
            None => json!({}),
        };
        Some(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request["request_id"], "response": output },
        }))
    }

    fn tools_in_band(&self) -> bool {
        true
    }

    fn tools_reply(&mut self, request: &Value, reply: Option<Value>) -> Option<Value> {
        // A notification gets an empty result, as the Agent SDK answers one.
        let reply = reply.unwrap_or_else(|| json!({ "jsonrpc": "2.0", "result": {}, "id": 0 }));
        Some(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request["request_id"], "response": { "mcp_response": reply } },
        }))
    }

    fn user_message(&mut self, text: &str) -> Vec<Value> {
        vec![json!({
            "type": "user",
            "message": { "role": "user", "content": text },
            "parent_tool_use_id": null,
        })]
    }

    fn interrupt(&mut self) -> Option<Value> {
        Some(self.control(json!({ "subtype": "interrupt" })))
    }

    fn ask(&self, request: &Value) -> Ask {
        match request["request"]["tool_name"].as_str() {
            Some("AskUserQuestion") => Ask::Question,
            Some("ExitPlanMode") => Ask::Plan,
            _ => Ask::Permission,
        }
    }

    fn permission_response(&mut self, request: &Value, decision: &Value) -> Value {
        let mut response = decision.clone();
        // An allow must echo the (possibly edited) tool input back.
        if response["behavior"] == "allow" && response.get("updatedInput").is_none() {
            response["updatedInput"] = request["request"]["input"].clone();
        }
        if response["behavior"] == "deny" && response.get("message").is_none() {
            response["message"] = json!("The user declined this action.");
        }
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request["request_id"],
                "response": response,
            },
        })
    }

    fn set_model(&mut self, model: &str) -> Option<Value> {
        Some(self.control(json!({ "subtype": "set_model", "model": model })))
    }

    fn set_permission_mode(&mut self, mode: &str) -> Option<Value> {
        Some(self.control(json!({ "subtype": "set_permission_mode", "mode": mode })))
    }

    fn set_effort(&mut self, effort: &str) -> Option<Value> {
        // The flag layer is what `--effort` writes to; it outranks settings files.
        Some(self.control(json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } })))
    }

    fn refresh(&mut self) -> Option<Value> {
        Some(self.get_settings())
    }

    fn usage(&mut self) -> Option<Value> {
        (!self.no_usage).then(|| self.get_usage())
    }

    fn heard(&mut self, line: &str) -> Vec<Signal> {
        untrusted(line).map(|(directory, held)| Signal::Untrusted { directory, held }).into_iter().collect()
    }

    fn mcp(&mut self, action: &McpAction) -> Option<(String, Value)> {
        let request = match action {
            McpAction::List => json!({ "subtype": "mcp_status" }),
            McpAction::Reconnect { server } => json!({ "subtype": "mcp_reconnect", "serverName": server }),
            McpAction::Toggle { server, enabled } => json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": enabled }),
        };
        let msg = self.control(request);
        let id = format!("oak-{}", self.next_id);
        self.asked.insert(id.clone());
        Some((id, msg))
    }

    fn mcp_servers(&self, answer: &Value) -> Vec<McpServerState> {
        // Oak's own server carries the brain; turning it off here would take the brain from the session.
        let rows = answer["mcpServers"].as_array().into_iter().flatten();
        rows.filter_map(mcp_server).filter(|server| server.name != mcp::SERVER).collect()
    }

    fn save(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }

    fn restore(&mut self, saved: &Value) {
        if let Ok(state) = Self::deserialize(saved) {
            *self = state;
        }
    }

    fn parse(&mut self, event: &Value) -> Parsed {
        let mut signals = Vec::new();
        for (made, tool_use) in self.spotter.spot(event, now_ms()) {
            signals.push(Signal::Made { made, tool_use });
        }
        let mut persist = true;
        let mut forward = true;
        let ty = event["type"].as_str().unwrap_or("");
        let subtype = event["subtype"].as_str().unwrap_or("");
        match ty {
            "system" => match subtype {
                "init" => {
                    if let Some(id) = event["session_id"].as_str() {
                        signals.push(Signal::SessionId(id.to_string()));
                    }
                    signals.push(Signal::TurnStart);
                    signals.push(Signal::Mode {
                        model: event["model"].as_str().map(str::to_string),
                        permission_mode: event["permissionMode"].as_str().map(str::to_string),
                        effort: None,
                    });
                }
                // What the harness is at: waiting for the model, or compacting.
                // Logged, so that a conversation opened in the middle of a turn
                // knows too. While it compacts it repeats itself to say how far
                // the summary has come, and those are only shown.
                "status" => {
                    let compacting = event["status"] == "compacting";
                    persist = !(compacting && self.compacting);
                    self.compacting = compacting;
                    if let Some(mode) = event["permissionMode"].as_str() {
                        signals.push(Signal::Mode { model: None, permission_mode: Some(mode.to_string()), effort: None });
                    }
                }
                "background_tasks_changed" => {
                    persist = false;
                    let n = event["tasks"].as_array().map(|a| a.len()).unwrap_or(0);
                    signals.push(Signal::Background(n));
                }
                "thinking_tokens" => persist = false,
                _ => {}
            },
            // An interrupted turn ends with an error result too.
            "result" => signals.push(Signal::TurnEnd { failed: event["is_error"].as_bool().unwrap_or(false) }),
            // A response of the model came in, so the session has cost more. The
            // turn's result says by how much, but a turn can run for an hour.
            "assistant" => {
                let calls = event["message"]["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use");
                if let Some(stage) = calls.filter_map(|b| stage::of_call(b["name"].as_str().unwrap_or_default(), &b["input"])).next_back() {
                    signals.push(Signal::Doing(stage));
                }
                if !self.no_cost && now_ms().saturating_sub(self.cost_asked_at) >= COST_EVERY_MS {
                    signals.push(Signal::Reply(self.get_cost()));
                }
            }
            // The model's answer as it is written. What it writes is logged
            // when a block of it is whole (`assistant`); that it has started on
            // one is logged here, so that a conversation opened in the middle
            // of a turn shows a thought or a call still being written.
            "stream_event" => persist = event["event"]["type"] == "content_block_start",
            "rate_limit_event" => {
                persist = false;
                if let Some(usage) = event_usage(&event["rate_limit_info"], now_ms()) {
                    signals.push(Signal::Usage { usage, whole: false });
                }
            }
            "keep_alive" => {
                persist = false;
                forward = false;
            }
            "control_request" => {
                let id = event["request_id"].as_str().unwrap_or("").to_string();
                let request = &event["request"];
                let own_tool = request["tool_name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(&format!("mcp__{}__", mcp::SERVER)));
                if request["subtype"] == "can_use_tool" && own_tool {
                    // Oak's own tools only read and write the brain, and what they
                    // write waits for the user's review. They never prompt.
                    persist = false;
                    forward = false;
                    signals.push(Signal::Reply(json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "success",
                            "request_id": id,
                            "response": { "behavior": "allow", "updatedInput": request["input"] },
                        },
                    })));
                } else if request["subtype"] == "can_use_tool" {
                    signals.push(Signal::Permission { id });
                } else if request["subtype"] == "mcp_message" && self.tools_in_band && request["server_name"] == mcp::SERVER {
                    persist = false;
                    forward = false;
                    signals.push(Signal::Tools { request: event.clone(), message: request["message"].clone() });
                } else if let Some(moment) = hook_moment(request) {
                    persist = false;
                    forward = false;
                    let tool_use = request["input"]["tool_use_id"].as_str().map(str::to_string);
                    signals.push(Signal::Ask { request: event.clone(), moment, tool_use });
                } else {
                    // Hooks, SDK MCP servers and the like are not hosted by Oak.
                    // Answer so the harness does not wait forever.
                    persist = false;
                    forward = false;
                    signals.push(Signal::Reply(json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "error",
                            "request_id": id,
                            "error": "not supported by this host",
                        },
                    })));
                }
            }
            "control_cancel_request" => {
                if let Some(id) = event["request_id"].as_str() {
                    signals.push(Signal::PermissionCancelled { id: id.to_string() });
                }
            }
            "control_response" => {
                persist = false;
                let resp = &event["response"];
                if resp["request_id"] == INIT_ID {
                    forward = false;
                    if resp["subtype"] == "success" {
                        signals.push(Signal::Info(resp["response"].clone()));
                    }
                } else if resp["request_id"].as_str().is_some_and(|id| self.quiet.remove(id)) {
                    // A get_settings answer. It holds the user's whole
                    // configuration, which is none of the interface's business,
                    // and an older harness that cannot answer is no error.
                    forward = false;
                    if let Some(effort) = resp["response"]["applied"]["effort"].as_str() {
                        signals.push(Signal::Mode {
                            model: None,
                            permission_mode: None,
                            effort: Some(effort.to_string()),
                        });
                    }
                } else if resp["request_id"].as_str().is_some_and(|id| self.asked.remove(id)) {
                    // The answer is for whoever asked. One about the MCP servers
                    // holds how each is configured, tokens included.
                    forward = false;
                    let answer = match resp["subtype"].as_str() {
                        Some("success") => Ok(resp["response"].clone()),
                        _ => Err(resp["error"].as_str().unwrap_or("the harness refused").to_string()),
                    };
                    signals.push(Signal::Answer { id: resp["request_id"].as_str().unwrap_or_default().to_string(), answer });
                } else if resp["request_id"].as_str().is_some_and(|id| self.asked_cost.remove(id)) {
                    forward = false;
                    match resp["response"]["text"].as_str().and_then(cost_total) {
                        Some(total) if resp["subtype"] == "success" => signals.push(Signal::Cost(total)),
                        // An older harness cannot answer, and a summary Oak cannot read will not get clearer.
                        _ => self.no_cost = true,
                    }
                } else if resp["request_id"].as_str().is_some_and(|id| self.asked_usage.remove(id)) {
                    // Holds the session's totals and the account's billing details;
                    // the interface gets the limits and the month's spend alone.
                    forward = false;
                    let body = &resp["response"];
                    if resp["subtype"] != "success" {
                        // An older harness cannot answer.
                        self.no_usage = true;
                    } else if body["rate_limits_available"] == false {
                        // An account billed by use has no limits: say so once, which
                        // also drops those of an account the client was signed in to before.
                        self.no_usage = true;
                        signals.push(Signal::Usage { usage: Usage { at: now_ms(), ..Usage::default() }, whole: true });
                    } else if body["rate_limits"].is_object() {
                        // When the provider's usage endpoint refuses the call, the harness
                        // answers from what its last responses said: the main limits, without
                        // the endpoint's own list and so without any model's.
                        let whole = body["rate_limits"]["limits"].is_array();
                        signals.push(Signal::Usage { usage: plan_usage(body, now_ms()), whole });
                    }
                    // Limits that apply but could not be read at all leave what was known standing.
                } else if resp["subtype"] == "success" {
                    let body = &resp["response"];
                    let model = body["model"].as_str().map(str::to_string);
                    let mode = body["mode"].as_str().map(str::to_string);
                    if model.is_some() || mode.is_some() {
                        signals.push(Signal::Mode { model, permission_mode: mode, effort: None });
                    }
                }
            }
            _ => {}
        }
        Parsed { persist, forward, signals }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_adapter_taken_up_again_carries_on_where_it_was() {
        let mut claude = Claude { brain: true, ..Claude::default() };
        let sent = claude.on_start();
        let usage = sent.iter().find(|m| m["request"]["subtype"] == "get_usage").unwrap()["request_id"].clone();
        let mut again = Claude::default();
        again.restore(&claude.save());
        assert!(again.brain);
        // Its next request does not reuse an id, and an answer it still waits for stays its own.
        assert_eq!(again.interrupt().unwrap()["request_id"], claude.interrupt().unwrap()["request_id"]);
        let answer = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": usage, "response": {} } });
        assert!(!again.parse(&answer).forward);
        // What cannot be read leaves it as it was.
        again.restore(&json!("not a state"));
        assert!(again.brain);
    }

    #[test]
    fn what_the_harness_is_at_is_logged_but_not_every_word_of_it() {
        let mut claude = Claude::default();
        let status = |status: Value| json!({ "type": "system", "subtype": "status", "status": status });
        let stream = |event: Value| json!({ "type": "stream_event", "event": event, "parent_tool_use_id": null });
        // Each request to the model is one, though they all read the same.
        assert!(claude.parse(&status(json!("requesting"))).persist);
        assert!(claude.parse(&status(json!("requesting"))).persist);
        // Compacting is logged once, and its progress and its end are told from it.
        assert!(claude.parse(&status(json!("compacting"))).persist);
        let progress = claude.parse(&json!({ "type": "system", "subtype": "status", "status": "compacting", "compact_output_chars": 120 }));
        assert!(!progress.persist && progress.forward);
        assert!(claude.parse(&status(Value::Null)).persist);
        assert!(claude.parse(&status(json!("compacting"))).persist);
        // A block of the answer is logged where it starts, not as it grows.
        let start = stream(json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }));
        assert!(claude.parse(&start).persist);
        for event in [
            json!({ "type": "message_start", "message": {} }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_stop" }),
        ] {
            let parsed = claude.parse(&stream(event));
            assert!(!parsed.persist && parsed.forward);
        }
        let tokens = claude.parse(&json!({ "type": "system", "subtype": "thinking_tokens", "estimated_tokens": 50 }));
        assert!(!tokens.persist && tokens.forward);
    }

    #[test]
    fn a_file_hook_asks_for_context_and_names_its_tool_call() {
        let event = json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {
                "subtype": "hook_callback",
                "callback_id": ON_FILE,
                "input": {
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Read",
                    "tool_input": { "file_path": "/p/docs/a.txt" },
                    "tool_use_id": "toolu_1",
                },
            },
        });
        let parsed = Claude::default().parse(&event);
        // Oak answers the hook itself: it is neither logged nor shown as it is.
        assert!(!parsed.persist && !parsed.forward);
        match &parsed.signals[..] {
            [Signal::Ask { moment: Moment::File(path), tool_use, .. }] => {
                assert_eq!(path, "/p/docs/a.txt");
                assert_eq!(tool_use.as_deref(), Some("toolu_1"));
            }
            other => panic!("unexpected signals: {other:?}"),
        }
    }

    /// The id of the usage request among what the adapter sent.
    fn usage_request(sent: &[Value]) -> String {
        let asked = sent.iter().find(|m| m["request"]["subtype"] == "get_usage").expect("asks for usage");
        assert_eq!((&asked["request"]["skip_behaviors"], &asked["request"]["detached"]), (&json!(true), &json!(true)));
        asked["request_id"].as_str().unwrap().to_string()
    }

    fn answer(id: &str, body: Value) -> Value {
        json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": body } })
    }

    #[test]
    fn the_plan_limits_are_asked_for_at_the_start_and_on_request() {
        let mut claude = Claude::default();
        let id = usage_request(&claude.on_start());
        // As a Max account answered on 2026-11-27: no five-hour limit running, one model with its own week.
        let body = json!({
            "session": { "total_cost_usd": 1.5 },
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": null,
                "seven_day": { "utilization": 36, "resets_at": "2026-11-30T11:00:00.576999+00:00" },
                "seven_day_opus": null,
                "model_scoped": [{ "display_name": "Fable", "utilization": 66, "resets_at": "2026-11-30T10:59:59.577133+00:00" }],
                "extra_usage": { "is_enabled": false },
                "limits": [{ "kind": "weekly_all", "percent": 36 }, { "kind": "weekly_scoped", "percent": 66 }],
            },
        });
        let parsed = claude.parse(&answer(&id, body));
        // The answer holds billing details: the interface gets what Oak reads out of it.
        assert!(!parsed.persist && !parsed.forward);
        match &parsed.signals[..] {
            [Signal::Usage { usage, whole: true }] => {
                assert_eq!(usage.plan.as_deref(), Some("max"));
                assert_eq!(
                    usage.windows,
                    [
                        Window { key: "seven_day".into(), model: None, used: 36.0, resets_at: Some(1_796_036_400_576) },
                        Window { key: "model:Fable".into(), model: Some("Fable".into()), used: 66.0, resets_at: Some(1_796_036_399_577) },
                    ]
                );
                // Nothing is billed past the plan while extra usage is off.
                assert_eq!(usage.spend, None);
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        // Oak asks again as the limits move. An answer the harness had to make up from
        // its last responses, the endpoint having refused, names the main limits only.
        let id = usage_request(&[claude.usage().expect("asks again")]);
        let reduced = json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": { "seven_day": { "utilization": 37, "resets_at": "2026-11-30T11:00:00.000Z" } },
        });
        match &claude.parse(&answer(&id, reduced)).signals[..] {
            [Signal::Usage { usage, whole: false }] => {
                assert_eq!(usage.windows, [Window { key: "seven_day".into(), model: None, used: 37.0, resets_at: Some(1_796_036_400_000) }]);
            }
            other => panic!("unexpected signals: {other:?}"),
        }
    }

    #[test]
    fn what_the_account_is_billed_for_use_comes_with_the_limits() {
        let spend = |extra: Value| {
            let mut claude = Claude::default();
            let id = usage_request(&claude.on_start());
            let body = json!({
                "session": {},
                "subscription_type": "enterprise",
                "rate_limits_available": true,
                "rate_limits": { "five_hour": null, "seven_day": null, "extra_usage": extra, "limits": [] },
            });
            let parsed = claude.parse(&answer(&id, body));
            let [Signal::Usage { usage, whole: true }] = &parsed.signals[..] else { panic!("unexpected signals: {:?}", parsed.signals) };
            assert!(usage.windows.is_empty());
            usage.spend.clone()
        };
        let of = |used: f64, limit: Option<f64>, currency: &str| Some(Spend { used, limit, currency: currency.into() });

        // A seat with a monthly cap: the amounts come in cents.
        let capped = json!({ "is_enabled": true, "monthly_limit": 50000, "used_credits": 27140, "utilization": 54, "currency": "usd" });
        assert_eq!(spend(capped), of(271.4, Some(500.0), "USD"));
        // No cap set: what was spent is still known. The currency is dollars unless the answer names one.
        assert_eq!(spend(json!({ "is_enabled": true, "monthly_limit": null, "used_credits": 1240 })), of(12.4, None, "USD"));
        // Yen have no smaller unit, and the answer may say how many places a currency has.
        assert_eq!(spend(json!({ "is_enabled": true, "monthly_limit": 80000, "used_credits": 1500, "currency": "JPY" })), of(1500.0, Some(80000.0), "JPY"));
        let places = json!({ "is_enabled": true, "monthly_limit": 80000, "used_credits": 1500, "currency": "JPY", "decimal_places": 0 });
        assert_eq!(spend(places), of(1500.0, Some(80000.0), "JPY"));
        // As a Max account answered on 2026-12-04, with extra usage off.
        let off = json!({ "is_enabled": false, "monthly_limit": null, "used_credits": null, "utilization": null, "currency": null, "decimal_places": null });
        assert_eq!(spend(off), None);
        // Turned on with nothing counted yet: there is no amount to show.
        assert_eq!(spend(json!({ "is_enabled": true, "monthly_limit": 50000, "used_credits": null })), None);
    }

    #[test]
    fn an_account_without_plan_limits_is_asked_once() {
        let mut claude = Claude::default();
        let id = usage_request(&claude.on_start());
        let body = json!({ "session": {}, "subscription_type": null, "rate_limits_available": false, "rate_limits": null });
        let parsed = claude.parse(&answer(&id, body));
        // It clears what an account the client was signed in to before left behind.
        assert!(matches!(&parsed.signals[..], [Signal::Usage { usage, whole: true }] if usage.windows.is_empty() && usage.plan.is_none()));
        assert!(claude.usage().is_none());

        // A harness too old to answer is not asked again either, and its refusal is not shown.
        let mut old = Claude::default();
        let id = usage_request(&old.on_start());
        let refusal = json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": "unknown request" } });
        let parsed = old.parse(&refusal);
        assert!(!parsed.forward && parsed.signals.is_empty());
        assert!(old.usage().is_none());

        // Limits that apply but could not be read say nothing, and can be asked for again.
        let mut offline = Claude::default();
        let id = usage_request(&offline.on_start());
        let parsed = offline.parse(&answer(&id, json!({ "subscription_type": "max", "rate_limits_available": true, "rate_limits": null })));
        assert!(parsed.signals.is_empty());
        assert!(offline.usage().is_some());
    }

    #[test]
    fn the_cost_so_far_is_asked_for_as_responses_come_in() {
        let mut claude = Claude::default();
        let cost_request = |sent: &[Value]| -> Option<String> {
            let asked = sent.iter().find(|m| m["request"]["subtype"] == "get_session_cost")?;
            asked["request_id"].as_str().map(str::to_string)
        };
        // At the start: what a resumed session has cost already.
        let id = cost_request(&claude.on_start()).expect("asks at the start");
        // As the harness answered on 2026-11-27.
        let summary = "Estimated cost:        $0.0004\nTotal duration (API):  1s\nTotal duration (wall): 1s\nUsage by model:\n    claude-haiku-5-5:  2 input, 301 output ($0.0004)";
        let parsed = claude.parse(&answer(&id, json!({ "text": summary })));
        assert!(!parsed.persist && !parsed.forward);
        assert!(matches!(&parsed.signals[..], [Signal::Cost(total)] if *total == 0.0004));

        // A response of the model moves the count, but it was asked for a moment ago.
        let said = json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "ok" }] } });
        assert!(claude.parse(&said).signals.is_empty());
        claude.cost_asked_at = now_ms() - COST_EVERY_MS;
        let parsed = claude.parse(&said);
        let id = match &parsed.signals[..] {
            [Signal::Reply(asked)] => cost_request(std::slice::from_ref(asked)).expect("asks for the cost"),
            other => panic!("unexpected signals: {other:?}"),
        };
        // The event itself is still logged and shown.
        assert!(parsed.persist && parsed.forward);

        // A harness that cannot say is not asked again.
        let refusal = json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": "unknown request" } });
        let parsed = claude.parse(&refusal);
        assert!(!parsed.forward && parsed.signals.is_empty());
        claude.cost_asked_at = 0;
        assert!(claude.parse(&said).signals.is_empty());
    }

    #[test]
    fn the_total_is_read_from_the_cost_summary() {
        assert_eq!(cost_total("Estimated cost:        $0.0004\nTotal duration (API):  1s"), Some(0.0004));
        assert_eq!(cost_total("Total cost:            $1,234.56\nTotal duration (API): 2h"), Some(1234.56));
        // The total, not a model's share further down.
        assert_eq!(cost_total("Session\nEstimated cost: $31.03\n    claude-opus-5-5: 1k input ($30.00)"), Some(31.03));
        assert_eq!(cost_total("Total duration (API):  1s\nUsage: 0 input"), None);
        assert_eq!(cost_total("Estimated cost: unknown ($)"), None);
        assert_eq!(cost_total(""), None);
    }

    #[test]
    fn a_rate_limit_event_updates_the_limits_it_names() {
        // As the harness sent it on 2026-11-27.
        let event = json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed",
                "resetsAt": 1796036400,
                "rateLimitType": "seven_day",
                "isUsingOverage": false,
                "unifiedWindows": {
                    "seven_day": { "utilization": 0.35, "resetsAt": 1796036400, "status": "allowed" },
                    "seven_day_overage_included": { "utilization": 0.66, "resetsAt": 1796036400 },
                },
            },
        });
        let parsed = Claude::default().parse(&event);
        assert!(!parsed.persist);
        match &parsed.signals[..] {
            [Signal::Usage { usage, whole: false }] => {
                assert_eq!(usage.plan, None);
                // The per-model limit comes without its model's name, so it waits for the next whole answer.
                assert_eq!(usage.windows, [Window { key: "seven_day".into(), model: None, used: 35.0, resets_at: Some(1_796_036_400_000) }]);
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        // An API-key session's events name no limits.
        let bare = json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed" } });
        assert!(Claude::default().parse(&bare).signals.is_empty());
    }

    #[test]
    fn a_plan_is_made_when_it_is_put_to_the_user() {
        let event = json!({
            "type": "control_request",
            "request_id": "r3",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "ExitPlanMode",
                "tool_use_id": "toolu_9",
                "input": { "plan": "# Plan\n1. do it" },
            },
        });
        let parsed = Claude::default().parse(&event);
        assert!(parsed.signals.iter().any(|s| matches!(
            s,
            Signal::Made { made: Made::Plan { text }, tool_use } if text.starts_with("# Plan") && tool_use.as_deref() == Some("toolu_9")
        )));
        // The request still waits for the user's answer.
        assert!(parsed.signals.iter().any(|s| matches!(s, Signal::Permission { id } if id == "r3")));
    }

    #[test]
    fn what_a_tool_wrote_or_showed_is_tied_to_its_call() {
        let mut spotter = Spotter::default();
        let call = |id: &str, name: &str, path: &str| {
            json!({
                "type": "assistant",
                "message": { "content": [{ "type": "tool_use", "id": id, "name": name, "input": { "file_path": path } }] },
            })
        };
        assert!(spotter.spot(&call("t1", "Write", "/tmp/a.md"), 10).is_empty());
        assert!(spotter.spot(&call("t2", "Edit", "/tmp/a.md"), 10).is_empty());
        assert!(spotter.spot(&call("t3", "Read", "/tmp/shot.png"), 10).is_empty());
        assert!(spotter.spot(&call("t4", "Write", "/tmp/b.md"), 10).is_empty());
        let result = |id: &str, content: Value, structured: Value, is_error: bool| {
            json!({
                "type": "user",
                "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error }] },
                "tool_use_result": structured,
            })
        };
        let wrote = spotter.spot(&result("t1", json!("ok"), json!({ "type": "create", "filePath": "/tmp/a.md", "content": "# A" }), false), 20);
        assert_eq!(
            wrote,
            [(Made::File { path: "/tmp/a.md".into(), wrote: Wrote::Created, content: Some("# A".into()) }, Some("t1".into()))]
        );
        // An edit reports the file as it was and what was swapped, which gives the file as it is.
        let report = json!({ "filePath": "/tmp/a.md", "originalFile": "# A\nold old", "oldString": "old", "newString": "new", "replaceAll": false });
        let changed = spotter.spot(&result("t2", json!("ok"), report, false), 20);
        assert_eq!(
            changed,
            [(Made::File { path: "/tmp/a.md".into(), wrote: Wrote::Edited, content: Some("# A\nnew old".into()) }, Some("t2".into()))]
        );
        assert_eq!(edited(&json!({ "originalFile": "a a", "oldString": "a", "newString": "b", "replaceAll": true })).as_deref(), Some("b b"));
        assert_eq!(edited(&json!({ "filePath": "/tmp/a.md" })), None);
        let image = json!([{ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" } }]);
        let shown = spotter.spot(&result("t3", image, json!({ "type": "image" }), false), 20);
        assert_eq!(
            shown,
            [(
                Made::Image { path: Some("/tmp/shot.png".into()), media_type: "image/png".into(), data: "AAAA".into(), tool: "Read".into() },
                Some("t3".into())
            )]
        );
        // A call that failed made nothing.
        assert!(spotter.spot(&result("t4", json!("denied"), json!("denied"), true), 20).is_empty());
    }

    #[test]
    fn a_shell_command_says_which_files_it_names_and_when_it_ran() {
        let mut spotter = Spotter::default();
        let call = json!({
            "type": "assistant",
            "message": { "content": [{
                "type": "tool_use", "id": "t1", "name": "Bash",
                "input": { "command": "node /tmp/run/drive.mjs > /tmp/run/out.json" },
            }] },
        });
        assert!(spotter.spot(&call, 1000).is_empty());
        // Also when it failed: it may have written files on its way.
        let result = json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "exit 1", "is_error": true }] },
        });
        assert_eq!(
            spotter.spot(&result, 4000),
            [(
                Made::Shell { paths: vec!["/tmp/run/drive.mjs".into(), "/tmp/run/out.json".into()], since: 1000, until: 4000 },
                Some("t1".into())
            )]
        );
    }

    #[test]
    fn what_is_held_back_for_want_of_trust_is_read_from_stderr() {
        // As Claude Code 2.1.332 said them on 2026-12-16, started in a linked worktree of /srv/app.
        let rules = "Ignoring 1 permissions.allow entry from .claude/settings.json: this workspace has not been trusted. Run Claude Code interactively here once and accept the trust dialog, or set projects[\"/srv/app\"].hasTrustDialogAccepted: true in /home/me/.claude.json.";
        let helper = "MCP server 'tracker': headersHelper not run \u{2014} this workspace has no persisted trust; accept the trust dialog here once interactively, or set projects[\"/srv/app\"].hasTrustDialogAccepted in /home/me/.claude.json.";
        let mut claude = Claude::default();
        match &claude.heard(rules)[..] {
            [Signal::Untrusted { directory, held }] => {
                assert_eq!(directory.as_deref(), Some("/srv/app"));
                assert_eq!(held, "Ignoring 1 permissions.allow entry from .claude/settings.json");
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        match &claude.heard(helper)[..] {
            [Signal::Untrusted { directory, held }] => {
                assert_eq!(directory.as_deref(), Some("/srv/app"));
                assert_eq!(held, "MCP server 'tracker': headersHelper not run");
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        // Started in a home directory, it names no folder: its trust is never kept.
        let home = "MCP server 'tracker': headersHelper not run \u{2014} this workspace has no persisted trust; not available to a session rooted at the home directory without a person present (home trust is session-only): run Claude Code interactively here and accept the trust dialog for that session, or work from a project directory you have trusted.";
        assert!(matches!(&claude.heard(home)[..], [Signal::Untrusted { directory: None, held }] if held.starts_with("MCP server 'tracker'")));
        // Anything else it says there is not about trust.
        for line in ["", "Warning: no stdin data received in 3s", "this workspace has not been trusted", "certificate not trusted"] {
            assert!(claude.heard(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn a_yes_to_trust_is_told_to_a_process_started_for_it() {
        let client = Client {
            id: "claude".into(),
            name: "Claude".into(),
            kind: "claude".into(),
            command: "claude".into(),
            args: vec![],
            env: Default::default(),
            // On a host the program is found there, not looked up here.
            host_id: Some("server".into()),
        };
        let Asking { command, stdin, answer } = trust(&client, "/srv/app").unwrap();
        let args: Vec<String> = command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        // Nothing of the folder runs for it, and it leaves no conversation behind.
        assert!(args.iter().any(|a| a == "--safe-mode") && args.iter().any(|a| a == "--no-session-persistence"));
        let request: Value = serde_json::from_str(stdin.trim_end()).unwrap();
        assert_eq!(request["request"], json!({ "subtype": "initialize", "workspaceTrust": { "accepted": true, "directory": "/srv/app" } }));
        let said = |recorded: Value| {
            let mut body = json!({ "commands": [], "pid": 7 });
            if !recorded.is_null() {
                body["workspace_trust_recorded"] = recorded;
            }
            let hook = json!({ "type": "system", "subtype": "hook_started" });
            let answer = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": TRUST_ID, "response": body } });
            format!("{hook}\n{answer}\n")
        };
        assert_eq!(answer(&said(json!(true))), Some(json!(true)));
        // The home directory's trust is never kept, and an older harness does not know the word.
        let refused = trust(&client, "/home/me").unwrap().answer;
        assert_eq!(refused(&said(json!(false))), Some(json!(false)));
        let old = trust(&client, "/srv/app").unwrap().answer;
        assert_eq!(old(&said(Value::Null)), Some(json!(false)));
        let silent = trust(&client, "/srv/app").unwrap().answer;
        assert_eq!(silent("not json\n"), None);
    }

    #[test]
    fn the_mcp_servers_are_asked_for_and_changed_for_the_interface() {
        let mut claude = Claude::default();
        let (id, asked) = claude.mcp(&McpAction::List).unwrap();
        assert_eq!((&asked["request_id"], &asked["request"]), (&json!(id), &json!({ "subtype": "mcp_status" })));
        // As Claude Code 2.1.332 answered on 2026-12-16, with Oak's own server among them.
        let body = json!({ "mcpServers": [
            { "name": "oak", "status": "connected", "scope": "dynamic", "tools": [{ "name": "brain_search" }] },
            { "name": "files", "status": "connected", "serverInfo": { "name": "files", "version": "0.1" },
              "config": { "type": "stdio", "command": "python3", "args": ["serve.py"] }, "transport": "stdio", "scope": "project", "source": "project",
              "tools": [{ "name": "hello", "annotations": {} }] },
            { "name": "tracker", "status": "failed", "error": "Dynamic Client Registration rejected (HTTP 401): ",
              "config": { "type": "http", "url": "https://tracker.example/mcp", "headers": { "Authorization": "Bearer secret" } },
              "transport": "http", "urlHost": "tracker.example", "scope": "project", "source": "project" },
        ] });
        let parsed = claude.parse(&answer(&id, body.clone()));
        // It holds how each server is configured: only whoever asked gets it.
        assert!(!parsed.persist && !parsed.forward);
        let [Signal::Answer { id: answered, answer: Ok(got) }] = &parsed.signals[..] else { panic!("{:?}", parsed.signals) };
        assert_eq!((answered, got), (&id, &body));
        let servers = claude.mcp_servers(got);
        assert_eq!(
            servers,
            [
                McpServerState {
                    name: "files".into(),
                    status: "connected".into(),
                    error: None,
                    scope: Some("project".into()),
                    transport: Some("stdio".into()),
                    tools: vec!["hello".into()],
                },
                McpServerState {
                    name: "tracker".into(),
                    status: "failed".into(),
                    error: Some("Dynamic Client Registration rejected (HTTP 401): ".into()),
                    scope: Some("project".into()),
                    transport: Some("http".into()),
                    tools: vec![],
                },
            ]
        );
        assert!(!serde_json::to_string(&servers).unwrap().contains("secret"));

        // A server that cannot be reached again says why, and that is the answer.
        let (id, asked) = claude.mcp(&McpAction::Reconnect { server: "tracker".into() }).unwrap();
        assert_eq!(asked["request"], json!({ "subtype": "mcp_reconnect", "serverName": "tracker" }));
        let refusal = json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": "connection refused" } });
        let parsed = claude.parse(&refusal);
        assert!(!parsed.forward);
        assert!(matches!(&parsed.signals[..], [Signal::Answer { answer: Err(why), .. }] if why == "connection refused"));
        let (_, asked) = claude.mcp(&McpAction::Toggle { server: "files".into(), enabled: false }).unwrap();
        assert_eq!(asked["request"], json!({ "subtype": "mcp_toggle", "serverName": "files", "enabled": false }));
    }

    #[test]
    fn a_prompt_hook_has_no_tool_call() {
        let event = json!({
            "type": "control_request",
            "request_id": "r2",
            "request": { "subtype": "hook_callback", "callback_id": ON_PROMPT, "input": { "prompt": "hello" } },
        });
        let parsed = Claude::default().parse(&event);
        assert!(matches!(&parsed.signals[..], [Signal::Ask { moment: Moment::Prompt(p), tool_use: None, .. }] if p == "hello"));
    }
    #[test]
    fn oak_serves_its_tools_over_the_channel_when_asked_to() {
        let client = Client {
            id: "server-claude".into(),
            name: "Claude on server".into(),
            kind: "claude".into(),
            command: "claude".into(),
            args: vec![],
            env: Default::default(),
            host_id: Some("server".into()),
        };
        let spec = |mcp| SpawnSpec { client: &client, cwd: "/srv/app", resume: None, model: None, permission_mode: None, effort: None, context: None, mcp };
        let mut claude = Claude::default();
        let cmd = claude.command(&spec(Some(&McpServer::InBand))).unwrap();
        // No server to start: the harness learns of it as it starts.
        assert!(!cmd.as_std().get_args().any(|a| a.to_string_lossy().starts_with("--mcp-config")));
        let start = claude.on_start();
        assert_eq!(start[0]["request"]["sdkMcpServers"], json!(["oak"]));
        assert!(start[0]["request"]["hooks"].is_object());

        let list = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" });
        let event = json!({ "type": "control_request", "request_id": "m1", "request": { "subtype": "mcp_message", "server_name": "oak", "message": list } });
        let parsed = claude.parse(&event);
        assert!(!parsed.persist && !parsed.forward);
        let [Signal::Tools { request, message }] = &parsed.signals[..] else { panic!("{:?}", parsed.signals) };
        assert_eq!(message, &list);
        let reply = json!({ "jsonrpc": "2.0", "id": 3, "result": { "tools": [] } });
        let answer = claude.tools_reply(request, Some(reply.clone())).unwrap();
        assert_eq!(answer["response"], json!({ "subtype": "success", "request_id": "m1", "response": { "mcp_response": reply } }));
        // A notification is acknowledged the way the Agent SDK does.
        let ack = claude.tools_reply(request, None).unwrap();
        assert_eq!(ack["response"]["response"]["mcp_response"], json!({ "jsonrpc": "2.0", "result": {}, "id": 0 }));

        // Another server's messages, or Oak's when it does not serve them here, are refused.
        let other = json!({ "type": "control_request", "request_id": "m2", "request": { "subtype": "mcp_message", "server_name": "else", "message": list } });
        assert!(matches!(&claude.parse(&other).signals[..], [Signal::Reply(r)] if r["response"]["subtype"] == "error"));
        let mut local = Claude::default();
        let server = McpServer::Process { command: "/usr/bin/oak".into(), args: vec!["mcp".into()] };
        let cmd = local.command(&spec(Some(&server))).unwrap();
        assert!(cmd.as_std().get_args().any(|a| a.to_string_lossy().starts_with("--mcp-config=")));
        assert!(local.on_start()[0]["request"]["sdkMcpServers"].is_null());
        assert!(matches!(&local.parse(&event).signals[..], [Signal::Reply(r)] if r["response"]["subtype"] == "error"));
    }
}
