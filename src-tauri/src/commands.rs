//! The commands the interface calls, by name. Thin wrappers over the hub,
//! store and git modules. The same commands answer the window of the app
//! the hub runs in and every client of a daemon (`daemon.rs`), so nothing
//! here knows how a call arrived.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::forge::{Forge, PullRequest};
use crate::git;
use crate::harness::{McpAction, Usage};
use crate::hub::{Hub, NewSession, Status};
use crate::remote::Machine;
use crate::search;
use crate::store::{Client, Here, Host, Project, Session, Settings};
use crate::util::{home_dir, new_id, slugify};

type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// What answers the calls: the hub, with the search index and the forge beside it.
pub struct Core {
    pub hub: Arc<Hub>,
    pub index: Arc<search::Index>,
    pub forge: Arc<Forge>,
}

impl Core {
    pub fn new(hub: Arc<Hub>) -> Arc<Core> {
        Arc::new(Core { hub, index: Arc::new(search::Index::default()), forge: Arc::new(Forge::default()) })
    }
}

/// What a command answers: a value, or the bytes of a file.
#[derive(Debug)]
pub enum Reply {
    Json(Value),
    Bytes(Vec<u8>),
}

fn json_of(value: impl Serialize) -> Res<Reply> {
    serde_json::to_value(value).map(Reply::Json).map_err(err)
}

fn done() -> Res<Reply> {
    Ok(Reply::Json(Value::Null))
}

/// The commands that change nothing the daemon keeps, which go on for a host
/// while its sessions are handed to its own daemon.
const READS: &[&str] = &[
    "get_state",
    "repo_info",
    "artifact_read",
    "scratch_files",
    "scratch_read",
    "load_session",
    "stop_session",
    "diff",
    "file_at",
    "session_git",
    "git_status",
    "search",
    "brain_view",
    "discover",
    "list_dir",
];

/// The argument `key` of a call. A missing one reads as null, which is
/// None for an optional argument.
fn arg<T: DeserializeOwned>(args: &Value, key: &str) -> Res<T> {
    serde_json::from_value(args.get(key).cloned().unwrap_or(Value::Null)).map_err(|e| format!("{key}: {e}"))
}

/// Answer one call. `args` holds the arguments by the names the interface
/// gives them (`projectId`).
pub async fn dispatch(core: &Core, cmd: &str, args: Value) -> Res<Reply> {
    let hub = &core.hub;
    let a = &args;
    // While a host's sessions are handed to its own daemon, what this one
    // keeps for it is being copied: a change now would not go along. Only
    // what reads may go on there.
    if !READS.contains(&cmd) && hub.held(a) {
        return Err("this host's sessions are moving to its own daemon; try again in a moment".into());
    }
    match cmd {
        "get_state" => json_of(get_state(hub).await?),

        "add_project" => {
            let host: Option<String> = arg(a, "hostId")?;
            json_of(hub.add_project(&arg::<String>(a, "path")?, host.as_deref()).await.map_err(err)?)
        }
        "remove_project" => {
            hub.remove_project(&arg::<String>(a, "id")?).await.map_err(err)?;
            done()
        }
        "rename_project" => {
            rename_project(hub, &arg::<String>(a, "id")?, &arg::<String>(a, "name")?)?;
            done()
        }
        "repo_info" => json_of(repo_info(hub, &arg::<String>(a, "projectId")?).await?),

        "create_session" => json_of(hub.create_session(arg::<NewSession>(a, "req")?).await.map_err(err)?),
        "rename_session" => {
            hub.rename_session(&arg::<String>(a, "id")?, &arg::<String>(a, "title")?);
            done()
        }
        "reorder_sessions" => {
            hub.reorder_sessions(&arg::<String>(a, "projectId")?, &arg::<Vec<String>>(a, "ids")?).map_err(err)?;
            done()
        }
        "delete_session" => {
            hub.delete_session(&arg::<String>(a, "id")?, arg::<bool>(a, "removeWorktree")?).await.map_err(err)?;
            done()
        }
        "create_tab" => json_of(hub.create_tab(&arg::<String>(a, "id")?, arg::<Option<String>>(a, "clientId")?).map_err(err)?),
        "rename_tab" => {
            hub.rename_tab(&arg::<String>(a, "id")?, &arg::<String>(a, "title")?);
            done()
        }
        "archive_tab" => {
            hub.archive_tab(&arg::<String>(a, "id")?).await.map_err(err)?;
            done()
        }
        "unarchive_tab" => {
            hub.unarchive_tab(&arg::<String>(a, "id")?).map_err(err)?;
            done()
        }
        "delete_tab" => json_of(hub.delete_tab(&arg::<String>(a, "id")?).await.map_err(err)?),
        "archive_session" => {
            hub.archive_session(&arg::<String>(a, "id")?).await.map_err(err)?;
            done()
        }
        "unarchive_session" => {
            hub.unarchive_session(&arg::<String>(a, "id")?).map_err(err)?;
            done()
        }

        // The bytes of one stored version of an artifact.
        "artifact_read" => {
            let path = hub.artifact_file(&arg::<String>(a, "id")?, &arg::<String>(a, "file")?).map_err(err)?;
            Ok(Reply::Bytes(tokio::fs::read(path).await.map_err(err)?))
        }
        // The session's scratch files that exist right now.
        "scratch_files" => json_of(hub.scratch_files(&arg::<String>(a, "id")?).await.map_err(err)?),
        // What a scratch file holds now. Unlike an artifact there is no copy: this is the file itself.
        "scratch_read" => {
            let path = hub.scratch_file(&arg::<String>(a, "id")?, &arg::<String>(a, "path")?).await.map_err(err)?;
            let size = tokio::fs::metadata(&path).await.map_err(err)?.len();
            if size > 25 * 1024 * 1024 {
                return Err("this file is too large to show".into());
            }
            Ok(Reply::Bytes(tokio::fs::read(path).await.map_err(err)?))
        }
        // Sum up one stretch of a conversation and log the summary (experimental).
        // `messages` holds the log line of each message the digest numbers.
        "summarize" => {
            let messages: Vec<u64> = arg(a, "messages")?;
            hub.summarize(&arg::<String>(a, "id")?, &arg::<String>(a, "stretch")?, arg(a, "turn")?, &arg::<String>(a, "digest")?, &messages)
                .await
                .map_err(err)?;
            done()
        }
        // Bring a turn's checklist up to date and log it (experimental). `digest` holds
        // the list so far and what happened since; `final` says the turn is over.
        "checklist" => {
            hub.checklist(&arg::<String>(a, "id")?, arg(a, "turn")?, &arg::<String>(a, "digest")?, arg(a, "final")?).await.map_err(err)?;
            done()
        }

        "load_session" => Ok(Reply::Json(hub.load(&arg::<String>(a, "id")?).await.map_err(err)?)),
        "start_session" => {
            hub.start(&arg::<String>(a, "id")?).await.map_err(err)?;
            done()
        }
        "stop_session" => {
            hub.stop(&arg::<String>(a, "id")?).await;
            done()
        }
        "send_message" => {
            hub.send(&arg::<String>(a, "id")?, arg(a, "text")?).await.map_err(err)?;
            done()
        }
        "interrupt" => {
            hub.interrupt(&arg::<String>(a, "id")?).await.map_err(err)?;
            done()
        }
        // Queue a message, or change what is queued (`queue::Action`).
        "queue" => {
            hub.queue(&arg::<String>(a, "id")?, arg(a, "action")?).await.map_err(err)?;
            done()
        }
        "respond_permission" => {
            hub.respond_permission(&arg::<String>(a, "id")?, &arg::<String>(a, "requestId")?, arg(a, "decision")?)
                .await
                .map_err(err)?;
            done()
        }
        // Whether the user trusts the folder a conversation works in, which its harness asked about.
        "answer_trust" => {
            hub.answer_trust(&arg::<String>(a, "id")?, arg(a, "trusted")?).await.map_err(err)?;
            done()
        }
        // How a conversation's MCP servers stand, after connecting to one again or turning one on or off.
        "mcp" => Ok(Reply::Json(hub.mcp(&arg::<String>(a, "id")?, arg::<McpAction>(a, "action")?).await.map_err(err)?)),
        "set_model" => {
            hub.set_model(&arg::<String>(a, "id")?, arg(a, "model")?).await.map_err(err)?;
            done()
        }
        "set_permission_mode" => {
            hub.set_permission_mode(&arg::<String>(a, "id")?, arg(a, "mode")?).await.map_err(err)?;
            done()
        }
        "set_effort" => {
            hub.set_effort(&arg::<String>(a, "id")?, arg(a, "effort")?).await.map_err(err)?;
            done()
        }

        "save_settings" => {
            let saved = hub.save_settings(arg::<Settings>(a, "settings")?).map_err(err)?;
            // A shorter wait before archiving applies to the sessions already past it.
            hub.archive_idle().await;
            json_of(saved)
        }

        "diff" => {
            let came_in: Option<bool> = arg(a, "cameIn")?;
            let own: Option<bool> = arg(a, "own")?;
            let id = arg::<String>(a, "id")?;
            json_of(diff(hub, &id, arg(a, "from")?, arg(a, "to")?, came_in.unwrap_or(false), own.unwrap_or(false)).await?)
        }
        "file_at" => {
            let (m, cwd) = session_cwd(hub, &arg::<String>(a, "id")?)?;
            json_of(git::show_file(&m, &cwd, &arg::<String>(a, "rev")?, &arg::<String>(a, "path")?).await.map_err(err)?)
        }
        "session_git" => {
            let fresh = arg::<Option<bool>>(a, "fresh")?.unwrap_or(false);
            // The app asks the forge itself, with the user's own gh, when the daemon is elsewhere.
            let forge = arg::<Option<bool>>(a, "forge")?.unwrap_or(true).then_some(&core.forge);
            json_of(session_git(hub, forge, arg(a, "ids")?, fresh).await)
        }
        "git_status" => {
            let (m, cwd) = session_cwd(hub, &arg::<String>(a, "id")?)?;
            json_of(git::status(&m, &cwd).await)
        }
        "search" => json_of(search(hub, &core.index, arg(a, "query")?).await?),

        // A project's brain: every entry, whatever its status, and the subjects.
        "brain_view" => Ok(Reply::Json(hub.brain_view(&arg::<String>(a, "projectId")?))),
        // Approve or reject an entry that waits for review.
        "brain_verdict" => {
            let note: Option<String> = arg(a, "note")?;
            hub.brain_verdict(&arg::<String>(a, "projectId")?, &arg::<String>(a, "id")?, arg(a, "approve")?, note.as_deref())
                .map_err(err)?;
            done()
        }
        "brain_amend" => {
            hub.brain_amend(&arg::<String>(a, "projectId")?, &arg::<String>(a, "id")?, &arg::<Value>(a, "patch")?).map_err(err)?;
            done()
        }
        "brain_retract" => {
            let reason: Option<String> = arg(a, "reason")?;
            hub.brain_retract(&arg::<String>(a, "projectId")?, &arg::<String>(a, "id")?, reason.as_deref()).map_err(err)?;
            done()
        }
        // Ask the agent that proposed an entry to reword it. Answers the session asked.
        "brain_revise" => json_of(
            hub.brain_request_revision(&arg::<String>(a, "projectId")?, &arg::<String>(a, "id")?, &arg::<String>(a, "note")?)
                .await
                .map_err(err)?,
        ),
        // Take an entry up with the agent that proposed it. Answers the session asked.
        "brain_take_up" => json_of(
            hub.brain_take_up(&arg::<String>(a, "projectId")?, &arg::<String>(a, "id")?, &arg::<String>(a, "note")?)
                .await
                .map_err(err)?,
        ),
        // Accept a class of proposal without review from now on, or stop doing so.
        "brain_policy" => {
            hub.brain_policy(&arg::<String>(a, "projectId")?, &arg::<String>(a, "class")?, arg(a, "auto")?).map_err(err)?;
            done()
        }
        // What the user has set for a project's brain.
        "brain_settings" => {
            hub.brain_settings(&arg::<String>(a, "projectId")?, &arg::<crate::brain::Settings>(a, "settings")?).map_err(err)?;
            done()
        }
        "brain_subject_save" => {
            hub.brain_subject_save(&arg::<String>(a, "projectId")?, &arg::<String>(a, "name")?, &arg::<Value>(a, "fields")?)
                .map_err(err)?;
            done()
        }
        "brain_subject_remove" => {
            hub.brain_subject_remove(&arg::<String>(a, "projectId")?, &arg::<String>(a, "name")?).map_err(err)?;
            done()
        }
        // Clear the "files changed" flag on an entry that still holds.
        "brain_dismiss" => {
            hub.brain_dismiss(&arg::<String>(a, "projectId")?, &arg::<String>(a, "id")?).map_err(err)?;
            done()
        }

        "save_client" => json_of(save_client(hub, arg(a, "client")?)?),
        "delete_client" => {
            delete_client(hub, &arg::<String>(a, "id")?)?;
            done()
        }
        "set_default_client" => {
            set_default_client(hub, &arg::<String>(a, "id")?)?;
            done()
        }
        "discover" => json_of(discover(hub)),

        // Add a host (no `id`) or change one. Oak connects to it first and adds a
        // client for each harness it finds there; a host it cannot reach is not saved.
        "save_host" => {
            let id: Option<String> = arg(a, "id")?;
            let host = hub
                .save_host(id.as_deref().filter(|id| !id.is_empty()), &arg::<String>(a, "name")?, &arg::<String>(a, "destination")?)
                .await
                .map_err(err)?;
            json_of(host)
        }
        "remove_host" => {
            hub.remove_host(&arg::<String>(a, "id")?).map_err(err)?;
            done()
        }
        // Handing a host's sessions to a daemon of its own (`handover.rs`): hold
        // them, list what goes, and let go of it once that daemon has it.
        "host_hold" => {
            hub.host_hold(&arg::<String>(a, "host")?).await.map_err(|e| format!("{e:#}"))?;
            done()
        }
        "host_release" => {
            hub.host_release(&arg::<String>(a, "host")?);
            done()
        }
        "host_part" => Ok(Reply::Json(hub.host_part(&arg::<String>(a, "host")?).map_err(err)?)),
        "host_cede" => {
            hub.host_cede(&arg::<String>(a, "host")?).map_err(|e| format!("{e:#}"))?;
            done()
        }
        // The folders in a directory on the daemon's machine or on a host, for
        // picking a project. No path is the home directory there.
        "list_dir" => {
            let host: Option<String> = arg(a, "hostId")?;
            let path: Option<String> = arg(a, "path")?;
            let machine = hub.host_machine(host.as_deref()).map_err(err)?;
            json_of(machine.list_dir(path.as_deref()).await.map_err(err)?)
        }

        other => Err(format!("Oak does not know the command {other}")),
    }
}

#[derive(Serialize)]
pub struct ProjectView {
    #[serde(flatten)]
    project: Project,
    is_git: bool,
    branch: Option<String>,
    exists: bool,
    /// The project's host answered when last asked. Always true on this machine.
    reachable: bool,
}

#[derive(Serialize)]
pub struct AppState {
    home: String,
    data_dir: String,
    clients: Vec<Client>,
    hosts: Vec<Host>,
    default_client_id: Option<String>,
    settings: Settings,
    projects: Vec<ProjectView>,
    sessions: Vec<Session>,
    statuses: HashMap<String, Status>,
    client_info: HashMap<String, Value>,
    /// What each client's account has used of its plan, as last reported.
    client_usage: HashMap<String, Usage>,
    /// Brain entries waiting for review, per project.
    brain_pending: HashMap<String, usize>,
    /// The host the daemon runs on. None on a computer, whose daemon is the app.
    machine: Option<Here>,
}

async fn get_state(hub: &Arc<Hub>) -> Res<AppState> {
    let (clients, hosts, default_client_id, settings, projects, sessions, data_dir, machine) = {
        let store = hub.store.lock().unwrap();
        (
            store.data.clients.clone(),
            store.data.hosts.clone(),
            store.data.default_client_id.clone(),
            store.data.settings.clone(),
            store.data.projects.clone(),
            store.data.sessions.clone(),
            store.dir.to_string_lossy().into_owned(),
            store.data.here.clone(),
        )
    };
    let mut views = Vec::with_capacity(projects.len());
    for project in projects {
        // A project on a host shows what was last seen of it: the state never waits on the network.
        if project.host_id.is_some() {
            let look = hub.host_look(&project);
            views.push(ProjectView { project, is_git: look.is_git, branch: look.branch, exists: look.exists, reachable: look.reachable });
            continue;
        }
        let path = PathBuf::from(&project.path);
        let exists = path.is_dir();
        let is_git = exists && git::repo_root(&Machine::Local, &path).await.is_some();
        let branch = if is_git { git::current_branch(&Machine::Local, &path).await } else { None };
        views.push(ProjectView { project, is_git, branch, exists, reachable: true });
    }
    let client_info = hub.client_info.lock().unwrap().clone();
    let client_usage = hub.client_usage.lock().unwrap().clone();
    Ok(AppState {
        home: home_dir().to_string_lossy().into_owned(),
        data_dir,
        clients,
        hosts,
        default_client_id,
        settings,
        projects: views,
        sessions,
        statuses: hub.statuses(),
        client_info,
        client_usage,
        brain_pending: hub.brain_pending(),
        machine,
    })
}

// ---------------------------------------------------------------- projects

fn rename_project(hub: &Hub, id: &str, name: &str) -> Res<()> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Ok(());
    }
    {
        let mut store = hub.store.lock().unwrap();
        if let Some(p) = store.data.projects.iter_mut().find(|p| p.id == id) {
            p.name = name;
        }
        store.save().map_err(err)?;
    }
    hub.emit_state();
    Ok(())
}

#[derive(Serialize)]
pub struct RepoInfo {
    is_git: bool,
    branch: Option<String>,
    /// The branch new work normally starts from.
    default_branch: Option<String>,
    branches: Vec<String>,
    worktrees: Vec<git::WorktreeEntry>,
}

/// Branches and worktrees of a project's repository, for the new-session form.
async fn repo_info(hub: &Hub, project_id: &str) -> Res<RepoInfo> {
    let path = {
        let store = hub.store.lock().unwrap();
        store.project(project_id).map(|p| PathBuf::from(&p.path)).ok_or("project not found")?
    };
    let m = hub.machine(project_id).map_err(err)?;
    // A host that cannot be asked is an error, not a directory git does not track.
    if git::find_root(&m, &path).await.map_err(err)?.is_none() {
        return Ok(RepoInfo { is_git: false, branch: None, default_branch: None, branches: vec![], worktrees: vec![] });
    }
    let (branch, default_branch, branches, worktrees) =
        tokio::join!(git::current_branch(&m, &path), git::default_branch(&m, &path), git::branches(&m, &path), git::worktree_list(&m, &path));
    Ok(RepoInfo { is_git: true, branch, default_branch, branches, worktrees })
}

// ------------------------------------------------------------------- diffs

/// Where a session works: its machine and directory.
fn session_cwd(hub: &Hub, id: &str) -> Res<(Machine, PathBuf)> {
    let cwd = {
        let store = hub.store.lock().unwrap();
        store.session(id).map(|s| PathBuf::from(&s.cwd)).ok_or_else(|| "session not found".to_string())?
    };
    Ok((hub.session_machine(id).map_err(err)?, cwd))
}

#[derive(Serialize)]
pub struct Diff {
    from: String,
    to: String,
    files: Vec<git::FileStat>,
    patch: String,
    /// Files that came in from the base branch rather than from the session.
    came_in: Option<git::CameIn>,
}

/// Changes between two snapshots. `to = "now"` snapshots the working tree
/// first; `from = "HEAD"` compares against the last commit. What came in
/// from the base branch between the snapshots is left out unless `came_in`.
/// `own` keeps only the files the conversation's own turns changed, for a
/// checkout others change too.
async fn diff(hub: &Hub, id: &str, from: String, to: String, came_in: bool, own: bool) -> Res<Diff> {
    let (m, cwd) = session_cwd(hub, id)?;
    let to = if to == "now" {
        hub.snapshot_now(id).await.map_err(err)?.ok_or("not a git repository")?
    } else {
        to
    };
    let only = if own {
        let mut paths: Vec<String> = hub.touched(&[id.to_string()]).await.into_iter().collect();
        paths.sort();
        Some(paths)
    } else {
        None
    };
    if from == to || only.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Diff { from, to, files: vec![], patch: String::new(), came_in: None });
    }
    let came = match from.as_str() {
        "HEAD" => None,
        _ => git::came_in(&m, &cwd, &from, &to, hub.session_base(id).as_deref()).await,
    };
    let exclude: &[String] = match (&came, came_in) {
        (Some(c), false) => c.paths.as_slice(),
        _ => &[],
    };
    let only = only.as_deref();
    let (files, patch) =
        tokio::join!(git::diff_files(&m, &cwd, &from, &to, only, exclude), git::diff_patch(&m, &cwd, &from, &to, only, exclude));
    Ok(Diff { from, to, files: files.map_err(err)?, patch: patch.map_err(err)?, came_in: came })
}

/// Where a session's branch stands: its changes against the branch it
/// started from, and its pull request.
#[derive(Serialize)]
pub struct SessionGit {
    #[serde(flatten)]
    branch: git::Branch,
    pr: Option<PullRequest>,
}

/// Git and pull request state of sessions, by id. Sessions that are not in a
/// repository are left out. `fresh` asks the forge again even when its last
/// answer is recent, as after a turn that may have opened a pull request.
/// Without a forge, no pull requests. A discovery session shares its
/// checkout, so only the files its own turns changed count, and the
/// branch's commits and pull request are left out.
async fn session_git(hub: &Arc<Hub>, forge: Option<&Arc<Forge>>, ids: Vec<String>, fresh: bool) -> HashMap<String, SessionGit> {
    let mut tasks = tokio::task::JoinSet::new();
    for id in ids {
        let Ok((m, cwd)) = session_cwd(hub, &id) else { continue };
        let base = hub.session_base(&id);
        let discovery = hub.store.lock().unwrap().session(&id).is_some_and(|s| s.discovery);
        let forge = forge.cloned();
        let hub = hub.clone();
        tasks.spawn(async move {
            let branch = if discovery {
                let own = hub.touched(&hub.conversations(&id)).await;
                git::shared(&m, &cwd, &own).await?
            } else {
                git::branch(&m, &cwd, base.as_deref()).await?
            };
            let pr = match (forge, branch.repo.as_deref(), branch.branch.as_deref()) {
                (Some(forge), Some(repo), Some(head)) => forge.pull_request(repo, head, fresh).await,
                _ => None,
            };
            Some((id, SessionGit { branch, pr }))
        });
    }
    let mut out = HashMap::new();
    while let Some(done) = tasks.join_next().await {
        if let Ok(Some((id, git))) = done {
            out.insert(id, git);
        }
    }
    out
}

/// Sessions whose conversation mentions every word of `query`.
async fn search(hub: &Hub, index: &Arc<search::Index>, query: String) -> Res<Vec<search::SessionHits>> {
    let logs: Vec<(String, PathBuf)> = {
        let store = hub.store.lock().unwrap();
        store.data.sessions.iter().map(|s| (s.id.clone(), store.log_path(&s.id))).collect()
    };
    let index = index.clone();
    // Reading logs is blocking work, and the first search reads all of them.
    tokio::task::spawn_blocking(move || index.search(&logs, &query)).await.map_err(err)
}

// ----------------------------------------------------------------- clients

fn save_client(hub: &Hub, mut client: Client) -> Res<Client> {
    client.name = client.name.trim().to_string();
    client.command = client.command.trim().to_string();
    if client.name.is_empty() || client.command.is_empty() {
        return Err("a client needs a name and a command".into());
    }
    {
        let mut store = hub.store.lock().unwrap();
        if client.id.is_empty() {
            let slug = slugify(&client.name);
            let base = store.own_id(&slug);
            client.id = if slug.is_empty() || store.client(&base).is_some() {
                format!("{base}-{}", &new_id()[..4])
            } else {
                base
            };
            store.data.clients.push(client.clone());
        } else if let Some(existing) = store.data.clients.iter_mut().find(|c| c.id == client.id) {
            *existing = client.clone();
        } else {
            store.data.clients.push(client.clone());
        }
        store.save().map_err(err)?;
    }
    hub.emit_state();
    Ok(client)
}

fn delete_client(hub: &Hub, id: &str) -> Res<()> {
    {
        let mut store = hub.store.lock().unwrap();
        if store.data.sessions.iter().any(|s| s.client_id == id) {
            return Err("this client still has sessions".into());
        }
        store.data.clients.retain(|c| c.id != id);
        if store.data.default_client_id.as_deref() == Some(id) {
            store.data.default_client_id = store.data.clients.iter().find(|c| c.host_id.is_none()).map(|c| c.id.clone());
        }
        // A host without one picked starts sessions on its first client.
        for host in store.data.hosts.iter_mut().filter(|h| h.default_client_id.as_deref() == Some(id)) {
            host.default_client_id = None;
        }
        store.save().map_err(err)?;
    }
    hub.emit_state();
    Ok(())
}

/// Make a client the one new sessions on its machine start on.
fn set_default_client(hub: &Hub, id: &str) -> Res<()> {
    {
        let mut store = hub.store.lock().unwrap();
        store.set_default_client(id)?;
        store.save().map_err(err)?;
    }
    hub.emit_state();
    Ok(())
}

/// Clients found on the daemon's machine that are not configured yet.
fn discover(hub: &Hub) -> Vec<Client> {
    let store = hub.store.lock().unwrap();
    store
        .found_clients()
        .into_iter()
        .filter(|c| {
            !store
                .data
                .clients
                .iter()
                .any(|e| e.host_id.is_none() && e.kind == c.kind && e.command == c.command && e.env == c.env)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn arguments_are_read_by_name() {
        let args = json!({ "id": "s1", "hostId": null, "ids": ["a", "b"], "fresh": true });
        assert_eq!(arg::<String>(&args, "id").unwrap(), "s1");
        assert_eq!(arg::<Option<String>>(&args, "hostId").unwrap(), None);
        // One the interface left out reads as none.
        assert_eq!(arg::<Option<String>>(&args, "path").unwrap(), None);
        assert_eq!(arg::<Vec<String>>(&args, "ids").unwrap(), ["a", "b"]);
        assert!(arg::<bool>(&args, "fresh").unwrap());
        assert!(arg::<String>(&args, "missing").unwrap_err().starts_with("missing: "));
    }
}
