//! Persistent app state: clients, projects, sessions.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::util::{home_dir, now_ms, prompt_subject};

/// A harness Oak can drive. Several clients may share a `kind` (for example
/// two Claude Code accounts with different config directories).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Client {
    pub id: String,
    pub name: String,
    /// Which harness adapter drives this client: "claude" or "codex".
    pub kind: String,
    /// Binary name or absolute path.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The host the harness is installed on. None is this machine. A
    /// session runs on its project's host, with one of that host's clients.
    #[serde(default)]
    pub host_id: Option<String>,
}

/// Another machine sessions can run on, reached over SSH.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Host {
    pub id: String,
    pub name: String,
    /// What `ssh` connects to: a name from `~/.ssh/config`, `user@host`, or `ssh://user@host:port`.
    pub destination: String,
    /// The home directory there, as the host last reported it.
    #[serde(default)]
    pub home: String,
    /// The user's id there, which names Claude Code's corner of its temp directory.
    #[serde(default)]
    pub uid: Option<u32>,
    pub created_at: u64,
    /// The client new sessions here start on, as the user picked it. Unset,
    /// they start on the host's first client.
    #[serde(default)]
    pub default_client_id: Option<String>,
    /// The host keeps its own sessions: an Oak daemon there runs them and
    /// keeps their projects, clients, conversations and brains, whether or
    /// not this computer is on (`handover.rs`). This state then holds none of
    /// them, only how the host is reached.
    #[serde(default)]
    pub daemon: bool,
    /// The host's sessions are being handed to its own daemon: this one has
    /// let go of their harnesses and attaches to none until that is finished
    /// or given up. Kept, so that an app that stops in between finishes it
    /// rather than attach to harnesses the host's daemon may have by then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ceding: bool,
}

/// The machine the daemon keeping this state runs on, when that is a host:
/// what the computer that set the daemon up there calls it. Unset on a
/// computer, whose daemon is the app.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Here {
    /// The id the host goes by on the computer that set its daemon up. What
    /// the daemon makes ids from (its Home, its clients) carries it, so that
    /// they differ from the ids that computer's own daemon gives out.
    pub id: String,
    pub name: String,
    /// What ssh connects to from that computer.
    #[serde(default)]
    pub destination: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// A directory on the project's machine.
    pub path: String,
    /// The built-in project rooted at the home directory.
    #[serde(default)]
    pub home: bool,
    pub created_at: u64,
    /// The host the project is on. None is this machine.
    #[serde(default)]
    pub host_id: Option<String>,
    /// The order the user dragged the project's sessions into in the sidebar,
    /// by session id (tabs are not in it). Sessions not in it are listed
    /// above it, the most recently used first; empty lists them all that way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_order: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Worktree {
    pub path: String,
    pub branch: String,
    #[serde(default)]
    pub base: Option<String>,
    /// Created by Oak, so Oak may remove it with the session.
    #[serde(default)]
    pub managed: bool,
}

/// How much of a first prompt is kept on its session's record. The record is
/// saved and sent to the window whole at every change, and a prompt can be a
/// pasted file.
const FIRST_PROMPT_MAX: usize = 8000;

/// The prompt a conversation started from, kept on its record so it can be
/// shown without reading the log.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FirstPrompt {
    /// The prompt as it was sent, up to `FIRST_PROMPT_MAX` characters of it.
    pub text: String,
    /// Its event in the conversation's log, which has all of it.
    pub seq: u64,
    pub ts: u64,
    /// The prompt is longer than `text`.
    #[serde(default)]
    pub cut: bool,
}

impl FirstPrompt {
    /// `text` as the prompt a conversation started from. A bare command such
    /// as `/clear` asks for no work, so it is not one.
    pub fn of(text: &str, seq: u64, ts: u64) -> Option<Self> {
        prompt_subject(text)?;
        let text = text.trim();
        let kept: String = text.chars().take(FIRST_PROMPT_MAX).collect();
        let cut = kept.len() < text.len();
        Some(FirstPrompt { text: kept, seq, ts, cut })
    }
}

/// The first prompt in a conversation's log that asked for something.
fn first_prompt_in(log: &Path) -> Option<FirstPrompt> {
    use std::io::BufRead;
    let file = std::fs::File::open(log).ok()?;
    std::io::BufReader::new(file).lines().map_while(Result::ok).find_map(|line| {
        // Most of a log is what the harness said, in lines that can be large: only what went in is parsed.
        if !line.contains(r#""kind":"in""#) {
            return None;
        }
        let event: Value = serde_json::from_str(&line).ok()?;
        if event["kind"] != "in" || event["data"]["type"] != "user" {
            return None;
        }
        FirstPrompt::of(event["data"]["text"].as_str()?, event["seq"].as_u64()?, event["ts"].as_u64()?)
    })
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub client_id: String,
    pub title: String,
    /// True until the user renames the session; lets Oak title it from the first prompt.
    #[serde(default)]
    pub title_auto: bool,
    pub cwd: String,
    #[serde(default)]
    pub worktree: Option<Worktree>,
    /// The harness's own conversation id, used to resume after a restart.
    #[serde(default)]
    pub harness_session_id: Option<String>,
    /// Set while the session waits for its worktree: Oak creates it on a
    /// branch the model names from the first prompt.
    #[serde(default)]
    pub worktree_pending: bool,
    /// A discovery session: it works in its git project's repository
    /// directory itself and never gets a worktree. Archived and deleted like
    /// any other session; deleting one leaves the repository's files alone.
    #[serde(default)]
    pub discovery: bool,
    /// A one-shot session: made from one form with its first prompt, which
    /// went to the harness as a `/goal`, on a worktree of its own.
    #[serde(default)]
    pub oneshot: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    /// The effort Oak asks the harness for. None leaves the choice to the harness.
    #[serde(default)]
    pub effort: Option<String>,
    /// The effort the harness last said it is running at.
    #[serde(default)]
    pub effort_applied: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub turn_count: u32,
    /// Latest snapshot commit of the working tree.
    #[serde(default)]
    pub last_snapshot: Option<String>,
    /// When the session was put away. An archived session keeps its log,
    /// artifacts and worktree, and comes back with its next prompt.
    #[serde(default)]
    pub archived_at: Option<u64>,
    /// The log has been read for artifacts made before Oak kept them.
    #[serde(default)]
    pub artifacts_scanned: bool,
    /// The session this one is a tab of. A tab is a conversation of its own
    /// (log, harness process, model) that works where its session works.
    /// What the tabs of a session share is kept the same on each of them:
    /// `project_id`, `title`, `title_auto`, `cwd`, `worktree`,
    /// `worktree_pending`, `discovery` and `archived_at`.
    #[serde(default)]
    pub tab_of: Option<String>,
    /// What this conversation is called as a tab. Unset, it goes by its
    /// client's name until its first prompt names it.
    #[serde(default)]
    pub tab_title: Option<String>,
    /// When this tab was put away by itself, its session staying in use. It
    /// keeps its log, artifacts and snapshots, and comes back when it is
    /// unarchived or prompted. Not shared with the session's other tabs.
    #[serde(default)]
    pub tab_archived_at: Option<u64>,
    /// The first prompt of this conversation that asked for something. Each
    /// tab has its own, and the earliest of them is what the session's work
    /// started from.
    #[serde(default)]
    pub first_prompt: Option<FirstPrompt>,
}

impl Session {
    /// The session this conversation belongs to: itself, or the one it is a tab of.
    pub fn root(&self) -> &str {
        self.tab_of.as_deref().unwrap_or(&self.id)
    }
}

/// What new sessions on one kind of harness start with. Unset fields leave
/// the choice to the harness.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Defaults {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Effort per model, keyed by the name the harness lists the model under.
    /// Wins over `effort` whenever a session runs that model.
    #[serde(default)]
    pub model_effort: BTreeMap<String, String>,
}

impl Defaults {
    /// The preferred effort for `model`. `models` is the harness's model list,
    /// which maps aliases ("opus") to the ids sessions report back.
    pub fn effort_for(&self, model: Option<&str>, models: Option<&Value>) -> Option<String> {
        let resolve = |name: &str| -> String {
            models
                .and_then(|m| m.as_array())
                .and_then(|list| list.iter().find(|m| m["value"] == name))
                .and_then(|m| m["resolvedModel"].as_str())
                .unwrap_or(name)
                .to_string()
        };
        // A session without a model runs whatever the harness calls its default.
        let model = model.unwrap_or("default");
        let per_model = self.model_effort.get(model).or_else(|| {
            let target = resolve(model);
            self.model_effort.iter().find(|(name, _)| resolve(name) == target).map(|(_, effort)| effort)
        });
        per_model.or(self.effort.as_ref()).filter(|e| !e.is_empty()).cloned()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Session defaults per harness kind ("claude", "codex").
    pub defaults: BTreeMap<String, Defaults>,
    /// Put in front of the branch names the model picks, for example "me/".
    pub branch_prefix: String,
    /// Let the model title a session from its first prompt.
    pub auto_title: bool,
    /// Archive a session once it has gone this many days without a turn. 0 never does.
    pub archive_after_days: u32,
    /// Experimental: offer a summary of each conversation, made apart from it by a small model.
    pub summaries: bool,
    /// Give agents the project brain: its digest in the system prompt, its
    /// tools, and the notes Oak adds during a turn. Off, a harness starts
    /// with none of them; the brain itself is kept and can still be reviewed.
    pub brain: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            defaults: BTreeMap::new(),
            branch_prefix: String::new(),
            auto_title: true,
            archive_after_days: 5,
            summaries: false,
            brain: true,
        }
    }
}

impl Settings {
    pub fn defaults_for(&self, kind: &str) -> Defaults {
        self.defaults.get(kind).cloned().unwrap_or_default()
    }

    /// Drop blanks so "unset" has one spelling on disk.
    pub fn normalize(&mut self) {
        fn clean(value: &mut Option<String>) {
            *value = value.take().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        }
        for defaults in self.defaults.values_mut() {
            clean(&mut defaults.model);
            clean(&mut defaults.permission_mode);
            clean(&mut defaults.effort);
            defaults.model_effort.retain(|model, effort| !model.trim().is_empty() && !effort.trim().is_empty());
        }
        self.branch_prefix = crate::util::branch_name(&self.branch_prefix, true);
    }
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Data {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub clients: Vec<Client>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub sessions: Vec<Session>,
    /// The client new sessions on this machine start on. Each host keeps its own.
    #[serde(default)]
    pub default_client_id: Option<String>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub hosts: Vec<Host>,
    /// The host the daemon keeping this state runs on. None on a computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub here: Option<Here>,
}

pub struct Store {
    pub dir: PathBuf,
    pub data: Data,
}

impl Store {
    pub fn load(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(dir.join("sessions"));
        let _ = std::fs::create_dir_all(dir.join("index"));
        let path = dir.join("state.json");
        let data: Data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut store = Store { dir, data };
        store.seed();
        store
    }

    /// An id for something on this machine, made from `base`. A host's
    /// daemon puts the host's id in front (`Here`), as the computer that set
    /// it up named what it kept for that host ("server-claude").
    pub fn own_id(&self, base: &str) -> String {
        match &self.data.here {
            Some(here) => format!("{}-{base}", here.id),
            None => base.to_string(),
        }
    }

    /// The harnesses found on this machine, as clients it could have.
    pub fn found_clients(&self) -> Vec<Client> {
        let mut clients = discover_clients();
        for client in &mut clients {
            client.id = self.own_id(&client.id);
        }
        clients
    }

    /// Make sure the built-in home project and at least one client exist.
    fn seed(&mut self) {
        let mut changed = false;
        if !self.data.projects.iter().any(|p| p.home && p.host_id.is_none()) {
            // On a host it is the Home that host had while a computer kept its sessions.
            let wanted = match &self.data.here {
                Some(here) => format!("home-{}", here.id),
                None => "home".to_string(),
            };
            let id = if self.project(&wanted).is_some() { format!("home-{}", crate::util::new_id()) } else { wanted };
            self.data.projects.insert(
                0,
                Project {
                    id,
                    name: "Home".into(),
                    path: home_dir().to_string_lossy().into_owned(),
                    home: true,
                    created_at: now_ms(),
                    host_id: None,
                    session_order: Vec::new(),
                },
            );
            changed = true;
        }
        if self.data.clients.is_empty() {
            self.data.clients = self.found_clients();
            changed = true;
        }
        // This machine's default is one of its own clients.
        let default_ok = self
            .data
            .default_client_id
            .as_ref()
            .is_some_and(|id| self.data.clients.iter().any(|c| &c.id == id && c.host_id.is_none()));
        if !default_ok {
            let first = self.data.clients.iter().find(|c| c.host_id.is_none()).map(|c| c.id.clone());
            changed |= self.data.default_client_id != first;
            self.data.default_client_id = first;
        }
        changed |= self.adopt_orphans();
        changed |= self.mark_discovery();
        changed |= self.find_first_prompts();
        // A host that keeps its own sessions keeps its Home too.
        let hosts: Vec<Host> = self.data.hosts.iter().filter(|h| !h.daemon).cloned().collect();
        for host in &hosts {
            changed |= self.home_on(host);
        }
        if changed {
            let _ = self.save();
        }
    }

    /// A session from before every session got a worktree may work in its
    /// repository itself. That is a discovery session, so it is marked as one.
    /// Projects on hosts came later, so only this machine's are looked at.
    fn mark_discovery(&mut self) -> bool {
        let repos: Vec<&str> = self
            .data
            .projects
            .iter()
            .filter(|p| !p.home && p.host_id.is_none() && Path::new(&p.path).ancestors().any(|dir| dir.join(".git").exists()))
            .map(|p| p.id.as_str())
            .collect();
        let mut changed = false;
        for session in self.data.sessions.iter_mut() {
            if !session.discovery && session.worktree.is_none() && !session.worktree_pending && repos.contains(&session.project_id.as_str()) {
                session.discovery = true;
                changed = true;
            }
        }
        changed
    }

    /// A conversation from before Oak kept first prompts gets its own from its
    /// log. One that was only ever sent bare commands has none, and its log is
    /// read again at the next start.
    fn find_first_prompts(&mut self) -> bool {
        let waiting: Vec<(usize, PathBuf)> = self
            .data
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| s.first_prompt.is_none() && s.turn_count > 0)
            .map(|(i, s)| (i, self.log_path(&s.id)))
            .collect();
        let mut changed = false;
        for (i, log) in waiting {
            if let Some(found) = first_prompt_in(&log) {
                self.data.sessions[i].first_prompt = Some(found);
                changed = true;
            }
        }
        changed
    }

    /// Tabs whose session is gone (a build older than tabs deletes one record
    /// at a time) become a session again: the oldest takes the others as its tabs.
    fn adopt_orphans(&mut self) -> bool {
        let ids: Vec<String> = self.data.sessions.iter().map(|s| s.id.clone()).collect();
        let lost: Vec<String> = self
            .data
            .sessions
            .iter()
            .filter_map(|s| s.tab_of.clone())
            .filter(|root| !ids.contains(root))
            .collect();
        for root in &lost {
            self.promote(root);
        }
        !lost.is_empty()
    }

    /// Make the oldest tab of `root` the session the others are tabs of.
    /// Returns its id.
    fn promote(&mut self, root: &str) -> Option<String> {
        let heir = self.data.sessions.iter().find(|s| s.tab_of.as_deref() == Some(root))?.id.clone();
        for session in self.data.sessions.iter_mut().filter(|s| s.tab_of.as_deref() == Some(root)) {
            session.tab_of = (session.id != heir).then(|| heir.clone());
        }
        Some(heir)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = self.dir.join("state.json");
        let tmp = self.dir.join("state.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.data)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn session(&self, id: &str) -> Option<&Session> {
        self.data.sessions.iter().find(|s| s.id == id)
    }

    pub fn session_mut(&mut self, id: &str) -> Option<&mut Session> {
        self.data.sessions.iter_mut().find(|s| s.id == id)
    }

    /// A session and its tabs, in tab order: the session's own conversation
    /// first, then its tabs as they were added. `id` may be any of them.
    pub fn group(&self, id: &str) -> Vec<&Session> {
        let Some(root) = self.session(id).map(Session::root) else { return Vec::new() };
        self.data.sessions.iter().filter(|s| s.root() == root).collect()
    }

    /// The tabs of a session that are in use, in tab order: the ones not put
    /// away by themselves. `id` may be any tab of the session.
    pub fn open_tabs(&self, id: &str) -> Vec<&Session> {
        self.group(id).into_iter().filter(|s| s.tab_archived_at.is_none()).collect()
    }

    /// Whether a tab can leave the strip, by being archived or deleted: a
    /// session keeps at least one tab in use.
    pub fn can_leave(&self, id: &str) -> bool {
        self.open_tabs(id).iter().any(|s| s.id != id)
    }

    /// Take one conversation out of the list. When it is the one its
    /// session's tabs point at, the oldest tab takes its place. Returns the
    /// session the remaining tabs belong to, if any remain.
    pub fn remove_session(&mut self, id: &str) -> Option<String> {
        let at = self.data.sessions.iter().position(|s| s.id == id)?;
        let gone = self.data.sessions.remove(at);
        if let Some(root) = gone.tab_of {
            return Some(root);
        }
        let heir = self.promote(&gone.id);
        // The session keeps its place in its project's order under its heir's id.
        if let Some(project) = self.data.projects.iter_mut().find(|p| p.id == gone.project_id) {
            if let Some(slot) = project.session_order.iter().position(|s| *s == gone.id) {
                match &heir {
                    Some(heir) => project.session_order[slot] = heir.clone(),
                    None => {
                        project.session_order.remove(slot);
                    }
                }
            }
        }
        heir
    }

    /// Put a project's sessions in the order the user dragged them into.
    /// Ids that are not sessions of the project, tabs among them, are left
    /// out. Returns whether the order changed.
    pub fn order_sessions(&mut self, project_id: &str, ids: &[String]) -> bool {
        let mut order: Vec<String> = Vec::with_capacity(ids.len());
        for id in ids {
            let ours = self.session(id).is_some_and(|s| s.project_id == project_id && s.tab_of.is_none());
            if ours && !order.contains(id) {
                order.push(id.clone());
            }
        }
        let Some(project) = self.data.projects.iter_mut().find(|p| p.id == project_id) else { return false };
        if project.session_order == order {
            return false;
        }
        project.session_order = order;
        true
    }

    pub fn client(&self, id: &str) -> Option<&Client> {
        self.data.clients.iter().find(|c| c.id == id)
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.data.projects.iter().find(|p| p.id == id)
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.data.hosts.iter().find(|h| h.id == id)
    }

    /// Give a host its Home project, rooted at its home directory as this
    /// machine's is at ours, or point it at the home the host reports now.
    /// Returns whether anything changed.
    pub fn home_on(&mut self, host: &Host) -> bool {
        if host.home.is_empty() {
            return false;
        }
        let home = self.data.projects.iter_mut().find(|p| p.home && p.host_id.as_deref() == Some(host.id.as_str()));
        match home {
            Some(project) if project.path == host.home => false,
            Some(project) => {
                project.path = host.home.clone();
                true
            }
            None => {
                // After the projects already there, so this machine's Home stays first.
                let at = self.data.projects.iter().rposition(|p| p.home).map(|i| i + 1).unwrap_or(0);
                self.data.projects.insert(
                    at,
                    Project {
                        id: format!("home-{}", host.id),
                        name: "Home".into(),
                        path: host.home.clone(),
                        home: true,
                        created_at: now_ms(),
                        host_id: Some(host.id.clone()),
                        session_order: Vec::new(),
                    },
                );
                true
            }
        }
    }

    /// The client a new conversation in `project` runs on: `wanted` when it is
    /// on the project's machine, else that machine's default client.
    pub fn client_for(&self, project: &Project, wanted: Option<&str>) -> Option<&Client> {
        let here = |c: &&Client| c.host_id == project.host_id;
        wanted.and_then(|id| self.client(id)).filter(here).or_else(|| self.default_client(project.host_id.as_deref()))
    }

    /// The client new sessions on a machine (None is this one) start on: the
    /// one picked as its default while it is still there, else its first.
    pub fn default_client(&self, host: Option<&str>) -> Option<&Client> {
        let picked = match host {
            None => self.data.default_client_id.as_deref(),
            Some(id) => self.data.hosts.iter().find(|h| h.id == id).and_then(|h| h.default_client_id.as_deref()),
        };
        let here = |c: &&Client| c.host_id.as_deref() == host;
        picked.and_then(|id| self.client(id)).filter(here).or_else(|| self.data.clients.iter().find(here))
    }

    /// Make a client the default of the machine it is on.
    pub fn set_default_client(&mut self, id: &str) -> Result<(), String> {
        let host = self.client(id).ok_or("there is no such client")?.host_id.clone();
        let slot = match host {
            None => &mut self.data.default_client_id,
            Some(host) => &mut self.data.hosts.iter_mut().find(|h| h.id == host).ok_or("its host is gone")?.default_client_id,
        };
        *slot = Some(id.to_string());
        Ok(())
    }

    pub fn log_path(&self, session_id: &str) -> PathBuf {
        self.dir.join("sessions").join(format!("{session_id}.jsonl"))
    }

    /// Where a session's artifacts are kept.
    pub fn artifacts_path(&self, session_id: &str) -> PathBuf {
        self.dir.join("artifacts").join(session_id)
    }

    /// Sessions that have gone long enough without a turn in any of their
    /// tabs to be archived, as of `now`.
    pub fn idle_sessions(&self, now: u64) -> Vec<String> {
        let days = self.data.settings.archive_after_days as u64;
        if days == 0 {
            return Vec::new();
        }
        let limit = days * 24 * 60 * 60 * 1000;
        self.data
            .sessions
            .iter()
            .filter(|s| s.tab_of.is_none() && s.archived_at.is_none())
            .filter(|s| self.group(&s.id).iter().all(|tab| now.saturating_sub(tab.updated_at) >= limit))
            .map(|s| s.id.clone())
            .collect()
    }
}

/// Find a binary on PATH, falling back to the places user-level installers use.
/// Desktop launchers often start apps without the shell's PATH additions.
pub fn resolve_binary(command: &str) -> Option<PathBuf> {
    if command.contains('/') {
        let p = PathBuf::from(command);
        return p.exists().then_some(p);
    }
    let home = home_dir();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in [".local/bin", ".claude/local", ".bun/bin", ".npm-global/bin", ".cargo/bin"] {
        dirs.push(home.join(extra));
    }
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.into_iter().map(|d| d.join(command)).find(|p| p.is_file())
}

fn looks_like_claude_config(dir: &Path) -> bool {
    [".claude.json", ".credentials.json", "projects", "settings.json"]
        .iter()
        .any(|f| dir.join(f).exists())
}

/// Detect installed harnesses and extra Claude Code config directories
/// (`CLAUDE_CONFIG_DIR` profiles such as `~/.claude-work`).
pub fn discover_clients() -> Vec<Client> {
    let home = home_dir();
    let mut configs: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&home) {
        for entry in rd.flatten() {
            let path = entry.path();
            if config_suffix(&path).is_some() && path.is_dir() && looks_like_claude_config(&path) {
                configs.push(path);
            }
        }
    }
    let configs: Vec<String> = configs.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    clients_from(None, resolve_binary("claude").is_some(), &configs, resolve_binary("codex").is_some())
}

/// What a Claude Code config directory is called after `.claude-`, when it is one by its name.
fn config_suffix(dir: &Path) -> Option<String> {
    let name = dir.file_name()?.to_string_lossy().into_owned();
    let bare = name.trim_start_matches('.');
    let suffix = bare.strip_prefix("claude-").or_else(|| bare.strip_prefix("claude_"))?;
    (!suffix.is_empty()).then(|| suffix.to_string())
}

/// The clients a machine offers: Claude Code with its default config and with
/// each extra config directory, and Codex. On a host they carry its id and name.
pub fn clients_from(host: Option<&Host>, claude: bool, configs: &[String], codex: bool) -> Vec<Client> {
    let id = |base: &str| match host {
        Some(host) => format!("{}-{base}", host.id),
        None => base.to_string(),
    };
    let name = |base: &str| match host {
        Some(host) => format!("{base} on {}", host.name),
        None => base.to_string(),
    };
    let client = |id: String, name: String, kind: &str, env: BTreeMap<String, String>| Client {
        id,
        name,
        kind: kind.into(),
        command: kind.into(),
        args: vec![],
        env,
        host_id: host.map(|h| h.id.clone()),
    };
    let mut out = Vec::new();
    if claude {
        out.push(client(id("claude"), name("Claude"), "claude", BTreeMap::new()));
        let mut extra: Vec<(String, &String)> =
            configs.iter().filter_map(|dir| config_suffix(Path::new(dir)).map(|suffix| (suffix, dir))).collect();
        extra.sort();
        for (suffix, dir) in extra {
            let env = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_string(), dir.clone())]);
            out.push(client(id(&format!("claude-{suffix}")), name(&format!("Claude · {suffix}")), "claude", env));
        }
    }
    if codex {
        out.push(client(id("codex"), name("Codex"), "codex", BTreeMap::new()));
    }
    out
}

/// The program to start for a client. On this machine it is looked up the
/// way a terminal would, plus the places user-level installers use; on a
/// host the shell there finds it.
pub fn program(client: &Client) -> anyhow::Result<PathBuf> {
    if client.host_id.is_some() {
        return Ok(PathBuf::from(&client.command));
    }
    resolve_binary(&client.command).ok_or_else(|| anyhow::anyhow!("could not find \"{}\" on PATH", client.command))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn defaults() -> Defaults {
        Defaults {
            effort: Some("medium".into()),
            model_effort: BTreeMap::from([("opus".to_string(), "xhigh".to_string())]),
            ..Default::default()
        }
    }

    #[test]
    fn a_models_own_effort_wins() {
        let d = defaults();
        assert_eq!(d.effort_for(Some("opus"), None).as_deref(), Some("xhigh"));
        assert_eq!(d.effort_for(Some("sonnet"), None).as_deref(), Some("medium"));
        assert_eq!(Defaults::default().effort_for(Some("opus"), None), None);
    }

    #[test]
    fn each_machine_starts_sessions_on_its_own_default_client() {
        let data: Data = serde_json::from_value(json!({
            "clients": [
                { "id": "claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "work", "name": "Claude · work", "kind": "claude", "command": "claude" },
                { "id": "server-claude", "name": "Claude on server", "kind": "claude", "command": "claude", "host_id": "server" },
                { "id": "server-work", "name": "Claude · work on server", "kind": "claude", "command": "claude", "host_id": "server" },
            ],
            "hosts": [{ "id": "server", "name": "server", "destination": "server", "created_at": 1 }],
            "projects": [
                { "id": "oak", "name": "oak", "path": "/code/oak", "created_at": 1 },
                { "id": "app", "name": "app", "path": "/code/app", "host_id": "server", "created_at": 1 },
            ],
            "default_client_id": "claude",
        }))
        .unwrap();
        let mut store = Store { dir: PathBuf::from("/nowhere"), data };
        let picked = |store: &Store, project: &str, wanted: Option<&str>| {
            let project = store.data.projects.iter().find(|p| p.id == project).unwrap();
            store.client_for(project, wanted).map(|c| c.id.clone())
        };
        assert_eq!(picked(&store, "oak", None).as_deref(), Some("claude"));
        // A host with none picked starts on its first client.
        assert_eq!(picked(&store, "app", None).as_deref(), Some("server-claude"));
        store.set_default_client("work").unwrap();
        store.set_default_client("server-work").unwrap();
        assert_eq!(store.data.default_client_id.as_deref(), Some("work"));
        assert_eq!(picked(&store, "oak", None).as_deref(), Some("work"));
        assert_eq!(picked(&store, "app", None).as_deref(), Some("server-work"));
        // Asking for a client works on its own machine only.
        assert_eq!(picked(&store, "oak", Some("claude")).as_deref(), Some("claude"));
        assert_eq!(picked(&store, "oak", Some("server-claude")).as_deref(), Some("work"));
        assert!(store.set_default_client("nobody").is_err());
    }

    #[test]
    fn aliases_and_reported_ids_name_the_same_model() {
        let models = json!([
            { "value": "default", "resolvedModel": "claude-opus-5-5" },
            { "value": "opus", "resolvedModel": "claude-opus-5-5" },
            { "value": "sonnet", "resolvedModel": "claude-sonnet-5-5" },
        ]);
        let d = defaults();
        // What a running session reports, and a session left on the harness default.
        assert_eq!(d.effort_for(Some("claude-opus-5-5"), Some(&models)).as_deref(), Some("xhigh"));
        assert_eq!(d.effort_for(None, Some(&models)).as_deref(), Some("xhigh"));
        assert_eq!(d.effort_for(Some("claude-sonnet-5-5"), Some(&models)).as_deref(), Some("medium"));
    }

    #[test]
    fn settings_are_tidied_on_save() {
        let mut settings: Settings = serde_json::from_value(json!({
            "defaults": { "claude": { "model": "  ", "effort": "high", "model_effort": { "opus": "", "sonnet": "low" } } },
            "branch_prefix": " my work ",
        }))
        .unwrap();
        settings.normalize();
        let claude = &settings.defaults["claude"];
        assert_eq!(claude.model, None);
        assert_eq!(claude.effort.as_deref(), Some("high"));
        assert_eq!(claude.model_effort.len(), 1);
        assert_eq!(settings.branch_prefix, "my-work/");
        assert!(settings.auto_title);
        assert!(!settings.summaries);
    }

    #[test]
    fn older_state_files_still_load() {
        let data: Data = serde_json::from_value(json!({
            "sessions": [{
                "id": "a", "project_id": "p", "client_id": "c", "title": "t", "cwd": "/",
                "created_at": 1, "updated_at": 1,
            }],
        }))
        .unwrap();
        assert!(!data.sessions[0].worktree_pending);
        assert_eq!(data.sessions[0].effort, None);
        assert_eq!(data.sessions[0].tab_of, None);
        assert_eq!(data.sessions[0].tab_title, None);
        assert_eq!(data.sessions[0].tab_archived_at, None);
        assert_eq!(data.sessions[0].archived_at, None);
        assert_eq!(data.sessions[0].first_prompt, None);
        assert!(!data.sessions[0].artifacts_scanned);
        assert_eq!(data.settings.archive_after_days, 5);
        assert!(data.hosts.is_empty());
    }

    #[test]
    fn a_session_in_its_repository_itself_is_a_discovery_session() {
        let dir = std::env::temp_dir().join(format!("oak-discovery-{}", crate::util::new_id()));
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        std::fs::create_dir_all(dir.join("plain")).unwrap();
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let session = |id: &str, project: &str, extra: Value| {
            let mut s = json!({ "id": id, "project_id": project, "client_id": "c", "title": "t", "cwd": "/", "created_at": 1, "updated_at": 1 });
            s.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            s
        };
        let data: Data = serde_json::from_value(json!({
            "projects": [
                { "id": "home", "name": "Home", "path": path("repo"), "home": true, "created_at": 1 },
                { "id": "repo", "name": "repo", "path": path("repo"), "created_at": 1 },
                { "id": "sub", "name": "sub", "path": path("repo/src"), "created_at": 1 },
                { "id": "plain", "name": "plain", "path": path("plain"), "created_at": 1 },
            ],
            "sessions": [
                session("old", "repo", json!({})),
                session("sub", "sub", json!({})),
                session("branch", "repo", json!({ "worktree": { "path": "/w", "branch": "b" } })),
                session("pending", "repo", json!({ "worktree_pending": true })),
                session("home", "home", json!({})),
                session("plain", "plain", json!({})),
            ],
        }))
        .unwrap();
        let mut store = Store { dir: dir.clone(), data };
        assert!(store.mark_discovery());
        let marked: Vec<&str> = store.data.sessions.iter().filter(|s| s.discovery).map(|s| s.id.as_str()).collect();
        assert_eq!(marked, ["old", "sub"]);
        assert!(!store.mark_discovery());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_host_offers_its_own_clients() {
        let host = Host { id: "server".into(), name: "server".into(), destination: "me@server".into(), home: "/home/me".into(), uid: Some(1000), created_at: 1, default_client_id: None, daemon: false, ceding: false };
        let configs = vec!["/home/me/.claude-work".to_string(), "/home/me/.notclaude".to_string()];
        let clients = clients_from(Some(&host), true, &configs, true);
        let seen: Vec<(&str, &str, Option<&str>)> = clients.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.host_id.as_deref())).collect();
        assert_eq!(
            seen,
            [
                ("server-claude", "Claude on server", Some("server")),
                ("server-claude-work", "Claude · work on server", Some("server")),
                ("server-codex", "Codex on server", Some("server")),
            ]
        );
        assert_eq!(clients[1].env["CLAUDE_CONFIG_DIR"], "/home/me/.claude-work");
        // The shell there finds the program; here it is looked up.
        assert_eq!(program(&clients[0]).unwrap(), PathBuf::from("claude"));
        let here = clients_from(None, true, &[], false);
        assert_eq!((here[0].id.as_str(), here[0].name.as_str(), here[0].host_id.as_deref()), ("claude", "Claude", None));
    }

    #[test]
    fn a_hosts_daemon_names_what_it_makes_for_its_host() {
        let dir = std::env::temp_dir().join(format!("oak-here-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        // All its state says when it first starts: which host it is on, and a host it runs sessions on itself.
        let told = json!({
            "here": { "id": "server", "name": "server", "destination": "me@server" },
            "hosts": [
                { "id": "pi", "name": "pi", "destination": "pi@pi", "home": "/home/pi", "created_at": 1 },
                { "id": "nas", "name": "nas", "destination": "me@nas", "home": "/home/nas", "created_at": 1, "daemon": true },
            ],
        });
        std::fs::write(dir.join("state.json"), told.to_string()).unwrap();
        let store = Store::load(dir.clone());
        // Its Home and the harnesses it finds go by the ids the host's things have on the computer that set it up.
        assert!(store.project("home-server").is_some_and(|p| p.home && p.host_id.is_none()));
        assert!(store.project("home").is_none());
        assert!(store.data.clients.iter().all(|c| c.id.starts_with("server-") && c.host_id.is_none()));
        assert_eq!(store.own_id("claude"), "server-claude");
        // A host run from here has its Home here; one that keeps its own sessions keeps that too.
        assert!(store.project("home-pi").is_some_and(|p| p.host_id.as_deref() == Some("pi")));
        assert!(store.project("home-nas").is_none());
        // A computer's own daemon names things plainly.
        let own = Store { dir: PathBuf::from("/nowhere"), data: Data::default() };
        assert_eq!(own.own_id("claude"), "claude");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_host_has_a_home_after_this_machines() {
        let data: Data = serde_json::from_value(json!({
            "projects": [
                { "id": "home", "name": "Home", "path": "/home/me", "home": true, "created_at": 1 },
                { "id": "app", "name": "app", "path": "/code/app", "created_at": 1 },
            ],
        }))
        .unwrap();
        let mut store = Store { dir: PathBuf::from("/nowhere"), data };
        let host = Host { id: "server".into(), name: "server".into(), destination: "server".into(), home: "/home/jb".into(), uid: None, created_at: 1, default_client_id: None, daemon: false, ceding: false };
        assert!(store.home_on(&host));
        assert!(!store.home_on(&host));
        let order: Vec<(&str, &str, Option<&str>)> =
            store.data.projects.iter().map(|p| (p.id.as_str(), p.path.as_str(), p.host_id.as_deref())).collect();
        assert_eq!(order, [("home", "/home/me", None), ("home-server", "/home/jb", Some("server")), ("app", "/code/app", None)]);
        // The home the host reports now is where its Home is.
        assert!(store.home_on(&Host { home: "/srv/jb".into(), ..host.clone() }));
        assert_eq!(store.project("home-server").unwrap().path, "/srv/jb");
        // A host that has not said where its home is gets none.
        assert!(!store.home_on(&Host { id: "quiet".into(), home: String::new(), ..host }));
    }

    #[test]
    fn a_session_runs_on_a_client_of_its_projects_machine() {
        let data: Data = serde_json::from_value(json!({
            "clients": [
                { "id": "claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "server-claude", "name": "Claude on server", "kind": "claude", "command": "claude", "host_id": "server" },
                { "id": "server-codex", "name": "Codex on server", "kind": "codex", "command": "codex", "host_id": "server" },
            ],
            "default_client_id": "claude",
            "projects": [
                { "id": "here", "name": "here", "path": "/code", "created_at": 1 },
                { "id": "there", "name": "there", "path": "/srv/code", "created_at": 1, "host_id": "server" },
                { "id": "bare", "name": "bare", "path": "/srv/code", "created_at": 1, "host_id": "empty" },
            ],
        }))
        .unwrap();
        let store = Store { dir: PathBuf::from("/nowhere"), data };
        let pick = |project: &str, wanted: Option<&str>| store.client_for(store.project(project).unwrap(), wanted).map(|c| c.id.clone());
        assert_eq!(pick("here", None).as_deref(), Some("claude"));
        assert_eq!(pick("here", Some("server-claude")).as_deref(), Some("claude"));
        assert_eq!(pick("there", None).as_deref(), Some("server-claude"));
        assert_eq!(pick("there", Some("server-codex")).as_deref(), Some("server-codex"));
        assert_eq!(pick("there", Some("claude")).as_deref(), Some("server-claude"));
        assert_eq!(pick("bare", None), None);
    }

    #[test]
    fn sessions_go_idle_after_the_set_number_of_days() {
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let session = |id: &str, updated_at: u64, archived_at: Option<u64>| {
            json!({
                "id": id, "project_id": "p", "client_id": "c", "title": id, "cwd": "/",
                "created_at": 1, "updated_at": updated_at, "archived_at": archived_at,
            })
        };
        let now = 100 * DAY;
        let data: Data = serde_json::from_value(json!({
            "sessions": [
                session("fresh", now - 4 * DAY, None),
                session("stale", now - 5 * DAY, None),
                session("put-away", now - 30 * DAY, Some(now - 20 * DAY)),
            ],
        }))
        .unwrap();
        let mut store = Store { dir: PathBuf::from("/nowhere"), data };
        assert_eq!(store.idle_sessions(now), ["stale"]);
        store.data.settings.archive_after_days = 3;
        assert_eq!(store.idle_sessions(now), ["fresh", "stale"]);
        store.data.settings.archive_after_days = 0;
        assert!(store.idle_sessions(now).is_empty());
    }

    fn tabbed(sessions: Value) -> Store {
        let data: Data = serde_json::from_value(json!({ "sessions": sessions })).unwrap();
        Store { dir: PathBuf::from("/nowhere"), data }
    }

    fn tab(id: &str, tab_of: Option<&str>, updated_at: u64) -> Value {
        json!({
            "id": id, "project_id": "p", "client_id": "c", "title": "work", "cwd": "/",
            "created_at": 1, "updated_at": updated_at, "tab_of": tab_of,
        })
    }

    fn ids(sessions: Vec<&Session>) -> Vec<&str> {
        sessions.into_iter().map(|s| s.id.as_str()).collect()
    }

    #[test]
    fn a_session_and_its_tabs_are_found_from_any_of_them() {
        let store = tabbed(json!([tab("a", None, 1), tab("other", None, 1), tab("b", Some("a"), 1), tab("c", Some("a"), 1)]));
        assert_eq!(ids(store.group("a")), ["a", "b", "c"]);
        assert_eq!(ids(store.group("c")), ["a", "b", "c"]);
        assert_eq!(ids(store.group("other")), ["other"]);
        assert!(store.group("gone").is_empty());
    }

    #[test]
    fn closing_the_first_tab_hands_the_session_to_the_next() {
        let mut store = tabbed(json!([tab("a", None, 1), tab("b", Some("a"), 1), tab("c", Some("a"), 1)]));
        // A tab that goes leaves the rest as they were.
        assert_eq!(store.remove_session("c").as_deref(), Some("a"));
        assert_eq!(ids(store.group("a")), ["a", "b"]);
        // The session's own conversation goes: its oldest tab is the session now.
        let mut store = tabbed(json!([tab("a", None, 1), tab("b", Some("a"), 1), tab("c", Some("a"), 1)]));
        assert_eq!(store.remove_session("a").as_deref(), Some("b"));
        assert_eq!(store.session("b").unwrap().tab_of, None);
        assert_eq!(ids(store.group("c")), ["b", "c"]);
        // The last one leaves nothing behind.
        assert_eq!(store.remove_session("c").as_deref(), Some("b"));
        assert_eq!(store.remove_session("b"), None);
        assert!(store.data.sessions.is_empty());
    }

    #[test]
    fn a_dragged_order_keeps_only_the_projects_sessions_and_follows_them() {
        let mut store = tabbed(json!([tab("a", None, 1), tab("b", None, 1), tab("a2", Some("a"), 1), tab("c", None, 1)]));
        store.data.projects = serde_json::from_value(json!([{ "id": "p", "name": "p", "path": "/", "created_at": 1 }])).unwrap();
        store.session_mut("c").unwrap().project_id = "q".into();
        let order = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // A tab, another project's session, an unknown id and a repeat are left out.
        assert!(store.order_sessions("p", &order(&["b", "a2", "c", "gone", "a", "b"])));
        assert_eq!(store.data.projects[0].session_order, ["b", "a"]);
        assert!(!store.order_sessions("p", &order(&["b", "a"])));
        assert!(!store.order_sessions("nowhere", &order(&["b"])));
        // The session's own conversation goes: its tab takes its place.
        store.remove_session("a");
        assert_eq!(store.data.projects[0].session_order, ["b", "a2"]);
        store.remove_session("b");
        assert_eq!(store.data.projects[0].session_order, ["a2"]);
    }

    #[test]
    fn a_session_keeps_a_tab_in_use() {
        let mut store = tabbed(json!([tab("a", None, 1), tab("b", Some("a"), 1), tab("c", Some("a"), 1)]));
        assert!(store.can_leave("a") && store.can_leave("c"));
        store.session_mut("a").unwrap().tab_archived_at = Some(5);
        store.session_mut("c").unwrap().tab_archived_at = Some(6);
        // The archived ones are still the session's, out of the strip.
        assert_eq!(ids(store.group("b")), ["a", "b", "c"]);
        assert_eq!(ids(store.open_tabs("a")), ["b"]);
        // The last one in use stays; one already put away can still be deleted.
        assert!(!store.can_leave("b"));
        assert!(store.can_leave("c"));
        assert!(!tabbed(json!([tab("only", None, 1)])).can_leave("only"));
    }

    #[test]
    fn tabs_left_without_their_session_become_one() {
        let mut store = tabbed(json!([tab("b", Some("gone"), 1), tab("c", Some("gone"), 1), tab("x", None, 1)]));
        assert!(store.adopt_orphans());
        assert_eq!(ids(store.group("c")), ["b", "c"]);
        assert_eq!(store.session("b").unwrap().tab_of, None);
        assert!(!store.adopt_orphans());
    }

    #[test]
    fn a_first_prompt_is_one_that_asks_for_something() {
        assert_eq!(FirstPrompt::of("/clear", 1, 2), None);
        assert_eq!(FirstPrompt::of("/model opus", 1, 2), None);
        let goal = FirstPrompt::of("  /goal fix the flaky test\n", 3, 4).unwrap();
        assert_eq!(goal, FirstPrompt { text: "/goal fix the flaky test".into(), seq: 3, ts: 4, cut: false });
        // A long one is cut by characters, not in the middle of one.
        let long = FirstPrompt::of(&"é".repeat(FIRST_PROMPT_MAX + 1), 1, 2).unwrap();
        assert_eq!(long.text.chars().count(), FIRST_PROMPT_MAX);
        assert!(long.cut);
    }

    #[test]
    fn a_conversation_from_before_gets_its_first_prompt_from_its_log() {
        let dir = std::env::temp_dir().join(format!("oak-first-prompt-{}", crate::util::new_id()));
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        let line = |seq: u64, kind: &str, data: Value| json!({ "session_id": "a", "seq": seq, "ts": seq * 10, "kind": kind, "data": data }).to_string();
        let log = [
            line(1, "oak", json!({ "type": "preparing", "text": "fix the flaky test" })),
            line(2, "in", json!({ "type": "user", "text": "/clear" })),
            line(3, "out", json!({ "type": "assistant", "text": "cleared" })),
            line(4, "in", json!({ "type": "queue_add", "id": "q", "text": "a message that waits" })),
            line(5, "in", json!({ "type": "user", "text": "fix the flaky test" })),
            line(6, "in", json!({ "type": "user", "text": "and then the slow one" })),
        ];
        std::fs::write(dir.join("sessions/a.jsonl"), log.join("\n")).unwrap();
        std::fs::write(dir.join("sessions/bare.jsonl"), line(1, "in", json!({ "type": "user", "text": "/clear" }))).unwrap();
        let used = |id: &str| {
            let mut session = tab(id, None, 1);
            session["turn_count"] = json!(1);
            session
        };
        let mut kept = used("kept");
        kept["first_prompt"] = json!({ "text": "already kept", "seq": 1, "ts": 1 });
        let mut store = tabbed(json!([used("a"), used("bare"), used("no-log"), kept, tab("unused", None, 1)]));
        store.dir = dir.clone();
        assert!(store.find_first_prompts());
        let first = |id: &str| store.session(id).unwrap().first_prompt.clone();
        assert_eq!(first("a"), Some(FirstPrompt { text: "fix the flaky test".into(), seq: 5, ts: 50, cut: false }));
        assert_eq!(first("kept").map(|p| p.text), Some("already kept".to_string()));
        // Only bare commands so far, no log at all, never used: nothing to go by.
        assert_eq!((first("bare"), first("no-log"), first("unused")), (None, None, None));
        assert!(!store.find_first_prompts());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_is_idle_only_when_all_its_tabs_are() {
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let now = 100 * DAY;
        let store = tabbed(json!([
            tab("quiet", None, now - 9 * DAY),
            tab("quiet-tab", Some("quiet"), now - 8 * DAY),
            tab("old", None, now - 9 * DAY),
            tab("busy-tab", Some("old"), now - DAY),
        ]));
        // A tab is never listed by itself: its session is what gets archived.
        assert_eq!(store.idle_sessions(now), ["quiet"]);
    }
}
