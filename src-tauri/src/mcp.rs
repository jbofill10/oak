//! Oak's own tool server, through which harnesses reach the project brain.
//!
//! Harnesses load MCP servers as stdio subprocesses, but the brain lives in
//! the running app. So the server has two halves: `oak mcp` is a small stdio
//! process the harness starts, which copies bytes to and from a unix socket,
//! and the app answers the JSON-RPC on the other end, where it knows which
//! session is asking. One implementation serves every harness. A harness on
//! a host has no `oak` to start, so Claude Code there passes the same
//! messages over its own stdio instead (`McpServer::InBand`).

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::hub::Hub;

/// The name harnesses know the server by. Claude Code calls its tools
/// `mcp__oak__<tool>`.
pub const SERVER: &str = "oak";

pub fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join("oak.sock")
}

fn tools() -> Value {
    let strings = |description: &str| json!({ "type": "array", "items": { "type": "string" }, "description": description });
    json!([
        {
            "name": "brain_search",
            "description": "Search the project brain: decisions, constraints, findings and facts about this project that the code does not show. Give a file or directory path to get what governs it, a few words to search by meaning (including alternatives that were rejected), or both. Call it before you work in an unfamiliar area or change how something is done.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "A few words, or an entry ID such as B-12." },
                    "path": { "type": "string", "description": "A file or directory, relative to the project root." },
                    "subject": { "type": "string", "description": "Limit the search to one subject." }
                }
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "brain_subject",
            "description": "Everything the project brain knows about one subject, such as a component of this project or an external service it depends on: its overview, where it lives, and its constraints, decisions, findings and facts. Call it without a name to list the subjects.",
            "inputSchema": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "Subject name or alias. Omit to list all subjects." } }
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "brain_get",
            "description": "One brain entry in full: the statement, the reasoning, the alternatives that were rejected, its scope and where it came from.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string", "description": "Entry ID, such as B-12." } },
                "required": ["id"]
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "brain_record",
            "description": "Propose an entry for the project brain. Record what a capable agent reading only the code would get wrong or have to rediscover: a choice between real alternatives and its reason, a rule the user states, an approach that failed and why, a non-obvious behaviour of an external service. Do not record what the code, the diff or the docs already show, or the progress of your task. Entries wait for the user's review unless they carry the user's own words as quote. For a fact or finding you verified in this session, pass proof so the user can check it at a glance. Only a few proposals per turn are kept, so record the ones that matter. Do not ask the user whether to record: they review proposals in the brain.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": crate::brain::KINDS,
                        "description": "decision: a choice between real alternatives. constraint: a rule that must hold. finding: something learned the hard way, such as an approach that failed. fact: how something works that the code here cannot show, mostly about external services. overview: the short description of one subject."
                    },
                    "statement": { "type": "string", "description": "One sentence that stands on its own, at most 240 characters. An overview may run to 1200. It is for the next agent: precise, in the code's terms." },
                    "brief": { "type": "string", "description": "The entry for the user who reviews it, at most 400 characters: what it means for someone using the project, what they would see, keep or lose. Plain words, no file, function or field names. Required, except for an overview or when quote carries the user's own words." },
                    "instead": { "type": "string", "description": "For a decision: what it was chosen over, in plain words the user can weigh, such as \"keeping closed tabs hidden so they can be reopened\". Required for a decision." },
                    "affects": { "type": "string", "enum": crate::brain::AFFECTS, "description": "What it touches. behavior: what someone using the project sees or can do. data: what is kept, deleted or sent. process: how work on the project is done. internals: only how the code is arranged, with none of the others changing." },
                    "why": { "type": "string", "description": "The reason, constraint or evidence behind it. Required for decisions and constraints." },
                    "rejected": strings("Alternatives that were considered, each with why it lost, such as \"sqlite: no concurrent writers\"."),
                    "scope": strings("Paths or globs, relative to the project root, that this governs. Omit when it applies project-wide."),
                    "subjects": strings("Names of the subjects this is about. A subject must exist: see brain_subject and brain_define_subject."),
                    "topics": strings("A few words and synonyms someone might search for this by."),
                    "basis": { "type": "string", "enum": ["user_said", "evidence", "judgment"], "description": "What it rests on: the user's words, something you verified, or your own judgment." },
                    "reversibility": { "type": "string", "enum": ["easy", "costly"], "description": "How hard it would be to undo work that relied on this." },
                    "evidence": { "type": "string", "description": "What it was verified against: a command and its output, a test, a file and line, a spec." },
                    "proof": strings("Lines of tool output from this session that show it, copied exactly as the tool printed them: a whole line, or a few lines in a row, per item. Oak finds the call each came from and shows the user that command and its output beside the entry. An item that is in no tool output is refused."),
                    "quote": { "type": "string", "description": "The user's exact words from this session that state this. Oak checks them against what the user typed." },
                    "supersedes": { "type": "string", "description": "ID of the entry this replaces, [user] entries included. Pass it as soon as you find that entry wrong or out of date, or your work makes it so. The old entry stays in force until the user accepts this one." }
                },
                "required": ["kind", "statement", "affects", "basis", "reversibility"]
            }
        },
        {
            "name": "brain_revise",
            "description": "Reword a brain entry that still waits for review, or give it a brief or proof, for instance when the user asks for it to be clearer or to see what it rests on. Pass only the fields to change. An accepted entry is not revised: record its replacement with brain_record and supersedes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Entry ID, such as B-12." },
                    "statement": { "type": "string" },
                    "brief": { "type": "string", "description": "The entry for the user who reviews it: what it means for someone using the project, in plain words with no file, function or field names." },
                    "instead": { "type": "string", "description": "For a decision: what it was chosen over, in plain words." },
                    "affects": { "type": "string", "enum": crate::brain::AFFECTS },
                    "why": { "type": "string" },
                    "kind": { "type": "string", "enum": crate::brain::KINDS },
                    "rejected": strings("Replaces the list of rejected alternatives."),
                    "scope": strings("Replaces the scope."),
                    "subjects": strings("Replaces the subjects."),
                    "topics": strings("Replaces the search words."),
                    "evidence": { "type": "string" },
                    "proof": strings("Replaces the proof: lines of tool output from this session, copied exactly as printed.")
                },
                "required": ["id"]
            }
        },
        {
            "name": "brain_define_subject",
            "description": "Define a subject that brain entries can be tagged with: a distinct component of this project, or an external service it depends on. Check brain_subject first and reuse an existing subject when one fits. Calling it again with the same name updates the subject.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Short name, such as billing-service." },
                    "description": { "type": "string", "description": "One line saying what it is, at most 160 characters." },
                    "paths": strings("Where it lives in this project, as paths or globs. Omit for an external subject."),
                    "aliases": strings("Other names it goes by."),
                    "external": { "type": "boolean", "description": "True when its code is not in this project." },
                    "distinct": { "type": "boolean", "description": "Set to true to confirm this differs from a similarly named subject." }
                },
                "required": ["name", "description"]
            }
        },
        {
            "name": "brain_retract",
            "description": "Withdraw a brain entry you proposed that turned out wrong or not worth keeping. Entries the user accepted can only be retracted by the user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["id", "reason"]
            }
        }
    ])
}

/// Oak's reply to one JSON-RPC message from a session, None for a notification.
pub async fn answer(hub: &Arc<Hub>, session: &str, message: &Value) -> Option<Value> {
    let id = message.get("id").filter(|id| !id.is_null())?.clone();
    let reply = |result: Value| Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    match message["method"].as_str()? {
        "initialize" => reply(json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            "instructions": "The project brain kept by Oak. The \"Project brain\" section of your instructions says when to read it and when to add to it.",
        })),
        "ping" => reply(json!({})),
        "tools/list" => reply(json!({ "tools": tools() })),
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or("");
            let (text, failed) = hub.brain_tool(session, name, &message["params"]["arguments"]).await;
            reply(json!({ "content": [{ "type": "text", "text": text }], "isError": failed }))
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {other}") },
        })),
    }
}

async fn serve(hub: Arc<Hub>, stream: tokio::net::UnixStream) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    // The shim says which session it belongs to before any JSON-RPC.
    let Ok(Some(hello)) = lines.next_line().await else { return };
    let hello = serde_json::from_str::<Value>(&hello).unwrap_or_default();
    // Oak started again on this data directory: open the window instead.
    if hello["show"] == true {
        hub.show_window();
        let _ = write.write_all(b"{\"shown\":true}\n").await;
        return;
    }
    let session = hello["session"].as_str().unwrap_or_default().to_string();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(response) = answer(&hub, &session, &message).await else { continue };
        let Ok(mut bytes) = serde_json::to_vec(&response) else { continue };
        bytes.push(b'\n');
        if write.write_all(&bytes).await.is_err() {
            break;
        }
    }
}

/// Listen for shims. Binds before returning, so a session spawned right after
/// startup already finds the socket. Returns None when the socket cannot be
/// created; sessions then run without the brain.
pub fn start(hub: &Arc<Hub>, data_dir: &Path) -> Option<PathBuf> {
    let path = socket_path(data_dir);
    let _ = std::fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path)
        .and_then(|l| l.set_nonblocking(true).map(|_| l))
        .map_err(|e| eprintln!("oak: the brain is off, cannot listen on {}: {e}", path.display()))
        .ok()?;
    let hub = hub.clone();
    crate::util::spawn(async move {
        let Ok(listener) = tokio::net::UnixListener::from_std(listener) else { return };
        while let Ok((stream, _)) = listener.accept().await {
            crate::util::spawn(serve(hub.clone(), stream));
        }
    });
    Some(path)
}

/// Copy bytes as they arrive, flushing each read. `std::io::copy` stalled
/// here: Codex sends two messages back to back, and the second did not reach
/// the app until stdin closed, so the server never finished starting.
pub(crate) fn pump(mut from: impl std::io::Read, mut to: impl std::io::Write) {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to.write_all(&buffer[..n]).and_then(|_| to.flush()).is_err() {
                    break;
                }
            }
        }
    }
}

/// Ask an Oak already running on this data directory to open its window.
/// False when none answers, such as a socket left behind by a crash.
#[cfg(feature = "desktop")]
pub fn wake(data_dir: &Path) -> bool {
    use std::io::{BufRead, Write};
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(socket_path(data_dir)) else { return false };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    if writeln!(stream, "{}", json!({ "show": true })).is_err() {
        return false;
    }
    let mut reply = String::new();
    std::io::BufReader::new(stream).read_line(&mut reply).is_ok() && reply.contains("shown")
}

/// `oak mcp --socket <path> --session <id>`: the stdio half. Passes each
/// JSON-RPC line from stdin to the app's socket and each reply back to
/// stdout, for as long as the harness runs.
///
/// The harness outlives Oak (`keeper.rs`), so the app's end may go away
/// while it runs, when Oak quits or restarts. The shim then connects again
/// once there is an Oak to connect to, and sends again what it had not had
/// an answer to, so a tool call in flight gets its answer late rather than
/// never. Oak answers each message on its own, so a new connection needs no
/// handshake beyond saying which session it is.
pub fn shim(args: &[String]) -> i32 {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::Mutex;

    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let (Some(socket), Some(session)) = (value("--socket"), value("--session")) else {
        eprintln!("usage: oak mcp --socket <path> --session <id>");
        return 2;
    };
    let hello = format!("{}\n", json!({ "session": session }));
    // The connection now, if there is one, and the requests not answered yet, by id.
    let link: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
    let waiting: Arc<Mutex<std::collections::BTreeMap<String, String>>> = Arc::default();

    {
        let (link, waiting) = (link.clone(), waiting.clone());
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if !line.ends_with('\n') {
                    line.push('\n');
                }
                if let Some(id) = request_id(&line) {
                    waiting.lock().unwrap().insert(id, line.clone());
                }
                let mut link = link.lock().unwrap();
                if let Some(stream) = link.as_mut() {
                    if stream.write_all(line.as_bytes()).is_err() {
                        // Sent again once connected again, if it was a request.
                        *link = None;
                    }
                }
            }
            // The harness is gone, and so is the reason for the shim.
            std::process::exit(0);
        });
    }

    let mut said_down = false;
    loop {
        let stream = match UnixStream::connect(&socket) {
            Ok(stream) => stream,
            Err(e) => {
                if !said_down {
                    eprintln!("oak mcp: waiting for Oak ({socket}: {e})");
                    said_down = true;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
        };
        said_down = false;
        let Ok(mut up) = stream.try_clone() else { continue };
        {
            // Held while the unanswered go out again, so that a new request does not get ahead of them.
            let mut link = link.lock().unwrap();
            let again: Vec<String> = waiting.lock().unwrap().values().cloned().collect();
            if up.write_all(hello.as_bytes()).is_err() || again.iter().any(|line| up.write_all(line.as_bytes()).is_err()) {
                continue;
            }
            *link = Some(up);
        }
        let mut lines = std::io::BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match lines.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // An answer to a request sent twice is passed on once.
            if let Some(id) = reply_id(&line) {
                if waiting.lock().unwrap().remove(&id).is_none() {
                    continue;
                }
            }
            let mut stdout = std::io::stdout().lock();
            if stdout.write_all(line.as_bytes()).and_then(|_| stdout.flush()).is_err() {
                return 0;
            }
        }
        *link.lock().unwrap() = None;
    }
}

/// The id of a JSON-RPC request, which waits for an answer.
fn request_id(line: &str) -> Option<String> {
    let message: Value = serde_json::from_str(line).ok()?;
    message.get("method")?;
    message.get("id").filter(|id| !id.is_null()).map(Value::to_string)
}

/// The id of a JSON-RPC reply.
fn reply_id(line: &str) -> Option<String> {
    let message: Value = serde_json::from_str(line).ok()?;
    if message.get("method").is_some() {
        return None;
    }
    message.get("id").filter(|id| !id.is_null()).map(Value::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shim_tells_requests_from_their_answers() {
        assert_eq!(request_id(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{}}"#).as_deref(), Some("3"));
        assert_eq!(request_id(r#"{"jsonrpc":"2.0","id":"a","method":"ping"}"#).as_deref(), Some("\"a\""));
        // A notification waits for nothing.
        assert_eq!(request_id(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), None);
        assert_eq!(reply_id(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#).as_deref(), Some("3"));
        assert_eq!(reply_id(r#"{"jsonrpc":"2.0","id":"a","error":{"code":-32601}}"#).as_deref(), Some("\"a\""));
        assert_eq!(reply_id(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call"}"#), None);
        assert_eq!(reply_id("not json"), None);
    }
}
