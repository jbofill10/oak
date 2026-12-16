//! Codex adapter.
//!
//! Runs `codex app-server`, which speaks newline-delimited JSON-RPC over
//! stdio. One process hosts one thread (Codex's word for a conversation). Like
//! the Claude adapter this keeps the harness in charge: Oak starts turns,
//! answers approval requests and renders the items Codex reports.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::process::Command;

use super::{result_text, Asking, Harness, McpServer, Parsed, Question, Signal, SpawnSpec, Spotted, ToolCall, Usage, Window};
use crate::artifacts::{shell_paths, Made, Wrote};
use crate::mcp;
use crate::stage;
use crate::store::program;
use crate::util::{new_id, now_ms};

/// `codex exec` with an output schema. Codex takes the schema from a file and
/// writes its final message to another, so both live in the scratch directory.
pub fn ask(question: &Question) -> Result<Asking> {
    let bin = program(question.client)?;
    let id = new_id();
    let schema = question.dir.join(format!("ask-{id}.schema.json"));
    let output = question.dir.join(format!("ask-{id}.json"));
    std::fs::write(&schema, question.schema.to_string())?;
    let mut command = Command::new(bin);
    command.args(["exec", "--skip-git-repo-check", "--ephemeral", "--sandbox", "read-only", "--color", "never"]);
    command.args(["-c", "model_reasoning_effort=\"low\""]);
    command.arg("--output-schema").arg(&schema);
    command.arg("--output-last-message").arg(&output);
    command.arg("-");
    for (k, v) in &question.client.env {
        command.env(k, v);
    }
    Ok(Asking {
        command,
        stdin: format!("{}\n\n{}", question.system, question.prompt),
        answer: Box::new(move |_stdout| {
            let text = std::fs::read_to_string(&output).ok();
            let _ = std::fs::remove_file(&schema);
            let _ = std::fs::remove_file(&output);
            serde_json::from_str(text?.trim()).ok()
        }),
    })
}

/// Reads finished items for what the agent made: a plan, files it added or
/// changed, a picture it looked at, what a command left behind.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Spotter {
    /// When each command that is still running started, in ms.
    started: HashMap<String, u64>,
}

impl Spotter {
    /// `at` is when the event happened, in ms.
    pub fn spot(&mut self, event: &Value, at: u64) -> Vec<Spotted> {
        let item = &event["params"]["item"];
        let id = item["id"].as_str().unwrap_or("");
        match event["method"].as_str() {
            Some("item/started") if item["type"] == "commandExecution" => {
                self.started.insert(id.to_string(), at);
                Vec::new()
            }
            Some("item/completed") => {
                let since = self.started.remove(id).unwrap_or(at);
                let mut out = spot(item);
                let names = item["command"].as_str().filter(|_| item["type"] == "commandExecution").map(shell_paths);
                if let Some(paths) = names.filter(|paths| !paths.is_empty()) {
                    out.push((Made::Shell { paths, since, until: at }, Some(id.to_string())));
                }
                out
            }
            _ => Vec::new(),
        }
    }
}

/// What one finished item says was made, leaving aside what takes timing to tell.
fn spot(item: &Value) -> Vec<Spotted> {
    let mut out = Vec::new();
    let tool_use = item["id"].as_str().map(str::to_string);
    match item["type"].as_str() {
        Some("plan") => {
            if let Some(text) = item["text"].as_str().filter(|t| !t.trim().is_empty()) {
                out.push((Made::Plan { text: text.to_string() }, tool_use));
            }
        }
        Some("fileChange") if item["status"] == "completed" => {
            for change in item["changes"].as_array().into_iter().flatten() {
                let Some(path) = change["path"].as_str() else { continue };
                let diff = change["diff"].as_str().unwrap_or("");
                let (wrote, content) = match change["kind"]["type"].as_str() {
                    // A new file's diff is its content, unless Codex sent it as hunks.
                    Some("add") => (Wrote::Created, (!diff.starts_with("@@ ")).then(|| diff.to_string())),
                    Some("update") => (Wrote::Edited, None),
                    _ => continue,
                };
                out.push((Made::File { path: path.to_string(), wrote, content }, tool_use.clone()));
            }
        }
        Some("imageView") => {
            if let Some(path) = item["path"].as_str() {
                let made = Made::Image {
                    path: Some(path.to_string()),
                    media_type: "image/png".into(),
                    data: String::new(),
                    tool: "imageView".into(),
                };
                out.push((made, tool_use));
            }
        }
        _ => {}
    }
    out
}

#[derive(Serialize, Deserialize)]
enum Request {
    Initialize,
    /// `resumed` is true when the thread was resumed rather than started.
    Thread { resumed: bool },
    Turn,
    /// Words put into the running turn, kept to send as a turn of their own
    /// should that turn be over by the time Codex reads them.
    Steer(String),
    Models,
    /// Where the account's plan limits stand.
    Limits,
    Other,
}

/// Where the plan's limits stand, from a rate-limit snapshot. Codex names a
/// limit by how long its period is.
fn limits_usage(snapshot: &Value, at: u64) -> Usage {
    let windows = ["primary", "secondary"]
        .into_iter()
        .filter_map(|slot| {
            let window = &snapshot[slot];
            let used = window["usedPercent"].as_f64()?;
            let key = match window["windowDurationMins"].as_u64() {
                Some(300) => "five_hour".to_string(),
                Some(10080) => "seven_day".to_string(),
                Some(mins) if mins % 1440 == 0 => format!("{}d", mins / 1440),
                Some(mins) if mins % 60 == 0 => format!("{}h", mins / 60),
                Some(mins) => format!("{mins}m"),
                None => slot.to_string(),
            };
            let resets_at = window["resetsAt"].as_u64().map(|seconds| seconds * 1000);
            Some(Window { key, model: None, used, resets_at })
        })
        .collect();
    Usage { plan: snapshot["planType"].as_str().map(str::to_string), windows, spend: None, at }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Codex {
    next_id: u64,
    requests: HashMap<u64, Request>,
    cwd: String,
    resume: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    /// Developer instructions for the thread: the project brain.
    context: Option<String>,
    effort: Option<String>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    /// Prompts sent before the thread exists.
    queued: Vec<String>,
    /// Words to steer a turn with that Codex was asked to start but has not
    /// said it started yet.
    early_steers: Vec<String>,
    spotter: Spotter,
}

/// The tool calls in one logged event. Codex reports a finished call as one
/// item that holds both what was asked and what came back.
pub fn tool_calls(event: &Value, calls: &mut Vec<ToolCall>) {
    if event["method"] != "item/completed" {
        return;
    }
    let item = &event["params"]["item"];
    let Some(id) = item["id"].as_str() else { return };
    let (tool, input, output) = match item["type"].as_str() {
        Some("commandExecution") => (
            "Bash".to_string(),
            json!({ "command": item["command"] }),
            item["aggregatedOutput"].as_str().unwrap_or_default().to_string(),
        ),
        Some("mcpToolCall") => (
            format!("mcp__{}__{}", item["server"].as_str().unwrap_or_default(), item["tool"].as_str().unwrap_or_default()),
            item["arguments"].clone(),
            result_text(&item["result"]["content"]),
        ),
        _ => return,
    };
    calls.push(ToolCall { id: id.to_string(), tool, input, output });
}

/// Oak's permission modes for Codex, as (approval policy, sandbox mode).
fn policy(mode: Option<&str>) -> (&'static str, &'static str) {
    match mode {
        Some("untrusted") => ("untrusted", "workspace-write"),
        Some("never") => ("never", "workspace-write"),
        Some("read-only") => ("on-request", "read-only"),
        _ => ("on-request", "workspace-write"),
    }
}

fn sandbox_policy(sandbox: &str) -> Value {
    if sandbox == "read-only" {
        json!({ "type": "readOnly", "networkAccess": false })
    } else {
        json!({
            "type": "workspaceWrite",
            "writableRoots": [],
            "networkAccess": false,
            "excludeTmpdirEnvVar": false,
            "excludeSlashTmp": false,
        })
    }
}

impl Codex {
    fn request(&mut self, kind: Request, method: &str, params: Value) -> Value {
        self.next_id += 1;
        self.requests.insert(self.next_id, kind);
        json!({ "id": self.next_id, "method": method, "params": params })
    }

    fn open_thread(&mut self) -> Value {
        let (approval, sandbox) = policy(self.mode.as_deref());
        let mut params = json!({ "cwd": self.cwd, "approvalPolicy": approval, "sandbox": sandbox });
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        if let Some(context) = &self.context {
            params["developerInstructions"] = json!(context);
        }
        match self.resume.clone() {
            Some(thread_id) => {
                params["threadId"] = json!(thread_id);
                self.request(Request::Thread { resumed: true }, "thread/resume", params)
            }
            None => self.request(Request::Thread { resumed: false }, "thread/start", params),
        }
    }

    fn start_turn(&mut self, thread_id: &str, text: &str) -> Value {
        let (approval, sandbox) = policy(self.mode.as_deref());
        let mut params = json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": text, "text_elements": [] }],
            "approvalPolicy": approval,
            "sandboxPolicy": sandbox_policy(sandbox),
        });
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &self.effort {
            params["effort"] = json!(effort);
        }
        self.request(Request::Turn, "turn/start", params)
    }

    fn steer_turn(&mut self, thread_id: &str, turn_id: &str, text: &str) -> Value {
        // Refused when that turn is no longer the one running.
        self.request(
            Request::Steer(text.to_string()),
            "turn/steer",
            json!({
                "threadId": thread_id,
                "expectedTurnId": turn_id,
                "input": [{ "type": "text", "text": text, "text_elements": [] }],
            }),
        )
    }

    /// Steer the turn that has just started with the words that waited for it.
    fn release_early_steers(&mut self, parsed: &mut Parsed) {
        let (Some(thread_id), Some(turn_id)) = (self.thread_id.clone(), self.turn_id.clone()) else { return };
        for text in std::mem::take(&mut self.early_steers) {
            let steer = self.steer_turn(&thread_id, &turn_id, &text);
            parsed.signals.push(Signal::Reply(steer));
        }
    }

    fn on_response(&mut self, event: &Value, parsed: &mut Parsed) {
        let Some(kind) = event["id"].as_u64().and_then(|id| self.requests.remove(&id)) else {
            return;
        };
        let failed = event.get("error").is_some();
        let result = &event["result"];
        match kind {
            Request::Initialize => {
                parsed.signals.push(Signal::Reply(json!({ "method": "initialized" })));
                let open = self.open_thread();
                parsed.signals.push(Signal::Reply(open));
                let models = self.request(Request::Models, "model/list", json!({}));
                parsed.signals.push(Signal::Reply(models));
                let limits = self.request(Request::Limits, "account/rateLimits/read", Value::Null);
                parsed.signals.push(Signal::Reply(limits));
            }
            Request::Thread { resumed } if failed => {
                if resumed {
                    // The thread is gone. Start a new one and let the UI say so.
                    self.resume = None;
                    let open = self.open_thread();
                    parsed.signals.push(Signal::Reply(open));
                    parsed.forward = true;
                    parsed.persist = true;
                } else {
                    parsed.forward = true;
                    parsed.persist = true;
                    if !self.queued.is_empty() {
                        self.queued.clear();
                        parsed.signals.push(Signal::TurnEnd { failed: true });
                    }
                }
            }
            Request::Thread { .. } => {
                if let Some(id) = result["thread"]["id"].as_str() {
                    self.thread_id = Some(id.to_string());
                    parsed.signals.push(Signal::SessionId(id.to_string()));
                    for text in std::mem::take(&mut self.queued) {
                        let turn = self.start_turn(id, &text);
                        parsed.signals.push(Signal::Reply(turn));
                    }
                }
                // A thread has no effort of its own until a turn sets one, so
                // only report the harness's when Oak is not about to override it.
                let effort = match &self.effort {
                    Some(_) => None,
                    None => result["reasoningEffort"].as_str().map(str::to_string),
                };
                parsed.signals.push(Signal::Mode {
                    model: result["model"].as_str().map(str::to_string),
                    permission_mode: None,
                    effort,
                });
            }
            Request::Turn => {
                if failed {
                    parsed.forward = true;
                    parsed.persist = true;
                    parsed.signals.push(Signal::TurnEnd { failed: true });
                    // Words meant for the turn that never started make one of their own.
                    let early = std::mem::take(&mut self.early_steers);
                    if !early.is_empty() {
                        if let Some(thread_id) = self.thread_id.clone() {
                            let turn = self.start_turn(&thread_id, &early.join("\n\n"));
                            parsed.signals.push(Signal::Reply(turn));
                        }
                    }
                } else if let Some(id) = result["turn"]["id"].as_str() {
                    self.turn_id = Some(id.to_string());
                    self.release_early_steers(parsed);
                }
            }
            // The turn ended before the words reached it: they start the next one.
            Request::Steer(text) if failed => {
                if let Some(thread_id) = self.thread_id.clone() {
                    let turn = self.start_turn(&thread_id, &text);
                    parsed.signals.push(Signal::Reply(turn));
                }
            }
            Request::Steer(_) => {}
            Request::Models => {
                let models: Vec<Value> = result["data"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter(|m| !m["hidden"].as_bool().unwrap_or(false))
                            .map(|m| {
                                let efforts: Vec<Value> = m["supportedReasoningEfforts"]
                                    .as_array()
                                    .map(|list| list.iter().map(|e| e["reasoningEffort"].clone()).collect())
                                    .unwrap_or_default();
                                json!({
                                    "value": m["model"],
                                    "displayName": m["displayName"],
                                    "description": m["description"],
                                    "supportsEffort": !efforts.is_empty(),
                                    "supportedEffortLevels": efforts,
                                    "defaultEffort": m["defaultReasoningEffort"],
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                parsed.signals.push(Signal::Info(json!({ "models": models, "commands": [] })));
            }
            Request::Limits => {
                // An account billed by use has none to read, which is no error to show.
                if !failed && result["rateLimits"].is_object() {
                    let usage = limits_usage(&result["rateLimits"], now_ms());
                    parsed.signals.push(Signal::Usage { usage, whole: true });
                }
            }
            Request::Other => {
                if failed {
                    parsed.forward = true;
                }
            }
        }
    }
}

impl Harness for Codex {
    fn command(&mut self, spec: &SpawnSpec) -> Result<Command> {
        let bin = program(spec.client)?;
        self.cwd = spec.cwd.to_string();
        self.resume = spec.resume.map(str::to_string);
        self.model = spec.model.map(str::to_string);
        self.mode = spec.permission_mode.map(str::to_string);
        self.context = spec.context.map(str::to_string);
        self.effort = spec.effort.map(str::to_string);
        let mut cmd = Command::new(bin);
        cmd.current_dir(spec.cwd);
        cmd.arg("app-server");
        if let Some(McpServer::Process { command, args }) = spec.mcp {
            // Config overrides are TOML; a JSON string or array of strings is valid TOML too.
            let key = format!("mcp_servers.{}", mcp::SERVER);
            cmd.args(["-c", &format!("{key}.command={}", json!(command))]);
            cmd.args(["-c", &format!("{key}.args={}", json!(args))]);
        }
        cmd.args(&spec.client.args);
        for (k, v) in &spec.client.env {
            cmd.env(k, v);
        }
        Ok(cmd)
    }

    fn on_start(&mut self) -> Vec<Value> {
        let init = self.request(
            Request::Initialize,
            "initialize",
            json!({
                "clientInfo": { "name": "oak", "title": "Oak", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": null,
            }),
        );
        vec![init]
    }

    fn user_message(&mut self, text: &str) -> Vec<Value> {
        match self.thread_id.clone() {
            Some(thread_id) => vec![self.start_turn(&thread_id, text)],
            None => {
                self.queued.push(text.to_string());
                vec![]
            }
        }
    }

    fn steer(&mut self, text: &str) -> Vec<Value> {
        let starting = self.requests.values().any(|r| matches!(r, Request::Turn));
        match (self.thread_id.clone(), self.turn_id.clone()) {
            (Some(thread_id), Some(turn_id)) => vec![self.steer_turn(&thread_id, &turn_id, text)],
            // A second `turn/start` would race the first: the words wait for it.
            (Some(_), None) if starting => {
                self.early_steers.push(text.to_string());
                vec![]
            }
            _ => self.user_message(text),
        }
    }

    fn interrupt(&mut self) -> Option<Value> {
        let (thread_id, turn_id) = (self.thread_id.clone()?, self.turn_id.clone()?);
        Some(self.request(
            Request::Other,
            "turn/interrupt",
            json!({ "threadId": thread_id, "turnId": turn_id }),
        ))
    }

    fn permission_response(&mut self, request: &Value, decision: &Value) -> Value {
        let offered = request["params"]["availableDecisions"].as_array();
        let offers = |name: &str| offered.map(|list| list.iter().any(|d| d == name)).unwrap_or(true);
        let answer = if decision["behavior"] == "allow" {
            // "Always allow" options carry the exact decision Codex offered.
            match decision["updatedPermissions"][0].get("decision") {
                Some(d) if !d.is_null() => d.clone(),
                _ => json!("accept"),
            }
        } else if offers("decline") {
            json!("decline")
        } else {
            json!("cancel")
        };
        json!({ "id": request["id"], "result": { "decision": answer } })
    }

    fn inline_context(&self) -> bool {
        // Codex has no hook Oak can host, so brain updates ride on the prompt.
        self.context.is_some()
    }

    fn set_model(&mut self, model: &str) -> Option<Value> {
        // Applied as an override on the next turn.
        self.model = Some(model.to_string());
        None
    }

    fn set_permission_mode(&mut self, mode: &str) -> Option<Value> {
        self.mode = Some(mode.to_string());
        None
    }

    fn set_effort(&mut self, effort: &str) -> Option<Value> {
        // Applied as an override on the next turn.
        self.effort = Some(effort.to_string());
        None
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
        let mut parsed = Parsed { persist: false, forward: false, signals: Vec::new() };
        let method = event["method"].as_str();
        let has_id = event.get("id").is_some_and(|id| !id.is_null());
        match (method, has_id) {
            (None, true) => self.on_response(event, &mut parsed),
            // A request from Codex that waits for an answer.
            (Some(method), true) => {
                let id = event["id"].to_string();
                if method == "item/commandExecution/requestApproval" || method == "item/fileChange/requestApproval" {
                    parsed.persist = true;
                    parsed.forward = true;
                    parsed.signals.push(Signal::Permission { id });
                } else if method == "mcpServer/elicitation/request"
                    && event["params"]["serverName"] == mcp::SERVER
                    && event["params"]["_meta"]["codex_approval_kind"] == "mcp_tool_call"
                {
                    // Codex asks before a tool that is not read-only. Oak's own tools
                    // only write proposals to the brain, so they never prompt.
                    parsed.signals.push(Signal::Reply(json!({
                        "id": event["id"],
                        "result": { "action": "accept", "content": {} },
                    })));
                } else {
                    parsed.signals.push(Signal::Reply(json!({
                        "id": event["id"],
                        "error": { "code": -32601, "message": "not supported by this host" },
                    })));
                }
            }
            (Some(method), false) => match method {
                "turn/started" => {
                    self.turn_id = event["params"]["turn"]["id"].as_str().map(str::to_string);
                    parsed.signals.push(Signal::TurnStart);
                    self.release_early_steers(&mut parsed);
                }
                "turn/completed" => {
                    self.turn_id = None;
                    parsed.persist = true;
                    parsed.forward = true;
                    let failed = matches!(event["params"]["turn"]["status"].as_str(), Some("failed" | "interrupted"));
                    parsed.signals.push(Signal::TurnEnd { failed });
                }
                "serverRequest/resolved" => {
                    parsed.persist = true;
                    parsed.forward = true;
                    let id = event["params"]["requestId"].to_string();
                    parsed.signals.push(Signal::PermissionCancelled { id });
                }
                "item/started" | "item/completed" | "error" => {
                    parsed.persist = true;
                    parsed.forward = true;
                    if method == "item/started" {
                        let item = &event["params"]["item"];
                        let stage = match item["type"].as_str() {
                            Some("commandExecution") => item["command"].as_str().and_then(stage::of_command),
                            Some("fileChange") => Some("dev"),
                            _ => None,
                        };
                        parsed.signals.extend(stage.map(Signal::Doing));
                    }
                    for (made, tool_use) in self.spotter.spot(event, now_ms()) {
                        parsed.signals.push(Signal::Made { made, tool_use });
                    }
                }
                "thread/tokenUsage/updated" => parsed.forward = true,
                // Sent as a turn goes, with only the limits that moved.
                "account/rateLimits/updated" => {
                    let usage = limits_usage(&event["params"]["rateLimits"], now_ms());
                    if !usage.windows.is_empty() {
                        parsed.signals.push(Signal::Usage { usage, whole: false });
                    }
                }
                m if m.ends_with("/delta") || m.ends_with("Delta") => parsed.forward = true,
                _ => {}
            },
            (None, false) => {}
        }
        parsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_adapter_taken_up_again_knows_its_thread() {
        let mut codex = Codex { thread_id: Some("thr_1".into()), turn_id: Some("turn_1".into()), ..Codex::default() };
        let init = codex.on_start().remove(0);
        let mut again = Codex::default();
        again.restore(&codex.save());
        // A prompt goes to the same thread, and the answer to a request still open is read as before.
        assert_eq!(again.user_message("hi")[0]["params"]["threadId"], "thr_1");
        assert_eq!(again.interrupt().unwrap()["params"]["turnId"], "turn_1");
        assert!(again.requests.values().any(|r| matches!(r, Request::Initialize)));
        assert!(again.requests.contains_key(&init["id"].as_u64().unwrap()));
    }

    #[test]
    fn the_plan_limits_are_read_at_the_start_and_followed_as_they_move() {
        let mut codex = Codex::default();
        let init = codex.on_start().remove(0);
        let parsed = codex.parse(&json!({ "id": init["id"], "result": {} }));
        let read = parsed
            .signals
            .iter()
            .find_map(|s| match s {
                Signal::Reply(msg) if msg["method"] == "account/rateLimits/read" => Some(msg.clone()),
                _ => None,
            })
            .expect("reads the limits");
        // As a Plus account answered on 2026-11-27.
        let answer = json!({ "id": read["id"], "result": { "rateLimits": {
            "limitId": "codex",
            "primary": { "usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1795857832 },
            "secondary": { "usedPercent": 1, "windowDurationMins": 10080, "resetsAt": 1796136790 },
            "planType": "plus",
        } } });
        let parsed = codex.parse(&answer);
        assert!(!parsed.persist && !parsed.forward);
        match &parsed.signals[..] {
            [Signal::Usage { usage, whole: true }] => {
                assert_eq!(usage.plan.as_deref(), Some("plus"));
                assert_eq!(
                    usage.windows,
                    [
                        Window { key: "five_hour".into(), model: None, used: 0.0, resets_at: Some(1_795_857_832_000) },
                        Window { key: "seven_day".into(), model: None, used: 1.0, resets_at: Some(1_796_136_790_000) },
                    ]
                );
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        // A rolling update names only what moved, and other period lengths name themselves.
        let update = json!({ "method": "account/rateLimits/updated", "params": { "rateLimits": {
            "primary": { "usedPercent": 7, "windowDurationMins": 1440, "resetsAt": null },
            "secondary": null,
            "planType": null,
        } } });
        match &codex.parse(&update).signals[..] {
            [Signal::Usage { usage, whole: false }] => {
                assert_eq!(usage.plan, None);
                assert_eq!(usage.windows, [Window { key: "1d".into(), model: None, used: 7.0, resets_at: None }]);
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        // An account billed by use has no limits to read: nothing is said and nothing is shown.
        let mut metered = Codex::default();
        let init = metered.on_start().remove(0);
        let parsed = metered.parse(&json!({ "id": init["id"], "result": {} }));
        let read = parsed.signals.iter().find_map(|s| match s {
            Signal::Reply(msg) if msg["method"] == "account/rateLimits/read" => Some(msg["id"].clone()),
            _ => None,
        });
        let parsed = metered.parse(&json!({ "id": read.unwrap(), "error": { "code": -32600, "message": "not signed in with ChatGPT" } }));
        assert!(!parsed.forward && parsed.signals.is_empty());
    }

    #[test]
    fn words_sent_mid_turn_steer_it_and_start_the_next_one_when_too_late() {
        let mut codex = Codex { thread_id: Some("th".into()), ..Codex::default() };
        // No turn runs: the words start one.
        let start = codex.steer("first").remove(0);
        assert_eq!(start["method"], "turn/start");
        // Until Codex says the turn started, more words wait for it, then steer it.
        assert!(codex.steer("early").is_empty());
        let started = codex.parse(&json!({ "method": "turn/started", "params": { "turn": { "id": "t1" } } }));
        match &started.signals[..] {
            [Signal::TurnStart, Signal::Reply(msg)] => {
                assert_eq!(msg["method"], "turn/steer");
                assert_eq!(msg["params"]["expectedTurnId"], "t1");
                assert_eq!(msg["params"]["input"][0]["text"], "early");
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        assert!(codex.parse(&json!({ "id": start["id"], "result": { "turn": { "id": "t1" } } })).signals.is_empty());
        let steer = codex.steer("and also this").remove(0);
        assert_eq!(steer["method"], "turn/steer");
        assert_eq!(steer["params"]["expectedTurnId"], "t1");
        assert_eq!(steer["params"]["input"][0]["text"], "and also this");
        // The turn ended before Codex read them, so they go as the next turn.
        let parsed = codex.parse(&json!({ "id": steer["id"], "error": { "code": -32600, "message": "no active turn" } }));
        match &parsed.signals[..] {
            [Signal::Reply(msg)] => {
                assert_eq!(msg["method"], "turn/start");
                assert_eq!(msg["params"]["input"][0]["text"], "and also this");
            }
            other => panic!("unexpected signals: {other:?}"),
        }
        // A stopped turn is not one that finished its work.
        let ended = |status: &str| json!({ "method": "turn/completed", "params": { "turn": { "id": "t1", "status": status } } });
        assert!(matches!(&codex.parse(&ended("interrupted")).signals[..], [Signal::TurnEnd { failed: true }]));
        assert!(matches!(&codex.parse(&ended("completed")).signals[..], [Signal::TurnEnd { failed: false }]));
    }

    #[test]
    fn finished_items_say_what_was_made() {
        let mut spotter = Spotter::default();
        let mut spot = |event: &Value| spotter.spot(event, 50);
        let done = |item: Value| json!({ "method": "item/completed", "params": { "item": item } });
        let plan = spot(&done(json!({ "type": "plan", "id": "i1", "text": "1. look\n2. fix" })));
        assert_eq!(plan, [(Made::Plan { text: "1. look\n2. fix".into() }, Some("i1".into()))]);
        let changes = spot(&done(json!({
            "type": "fileChange",
            "id": "i2",
            "status": "completed",
            "changes": [
                { "path": "/tmp/report.md", "kind": { "type": "add" }, "diff": "# Report\n" },
                { "path": "/work/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "@@ -1 +1 @@\n-a\n+b\n" },
                { "path": "/work/old.rs", "kind": { "type": "delete" }, "diff": "" },
            ],
        })));
        assert_eq!(
            changes,
            [
                (Made::File { path: "/tmp/report.md".into(), wrote: Wrote::Created, content: Some("# Report\n".into()) }, Some("i2".into())),
                (Made::File { path: "/work/a.rs".into(), wrote: Wrote::Edited, content: None }, Some("i2".into())),
            ]
        );
        // A change the user declined made nothing, and neither does an item that only started.
        assert!(spot(&done(json!({ "type": "fileChange", "id": "i3", "status": "declined", "changes": [] }))).is_empty());
        assert!(spot(&json!({ "method": "item/started", "params": { "item": { "type": "plan", "id": "i4", "text": "x" } } })).is_empty());
    }

    #[test]
    fn a_command_says_which_files_it_names_and_when_it_ran() {
        let mut spotter = Spotter::default();
        let item = json!({ "type": "commandExecution", "id": "c1", "command": "/usr/bin/bash -lc 'python3 /tmp/run/plot.py'", "status": "completed" });
        assert!(spotter.spot(&json!({ "method": "item/started", "params": { "item": item } }), 100).is_empty());
        assert_eq!(
            spotter.spot(&json!({ "method": "item/completed", "params": { "item": item } }), 900),
            [(Made::Shell { paths: vec!["/usr/bin/bash".into(), "/tmp/run/plot.py".into()], since: 100, until: 900 }, Some("c1".into()))]
        );
    }
}
