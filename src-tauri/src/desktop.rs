//! The app's side of the daemon: where it lives, the window's calls to it,
//! and moving it to another machine.
//!
//! While the daemon lives on this computer the app runs the hub itself, as
//! it always has. The hub stops when the app quits, but the harnesses it
//! started do not: they run under keepers (`keeper.rs`), and the hub of the
//! next app attaches to them again. Once the daemon lives on a host, the app
//! is one of its clients (`link.rs`): the hub runs there whether or not the
//! app is open. Which machine it is, the app keeps
//! in `daemon.json` in its data directory, since the daemon's own state is
//! wherever the daemon is.
//!
//! A daemon on a host can have several apps as its clients. The first got
//! there by moving its daemon to the host; every other one joins it
//! (`Backend::join`), and what its own daemon held until then is taken in
//! by the daemon it joins (`joining.rs`). A host can also hold more than one
//! daemon, told apart by their names (`moving::daemons`).

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tauri::{AppHandle, Emitter, State};

use crate::commands::{self, Core, Reply};
use crate::forge::Forge;
use crate::hub::{Emit, Hub};
use crate::link::{Link, LinkState, Via};
use crate::moving::{self, Found, Place};
use crate::remote::{self, Machine, Remote};
use crate::store::{daemon_name, Data, Here, Host, Store};
use crate::util::{home_dir, new_id, now_ms, slugify};

/// Where the app keeps which machine its daemon lives on.
const CONFIG: &str = "daemon.json";

/// A host the daemon lives on, as this computer reaches it.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DaemonHost {
    pub id: String,
    pub name: String,
    /// What ssh connects to from this computer.
    pub destination: String,
    /// The home directory there, under which the daemon keeps its data.
    pub home: String,
    /// The daemon's data directory there, when it is not the first daemon on
    /// the host (`moving::daemon_dir`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

impl DaemonHost {
    /// Oak's data directory there, which holds its binary and the first daemon.
    fn base(&self) -> PathBuf {
        remote::data_dir(&self.home)
    }

    /// The daemon's own data directory.
    fn dir(&self) -> PathBuf {
        self.dir.as_ref().map(PathBuf::from).unwrap_or_else(|| self.base())
    }

    fn remote(&self, data_dir: &Path) -> Arc<Remote> {
        Arc::new(Remote::new(&self.id, &self.destination, data_dir))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct Config {
    /// The host the daemon lives on. None is this computer.
    #[serde(default)]
    host: Option<DaemonHost>,
    /// This computer's id among the daemon's hosts while it lives elsewhere.
    #[serde(default)]
    self_id: Option<String>,
}

#[derive(Clone)]
enum Mode {
    /// The daemon is this app.
    Here(Arc<Core>),
    /// The daemon lives on a host.
    There(Arc<Link>),
}

pub struct Backend {
    app: AppHandle,
    /// This computer's data directory.
    dir: PathBuf,
    mode: RwLock<Mode>,
    config: Mutex<Config>,
    /// Held for as long as the daemon moves.
    moving: tokio::sync::Mutex<()>,
    /// What the move is doing now.
    step: Mutex<Option<String>>,
    /// Pull requests, from this computer's `gh`, while the daemon lives on a host.
    forge: Arc<Forge>,
    /// Held while this app's own hub runs, so that no `oak daemon` runs a
    /// second one on the same state (`daemon::take_lock`).
    lock: Mutex<Option<std::fs::File>>,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Events for the window, from this app's hub or a daemon on a host.
fn emitter(app: &AppHandle) -> Emit {
    let app = app.clone();
    Arc::new(move |event: &str, payload: Value| {
        if event == "oak:show" {
            crate::show_window(&app);
            return;
        }
        let _ = app.emit(event, payload);
    })
}

/// The hub on this computer, with its tool server and idle check running.
fn local_core(app: &AppHandle, dir: &Path) -> Arc<Core> {
    let hub = Hub::new(emitter(app), Store::load(dir.to_path_buf()));
    hub.serve_tools();
    hub.watch_idle();
    // Harnesses that kept working while Oak was closed.
    hub.reattach_all();
    Core::new(hub)
}

/// Where the daemon's binary is on a host whose data directory is `dir`.
fn bin_on(dir: &Path) -> PathBuf {
    dir.join("bin").join("oak")
}

/// The headless daemon this app installs on hosts: `oak-daemon` beside the
/// app or in ~/.local/bin, where the installer puts it.
fn daemon_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OAK_DAEMON_BIN") {
        return Some(PathBuf::from(path));
    }
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join("oak-daemon")));
    [beside, Some(home_dir().join(".local/bin/oak-daemon"))].into_iter().flatten().find(|p| p.is_file())
}

/// The processor the daemon binary runs on, and its fingerprint.
fn daemon_build(path: &Path) -> Option<(&'static str, String)> {
    use std::io::Read;
    let mut head = [0u8; 64];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    let arch = moving::elf_arch(&head)?;
    // Remembered per file version: hashing reads the whole binary.
    type Seen = (PathBuf, u64, std::time::SystemTime, String);
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let mut seen = SEEN.lock().unwrap();
    if let Some((p, len, at, build)) = seen.as_ref() {
        if p == path && *len == meta.len() && *at == modified {
            return Some((arch, build.clone()));
        }
    }
    let build = crate::daemon::build_of(path);
    *seen = Some((path.to_path_buf(), meta.len(), modified, build.clone()));
    Some((arch, build))
}

/// Where the daemon stands, for the window.
#[derive(Serialize)]
pub struct DaemonStatus {
    /// The host the daemon lives on. None while it lives on this computer.
    host: Option<DaemonHost>,
    /// This computer's id among the daemon's hosts while it lives elsewhere.
    self_id: Option<String>,
    connected: bool,
    error: Option<String>,
    /// The daemon speaks another protocol: it has to be updated to be used.
    outdated: bool,
    /// The daemon runs another build than the one this app would install.
    stale: bool,
    /// The processor of the daemon this app can install on hosts, if it has one.
    installable: Option<String>,
    /// What a move of the daemon is doing now.
    moving: Option<String>,
}

/// What stands in the way of moving the daemon, and what the move would change.
#[derive(Serialize, Default)]
pub struct Check {
    /// What stops the move.
    blockers: Vec<String>,
    /// What the move would change that is worth knowing first.
    warnings: Vec<String>,
    /// The name the machine the daemon leaves will go by.
    left_name: String,
    /// How the machine the daemon moves to will reach the one it leaves.
    left_destination: String,
    /// The name of the machine the daemon would move to.
    target_name: String,
    /// The name the daemon would go by there, if it has or is given one.
    daemon_name: Option<String>,
    /// The daemons that live on the target already.
    found: Vec<Found>,
}

/// How a move goes, once nothing stands in its way.
struct Plan {
    from: Place,
    to: Place,
    /// The target's id among the daemon's hosts.
    to_id: String,
    left: Host,
    /// The config once the daemon is on the target.
    config: Config,
    /// The daemon's binary and where Oak keeps it, for a target that is a host.
    binary: Option<(PathBuf, Place)>,
    /// The name the daemon is given with the move, if any.
    name: Option<String>,
}

/// A daemon on a host, as the window lists it.
#[derive(Serialize)]
pub struct FoundDaemon {
    dir: String,
    name: Option<String>,
    /// This app is one of its clients.
    current: bool,
}

/// What joining a daemon on a host would meet, and what would come along.
#[derive(Serialize, Default)]
pub struct JoinCheck {
    /// What stops it.
    blockers: Vec<String>,
    /// What it would change that is worth knowing first.
    warnings: Vec<String>,
    /// What of this computer comes along, in sentences.
    brings: Vec<String>,
    /// The name the daemon goes by, if it has one.
    daemon_name: Option<String>,
    /// The name this computer will go by to that daemon.
    left_name: String,
    /// How the daemon's machine will reach this computer.
    left_destination: String,
    /// The name of the machine the daemon lives on.
    target_name: String,
}

/// How joining goes, once nothing stands in its way.
struct JoinPlan {
    /// Where the daemon is.
    to: Place,
    /// This computer as that daemon will know it, when its own daemon's state
    /// comes along. None for an app that only changes daemons.
    left: Option<Host>,
    /// The id the daemon's machine goes by in this computer's own state.
    target_id: String,
    /// The config once this app uses that daemon.
    config: Config,
    /// Names what this computer stages for the daemon to take in.
    token: String,
    /// The name to give the daemon, which has none.
    name: Option<String>,
}

/// What the move needs to know of the daemon's state.
struct Known {
    hosts: Vec<Host>,
    here: Option<Here>,
    /// Each project's name, machine (None: the daemon's) and whether it is its Home with no sessions.
    projects: Vec<(String, Option<String>, bool)>,
}

impl Known {
    fn read(state: &Value) -> Result<Known> {
        let hosts: Vec<Host> = serde_json::from_value(state["hosts"].clone()).context("the daemon's hosts cannot be read")?;
        let here = serde_json::from_value::<Option<Here>>(state["machine"].clone()).ok().flatten();
        let none = Vec::new();
        let sessions = state["sessions"].as_array().unwrap_or(&none);
        let projects = state["projects"]
            .as_array()
            .unwrap_or(&none)
            .iter()
            .map(|p| {
                let id = p["id"].as_str().unwrap_or_default();
                let idle_home = p["home"] == true && !sessions.iter().any(|s| s["project_id"] == id);
                (p["name"].as_str().unwrap_or("a project").to_string(), p["host_id"].as_str().map(str::to_string), idle_home)
            })
            .collect();
        Ok(Known { hosts, here, projects })
    }

    /// The names of the projects on a machine worth reaching: all but an unused Home.
    fn on(&self, machine: Option<&str>) -> Vec<String> {
        self.projects.iter().filter(|(_, m, idle_home)| m.as_deref() == machine && !idle_home).map(|(name, _, _)| name.clone()).collect()
    }
}

/// The move did not happen: the daemon where it was runs sessions again.
async fn resume(mode: &Mode) {
    match mode {
        Mode::Here(core) => core.hub.resume(),
        Mode::There(link) => {
            let _ = link.call_json("daemon_resume", Value::Null).await;
        }
    }
}

/// A daemon found on a host, as a sentence names it.
fn called_as(found: &Found) -> String {
    match &found.name {
        Some(name) => format!("the daemon {name}"),
        None => "a daemon with no name".to_string(),
    }
}

/// What to warn of when the daemon on `where_to` could not run sessions on
/// machines that hold projects: each machine's name, how `from` would reach
/// it over ssh, and its projects.
async fn reach_warnings(where_to: &str, from: &Machine, machines: &[(String, String, Vec<String>)]) -> Vec<String> {
    let destinations: Vec<String> = machines.iter().map(|(_, d, _)| d.clone()).filter(|d| !d.is_empty()).collect();
    let reached = moving::reach_from(from, &destinations).await;
    let mut warnings = Vec::new();
    for (name, destination, projects) in machines {
        let shown = listed(projects);
        let (stay, their) = if projects.len() == 1 { ("stays", "its") } else { ("stay", "their") };
        if destination.is_empty() {
            warnings.push(format!(
                "{where_to} will not know how to reach {name}: {shown} {stay} listed, but {their} sessions cannot run until you say how {where_to} connects to it."
            ));
        } else if let Some((_, Some(said))) = reached.iter().find(|(d, _)| d == destination) {
            warnings.push(format!(
                "{where_to} cannot reach {name} as {destination} ({said}): {shown} {stay} listed, but {their} sessions cannot run from there."
            ));
        }
    }
    warnings
}

/// A clause as a sentence of its own.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str().trim_end_matches('.')),
        None => String::new(),
    }
}

fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if first.len() < 4 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..3].join(", "), names.len() - 3),
    }
}

impl Backend {
    pub fn start(app: AppHandle) -> Arc<Backend> {
        let dir = crate::util::data_dir();
        let config: Config = std::fs::read_to_string(dir.join(CONFIG))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let mut lock = None;
        let mode = match &config.host {
            Some(host) => {
                // Oak stopped during a move, after the daemon came up there but
                // before this computer's copy was set aside: finish that.
                let state = dir.join("state.json");
                if state.exists() {
                    let _ = std::fs::rename(&state, dir.join(crate::store::MOVED_STATE));
                }
                Mode::There(Link::open(Self::via(host, &dir), emitter(&app)))
            }
            None => match crate::daemon::take_lock(&dir) {
                Some(file) => {
                    lock = Some(file);
                    Mode::Here(local_core(&app, &dir))
                }
                // `oak daemon` keeps this state already: be its client, not a second hub on it.
                None => Mode::There(Link::open(Via::Socket(crate::daemon::socket_path(&dir)), emitter(&app))),
            },
        };
        Arc::new(Backend {
            app,
            dir,
            mode: RwLock::new(mode),
            config: Mutex::new(config),
            moving: tokio::sync::Mutex::new(()),
            step: Mutex::new(None),
            forge: Arc::new(Forge::default()),
            lock: Mutex::new(lock),
        })
    }

    /// Note where the daemon lives, in one step: a torn file would send the
    /// app to the wrong machine at its next start.
    fn write_config(&self, config: &Config) -> Result<()> {
        let path = self.dir.join(CONFIG);
        let tmp = self.dir.join(format!("{CONFIG}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(config)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    fn via(host: &DaemonHost, dir: &Path) -> Via {
        Via::Ssh {
            remote: host.remote(dir),
            bin: bin_on(&host.base()).to_string_lossy().into_owned(),
            dir: host.dir().to_string_lossy().into_owned(),
        }
    }

    fn mode(&self) -> Mode {
        self.mode.read().unwrap().clone()
    }

    /// Let go of the harnesses of this app's hub, which carry on without it.
    /// A daemon on a host keeps going.
    pub fn shutdown(&self) {
        if let Mode::Here(core) = self.mode() {
            core.hub.shutdown();
        }
    }

    pub async fn reply(&self, cmd: &str, args: Value) -> Result<Reply, String> {
        match self.mode() {
            Mode::Here(core) => commands::dispatch(&core, cmd, args).await,
            Mode::There(link) if cmd == "session_git" => self.session_git(&link, args).await,
            Mode::There(link) => link.call(cmd, args).await,
        }
    }

    /// Sessions' branches from the daemon on a host, and their pull requests
    /// from `gh` on this computer, signed in as the user, as they would be
    /// with the daemon here.
    async fn session_git(&self, link: &Link, mut args: Value) -> Result<Reply, String> {
        let fresh = args["fresh"].as_bool().unwrap_or(false);
        args["forge"] = json!(false);
        let mut found = link.call_json("session_git", args).await?;
        let mut tasks = tokio::task::JoinSet::new();
        if let Some(map) = found.as_object() {
            for (id, git) in map {
                let (Some(repo), Some(head)) = (git["repo"].as_str(), git["branch"].as_str()) else { continue };
                let (forge, id, repo, head) = (self.forge.clone(), id.clone(), repo.to_string(), head.to_string());
                tasks.spawn(async move { (id, forge.pull_request(&repo, &head, fresh).await) });
            }
        }
        while let Some(done) = tasks.join_next().await {
            if let Ok((id, pr)) = done {
                found[id.as_str()]["pr"] = json!(pr);
            }
        }
        Ok(Reply::Json(found))
    }

    async fn reply_json(&self, cmd: &str, args: Value) -> Result<Value> {
        match self.reply(cmd, args).await.map_err(|e| anyhow!(e))? {
            Reply::Json(value) => Ok(value),
            Reply::Bytes(_) => bail!("{cmd} answered bytes"),
        }
    }

    fn changed(&self) {
        let _ = self.app.emit("oak:daemon", Value::Null);
    }

    fn set_step(&self, step: Option<&str>) {
        *self.step.lock().unwrap() = step.map(str::to_string);
        self.changed();
    }

    pub fn status(&self) -> DaemonStatus {
        let config = self.config.lock().unwrap().clone();
        let link = match self.mode() {
            Mode::Here(_) => LinkState { connected: true, ..Default::default() },
            Mode::There(link) => link.state(),
        };
        let build = daemon_binary().and_then(|path| daemon_build(&path));
        let running = link.hello.as_ref().and_then(|h| h["build"].as_str()).unwrap_or_default().to_string();
        let stale = config.host.is_some() && link.connected && build.as_ref().is_some_and(|(_, b)| !running.is_empty() && *b != running);
        DaemonStatus {
            host: config.host,
            self_id: config.self_id,
            connected: link.connected,
            error: link.error,
            outdated: link.outdated,
            stale,
            installable: build.map(|(arch, _)| arch.to_string()),
            moving: self.step.lock().unwrap().clone(),
        }
    }

    /// A file of a session to open on this computer: Oak's copy of an
    /// artifact or a scratch file. From a daemon on a host it is fetched
    /// into a temporary directory first.
    pub async fn local_file(&self, kind: &str, id: &str, file: &str) -> Result<PathBuf> {
        match self.mode() {
            Mode::Here(core) => match kind {
                "artifact" => core.hub.artifact_file(id, file),
                _ => core.hub.scratch_file(id, file).await,
            },
            Mode::There(link) => {
                let (cmd, args) = match kind {
                    "artifact" => ("artifact_read", json!({ "id": id, "file": file })),
                    _ => ("scratch_read", json!({ "id": id, "path": file })),
                };
                let Reply::Bytes(bytes) = link.call(cmd, args).await.map_err(|e| anyhow!(e))? else {
                    bail!("the daemon sent no file");
                };
                let name = Path::new(file).file_name().map(|n| n.to_os_string()).unwrap_or_else(|| "file".into());
                let dir = self.dir.join("tmp").join("open").join(crate::util::slugify(id));
                tokio::fs::create_dir_all(&dir).await?;
                let path = dir.join(name);
                tokio::fs::write(&path, bytes).await?;
                Ok(path)
            }
        }
    }

    /// How many other apps are connected to the daemon now. None can be to
    /// the one this app is, and a daemon that does not say has none known.
    async fn others(&self) -> u64 {
        match self.mode() {
            Mode::Here(_) => 0,
            Mode::There(link) => match link.call_json("daemon_working", Value::Null).await {
                Ok(answer) => answer["clients"].as_u64().unwrap_or(1).saturating_sub(1),
                Err(_) => 0,
            },
        }
    }

    /// The sessions working now, as a sentence, or None when none are.
    async fn working(&self) -> Result<Option<String>> {
        match self.mode() {
            Mode::Here(core) => {
                let ids = core.hub.working();
                Ok((!ids.is_empty()).then(|| core.hub.working_message(&ids)))
            }
            Mode::There(link) => {
                let answer = link.call_json("daemon_working", Value::Null).await.map_err(|e| anyhow!(e))?;
                Ok(answer["message"].as_str().map(str::to_string))
            }
        }
    }

    /// What a move of the daemon to `target` (a host's id, None for this
    /// computer) would meet, and how it would go. `name` and `destination`
    /// are what the machine it leaves is to be called and reached by, and
    /// `called` what the daemon is to go by from then on.
    async fn plan(
        &self,
        target: Option<String>,
        name: Option<String>,
        destination: Option<String>,
        called: Option<String>,
    ) -> Result<(Check, Option<Plan>)> {
        let config = self.config.lock().unwrap().clone();
        let state = self.reply_json("get_state", json!({})).await?;
        let known = Known::read(&state)?;
        let mut check = Check::default();
        // The name it is given now, else the one it has.
        let given = called.as_deref().and_then(daemon_name);
        check.daemon_name = given.clone().or_else(|| state["daemon_name"].as_str().and_then(daemon_name));
        // A host that is this computer is this computer.
        let target = target.filter(|t| config.self_id.as_deref() != Some(t.as_str()));
        if target.is_none() && config.host.is_none() {
            bail!("the daemon already lives on this computer");
        }
        if let (Some(t), Some(here)) = (&target, &known.here) {
            if config.host.is_some() && here.id == *t {
                bail!("the daemon already lives on {}", here.name);
            }
        }

        // The machine the daemon leaves, as a host of the daemon on the target.
        let hello = match self.mode() {
            Mode::There(link) => link.state().hello,
            Mode::Here(_) => None,
        };
        let target_host = match &target {
            Some(t) => Some(known.hosts.iter().find(|h| h.id == *t).cloned().ok_or_else(|| anyhow!("{t} is not one of the hosts"))?),
            None => None,
        };
        let (left_id, default_name, default_destination, left_home, left_uid) = match &config.host {
            None => {
                let name = known.here.as_ref().map(|h| h.name.clone()).or_else(crate::util::hostname).unwrap_or_else(|| "desktop".into());
                let id = match &known.here {
                    Some(here) => here.id.clone(),
                    None => {
                        let data: crate::store::Data = serde_json::from_value(json!({ "hosts": known.hosts.clone(), "projects": state["projects"].clone() }))
                            .unwrap_or_default();
                        moving::left_id(&name, &data)
                    }
                };
                let destination = known.here.as_ref().map(|h| h.destination.clone()).unwrap_or_default();
                // SAFETY: getuid has no preconditions and cannot fail.
                (id, name, destination, home_dir().to_string_lossy().into_owned(), Some(unsafe { libc::getuid() }))
            }
            Some(host) => {
                let here = known.here.clone().ok_or_else(|| anyhow!("the daemon on {} does not say what it is called", host.name))?;
                // This computer reaches it as the app does; another host as the daemon was reached before it moved.
                let destination = match &target {
                    None => host.destination.clone(),
                    Some(_) if !here.destination.is_empty() => here.destination.clone(),
                    Some(_) => host.destination.clone(),
                };
                let home = hello.as_ref().and_then(|h| h["home"].as_str()).map(str::to_string).unwrap_or_else(|| host.home.clone());
                let uid = hello.as_ref().and_then(|h| h["uid"].as_u64()).map(|u| u as u32);
                (here.id, here.name, destination, home, uid)
            }
        };
        check.left_name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or(default_name);
        check.left_destination = destination.map(|d| d.trim().to_string()).unwrap_or(default_destination);
        let left = Host {
            id: left_id.clone(),
            name: check.left_name.clone(),
            destination: check.left_destination.clone(),
            home: left_home,
            uid: left_uid,
            created_at: now_ms(),
            // The move gives it the default this machine has now.
            default_client_id: None,
        };
        check.target_name = target_host.as_ref().map(|h| h.name.clone()).unwrap_or_else(|| "this computer".into());
        let where_to = check.target_name.clone();

        if let Some(busy) = self.working().await? {
            check.blockers.push(sentence(&busy));
        }
        // A daemon on a host may have other apps as its clients, which do not follow it.
        match self.others().await {
            0 => {}
            1 => check.warnings.push("Another app is connected to this daemon. Once the daemon moves, that app cannot reach it any more.".into()),
            n => check.warnings.push(format!("{n} other apps are connected to this daemon. Once the daemon moves, they cannot reach it any more.")),
        }

        // Where the daemon is now, and where it would be.
        let from = match &config.host {
            None => Place { machine: Machine::Local, dir: self.dir.clone() },
            Some(host) => Place { machine: Machine::Remote(host.remote(&self.dir)), dir: host.dir() },
        };
        // The target's own data directory for the daemon, when it is not Oak's there.
        let mut beside: Option<String> = None;
        let to_id = match &target_host {
            Some(host) => host.id.clone(),
            None => config.self_id.clone().ok_or_else(|| anyhow!("Oak cannot tell which of the daemon's hosts is this computer"))?,
        };
        if let Some(host) = target_host.as_ref().filter(|h| h.home.is_empty()) {
            check.blockers.push(format!("Oak does not know the home directory on {}: check it again under Hosts.", host.name));
        }
        // The state as it would be there, tried on a copy, so that a move
        // that cannot rewrite it fails before any session stops.
        let mut trial: crate::store::Data = serde_json::from_value(json!({
            "hosts": state["hosts"].clone(),
            "projects": state["projects"].clone(),
            "clients": state["clients"].clone(),
            "default_client_id": state["default_client_id"].clone(),
        }))
        .context("the daemon's state cannot be read")?;
        if let Err(e) = trial.relocate(&to_id, left.clone()) {
            check.blockers.push(sentence(&format!("{e:#}")));
        }
        let mut binary = None;
        let to = match &target_host {
            None => Place { machine: Machine::Local, dir: self.dir.clone() },
            Some(host) => {
                let remote = Arc::new(Remote::new(&host.id, &host.destination, &self.dir));
                let machine = Machine::Remote(remote.clone());
                let base = remote::data_dir(&host.home);
                match remote.connect().await {
                    Err(e) => check.blockers.push(format!("This computer cannot reach {where_to} ({}): {e:#}.", host.destination)),
                    Ok(()) => match moving::platform(&machine).await {
                        Err(e) => check.blockers.push(format!("Oak cannot tell what system {where_to} runs: {e:#}.")),
                        Ok((os, arch)) => {
                            let ours = daemon_binary().and_then(|path| daemon_build(&path).map(|(a, _)| (path, a)));
                            match ours {
                                None => check.blockers.push(
                                    "This Oak has no daemon to install on a host: install a release the buildbox built, which brings oak-daemon."
                                        .into(),
                                ),
                                Some((_, a)) if os != "Linux" || a != arch => check.blockers.push(format!(
                                    "{where_to} runs {os} on {arch}, and this Oak only has a daemon for Linux on {a}."
                                )),
                                Some((path, _)) => binary = Some((path, Place { machine: machine.clone(), dir: base.clone() })),
                            }
                        }
                    },
                }
                // A daemon that lives there already keeps its place: this one goes beside it, by its name.
                let mut dir = base.clone();
                if check.blockers.is_empty() {
                    match moving::daemons(&machine, &base).await {
                        Err(e) => check.blockers.push(format!("Oak cannot tell which daemons live on {where_to}: {e:#}.")),
                        Ok(found) => {
                            if found.iter().any(|f| Path::new(&f.dir) == base) {
                                let there = listed(&found.iter().map(called_as).collect::<Vec<_>>());
                                let same_name = |name: &str| found.iter().any(|f| f.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)));
                                match check.daemon_name.as_deref().and_then(|name| moving::daemon_dir(&base, name).map(|dir| (name, dir))) {
                                    None => check.blockers.push(format!(
                                        "{where_to} already holds {there}. Name this daemon to put it beside, or join that one under Hosts to share its sessions."
                                    )),
                                    Some((name, _)) if same_name(name) => check.blockers.push(format!(
                                        "A daemon called {name} already lives on {where_to}. Give this one another name, or join that one under Hosts."
                                    )),
                                    Some((_, wanted)) if found.iter().any(|f| Path::new(&f.dir) == wanted) => check.blockers.push(format!(
                                        "{where_to} already keeps a daemon in {}. Give this one another name.",
                                        wanted.display()
                                    )),
                                    Some((name, wanted)) => {
                                        check.warnings.push(format!(
                                            "{where_to} already holds {there}. This daemon will run beside it as {name}, with its own sessions. To share that one's sessions instead, join it under Hosts."
                                        ));
                                        beside = Some(wanted.to_string_lossy().into_owned());
                                        dir = wanted;
                                    }
                                }
                            }
                            check.found = found;
                        }
                    }
                }
                Place { machine, dir }
            }
        };
        if check.blockers.is_empty() && to.has_state().await {
            check.blockers.push(format!(
                "{where_to} already has an Oak with sessions of its own in {}. Move that state away first.",
                to.dir.join("state.json").display()
            ));
        }

        // From the target, every machine with projects must be reached for their sessions to run.
        if check.blockers.is_empty() {
            let mut machines: Vec<(String, String, Vec<String>)> = Vec::new();
            let left_projects = known.on(None);
            if !left_projects.is_empty() {
                machines.push((left.name.clone(), left.destination.clone(), left_projects));
            }
            for host in known.hosts.iter().filter(|h| h.id != to_id) {
                let projects = known.on(Some(&host.id));
                if !projects.is_empty() {
                    machines.push((host.name.clone(), host.destination.clone(), projects));
                }
            }
            check.warnings.extend(reach_warnings(&where_to, &to.machine, &machines).await);
        }

        let plan = check.blockers.is_empty().then(|| Plan {
            from,
            to,
            to_id,
            left,
            config: match &target_host {
                Some(host) => Config {
                    host: Some(DaemonHost {
                        id: host.id.clone(),
                        name: host.name.clone(),
                        destination: host.destination.clone(),
                        home: host.home.clone(),
                        dir: beside,
                    }),
                    // This computer is the machine left, or a host already.
                    self_id: if config.host.is_none() { Some(left_id) } else { config.self_id.clone() },
                },
                None => Config::default(),
            },
            binary,
            name: given,
        });
        Ok((check, plan))
    }

    pub async fn check(&self, target: Option<String>, name: Option<String>, destination: Option<String>, called: Option<String>) -> Result<Check> {
        Ok(self.plan(target, name, destination, called).await?.0)
    }

    /// Move the daemon to `target`, a host's id, or this computer when None.
    pub async fn move_to(self: &Arc<Self>, target: Option<String>, name: String, destination: String, called: Option<String>) -> Result<()> {
        let Ok(_moving) = self.moving.try_lock() else { bail!("the daemon is already moving") };
        let result = self.relocate(target, name, destination, called).await;
        self.set_step(None);
        result
    }

    async fn relocate(self: &Arc<Self>, target: Option<String>, name: String, destination: String, called: Option<String>) -> Result<()> {
        self.set_step(Some("Checking"));
        let (check, plan) = self.plan(target, Some(name), Some(destination), called).await?;
        let Some(plan) = plan else {
            bail!("{}", check.blockers.first().cloned().unwrap_or_else(|| "the daemon cannot move".into()));
        };
        let mode = self.mode();
        let to_name = check.target_name.clone();

        self.set_step(Some("Stopping the sessions"));
        let quiesced = match &mode {
            Mode::Here(core) => core.hub.quiesce().await,
            Mode::There(link) => link.call_json("daemon_quiesce", Value::Null).await.map(|_| ()).map_err(|e| anyhow!(e)),
        };
        if let Err(e) = quiesced {
            // It may have quiesced all the same, and only the answer was lost.
            resume(&mode).await;
            return Err(e);
        }

        let copied = async {
            self.set_step(Some("Reading the state"));
            let (state, paths) = moving::read_state(&plan.from).await?;
            let (state, paths) = moving::rewrite(&state, paths.as_deref(), &plan.to_id, plan.left.clone(), plan.name.as_deref())?;
            if let Some((binary, base)) = &plan.binary {
                self.set_step(Some(&format!("Installing the daemon on {to_name}")));
                let bytes = tokio::fs::read(binary).await.context("cannot read the daemon to install")?;
                moving::install(base, &bytes).await?;
            }
            self.set_step(Some(&format!("Copying sessions, logs and brains to {to_name}")));
            moving::transfer(&plan.from, &plan.to, &state, paths.as_deref()).await
        }
        .await;
        if let Err(e) = copied {
            moving::abandon(&plan.to).await;
            resume(&mode).await;
            return Err(e);
        }

        // Start the daemon where it now lives; the move only counts once it answers.
        self.set_step(Some(&format!("Starting the daemon on {to_name}")));
        let next = match &plan.config.host {
            Some(host) => {
                let link = Link::open(Self::via(host, &self.dir), emitter(&self.app));
                if let Err(e) = link.wait_up().await {
                    link.close();
                    // The copy there must not come up later as a second daemon.
                    let _ = moving::retire(&plan.to).await;
                    resume(&mode).await;
                    bail!("the daemon did not start on {to_name}: {e}");
                }
                Mode::There(link)
            }
            None => match crate::daemon::take_lock(&self.dir) {
                Some(file) => {
                    *self.lock.lock().unwrap() = Some(file);
                    Mode::Here(local_core(&self.app, &self.dir))
                }
                None => {
                    let _ = moving::retire(&plan.to).await;
                    resume(&mode).await;
                    bail!("another Oak keeps its daemon on this computer's data directory");
                }
            },
        };

        // From here on the app goes to the new daemon, also after a restart.
        if let Err(e) = self.write_config(&plan.config) {
            match &next {
                Mode::There(link) => link.close(),
                Mode::Here(core) => core.hub.retire(),
            }
            let _ = moving::retire(&plan.to).await;
            resume(&mode).await;
            return Err(e.context("cannot note where the daemon lives"));
        }
        *self.config.lock().unwrap() = plan.config.clone();
        *self.mode.write().unwrap() = next;
        let _ = self.app.emit("oak:resync", Value::Null);
        let _ = self.app.emit("oak:state", Value::Null);

        // Retire where it was.
        self.set_step(Some("Retiring the old daemon"));
        match &mode {
            Mode::Here(core) => {
                core.hub.retire();
                let state = self.dir.join("state.json");
                if let Err(e) = std::fs::rename(&state, self.dir.join(crate::store::MOVED_STATE)) {
                    eprintln!("oak: the state left on this computer was not set aside: {e}");
                }
                self.lock.lock().unwrap().take();
            }
            Mode::There(link) => {
                if link.call_json("daemon_retire", Value::Null).await.is_err() {
                    if let Err(e) = moving::retire(&plan.from).await {
                        eprintln!("oak: the daemon left behind was not retired: {e:#}");
                    }
                }
                link.close();
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------- joining

    /// A host as this computer reaches it: the one the app's daemon lives
    /// on, or one of the daemon's hosts.
    async fn reach(&self, host_id: &str) -> Result<DaemonHost> {
        let own = self.config.lock().unwrap().host.clone();
        if let Some(host) = own.filter(|h| h.id == host_id) {
            return Ok(DaemonHost { dir: None, ..host });
        }
        let state = self.reply_json("get_state", json!({})).await?;
        let hosts: Vec<Host> = serde_json::from_value(state["hosts"].clone()).context("the daemon's hosts cannot be read")?;
        let host = hosts.into_iter().find(|h| h.id == host_id).ok_or_else(|| anyhow!("{host_id} is not one of the hosts"))?;
        if host.home.is_empty() {
            bail!("Oak does not know the home directory on {}: check it again under Hosts", host.name);
        }
        Ok(DaemonHost { id: host.id, name: host.name, destination: host.destination, home: host.home, dir: None })
    }

    /// The daemons living on a host, each by its name if it has one.
    pub async fn found(&self, host_id: &str) -> Result<Vec<FoundDaemon>> {
        let host = self.reach(host_id).await?;
        let current = self.config.lock().unwrap().host.clone().filter(|h| h.id == host_id).map(|h| h.dir());
        let machine = Machine::Remote(host.remote(&self.dir));
        let found = moving::daemons(&machine, &host.base()).await?;
        Ok(found
            .into_iter()
            .map(|f| FoundDaemon { current: current.as_deref() == Some(Path::new(&f.dir)), dir: f.dir, name: f.name })
            .collect())
    }

    /// What joining the daemon in `dir` on a host would meet, and how it
    /// would go. `called` names a daemon that has no name. `name` and
    /// `destination` are what this computer is to be called by that daemon
    /// and reached by from its machine.
    async fn join_plan(
        &self,
        host_id: String,
        dir: String,
        called: Option<String>,
        name: Option<String>,
        destination: Option<String>,
    ) -> Result<(JoinCheck, Option<JoinPlan>)> {
        let config = self.config.lock().unwrap().clone();
        let reached = self.reach(&host_id).await?;
        let where_to = reached.name.clone();
        let mut check = JoinCheck { target_name: where_to.clone(), ..Default::default() };
        let base = reached.base();
        let host = DaemonHost { dir: (Path::new(&dir) != base).then(|| dir.clone()), ..reached };
        if config.host.as_ref().is_some_and(|h| h.id == host.id && h.dir() == host.dir()) {
            bail!("this app already uses that daemon");
        }
        let remote = host.remote(&self.dir);
        let machine = Machine::Remote(remote.clone());
        let to = Place { machine: machine.clone(), dir: host.dir() };
        if let Err(e) = remote.connect().await {
            check.blockers.push(format!("This computer cannot reach {where_to} ({}): {e:#}.", host.destination));
            return Ok((check, None));
        }
        if !moving::daemons(&machine, &base).await?.iter().any(|f| f.dir == dir) {
            bail!("no Oak daemon lives in {dir} on {where_to}");
        }

        // Ask the daemon what it holds, on a connection the window hears nothing of.
        let quiet: Emit = Arc::new(|_: &str, _: Value| {});
        let link = Link::open(Self::via(&host, &self.dir), quiet);
        let answered = match link.wait_up().await {
            Ok(()) => link.call_json("get_state", json!({})).await,
            Err(_) if link.state().outdated => Err(format!(
                "The daemon on {where_to} runs another version of Oak than this app. Update Oak on this computer, or update that daemon from a computer that already uses it."
            )),
            Err(e) => Err(format!("The daemon on {where_to} did not answer: {e}.")),
        };
        link.close();
        let theirs = match answered {
            Ok(state) => state,
            Err(why) => {
                check.blockers.push(why);
                return Ok((check, None));
            }
        };
        let known = Known::read(&theirs)?;
        check.daemon_name = theirs["daemon_name"].as_str().and_then(daemon_name);
        // Only a daemon with no name is given one here.
        let given = called.as_deref().and_then(daemon_name).filter(|_| check.daemon_name.is_none());
        // What the daemon's machine goes by to the daemon itself, which the window knows it by.
        let their_id = known.here.as_ref().map(|h| h.id.clone()).unwrap_or_else(|| host_id.clone());
        let host = DaemonHost { id: their_id.clone(), ..host };
        let home = home_dir().to_string_lossy().into_owned();

        // An app that is another daemon's client has nothing of its own to bring.
        if !matches!(self.mode(), Mode::Here(_)) {
            check.brings.push(
                "Nothing is copied: the daemon this app uses now keeps its sessions, and this app shows the other one's instead.".into(),
            );
            // This computer, if that daemon knows it as the one it uses now does.
            let self_id = config.self_id.filter(|id| known.hosts.iter().any(|h| &h.id == id && h.home == home));
            let plan = JoinPlan { to, left: None, target_id: host_id, config: Config { host: Some(host), self_id }, token: String::new(), name: given };
            return Ok((check, Some(plan)));
        }

        // This computer as that daemon will know it: a host it has already by
        // this name and home directory, else a new one.
        let own = self.reply_json("get_state", json!({})).await?;
        let mine = Known::read(&own)?;
        let default_name = mine.here.as_ref().map(|h| h.name.clone()).or_else(crate::util::hostname).unwrap_or_else(|| "desktop".into());
        let wanted = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or(default_name);
        // The same machine has this home directory and goes there by this id
        // or this name. It keeps the name that daemon has for it.
        let slug = slugify(&wanted);
        let same = known.hosts.iter().find(|h| h.home == home && (h.id == slug || slugify(&h.name) == slug));
        check.left_name = same.map(|h| h.name.clone()).unwrap_or(wanted);
        let default_destination = same
            .map(|h| h.destination.clone())
            .filter(|d| !d.is_empty())
            .or_else(|| mine.here.as_ref().map(|h| h.destination.clone()))
            .unwrap_or_default();
        check.left_destination = destination.map(|d| d.trim().to_string()).unwrap_or(default_destination);
        let mut their_data: Data = serde_json::from_value(json!({
            "hosts": theirs["hosts"].clone(),
            "projects": theirs["projects"].clone(),
            "clients": theirs["clients"].clone(),
            "sessions": theirs["sessions"].clone(),
            "here": theirs["machine"].clone(),
        }))
        .context("that daemon's state cannot be read")?;
        let left_id = match same {
            Some(host) => host.id.clone(),
            None => {
                // Free there, and not one of this computer's own hosts, which keep their ids on the way.
                let id = moving::left_id(&check.left_name, &their_data);
                if id == their_id || mine.hosts.iter().any(|h| h.id == id) {
                    format!("host-{}", &new_id()[..6])
                } else {
                    id
                }
            }
        };
        let left = Host {
            id: left_id.clone(),
            name: check.left_name.clone(),
            destination: check.left_destination.clone(),
            home,
            // SAFETY: getuid has no preconditions and cannot fail.
            uid: Some(unsafe { libc::getuid() }),
            created_at: now_ms(),
            default_client_id: None,
        };

        if let Some(busy) = self.working().await? {
            check.blockers.push(sentence(&busy));
        }
        // This computer's state as that daemon would take it in, tried on
        // copies, so that a join that cannot work fails before any session stops.
        let mut trial: Data = serde_json::from_value(json!({
            "hosts": own["hosts"].clone(),
            "projects": own["projects"].clone(),
            "clients": own["clients"].clone(),
            "sessions": own["sessions"].clone(),
            "default_client_id": own["default_client_id"].clone(),
        }))
        .context("this computer's state cannot be read")?;
        match trial.relocate(&host_id, left.clone()) {
            Err(e) => check.blockers.push(sentence(&format!("{e:#}"))),
            Ok(()) => {
                let names: Vec<(String, String, bool)> = trial.projects.iter().map(|p| (p.id.clone(), p.name.clone(), p.home)).collect();
                let done = their_data.absorb(trial);
                let sessions = their_data.sessions.iter().filter(|s| s.tab_of.is_none() && done.sessions.contains(&s.id)).count();
                check.brings.push(match sessions {
                    0 => "This computer has no sessions of its own to bring.".to_string(),
                    1 => "This computer's session comes along, with its conversation, artifacts and brain.".to_string(),
                    n => format!("This computer's {n} sessions come along, with their conversations, artifacts and brains."),
                });
                // Projects both have, but for each machine's Home.
                let shared: Vec<String> = names
                    .iter()
                    .filter(|(id, _, home)| !home && done.projects.get(id).is_some_and(|here| !done.new_projects.contains(here)))
                    .map(|(_, name, _)| name.clone())
                    .collect();
                if !shared.is_empty() {
                    let (is, them) = if shared.len() == 1 { ("is", "it") } else { ("are", "them") };
                    check.brings.push(format!(
                        "{} {is} on that daemon already: this computer's sessions and brain entries for {them} join the ones there. Its brain entries get new numbers.",
                        listed(&shared)
                    ));
                }
                if same.is_some() {
                    check.brings.push(format!("That daemon already knows this computer as {}.", check.left_name));
                }
                check.brings.push("What this computer had stays on it as a copy, set aside.".into());

                // From the daemon's machine, every machine it does not know yet must be reached for its sessions to run.
                let new_here = |id: &str| done.hosts.get(id).is_some_and(|here| done.new_hosts.contains(here));
                let mut machines: Vec<(String, String, Vec<String>)> = Vec::new();
                let own_projects = mine.on(None);
                if !own_projects.is_empty() && (new_here(&left_id) || same.is_some_and(|h| h.destination.is_empty())) {
                    machines.push((left.name.clone(), left.destination.clone(), own_projects));
                }
                for other in mine.hosts.iter().filter(|h| h.id != host_id && new_here(&h.id)) {
                    let projects = mine.on(Some(&other.id));
                    if !projects.is_empty() {
                        machines.push((other.name.clone(), other.destination.clone(), projects));
                    }
                }
                if check.blockers.is_empty() {
                    check.warnings.extend(reach_warnings(&where_to, &machine, &machines).await);
                }
            }
        }

        let plan = check.blockers.is_empty().then(|| JoinPlan {
            to,
            left: Some(left),
            target_id: host_id,
            config: Config { host: Some(host), self_id: Some(left_id) },
            token: new_id(),
            name: given,
        });
        Ok((check, plan))
    }

    pub async fn join_check(
        &self,
        host_id: String,
        dir: String,
        called: Option<String>,
        name: Option<String>,
        destination: Option<String>,
    ) -> Result<JoinCheck> {
        Ok(self.join_plan(host_id, dir, called, name, destination).await?.0)
    }

    /// Make this app a client of the daemon in `dir` on a host. What its own
    /// daemon holds goes there first and is taken in by that daemon; an app
    /// that is another daemon's client only changes daemons.
    pub async fn join(self: &Arc<Self>, host_id: String, dir: String, called: Option<String>, name: String, destination: String) -> Result<()> {
        let Ok(_moving) = self.moving.try_lock() else { bail!("the daemon is moving") };
        let result = self.enter(host_id, dir, called, name, destination).await;
        self.set_step(None);
        result
    }

    async fn enter(self: &Arc<Self>, host_id: String, dir: String, called: Option<String>, name: String, destination: String) -> Result<()> {
        self.set_step(Some("Checking"));
        let (check, plan) = self.join_plan(host_id, dir, called, Some(name), Some(destination)).await?;
        let Some(plan) = plan else {
            bail!("{}", check.blockers.first().cloned().unwrap_or_else(|| "this app cannot join that daemon".into()));
        };
        if check.daemon_name.is_none() && plan.name.is_none() {
            bail!("that daemon has no name yet: give it one first");
        }
        let Some(host) = plan.config.host.clone() else { bail!("this app cannot join that daemon") };
        let to_name = check.target_name.clone();
        let mode = self.mode();
        // What this app's own daemon holds, and this computer as the other will know it.
        let brought = match (&mode, &plan.left) {
            (Mode::Here(core), Some(left)) => Some((core.clone(), left.clone())),
            _ => None,
        };

        if let Some((core, left)) = &brought {
            self.set_step(Some("Stopping the sessions"));
            if let Err(e) = core.hub.quiesce().await {
                // It may have quiesced all the same.
                core.hub.resume();
                return Err(e);
            }
            let staged = async {
                self.set_step(Some("Reading the state"));
                let from = Place { machine: Machine::Local, dir: self.dir.clone() };
                let (state, paths) = moving::read_state(&from).await?;
                let (state, paths) = moving::rewrite(&state, paths.as_deref(), &plan.target_id, left.clone(), None)?;
                self.set_step(Some(&format!("Copying sessions, logs and brains to {to_name}")));
                moving::stage(&from, &plan.to, &plan.token, &state, paths.as_deref()).await
            }
            .await;
            if let Err(e) = staged {
                moving::unstage(&plan.to, &plan.token).await;
                core.hub.resume();
                return Err(e);
            }
        }

        // The join only counts once the daemon has taken in what came and the
        // app has noted where it goes from now on, also after a restart.
        self.set_step(Some(&format!("Joining the daemon on {to_name}")));
        let link = Link::open(Self::via(&host, &self.dir), emitter(&self.app));
        let joined = async {
            link.wait_up().await.map_err(|e| anyhow!(e))?;
            if let Some(name) = &plan.name {
                link.call_json("name_daemon", json!({ "name": name })).await.map_err(|e| anyhow!(e))?;
            }
            if brought.is_some() {
                link.call_json("daemon_absorb", json!({ "from": plan.token })).await.map_err(|e| anyhow!(e))?;
            }
            self.write_config(&plan.config).context("cannot note which daemon this app uses")
        }
        .await;
        if let Err(e) = joined {
            link.close();
            if let Some((core, _)) = &brought {
                moving::unstage(&plan.to, &plan.token).await;
                core.hub.resume();
            }
            return Err(e.context(format!("this computer did not join the daemon on {to_name}")));
        }
        *self.config.lock().unwrap() = plan.config.clone();
        *self.mode.write().unwrap() = Mode::There(link);
        let _ = self.app.emit("oak:resync", Value::Null);
        let _ = self.app.emit("oak:state", Value::Null);

        // What was this app's daemon until now.
        match &mode {
            Mode::Here(core) => {
                self.set_step(Some("Retiring this computer's daemon"));
                core.hub.retire();
                let state = self.dir.join("state.json");
                if let Err(e) = std::fs::rename(&state, self.dir.join(crate::store::MOVED_STATE)) {
                    eprintln!("oak: the state left on this computer was not set aside: {e}");
                }
                self.lock.lock().unwrap().take();
            }
            Mode::There(old) => old.close(),
        }
        Ok(())
    }

    /// Install this app's daemon on the host the daemon lives on, and restart
    /// it there. Its harnesses stop with it; conversations resume when next
    /// prompted.
    pub async fn update(&self) -> Result<()> {
        let Ok(_moving) = self.moving.try_lock() else { bail!("the daemon is moving") };
        let Some(host) = self.config.lock().unwrap().host.clone() else {
            bail!("the daemon lives on this computer: it is this app");
        };
        let Mode::There(link) = self.mode() else { bail!("the daemon lives on this computer") };
        if link.state().connected {
            if let Some(busy) = self.working().await? {
                bail!("{busy}");
            }
        }
        let path = daemon_binary().ok_or_else(|| anyhow!("this Oak has no daemon to install"))?;
        // The binary is Oak's there, shared by the daemons on the host; only this one restarts.
        let place = Place { machine: Machine::Remote(host.remote(&self.dir)), dir: host.dir() };
        let base = Place { machine: place.machine.clone(), dir: host.base() };
        let (os, arch) = moving::platform(&place.machine).await?;
        let (ours, _) = daemon_build(&path).ok_or_else(|| anyhow!("{} is not a Linux binary", path.display()))?;
        if os != "Linux" || ours != arch {
            bail!("{} runs {os} on {arch}, and this Oak only has a daemon for Linux on {ours}", host.name);
        }
        self.set_step(Some(&format!("Installing the daemon on {}", host.name)));
        let bytes = tokio::fs::read(&path).await?;
        let installed = moving::install(&base, &bytes).await;
        if installed.is_ok() {
            self.set_step(Some("Restarting it"));
            // The link connects again on its own, and `oak attach` starts the new build.
            let _ = moving::stop(&place).await;
        }
        self.set_step(None);
        installed.map(|_| ())
    }
}

// ---------------------------------------------------------------- commands

type BackendState<'a> = State<'a, Arc<Backend>>;

/// Run a command on the daemon, wherever it lives.
#[tauri::command]
pub async fn call(backend: BackendState<'_>, cmd: String, args: Value) -> Result<Value, String> {
    match backend.reply(&cmd, args).await? {
        Reply::Json(value) => Ok(value),
        Reply::Bytes(_) => Err(format!("{cmd} answers with bytes")),
    }
}

/// Run a command that answers with the bytes of a file.
#[tauri::command]
pub async fn call_bytes(backend: BackendState<'_>, cmd: String, args: Value) -> Result<tauri::ipc::Response, String> {
    match backend.reply(&cmd, args).await? {
        Reply::Bytes(bytes) => Ok(tauri::ipc::Response::new(bytes)),
        Reply::Json(_) => Err(format!("{cmd} answers with a value")),
    }
}

/// Open a session's artifact (`kind` "artifact") or scratch file in the
/// program this computer uses for its type, or show it in the file manager.
#[tauri::command]
pub async fn open_file(app: AppHandle, backend: BackendState<'_>, kind: String, id: String, file: String, reveal: bool) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = backend.local_file(&kind, &id, &file).await.map_err(err)?;
    if reveal {
        app.opener().reveal_item_in_dir(path).map_err(err)
    } else {
        app.opener().open_path(path.to_string_lossy(), None::<&str>).map_err(err)
    }
}

#[tauri::command]
pub async fn daemon_status(backend: BackendState<'_>) -> Result<DaemonStatus, String> {
    Ok(backend.status())
}

/// What moving the daemon to `target` (a host's id, null for this computer)
/// would meet. `daemon_name` is what the daemon is to be called from then on.
#[tauri::command]
pub async fn daemon_check(
    backend: BackendState<'_>,
    target: Option<String>,
    name: Option<String>,
    destination: Option<String>,
    daemon_name: Option<String>,
) -> Result<Check, String> {
    backend.check(target, name, destination, daemon_name).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn daemon_move(
    backend: BackendState<'_>,
    target: Option<String>,
    name: String,
    destination: String,
    daemon_name: Option<String>,
) -> Result<(), String> {
    let backend = backend.inner().clone();
    backend.move_to(target, name, destination, daemon_name).await.map_err(|e| format!("{e:#}"))
}

/// The daemons living on `host`: one of the hosts, or the host this app's daemon lives on.
#[tauri::command]
pub async fn daemon_found(backend: BackendState<'_>, host: String) -> Result<Vec<FoundDaemon>, String> {
    backend.found(&host).await.map_err(|e| format!("{e:#}"))
}

/// What joining the daemon in `dir` on `host` would meet and bring along.
#[tauri::command]
pub async fn daemon_join_check(
    backend: BackendState<'_>,
    host: String,
    dir: String,
    daemon_name: Option<String>,
    name: Option<String>,
    destination: Option<String>,
) -> Result<JoinCheck, String> {
    backend.join_check(host, dir, daemon_name, name, destination).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn daemon_join(
    backend: BackendState<'_>,
    host: String,
    dir: String,
    daemon_name: Option<String>,
    name: String,
    destination: String,
) -> Result<(), String> {
    let backend = backend.inner().clone();
    backend.join(host, dir, daemon_name, name, destination).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn daemon_update(backend: BackendState<'_>) -> Result<(), String> {
    backend.update().await.map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clauses_become_sentences() {
        assert_eq!(sentence("wait until it is done"), "Wait until it is done.");
        assert_eq!(sentence("done."), "Done.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn project_lists_read_as_a_sentence() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(listed(&names(&["oak"])), "oak");
        assert_eq!(listed(&names(&["oak", "Home"])), "oak and Home");
        assert_eq!(listed(&names(&["a", "b", "c", "d"])), "a, b, c and d");
        assert_eq!(listed(&names(&["a", "b", "c", "d", "e", "f"])), "a, b, c and 3 more");
    }

    #[test]
    fn what_a_move_reads_of_the_state() {
        let state = json!({
            "hosts": [{ "id": "server", "name": "server", "destination": "server", "home": "/home/jb", "created_at": 1 }],
            "machine": null,
            "projects": [
                { "id": "home", "name": "Home", "home": true },
                { "id": "home-server", "name": "Home", "home": true, "host_id": "server" },
                { "id": "oak", "name": "oak", "home": false },
                { "id": "app", "name": "app", "home": false, "host_id": "server" }
            ],
            "sessions": [{ "id": "s", "project_id": "home-server" }]
        });
        let known = Known::read(&state).unwrap();
        assert_eq!(known.hosts.len(), 1);
        assert_eq!(known.here, None);
        // An unused Home needs no reaching; one with sessions does.
        assert_eq!(known.on(None), ["oak"]);
        assert_eq!(known.on(Some("server")), ["Home", "app"]);
    }
}
