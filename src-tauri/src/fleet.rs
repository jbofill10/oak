//! One window over several daemons.
//!
//! Every machine keeps its own sessions: this computer's daemon is the app,
//! and each host that was given one runs its own (`handover.rs`). The
//! window still sees one list of projects and sessions and calls one set of
//! commands. This is how the two meet: which daemon a call is for
//! (`subject`, `Owners`), how a host's daemon reads a call made of the
//! window's view and how its answer reads back (`outbound`, `inbound`), and
//! how the states of all of them become the one the window is shown (`own`,
//! `merge`).
//!
//! To its own daemon a host is "this machine": its projects and clients have
//! no host. In the window they are that host's, by the id the host has on
//! this computer. Sessions and projects keep their ids everywhere, and a
//! host's daemon makes its own ids from the host's (`Store::own_id`), so
//! nothing here renames one; what goes by an id another machine already
//! uses is left out of the window rather than mixed up with it.

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// What a call is about, which decides the daemon that answers it.
#[derive(Debug, PartialEq)]
pub enum Subject {
    /// The state: this computer's, with what every host's daemon keeps put in.
    State,
    /// Every daemon answers with a list, and the lists are joined.
    Each,
    /// Every daemon is told the same; this computer's answers.
    Told,
    /// Sessions by id, each asked of the daemon that keeps it.
    Sessions(Vec<String>),
    Session(String),
    Project(String),
    Client(String),
    /// A machine: a host by its id, or this computer.
    Machine(Option<String>),
    /// This computer's daemon alone.
    Here,
}

/// What the call `cmd` with `args` is about.
pub fn subject(cmd: &str, args: &Value) -> Subject {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let host = |value: &Value| value.as_str().filter(|id| !id.is_empty()).map(str::to_string);
    match cmd {
        "get_state" => Subject::State,
        "search" | "discover" => Subject::Each,
        "save_settings" => Subject::Told,
        "session_git" => {
            Subject::Sessions(args["ids"].as_array().map(|ids| ids.iter().map(text).collect()).unwrap_or_default())
        }
        "remove_project" | "rename_project" => Subject::Project(text(&args["id"])),
        "repo_info" | "reorder_sessions" => Subject::Project(text(&args["projectId"])),
        "create_session" => Subject::Project(text(&args["req"]["project_id"])),
        "delete_client" | "set_default_client" => Subject::Client(text(&args["id"])),
        "save_client" => Subject::Machine(host(&args["client"]["host_id"])),
        "add_project" | "list_dir" => Subject::Machine(host(&args["hostId"])),
        "save_host" | "remove_host" | "host_hold" | "host_release" | "host_part" | "host_cede" => Subject::Here,
        _ if cmd.starts_with("brain_") => Subject::Project(text(&args["projectId"])),
        // Everything else is about one conversation.
        _ => Subject::Session(text(&args["id"])),
    }
}

/// How long an id a daemon just made is remembered as that daemon's, until
/// what the daemon says it keeps has caught up with it.
const NOTED_FOR: Duration = Duration::from_secs(30);

/// Which host's daemon keeps each session, project and client. What none of
/// them keeps is this computer's.
#[derive(Default)]
pub struct Owners {
    sessions: HashMap<String, String>,
    projects: HashMap<String, String>,
    clients: HashMap<String, String>,
    /// Ids from a daemon's answers, with the host and when: a session just
    /// made is called on before the daemon's state has been read again.
    noted: HashMap<String, (String, Instant)>,
}

impl Owners {
    /// The host whose daemon keeps what a call is about, or None for this computer's.
    pub fn of(&self, subject: &Subject) -> Option<String> {
        let (kept, id) = match subject {
            Subject::Session(id) => (&self.sessions, id),
            Subject::Project(id) => (&self.projects, id),
            Subject::Client(id) => (&self.clients, id),
            _ => return None,
        };
        kept.get(id).or_else(|| self.noted.get(id).map(|(host, _)| host)).cloned()
    }

    /// The host whose daemon keeps a session.
    pub fn of_session(&self, id: &str) -> Option<String> {
        self.sessions.get(id).or_else(|| self.noted.get(id).map(|(host, _)| host)).cloned()
    }

    /// A host's daemon keeps what `part` lists (`own`), and no longer what it listed before.
    pub fn keep(&mut self, host: &str, part: &Value) {
        let ids = |key: &str| -> Vec<String> {
            part[key].as_array().map(|list| list.iter().filter_map(|item| item["id"].as_str().map(str::to_string)).collect()).unwrap_or_default()
        };
        for (kept, key) in [(&mut self.sessions, "sessions"), (&mut self.projects, "projects"), (&mut self.clients, "clients")] {
            kept.retain(|_, owner| owner != host);
            kept.extend(ids(key).into_iter().map(|id| (id, host.to_string())));
        }
        self.noted.retain(|_, (_, at)| at.elapsed() < NOTED_FOR);
    }

    /// A host's daemon answered `cmd` with something it made, or with the
    /// session it started for the call: its id is that daemon's.
    pub fn note(&mut self, host: &str, cmd: &str, reply: &Value) {
        let id = match cmd {
            "create_session" | "create_tab" | "add_project" | "save_client" => reply["id"].as_str(),
            "brain_take_up" | "brain_revise" => reply.as_str(),
            _ => None,
        };
        if let Some(id) = id {
            self.noted.insert(id.to_string(), (host.to_string(), Instant::now()));
        }
    }

    /// The host is no longer one whose daemon this app shows.
    pub fn forget(&mut self, host: &str) {
        for kept in [&mut self.sessions, &mut self.projects, &mut self.clients] {
            kept.retain(|_, owner| owner != host);
        }
        self.noted.retain(|_, (owner, _)| owner != host);
    }
}

/// A host's client as the window names it: with the host's name, as the
/// clients of a host run from this computer are named ("Claude on server").
fn shown_name(name: &str, host_name: &str) -> String {
    let suffix = format!(" on {host_name}");
    if name.ends_with(&suffix) {
        name.to_string()
    } else {
        format!("{name}{suffix}")
    }
}

/// The same client as its own daemon names it.
fn plain_name(name: &str, host_name: &str) -> String {
    name.strip_suffix(&format!(" on {host_name}")).unwrap_or(name).to_string()
}

/// A call as a host's own daemon takes it: what names the host in the
/// window's view is that daemon's own machine.
pub fn outbound(cmd: &str, mut args: Value, host_name: &str) -> Value {
    match cmd {
        "add_project" | "list_dir" => args["hostId"] = Value::Null,
        "save_client" => {
            let name = plain_name(args["client"]["name"].as_str().unwrap_or_default(), host_name);
            args["client"]["name"] = json!(name);
            args["client"]["host_id"] = Value::Null;
        }
        // Pull requests are looked up on this computer, with the user's own `gh`.
        "session_git" => args["forge"] = json!(false),
        _ => {}
    }
    args
}

/// A host's daemon's answer as the window reads it.
pub fn inbound(cmd: &str, mut reply: Value, host_id: &str, host_name: &str) -> Value {
    match cmd {
        "add_project" => reply["host_id"] = json!(host_id),
        "save_client" => to_host_client(&mut reply, host_id, host_name),
        "discover" => {
            for client in reply.as_array_mut().into_iter().flatten() {
                to_host_client(client, host_id, host_name);
            }
        }
        _ => {}
    }
    reply
}

fn to_host_client(client: &mut Value, host_id: &str, host_name: &str) {
    if client.is_object() {
        client["name"] = json!(shown_name(client["name"].as_str().unwrap_or_default(), host_name));
        client["host_id"] = json!(host_id);
    }
}

/// The entries of the object at `key` whose key passes `keep`.
fn picked(state: &Value, key: &str, keep: impl Fn(&str) -> bool) -> Value {
    let kept: Map<String, Value> =
        state[key].as_object().map(|map| map.iter().filter(|(id, _)| keep(id.as_str())).map(|(id, value)| (id.clone(), value.clone())).collect()).unwrap_or_default();
    Value::Object(kept)
}

/// What a host's daemon keeps for its own machine, out of the state it
/// answered with, as the window shows it: its projects and clients are the
/// host's, by the id and name the host has on this computer. While the
/// daemon is out of reach this is what it last said, and its projects are
/// marked so. What it keeps for other machines is not this app's to show.
pub fn own(state: &Value, host_id: &str, host_name: &str, connected: bool) -> Value {
    let list = |key: &str| state[key].as_array().cloned().unwrap_or_default();
    let id_of = |item: &Value| item["id"].as_str().unwrap_or_default().to_string();
    let mut projects = Vec::new();
    for mut project in list("projects").into_iter().filter(|p| p["host_id"].is_null()) {
        project["host_id"] = json!(host_id);
        if !connected {
            project["reachable"] = json!(false);
        }
        projects.push(project);
    }
    let project_ids: HashSet<String> = projects.iter().map(id_of).collect();
    let sessions: Vec<Value> =
        list("sessions").into_iter().filter(|s| project_ids.contains(s["project_id"].as_str().unwrap_or_default())).collect();
    let session_ids: HashSet<String> = sessions.iter().map(id_of).collect();
    let mut clients = Vec::new();
    for mut client in list("clients").into_iter().filter(|c| c["host_id"].is_null()) {
        to_host_client(&mut client, host_id, host_name);
        clients.push(client);
    }
    let client_ids: HashSet<String> = clients.iter().map(id_of).collect();
    json!({
        "projects": projects,
        "sessions": sessions,
        "clients": clients,
        "default_client_id": state["default_client_id"],
        "statuses": picked(state, "statuses", |id| session_ids.contains(id)),
        "client_info": picked(state, "client_info", |id| client_ids.contains(id)),
        "client_usage": picked(state, "client_usage", |id| client_ids.contains(id)),
        "brain_pending": picked(state, "brain_pending", |id| project_ids.contains(id)),
    })
}

/// This computer's state with what each host's daemon keeps (`own`) put in,
/// which is what the window is shown. A project, session or client of a host
/// that goes by an id already there is left out, with what belongs to it.
pub fn merge(mut state: Value, parts: &[(String, Value)]) -> Value {
    for (host, part) in parts {
        let mut left_out: HashSet<String> = HashSet::new();
        let mut came: HashSet<String> = HashSet::new();
        for key in ["projects", "clients", "sessions"] {
            let known: HashSet<String> =
                state[key].as_array().map(|list| list.iter().filter_map(|item| item["id"].as_str().map(str::to_string)).collect()).unwrap_or_default();
            let Some(list) = state[key].as_array_mut() else { continue };
            for item in part[key].as_array().into_iter().flatten() {
                let id = item["id"].as_str().unwrap_or_default().to_string();
                // A session of a project that was left out has nowhere to be listed.
                let orphan = key == "sessions" && left_out.contains(item["project_id"].as_str().unwrap_or_default());
                if id.is_empty() || known.contains(&id) || orphan {
                    left_out.insert(id);
                } else {
                    came.insert(id);
                    list.push(item.clone());
                }
            }
        }
        for key in ["statuses", "client_info", "client_usage", "brain_pending"] {
            let Some(map) = state[key].as_object_mut() else { continue };
            for (id, value) in part[key].as_object().into_iter().flatten() {
                if came.contains(id) {
                    map.insert(id.clone(), value.clone());
                }
            }
        }
        // The host's default client is the one its daemon starts sessions on.
        let default = part["default_client_id"].as_str().filter(|id| came.contains(*id));
        if let Some(known) = state["hosts"].as_array_mut().and_then(|hosts| hosts.iter_mut().find(|h| h["id"] == host.as_str())) {
            known["default_client_id"] = json!(default);
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This computer's state: one host that keeps its own sessions, one run from here.
    fn here() -> Value {
        json!({
            "home": "/home/me",
            "clients": [
                { "id": "claude", "name": "Claude", "kind": "claude", "host_id": null },
                { "id": "pi-codex", "name": "Codex on pi", "kind": "codex", "host_id": "pi" },
            ],
            "default_client_id": "claude",
            "hosts": [
                { "id": "server", "name": "big box", "destination": "me@server", "daemon": true, "default_client_id": null },
                { "id": "pi", "name": "pi", "destination": "pi@pi", "daemon": false, "default_client_id": "pi-codex" },
            ],
            "projects": [
                { "id": "home", "name": "Home", "home": true, "host_id": null, "reachable": true },
                { "id": "pix", "name": "pix", "home": false, "host_id": "pi", "reachable": true },
            ],
            "sessions": [{ "id": "s1", "project_id": "home", "client_id": "claude" }],
            "statuses": { "s1": { "session_id": "s1", "state": "idle" } },
            "client_info": { "claude": { "models": [] } },
            "client_usage": {},
            "brain_pending": { "home": 1 },
        })
    }

    /// What the daemon on that host answers: to it the host is its own machine.
    fn there() -> Value {
        json!({
            "home": "/home/jb",
            "machine": { "id": "server", "name": "server", "destination": "me@server" },
            "clients": [
                { "id": "server-claude", "name": "Claude", "kind": "claude", "host_id": null },
                { "id": "laptop-claude", "name": "Claude on laptop", "kind": "claude", "host_id": "laptop" },
            ],
            "default_client_id": "server-claude",
            "hosts": [{ "id": "laptop", "name": "laptop", "destination": "" }],
            "projects": [
                { "id": "home-server", "name": "Home", "home": true, "host_id": null, "reachable": true },
                { "id": "app", "name": "app", "home": false, "host_id": null, "reachable": true },
                { "id": "notes", "name": "notes", "home": false, "host_id": "laptop", "reachable": true },
            ],
            "sessions": [
                { "id": "t1", "project_id": "app", "client_id": "server-claude" },
                { "id": "t2", "project_id": "notes", "client_id": "laptop-claude" },
            ],
            "statuses": { "t1": { "session_id": "t1", "state": "running" }, "t2": { "session_id": "t2", "state": "idle" } },
            "client_info": { "server-claude": { "models": ["opus"] }, "laptop-claude": {} },
            "client_usage": { "server-claude": { "five_hour": 0.5 } },
            "brain_pending": { "app": 2, "notes": 1 },
        })
    }

    fn ids(value: &Value) -> Vec<&str> {
        value.as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_call_goes_to_the_daemon_that_keeps_what_it_is_about() {
        assert_eq!(subject("get_state", &json!({})), Subject::State);
        assert_eq!(subject("search", &json!({ "query": "x" })), Subject::Each);
        assert_eq!(subject("save_settings", &json!({ "settings": {} })), Subject::Told);
        assert_eq!(subject("session_git", &json!({ "ids": ["s1", "t1"] })), Subject::Sessions(vec!["s1".into(), "t1".into()]));
        assert_eq!(subject("send_message", &json!({ "id": "t1", "text": "go" })), Subject::Session("t1".into()));
        assert_eq!(subject("create_tab", &json!({ "id": "t1" })), Subject::Session("t1".into()));
        // The same argument names a project for these.
        assert_eq!(subject("rename_project", &json!({ "id": "app", "name": "x" })), Subject::Project("app".into()));
        assert_eq!(subject("brain_view", &json!({ "projectId": "app" })), Subject::Project("app".into()));
        assert_eq!(subject("create_session", &json!({ "req": { "project_id": "app" } })), Subject::Project("app".into()));
        assert_eq!(subject("set_default_client", &json!({ "id": "server-claude" })), Subject::Client("server-claude".into()));
        assert_eq!(subject("save_client", &json!({ "client": { "host_id": "server" } })), Subject::Machine(Some("server".into())));
        assert_eq!(subject("save_client", &json!({ "client": { "host_id": null } })), Subject::Machine(None));
        assert_eq!(subject("add_project", &json!({ "path": "/x", "hostId": "server" })), Subject::Machine(Some("server".into())));
        assert_eq!(subject("list_dir", &json!({ "hostId": null })), Subject::Machine(None));
        assert_eq!(subject("save_host", &json!({ "id": "server" })), Subject::Here);
        assert_eq!(subject("host_cede", &json!({ "host": "server" })), Subject::Here);
    }

    #[test]
    fn a_hosts_daemon_keeps_what_it_says_and_what_it_just_made() {
        let mut owners = Owners::default();
        let part = own(&there(), "server", "big box", true);
        owners.keep("server", &part);
        assert_eq!(owners.of(&Subject::Session("t1".into())).as_deref(), Some("server"));
        assert_eq!(owners.of(&Subject::Project("app".into())).as_deref(), Some("server"));
        assert_eq!(owners.of(&Subject::Client("server-claude".into())).as_deref(), Some("server"));
        assert_eq!(owners.of_session("t1").as_deref(), Some("server"));
        // What it keeps for another machine, and what is this computer's, is not its to answer for here.
        assert_eq!(owners.of(&Subject::Session("t2".into())), None);
        assert_eq!(owners.of(&Subject::Session("s1".into())), None);
        assert_eq!(owners.of(&Subject::Machine(Some("server".into()))), None);

        // A session it just made is its own before its state says so, and stays so when an older state is read.
        owners.note("server", "create_session", &json!({ "id": "t9", "project_id": "app" }));
        owners.note("server", "rename_session", &json!({ "id": "nope" }));
        owners.note("server", "brain_take_up", &json!("t8"));
        assert_eq!(owners.of_session("t9").as_deref(), Some("server"));
        assert_eq!(owners.of_session("t8").as_deref(), Some("server"));
        assert_eq!(owners.of_session("nope"), None);
        owners.keep("server", &part);
        assert_eq!(owners.of_session("t9").as_deref(), Some("server"));

        // What it no longer lists is no longer its own, and a host that is gone keeps nothing.
        let mut less = there();
        less["sessions"] = json!([]);
        owners.keep("server", &own(&less, "server", "big box", true));
        assert_eq!(owners.of_session("t1"), None);
        assert_eq!(owners.of(&Subject::Project("app".into())).as_deref(), Some("server"));
        owners.forget("server");
        assert_eq!(owners.of(&Subject::Project("app".into())), None);
        assert_eq!(owners.of_session("t9"), None);
    }

    #[test]
    fn what_a_hosts_daemon_keeps_shows_as_the_hosts() {
        let part = own(&there(), "server", "big box", true);
        assert_eq!(ids(&part["projects"]), ["home-server", "app"]);
        assert!(part["projects"].as_array().unwrap().iter().all(|p| p["host_id"] == "server" && p["reachable"] == true));
        assert_eq!(ids(&part["sessions"]), ["t1"]);
        assert_eq!(ids(&part["clients"]), ["server-claude"]);
        assert_eq!(part["clients"][0]["name"], "Claude on big box");
        assert_eq!(part["clients"][0]["host_id"], "server");
        assert_eq!(part["default_client_id"], "server-claude");
        assert_eq!(part["statuses"], json!({ "t1": { "session_id": "t1", "state": "running" } }));
        assert_eq!(part["client_info"], json!({ "server-claude": { "models": ["opus"] } }));
        assert_eq!(part["brain_pending"], json!({ "app": 2 }));
        // Out of reach, what it last said still shows, marked so.
        let away = own(&there(), "server", "big box", false);
        assert!(away["projects"].as_array().unwrap().iter().all(|p| p["reachable"] == false));
        assert_eq!(away["statuses"]["t1"]["state"], "running");
    }

    #[test]
    fn the_window_sees_every_machines_sessions_as_one_state() {
        let part = own(&there(), "server", "big box", true);
        let state = merge(here(), &[("server".to_string(), part)]);
        assert_eq!(ids(&state["projects"]), ["home", "pix", "home-server", "app"]);
        assert_eq!(ids(&state["sessions"]), ["s1", "t1"]);
        assert_eq!(ids(&state["clients"]), ["claude", "pi-codex", "server-claude"]);
        assert_eq!(state["statuses"]["t1"]["state"], "running");
        assert_eq!(state["statuses"]["s1"]["state"], "idle");
        assert_eq!(state["client_info"]["server-claude"]["models"][0], "opus");
        assert_eq!(state["client_usage"]["server-claude"]["five_hour"], 0.5);
        assert_eq!(state["brain_pending"], json!({ "home": 1, "app": 2 }));
        // Each machine has its default: the host's is its daemon's, the others are as this computer has them.
        assert_eq!(state["default_client_id"], "claude");
        assert_eq!(state["hosts"][0]["default_client_id"], "server-claude");
        assert_eq!(state["hosts"][1]["default_client_id"], "pi-codex");
        assert_eq!(state["home"], "/home/me");
        // With no host heard from yet, the state is this computer's as it is.
        assert_eq!(merge(here(), &[]), here());
    }

    #[test]
    fn an_id_another_machine_uses_is_left_out_with_what_belongs_to_it() {
        let mut theirs = there();
        // A daemon that names its Home and a client as this computer does.
        theirs["projects"][0]["id"] = json!("home");
        theirs["clients"][0]["id"] = json!("claude");
        theirs["default_client_id"] = json!("claude");
        theirs["sessions"] = json!([
            { "id": "t1", "project_id": "app", "client_id": "claude" },
            { "id": "t3", "project_id": "home", "client_id": "claude" },
            { "id": "s1", "project_id": "app", "client_id": "claude" },
        ]);
        theirs["brain_pending"] = json!({ "home": 7, "app": 2 });
        let state = merge(here(), &[("server".to_string(), own(&theirs, "server", "big box", true))]);
        assert_eq!(ids(&state["projects"]), ["home", "pix", "app"]);
        assert_eq!(ids(&state["clients"]), ["claude", "pi-codex"]);
        assert_eq!(ids(&state["sessions"]), ["s1", "t1"]);
        assert_eq!(state["sessions"][0]["project_id"], "home");
        assert_eq!(state["brain_pending"], json!({ "home": 1, "app": 2 }));
        assert_eq!(state["client_info"]["claude"], json!({ "models": [] }));
        assert_eq!(state["hosts"][0]["default_client_id"], Value::Null);
    }

    #[test]
    fn calls_and_answers_are_read_as_each_side_names_the_host() {
        let add = outbound("add_project", json!({ "path": "/srv/app", "hostId": "server" }), "big box");
        assert_eq!(add, json!({ "path": "/srv/app", "hostId": null }));
        assert_eq!(inbound("add_project", json!({ "id": "app", "host_id": null }), "server", "big box")["host_id"], "server");
        let save = outbound("save_client", json!({ "client": { "id": "", "name": "Claude work on big box", "host_id": "server" } }), "big box");
        assert_eq!(save["client"], json!({ "id": "", "name": "Claude work", "host_id": null }));
        let saved = inbound("save_client", json!({ "id": "server-claude-work", "name": "Claude work", "host_id": null }), "server", "big box");
        assert_eq!((saved["name"].as_str(), saved["host_id"].as_str()), (Some("Claude work on big box"), Some("server")));
        let found = inbound("discover", json!([{ "id": "server-codex", "name": "Codex" }]), "server", "big box");
        assert_eq!(found, json!([{ "id": "server-codex", "name": "Codex on big box", "host_id": "server" }]));
        assert_eq!(outbound("session_git", json!({ "ids": ["t1"], "fresh": true }), "big box")["forge"], false);
        // Anything else passes as it is.
        let sent = json!({ "id": "t1", "text": "go" });
        assert_eq!(outbound("send_message", sent.clone(), "big box"), sent);
        assert_eq!(inbound("load_session", json!({ "log": "" }), "server", "big box"), json!({ "log": "" }));
    }
}
