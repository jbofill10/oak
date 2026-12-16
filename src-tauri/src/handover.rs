//! Handing a host's sessions over to a daemon of its own.
//!
//! Every machine keeps its own sessions. This computer's daemon is the app.
//! A host's is an `oak daemon` running there (`daemon.rs`), which goes on
//! looking after the host's sessions while this computer sleeps or Oak is
//! closed: it answers their harnesses, sends what is queued and keeps their
//! conversations. The app shows them beside its own (`fleet.rs`).
//!
//! A host starts out without one: the computer that added it runs its
//! sessions over ssh and keeps their records. Giving the host its daemon
//! hands those over. What this computer's state holds for the host is cut
//! out as that daemon keeps it (`Data::part_on`): to the daemon the host is
//! its own machine, so its projects and clients have no host. The cut goes
//! there with the conversations, artifacts and brains it names, the daemon
//! takes it in as it would a second computer's (`Data::absorb`, in
//! `joining.rs`), and only then does this computer let go of it
//! (`Data::cede`). Ids stay as they were, so a hand-over tried twice adds
//! nothing, and worktrees stay where they are: they were on the host already.
//!
//! No session stops for it. A harness runs under a keeper on the host
//! (`keeper.rs`), whoever is attached to it, so this computer only lets go
//! of its attachment (`Hub::let_go`), noting how far it had read, and that
//! note goes along: the host's daemon attaches where this computer left
//! off, as an Oak that was restarted would, and carries the turn on. While
//! the hand-over is under way the host is marked (`Host::ceding`) and this
//! computer attaches to none of its harnesses, also after a restart, so that
//! two daemons never answer the same one.

use crate::store::{Client, Data, Here, Project, Session};

/// Where what a computer handed to a host's daemon is set aside, in its data
/// directory: one directory per hand-over, a copy nothing reads again.
pub const ASIDE: &str = "handed-over";

impl Data {
    /// What this state holds for the host `id`, as a daemon on that host
    /// keeps it: the host is that daemon's own machine, and no other machine
    /// comes along. None when there is no such host.
    pub fn part_on(&self, id: &str) -> Option<Data> {
        let host = self.hosts.iter().find(|h| h.id == id)?;
        let there = |machine: &Option<String>| machine.as_deref() == Some(id);
        // A host's clients are named for it ("Claude on server"), as `clients_from` names them.
        let suffix = format!(" on {}", host.name);
        let clients: Vec<Client> = self
            .clients
            .iter()
            .filter(|c| there(&c.host_id))
            .map(|c| Client { name: c.name.strip_suffix(&suffix).unwrap_or(&c.name).to_string(), host_id: None, ..c.clone() })
            .collect();
        let projects: Vec<Project> =
            self.projects.iter().filter(|p| there(&p.host_id)).map(|p| Project { host_id: None, ..p.clone() }).collect();
        let sessions: Vec<Session> = self.sessions.iter().filter(|s| projects.iter().any(|p| p.id == s.project_id)).cloned().collect();
        let default_client_id = host.default_client_id.clone().filter(|picked| clients.iter().any(|c| &c.id == picked));
        Some(Data {
            version: self.version,
            clients,
            projects,
            sessions,
            default_client_id,
            settings: self.settings.clone(),
            hosts: Vec::new(),
            here: Some(Here { id: host.id.clone(), name: host.name.clone(), destination: host.destination.clone() }),
        })
    }

    /// Let go of what `part_on` gives for the host `id`: the host keeps its
    /// own sessions from now on. Returns whether there is such a host.
    pub fn cede(&mut self, id: &str) -> bool {
        let Some(at) = self.hosts.iter().position(|h| h.id == id) else { return false };
        let there = |machine: &Option<String>| machine.as_deref() == Some(id);
        let projects: Vec<String> = self.projects.iter().filter(|p| there(&p.host_id)).map(|p| p.id.clone()).collect();
        self.sessions.retain(|s| !projects.contains(&s.project_id));
        self.projects.retain(|p| !there(&p.host_id));
        self.clients.retain(|c| !there(&c.host_id));
        let host = &mut self.hosts[at];
        host.daemon = true;
        host.ceding = false;
        // Its default is one of its clients, which its daemon keeps now.
        host.default_client_id = None;
        true
    }
}

/// The directory a key of `brain/paths.json` (`hub::brain_key`) names on the
/// host `host`, which is the key as that host's own daemon keeps it. None
/// for a directory on another machine.
pub fn brain_key_there(key: &str, host: &str) -> Option<String> {
    let (machine, path) = key.split_once(':')?;
    (machine == host && path.starts_with('/')).then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A desktop that runs the sessions of two hosts over ssh.
    fn desktop() -> Data {
        serde_json::from_value(json!({
            "clients": [
                { "id": "claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "server-claude", "name": "Claude on server", "kind": "claude", "command": "claude", "host_id": "server" },
                { "id": "server-claude-work", "name": "Claude · work on server", "kind": "claude", "command": "claude", "host_id": "server",
                  "env": { "CLAUDE_CONFIG_DIR": "/home/jb/.claude-work" } },
                { "id": "pi-codex", "name": "Codex on pi", "kind": "codex", "command": "codex", "host_id": "pi" }
            ],
            "default_client_id": "claude",
            "settings": { "branch_prefix": "me/" },
            "hosts": [
                { "id": "server", "name": "server", "destination": "me@server", "home": "/home/jb", "uid": 1000, "created_at": 1,
                  "default_client_id": "server-claude-work" },
                { "id": "pi", "name": "pi", "destination": "pi@pi", "home": "/home/pi", "created_at": 2 }
            ],
            "projects": [
                { "id": "home", "name": "Home", "path": "/home/me", "home": true, "created_at": 1 },
                { "id": "home-server", "name": "Home", "path": "/home/jb", "home": true, "host_id": "server", "created_at": 2 },
                { "id": "oak", "name": "oak", "path": "/home/me/oak", "created_at": 3 },
                { "id": "app", "name": "app", "path": "/home/jb/app", "host_id": "server", "created_at": 4, "session_order": ["s2"] },
                { "id": "pix", "name": "pix", "path": "/home/pi/pix", "host_id": "pi", "created_at": 5 }
            ],
            "sessions": [
                { "id": "s1", "project_id": "oak", "client_id": "claude", "title": "here", "cwd": "/home/me/oak", "created_at": 1, "updated_at": 1 },
                { "id": "s2", "project_id": "app", "client_id": "server-claude", "title": "there", "cwd": "/home/jb/.local/share/oak/worktrees/app/x", "created_at": 1, "updated_at": 1 },
                { "id": "s3", "project_id": "app", "client_id": "server-claude-work", "title": "a tab", "cwd": "/home/jb/.local/share/oak/worktrees/app/x", "created_at": 1, "updated_at": 1, "tab_of": "s2" },
                { "id": "s4", "project_id": "home-server", "client_id": "server-claude", "title": "at home", "cwd": "/home/jb", "created_at": 1, "updated_at": 1 },
                { "id": "s5", "project_id": "pix", "client_id": "pi-codex", "title": "pi", "cwd": "/home/pi/pix", "created_at": 1, "updated_at": 1 }
            ]
        }))
        .unwrap()
    }

    fn ids<T>(items: &[T], id: impl Fn(&T) -> &str) -> Vec<&str> {
        items.iter().map(id).collect()
    }

    #[test]
    fn a_hosts_part_is_its_own_machines_to_its_daemon() {
        let data = desktop();
        let part = data.part_on("server").unwrap();
        assert_eq!(part.here, Some(Here { id: "server".into(), name: "server".into(), destination: "me@server".into() }));
        assert!(part.hosts.is_empty());
        assert_eq!(ids(&part.projects, |p| p.id.as_str()), ["home-server", "app"]);
        assert!(part.projects.iter().all(|p| p.host_id.is_none()));
        assert_eq!(part.projects[1].session_order, ["s2"]);
        // Its clients lose the host's name, and its default is the one picked for it.
        let clients: Vec<(&str, &str, Option<&str>)> = part.clients.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.host_id.as_deref())).collect();
        assert_eq!(clients, [("server-claude", "Claude", None), ("server-claude-work", "Claude · work", None)]);
        assert_eq!(part.default_client_id.as_deref(), Some("server-claude-work"));
        // Sessions and their tabs come as they are: their directories are on the host already.
        assert_eq!(ids(&part.sessions, |s| s.id.as_str()), ["s2", "s3", "s4"]);
        assert_eq!(part.sessions[1].tab_of.as_deref(), Some("s2"));
        assert_eq!(part.sessions[0].cwd, "/home/jb/.local/share/oak/worktrees/app/x");
        assert_eq!(part.settings.branch_prefix, "me/");
        assert!(data.part_on("nowhere").is_none());
        // A host with nothing yet still has a part: an empty one.
        let mut bare = desktop();
        bare.cede("pi");
        let pi = bare.part_on("pi").unwrap();
        assert!(pi.projects.is_empty() && pi.sessions.is_empty() && pi.clients.is_empty());
    }

    #[test]
    fn a_computer_lets_go_of_what_a_hosts_daemon_keeps() {
        let mut data = desktop();
        assert!(data.cede("server"));
        assert_eq!(ids(&data.projects, |p| p.id.as_str()), ["home", "oak", "pix"]);
        assert_eq!(ids(&data.sessions, |s| s.id.as_str()), ["s1", "s5"]);
        assert_eq!(ids(&data.clients, |c| c.id.as_str()), ["claude", "pi-codex"]);
        let server = data.hosts.iter().find(|h| h.id == "server").unwrap();
        assert!(server.daemon && server.default_client_id.is_none());
        // The other host is still run from here, and this computer keeps its default.
        assert!(!data.hosts.iter().find(|h| h.id == "pi").unwrap().daemon);
        assert_eq!(data.default_client_id.as_deref(), Some("claude"));
        // Nothing is left to hand over, and no such host is no host.
        let again = data.part_on("server").unwrap();
        assert!(again.projects.is_empty() && again.sessions.is_empty() && again.clients.is_empty());
        assert!(!data.cede("nowhere"));
    }

    #[test]
    fn a_hosts_daemon_takes_its_part_in_once() {
        // The daemon as it starts on the host: its Home and a client it found there.
        let mut theirs: Data = serde_json::from_value(json!({
            "here": { "id": "server", "name": "server", "destination": "me@server" },
            "clients": [{ "id": "server-claude", "name": "Claude", "kind": "claude", "command": "claude" }],
            "default_client_id": "server-claude",
            "projects": [{ "id": "home-server", "name": "Home", "path": "/home/jb", "home": true, "created_at": 9 }]
        }))
        .unwrap();
        let part = desktop().part_on("server").unwrap();
        let done = theirs.absorb(part);
        // What it had already is the same thing; the rest is new, under the ids it had.
        assert_eq!(done.projects["home-server"], "home-server");
        assert_eq!(done.projects["app"], "app");
        assert_eq!(done.clients["server-claude"], "server-claude");
        assert_eq!(done.clients["server-claude-work"], "server-claude-work");
        assert_eq!(done.sessions, ["s2", "s3", "s4"]);
        assert_eq!(theirs.projects.len(), 2);
        assert_eq!(theirs.clients.len(), 2);
        assert!(theirs.hosts.is_empty());
        let session = theirs.sessions.iter().find(|s| s.id == "s3").unwrap();
        assert_eq!((session.project_id.as_str(), session.client_id.as_str()), ("app", "server-claude-work"));
        // A hand-over that is tried again, after this computer failed to let go, adds nothing.
        let again = theirs.absorb(desktop().part_on("server").unwrap());
        assert!(again.sessions.is_empty() && again.new_projects.is_empty());
        assert_eq!((theirs.projects.len(), theirs.clients.len(), theirs.sessions.len()), (2, 2, 3));
    }

    #[test]
    fn brain_keys_of_a_host_are_directories_to_its_daemon() {
        assert_eq!(brain_key_there("server:/home/jb/app", "server").as_deref(), Some("/home/jb/app"));
        assert_eq!(brain_key_there("pi:/home/pi/pix", "server"), None);
        assert_eq!(brain_key_there("/home/me/oak", "server"), None);
        assert_eq!(brain_key_there("server:relative", "server"), None);
    }
}
