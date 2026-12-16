//! One daemon taking in what another kept.
//!
//! A host's daemon takes in what a computer kept for the host until the
//! host got a daemon of its own (`handover.rs`). The computer cuts the
//! host's part out of its state as that daemon keeps it (`Data::part_on`),
//! copies it with its files into a directory of the daemon's (`STAGING`),
//! and asks the daemon to take them in (`Hub::absorb`). Here is how two
//! states become one. A second computer that kept sessions for the same
//! host hands them over the same way, so this has to fold what both have.
//!
//! The two name the same things differently, so they are matched by what
//! they are: a host by its home directory and its id or address, a client
//! by its machine and how its harness is started, a project by its machine
//! and directory. What matches is folded together and the rest is added. A
//! session keeps its id, which no other session has, so taking the same
//! state in twice adds nothing.

use std::collections::BTreeMap;
use std::path::Path;

use crate::store::{Client, Data, Host, Project};
use crate::util::new_id;

/// Where a computer puts the state and files it hands to a daemon, in the
/// daemon's data directory: one directory per hand-over, named by a token
/// the computer made up.
pub const STAGING: &str = ".joining";

/// What taking a state in did, by the ids things went by in that state.
#[derive(Debug, Default, PartialEq)]
pub struct Absorbed {
    /// Each of its hosts, and the host here that it is.
    pub hosts: BTreeMap<String, String>,
    /// Each of its clients, and the client here that it is.
    pub clients: BTreeMap<String, String>,
    /// Each of its projects, and the project here that it is.
    pub projects: BTreeMap<String, String>,
    /// The sessions that came. One already here did not come again.
    pub sessions: Vec<String>,
    /// The hosts that were not known here, by their ids here.
    pub new_hosts: Vec<String>,
    /// The projects that were not here, by their ids here.
    pub new_projects: Vec<String>,
}

/// `base`, or `base` with the first number after it that makes it free.
fn free(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).unwrap_or_else(new_id)
}

impl Data {
    /// Whether a host could not go by `id` here.
    fn host_id_taken(&self, id: &str) -> bool {
        // "local" names the daemon's machine in the interface, and that
        // machine keeps its own id for when the daemon moves on.
        id.is_empty()
            || id == "local"
            || self.here.as_ref().is_some_and(|h| h.id == id)
            || self.hosts.iter().any(|h| h.id == id)
            || self.projects.iter().any(|p| p.id == format!("home-{id}"))
    }

    /// Take in a state another daemon kept. `other` is that state as this
    /// daemon's machine would keep it: what is on this machine has no host.
    /// The settings and each machine's default client stay as they are here.
    pub fn absorb(&mut self, other: Data) -> Absorbed {
        let mut done = Absorbed::default();

        // A host's default client is one of the clients, which come next.
        let mut defaults: Vec<(String, String)> = Vec::new();
        for host in other.hosts {
            let same = self
                .hosts
                .iter()
                .position(|h| h.home == host.home && (h.id == host.id || (!h.destination.is_empty() && h.destination == host.destination)));
            let id = match same {
                Some(at) => {
                    let known = &mut self.hosts[at];
                    // The other state says how the host can be reached, if this daemon did not know.
                    if known.destination.is_empty() {
                        known.destination = host.destination.clone();
                    }
                    if known.uid.is_none() {
                        known.uid = host.uid;
                    }
                    known.id.clone()
                }
                None => {
                    let id = free(&host.id, |id| self.host_id_taken(id));
                    if let Some(default) = &host.default_client_id {
                        defaults.push((id.clone(), default.clone()));
                    }
                    self.hosts.push(Host { id: id.clone(), default_client_id: None, ..host.clone() });
                    done.new_hosts.push(id.clone());
                    id
                }
            };
            done.hosts.insert(host.id, id);
        }
        let host_here = |host: &Option<String>, done: &Absorbed| host.as_ref().map(|h| done.hosts.get(h).cloned().unwrap_or_else(|| h.clone()));

        for client in other.clients {
            let host_id = host_here(&client.host_id, &done);
            let same = self
                .clients
                .iter()
                .find(|c| {
                    c.host_id == host_id && c.kind == client.kind && c.command == client.command && c.args == client.args && c.env == client.env
                })
                .map(|c| c.id.clone());
            let id = match same {
                Some(id) => id,
                None => {
                    let id = free(&client.id, |id| id.is_empty() || self.clients.iter().any(|c| c.id == id));
                    self.clients.push(Client { id: id.clone(), host_id, ..client.clone() });
                    id
                }
            };
            done.clients.insert(client.id, id);
        }
        for (host, default) in defaults {
            let default = done.clients.get(&default).cloned();
            if let Some(known) = self.hosts.iter_mut().find(|h| h.id == host) {
                known.default_client_id = default;
            }
        }

        for project in other.projects {
            let host_id = host_here(&project.host_id, &done);
            // Each machine has one Home; any other project is its directory.
            let same = self
                .projects
                .iter()
                .position(|p| p.host_id == host_id && p.home == project.home && (project.home || p.path == project.path));
            let id = match same {
                Some(at) => {
                    let known = &mut self.projects[at];
                    // The order it kept its sessions in follows the order kept here.
                    for session in &project.session_order {
                        if !known.session_order.contains(session) {
                            known.session_order.push(session.clone());
                        }
                    }
                    known.id.clone()
                }
                None => {
                    let wanted = match (&host_id, project.home) {
                        (Some(host), true) => format!("home-{host}"),
                        _ => project.id.clone(),
                    };
                    let taken = |id: &str| id.is_empty() || self.projects.iter().any(|p| p.id == id);
                    let id = if taken(&wanted) { new_id() } else { wanted };
                    self.projects.push(Project { id: id.clone(), host_id, ..project.clone() });
                    done.new_projects.push(id.clone());
                    id
                }
            };
            done.projects.insert(project.id, id);
        }

        for mut session in other.sessions {
            // A session of no project has nowhere to be listed.
            let Some(project) = done.projects.get(&session.project_id) else { continue };
            session.project_id = project.clone();
            if let Some(client) = done.clients.get(&session.client_id) {
                session.client_id = client.clone();
            }
            match self.sessions.iter_mut().find(|s| s.id == session.id) {
                // The same conversation, taken in before: a hand-over that is tried
                // again brings its record as whoever ran it since left it.
                Some(known) => {
                    if session.updated_at > known.updated_at {
                        *known = session;
                    }
                }
                None => {
                    done.sessions.push(session.id.clone());
                    self.sessions.push(session);
                }
            }
        }
        done
    }
}

/// Whether `name` is safe as the name of a file of its own: an id, not a path.
pub fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Move a staged file or directory into place, unless something is there
/// already or nothing was staged. Returns whether it moved.
pub fn bring(from: &Path, to: &Path) -> std::io::Result<bool> {
    if !from.exists() || to.exists() {
        return Ok(false);
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to)?;
    Ok(true)
}

/// Move a staged conversation log into place, also over one that is there
/// when the staged one holds more: logs only grow, so the longer of two is
/// the later, as when a hand-over that failed half way is tried again after
/// the conversation went on. Returns whether it moved.
pub fn bring_longer(from: &Path, to: &Path) -> std::io::Result<bool> {
    let Ok(staged) = std::fs::metadata(from) else { return Ok(false) };
    if std::fs::metadata(to).is_ok_and(|here| here.len() >= staged.len()) {
        return Ok(false);
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to)?;
    Ok(true)
}

/// A key of `brain/paths.json` (`hub::brain_key`) from the state that was
/// taken in, as it reads here: its host by the id the host has here.
pub fn brain_key_here(key: &str, hosts: &BTreeMap<String, String>) -> String {
    if key.starts_with('/') {
        return key.to_string();
    }
    match key.split_once(':') {
        Some((host, path)) => format!("{}:{path}", hosts.get(host).map(String::as_str).unwrap_or(host)),
        None => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A daemon on `server` that also keeps the sessions of a desktop it reaches over ssh.
    fn daemon() -> Data {
        serde_json::from_value(json!({
            "here": { "id": "server", "name": "server", "destination": "server" },
            "hosts": [{ "id": "desktop", "name": "desktop", "destination": "", "home": "/home/me", "created_at": 1 }],
            "clients": [
                { "id": "server-claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "claude", "name": "Claude on desktop", "kind": "claude", "command": "claude", "host_id": "desktop" },
            ],
            "default_client_id": "server-claude",
            "projects": [
                { "id": "home-server", "name": "Home", "path": "/home/jb", "home": true, "created_at": 1 },
                { "id": "home", "name": "Home", "path": "/home/me", "home": true, "created_at": 1, "host_id": "desktop" },
                { "id": "app1", "name": "app", "path": "/srv/app", "created_at": 1, "session_order": ["s1"] },
                { "id": "oak1", "name": "oak", "path": "/home/me/oak", "created_at": 1, "host_id": "desktop" },
            ],
            "sessions": [
                { "id": "s1", "project_id": "app1", "client_id": "server-claude", "title": "one", "cwd": "/srv/app", "created_at": 1, "updated_at": 1 },
            ],
        }))
        .unwrap()
    }

    /// What a laptop kept, as the daemon on `server` would keep it: the laptop is one of its hosts.
    fn joining() -> Data {
        serde_json::from_value(json!({
            "here": { "id": "server", "name": "server", "destination": "server" },
            "hosts": [
                { "id": "laptop", "name": "laptop", "destination": "me@laptop", "home": "/Users/me", "created_at": 2, "default_client_id": "claude" },
                { "id": "desktop", "name": "desktop", "destination": "me@desktop", "home": "/home/me", "created_at": 2 },
            ],
            "clients": [
                { "id": "server-claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "server-work", "name": "Claude · work", "kind": "claude", "command": "claude", "env": { "CLAUDE_CONFIG_DIR": "/home/jb/.claude-work" } },
                { "id": "claude", "name": "Claude on laptop", "kind": "claude", "command": "claude", "host_id": "laptop" },
            ],
            "projects": [
                { "id": "home-server", "name": "Home", "path": "/home/jb", "home": true, "created_at": 2 },
                { "id": "home", "name": "Home", "path": "/Users/me", "home": true, "created_at": 2, "host_id": "laptop" },
                { "id": "app2", "name": "app", "path": "/srv/app", "created_at": 2, "session_order": ["t1"] },
                { "id": "oak1", "name": "notes", "path": "/Users/me/notes", "created_at": 2, "host_id": "laptop" },
            ],
            "sessions": [
                { "id": "t1", "project_id": "app2", "client_id": "server-work", "title": "two", "cwd": "/srv/app", "created_at": 2, "updated_at": 2 },
                { "id": "t2", "project_id": "oak1", "client_id": "claude", "title": "three", "cwd": "/Users/me/notes", "created_at": 2, "updated_at": 2 },
                { "id": "t3", "project_id": "home", "client_id": "claude", "title": "four", "cwd": "/Users/me", "created_at": 2, "updated_at": 2 },
                { "id": "s1", "project_id": "app2", "client_id": "server-claude", "title": "one again", "cwd": "/srv/app", "created_at": 2, "updated_at": 2 },
            ],
        }))
        .unwrap()
    }

    #[test]
    fn what_two_states_share_is_folded_and_the_rest_added() {
        let mut data = daemon();
        let done = data.absorb(joining());

        // The desktop is the host known here; the laptop is new, with the default it had.
        assert_eq!(done.hosts["desktop"], "desktop");
        assert_eq!(done.new_hosts, ["laptop"]);
        let desktop = data.hosts.iter().find(|h| h.id == "desktop").unwrap();
        assert_eq!(desktop.destination, "me@desktop");
        let laptop = data.hosts.iter().find(|h| h.id == "laptop").unwrap();
        // Its client "claude" is taken here by the desktop's, so it goes by another id.
        assert_eq!(done.clients["claude"], "claude-2");
        assert_eq!(laptop.default_client_id.as_deref(), Some("claude-2"));
        assert_eq!(done.clients["server-claude"], "server-claude");
        assert_eq!(done.clients["server-work"], "server-work");
        assert_eq!(data.clients.len(), 4);
        assert_eq!(data.default_client_id.as_deref(), Some("server-claude"));

        // The same directory on the same machine is one project; the laptop's Home and notes are new.
        assert_eq!(done.projects["app2"], "app1");
        assert_eq!(done.projects["home-server"], "home-server");
        assert_eq!(done.projects["home"], "home-laptop");
        let notes = done.projects["oak1"].clone();
        assert_ne!(notes, "oak1");
        assert_eq!(done.new_projects, ["home-laptop".to_string(), notes.clone()]);
        let app = data.projects.iter().find(|p| p.id == "app1").unwrap();
        assert_eq!(app.session_order, ["s1", "t1"]);
        assert_eq!(data.projects.iter().find(|p| p.id == notes).unwrap().host_id.as_deref(), Some("laptop"));

        // Sessions keep their ids and follow their projects and clients; one already here is
        // not counted again, and takes the later of the two records.
        assert_eq!(done.sessions, ["t1", "t2", "t3"]);
        let session = |id: &str| data.sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!((session("t1").project_id.as_str(), session("t1").client_id.as_str()), ("app1", "server-work"));
        assert_eq!((session("t2").project_id.as_str(), session("t2").client_id.as_str()), (notes.as_str(), "claude-2"));
        assert_eq!(session("t3").project_id, "home-laptop");
        assert_eq!((session("s1").title.as_str(), session("s1").project_id.as_str()), ("one again", "app1"));

        // Taken in again, nothing comes.
        let again = data.absorb(joining());
        assert!(again.sessions.is_empty() && again.new_hosts.is_empty() && again.new_projects.is_empty());
        assert_eq!(data.clients.len(), 4);
    }

    #[test]
    fn a_host_by_a_taken_id_goes_by_another() {
        let mut data = daemon();
        let other: Data = serde_json::from_value(json!({
            "hosts": [
                // Another machine that calls itself what the daemon's machine is called here.
                { "id": "server", "name": "server", "destination": "me@other", "home": "/home/other", "created_at": 2 },
                // Another machine by the desktop's id: its home is elsewhere.
                { "id": "desktop", "name": "desktop", "destination": "me@mac", "home": "/Users/me", "created_at": 2 },
            ],
            "projects": [{ "id": "home-server", "name": "Home", "path": "/home/other", "home": true, "created_at": 2, "host_id": "server" }],
        }))
        .unwrap();
        let done = data.absorb(other);
        assert_eq!(done.hosts["server"], "server-2");
        assert_eq!(done.hosts["desktop"], "desktop-2");
        assert_eq!(done.projects["home-server"], "home-server-2");
        assert_eq!(data.projects.iter().find(|p| p.id == "home-server-2").unwrap().host_id.as_deref(), Some("server-2"));
    }

    #[test]
    fn brain_keys_follow_their_hosts() {
        let hosts = BTreeMap::from([("desktop".to_string(), "desktop-2".to_string())]);
        assert_eq!(brain_key_here("/srv/app", &hosts), "/srv/app");
        assert_eq!(brain_key_here("desktop:/home/me/oak", &hosts), "desktop-2:/home/me/oak");
        assert_eq!(brain_key_here("laptop:/Users/me", &hosts), "laptop:/Users/me");
    }

    #[test]
    fn staged_files_move_only_into_free_places() {
        let dir = std::env::temp_dir().join(format!("oak-joining-{}", new_id()));
        std::fs::create_dir_all(dir.join("staged")).unwrap();
        std::fs::write(dir.join("staged/a.jsonl"), "theirs").unwrap();
        std::fs::write(dir.join("staged/b.jsonl"), "theirs").unwrap();
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        std::fs::write(dir.join("sessions/b.jsonl"), "ours").unwrap();
        assert!(bring(&dir.join("staged/a.jsonl"), &dir.join("sessions/a.jsonl")).unwrap());
        assert!(!bring(&dir.join("staged/b.jsonl"), &dir.join("sessions/b.jsonl")).unwrap());
        assert!(!bring(&dir.join("staged/none.jsonl"), &dir.join("sessions/none.jsonl")).unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("sessions/a.jsonl")).unwrap(), "theirs");
        assert_eq!(std::fs::read_to_string(dir.join("sessions/b.jsonl")).unwrap(), "ours");
        // A log is taken over one that is there only when it holds more.
        std::fs::write(dir.join("staged/b.jsonl"), "theirs, and what came after").unwrap();
        std::fs::write(dir.join("staged/c.jsonl"), "old").unwrap();
        std::fs::write(dir.join("sessions/c.jsonl"), "older and longer").unwrap();
        std::fs::write(dir.join("staged/d.jsonl"), "new here").unwrap();
        assert!(bring_longer(&dir.join("staged/b.jsonl"), &dir.join("sessions/b.jsonl")).unwrap());
        assert!(!bring_longer(&dir.join("staged/c.jsonl"), &dir.join("sessions/c.jsonl")).unwrap());
        assert!(bring_longer(&dir.join("staged/d.jsonl"), &dir.join("sessions/d.jsonl")).unwrap());
        assert!(!bring_longer(&dir.join("staged/none.jsonl"), &dir.join("sessions/none.jsonl")).unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("sessions/b.jsonl")).unwrap(), "theirs, and what came after");
        assert_eq!(std::fs::read_to_string(dir.join("sessions/c.jsonl")).unwrap(), "older and longer");
        assert_eq!(std::fs::read_to_string(dir.join("sessions/d.jsonl")).unwrap(), "new here");
        assert!(plain_name("a1b2") && plain_name("home-server") && !plain_name("../x") && !plain_name("a/b") && !plain_name(""));
        let _ = std::fs::remove_dir_all(dir);
    }
}
