//! The app's side of the daemons: its own, and the one of each host.
//!
//! Every machine keeps its own sessions. This computer's daemon is the app:
//! it runs the hub itself, as it always has. The hub stops when the app
//! quits, but the harnesses it started do not: they run under keepers
//! (`keeper.rs`), and the hub of the next app attaches to them again.
//!
//! A host that sessions run on gets a daemon of its own (`daemon.rs`), which
//! this app installs and starts there, and hands the host's sessions to,
//! the running ones as they are (`handover.rs`). From then on
//! they are that daemon's: it goes on looking after them while this
//! computer sleeps or Oak is closed, and the app is one of its clients
//! (`link.rs`), showing what it keeps beside this computer's own
//! (`fleet.rs`). Another computer that adds the same host
//! finds the daemon there and shows the same sessions. A host that cannot
//! run the daemon (another system or processor than Oak's daemon build)
//! stays as hosts were: its sessions run from this computer over ssh.

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

use crate::commands::{self, Core, Reply};
use crate::fleet::{self, Owners, Subject};
use crate::forge::Forge;
use crate::hub::{Emit, Hub};
use crate::link::{Link, Via};
use crate::moving::{self, Place};
use crate::remote::{self, Machine, Remote};
use crate::store::{Host, Store};
use crate::util::{home_dir, new_id};

/// How long after the app starts it first gives hosts their daemons, once
/// the window is up.
const SETTLE: Duration = Duration::from_secs(5);

/// How often the app looks for hosts that have no daemon yet.
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// How long a host is left alone after a try to give it its daemon failed:
/// it was most likely out of reach.
const TRY_AGAIN: Duration = Duration::from_secs(2 * 60);

/// How long, when the host cannot run Oak's daemon at all: another system or
/// processor, which a new build of Oak may come to cover.
const TRY_UNFIT_AGAIN: Duration = Duration::from_secs(60 * 60);

/// Whether the app gives hosts their daemons by itself when nothing says
/// otherwise. While it does not, a host gets one from its row under
/// Settings > Hosts.
const ADOPT_BY_DEFAULT: bool = false;

/// Whether this app gives hosts their daemons by itself: when a host is
/// added, and at once for one that has none. `OAK_ADOPT_HOSTS=0` leaves it
/// to the button under Settings > Hosts, for an instance that must leave its
/// hosts as they are; `1` asks for it.
fn adopts_by_itself() -> bool {
    match std::env::var("OAK_ADOPT_HOSTS").ok().as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => ADOPT_BY_DEFAULT,
    }
}

/// How a hand-over that did not finish left things.
enum Undone {
    /// Nothing reached the host's daemon that it acted on to the end: this
    /// computer runs the host's sessions again.
    Back(anyhow::Error),
    /// The host's daemon may have taken the sessions in: they stay held
    /// here, and the hand-over is finished once the daemon can be asked.
    Open(anyhow::Error),
}

/// This computer's daemon.
enum Own {
    /// The hub in this app.
    Here(Arc<Core>),
    /// An `oak daemon` that keeps this computer's state already.
    There(Arc<Link>),
}

/// The daemon of a host that keeps its own sessions, as this app reaches it.
struct Satellite {
    /// The host as it was when the link was opened. One that is reached
    /// another way since, or renamed, gets a new link.
    host: Host,
    link: Arc<Link>,
    /// What the daemon last said it keeps (its `get_state`): from the copy
    /// on this computer's disk until it is heard from, so that a host that
    /// is off still lists its sessions.
    state: Mutex<Option<Value>>,
    /// Held while its state is read again.
    reading: tokio::sync::Mutex<()>,
    /// Its state changed since it was last read.
    changed: AtomicBool,
}

/// Why the last try to give a host its daemon failed, and when to try again.
struct Failed {
    why: String,
    again: Instant,
}

pub struct Backend {
    app: AppHandle,
    /// This computer's data directory.
    dir: PathBuf,
    own: Own,
    /// The daemons of the hosts that keep their own sessions, by host id.
    satellites: RwLock<HashMap<String, Arc<Satellite>>>,
    /// Which of them keeps each session, project and client.
    owners: Mutex<Owners>,
    /// Held while a host is given its daemon, or its daemon is updated.
    busy: tokio::sync::Mutex<()>,
    /// What that is doing now, and for which host.
    step: Mutex<Option<Step>>,
    failed: Mutex<HashMap<String, Failed>>,
    /// The hosts whose daemon this app has replaced with its own build since
    /// it started. Once is enough: a build that still differs would be
    /// replaced over and over.
    freshened: Mutex<HashSet<String>>,
    /// Pull requests of sessions on hosts, from this computer's `gh`.
    forge: Arc<Forge>,
    /// Held while this app's own hub runs, so that no `oak daemon` runs a
    /// second one on the same state (`daemon::take_lock`).
    _lock: Option<std::fs::File>,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Events for the window.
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

/// Oak once had a single daemon, which could live on a host with the app as
/// its client (`daemon.json`), and this computer's state was then set aside
/// as `state.moved.json`. Every machine keeps its own sessions now, so an app
/// of that time runs its own daemon again, on the state it had when it left.
fn leave_single_daemon(dir: &Path) {
    let config = dir.join("daemon.json");
    if !config.exists() {
        return;
    }
    let (state, moved) = (dir.join("state.json"), dir.join("state.moved.json"));
    if !state.exists() && moved.exists() {
        let _ = std::fs::rename(&moved, &state);
    }
    let _ = std::fs::rename(&config, dir.join("daemon.json.old"));
}

/// Where the daemon's binary is on a host whose data directory is `dir`.
fn bin_on(dir: &Path) -> PathBuf {
    dir.join("bin").join("oak")
}

/// How a link reaches the daemon of a host.
fn via(host: &Host, dir: &Path) -> Via {
    let there = remote::data_dir(&host.home);
    Via::Ssh {
        remote: Arc::new(Remote::new(&host.id, &host.destination, dir)),
        bin: bin_on(&there).to_string_lossy().into_owned(),
        dir: there.to_string_lossy().into_owned(),
    }
}

/// A host's daemon, as a sentence names it.
fn whose(host: &Host) -> String {
    format!("the daemon on {}", host.name)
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

/// The daemon this app would install on a host, if the host can run it.
async fn installable(machine: &Machine, name: &str) -> Result<PathBuf> {
    let (os, arch) = moving::platform(machine).await.with_context(|| format!("Oak cannot tell what system {name} runs"))?;
    let Some(path) = daemon_binary() else {
        bail!("this Oak has no daemon to install on a host: install a release, which brings oak-daemon");
    };
    let Some((ours, _)) = daemon_build(&path) else {
        bail!("{} is not a daemon for a Linux host", path.display());
    };
    if os != "Linux" || ours != arch {
        bail!("{name} runs {os} on {arch}, and this Oak only has a daemon for Linux on {ours}");
    }
    Ok(path)
}

/// What giving a host its daemon, or updating it, is doing now.
#[derive(Serialize, Clone)]
pub struct Step {
    host: String,
    step: String,
}

/// How this app stands with the daemon of one host.
#[derive(Serialize)]
pub struct HostDaemon {
    connected: bool,
    /// Why the last try to connect failed, or that the connection dropped.
    error: Option<String>,
    /// The daemon speaks another protocol: it has to be updated to be used.
    outdated: bool,
    /// The daemon runs another build than the one this app would install.
    stale: bool,
}

/// Where the daemons of the hosts stand, for the window.
#[derive(Serialize)]
pub struct DaemonStatus {
    /// Each host that keeps its own sessions, by its id.
    hosts: BTreeMap<String, HostDaemon>,
    /// Why the last try to give a host its daemon failed, by host id.
    failed: BTreeMap<String, String>,
    /// The processor of the daemon this app can install on hosts, if it has one.
    installable: Option<String>,
    /// The app gives hosts their daemons by itself.
    automatic: bool,
    busy: Option<Step>,
}

impl Backend {
    pub fn start(app: AppHandle) -> Arc<Backend> {
        let dir = crate::util::data_dir();
        leave_single_daemon(&dir);
        let lock = crate::daemon::take_lock(&dir);
        let own = match &lock {
            Some(_) => Own::Here(local_core(&app, &dir)),
            // `oak daemon` keeps this state already: be its client, not a second hub on it.
            None => Own::There(Link::open(Via::Socket(crate::daemon::socket_path(&dir)), "this computer's daemon", emitter(&app))),
        };
        let backend = Arc::new(Backend {
            app,
            dir,
            own,
            satellites: RwLock::new(HashMap::new()),
            owners: Mutex::new(Owners::default()),
            busy: tokio::sync::Mutex::new(()),
            step: Mutex::new(None),
            failed: Mutex::new(HashMap::new()),
            freshened: Mutex::new(HashSet::new()),
            forge: Arc::new(Forge::default()),
            _lock: lock,
        });
        let tending = backend.clone();
        crate::util::spawn(async move { tending.tend().await });
        backend
    }

    /// Connect to the daemon of every host that has one, without waiting
    /// for the window to ask, and from then on give each host that has none
    /// its own (`adopts_by_itself`). A hand-over that an app stopped in the
    /// middle of is finished whatever that says.
    async fn tend(self: Arc<Self>) {
        let _ = self.state().await;
        tokio::time::sleep(SETTLE).await;
        loop {
            let hosts = match self.own_json("get_state", json!({})).await {
                Ok(state) => serde_json::from_value::<Vec<Host>>(state["hosts"].clone()).unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            for host in hosts.iter().filter(|h| !h.daemon && (h.ceding || adopts_by_itself())) {
                let wait = self.failed.lock().unwrap().get(&host.id).is_some_and(|f| Instant::now() < f.again);
                if !wait {
                    let _ = self.adopt(&host.id).await;
                }
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    /// Let go of the harnesses of this app's hub, which carry on without it.
    /// The daemons on hosts keep going as they are.
    pub fn shutdown(&self) {
        if let Own::Here(core) = &self.own {
            core.hub.shutdown();
        }
    }

    fn satellite(&self, host: &str) -> Option<Arc<Satellite>> {
        self.satellites.read().unwrap().get(host).cloned()
    }

    /// The hosts' daemons that answer now.
    fn connected(&self) -> Vec<Arc<Satellite>> {
        self.satellites.read().unwrap().values().filter(|s| s.link.state().connected).cloned().collect()
    }

    /// Where the last state a host's daemon answered with is kept on this computer.
    fn kept_path(&self, host: &str) -> PathBuf {
        self.dir.join("hosts").join(format!("{host}.json"))
    }

    fn changed(&self) {
        let _ = self.app.emit("oak:daemon", Value::Null);
    }

    /// Say what giving `host` its daemon, or updating it, is doing now.
    fn set_step(&self, host: &str, step: &str) {
        *self.step.lock().unwrap() = Some(Step { host: host.to_string(), step: step.to_string() });
        self.changed();
    }

    fn clear_step(&self) {
        *self.step.lock().unwrap() = None;
        self.changed();
    }

    // ------------------------------------------------------------------ calls

    /// A call to this computer's daemon.
    async fn own_call(&self, cmd: &str, args: Value) -> Result<Reply, String> {
        match &self.own {
            Own::Here(core) => commands::dispatch(core, cmd, args).await,
            Own::There(link) => link.call(cmd, args).await,
        }
    }

    async fn own_json(&self, cmd: &str, args: Value) -> Result<Value> {
        match self.own_call(cmd, args).await.map_err(|e| anyhow!(e))? {
            Reply::Json(value) => Ok(value),
            Reply::Bytes(_) => bail!("{cmd} answered bytes"),
        }
    }

    /// A call to the daemon of a host, made of the window's view of it.
    async fn on_host(&self, host: &str, cmd: &str, args: Value) -> Result<Reply, String> {
        let satellite = self.satellite(host).ok_or("this host is no longer set up")?;
        let (id, name) = (&satellite.host.id, &satellite.host.name);
        match satellite.link.call(cmd, fleet::outbound(cmd, args, name)).await? {
            Reply::Json(value) => {
                let value = fleet::inbound(cmd, value, id, name);
                self.owners.lock().unwrap().note(id, cmd, &value);
                Ok(Reply::Json(value))
            }
            bytes => Ok(bytes),
        }
    }

    /// Answer one call of the window, from the daemon that keeps what it is about.
    pub async fn reply(self: &Arc<Self>, cmd: &str, args: Value) -> Result<Reply, String> {
        let subject = fleet::subject(cmd, &args);
        match subject {
            Subject::State => self.state().await.map(Reply::Json),
            Subject::Each => self.each(cmd, args).await,
            Subject::Told => self.told(cmd, args).await,
            Subject::Sessions(ids) => self.session_git(ids, args).await,
            Subject::Machine(Some(host)) if self.satellite(&host).is_some() => self.on_host(&host, cmd, args).await,
            Subject::Machine(_) => self.own_call(cmd, args).await,
            Subject::Here => {
                let fresh = cmd == "save_host" && args["id"].as_str().unwrap_or_default().is_empty() && adopts_by_itself();
                let reply = self.own_call(cmd, args).await?;
                // A host just added gets its own daemon straight away.
                if let (true, Reply::Json(host)) = (fresh, &reply) {
                    if let Some(id) = host["id"].as_str() {
                        let (backend, id) = (self.clone(), id.to_string());
                        crate::util::spawn(async move {
                            let _ = backend.adopt(&id).await;
                        });
                    }
                }
                Ok(reply)
            }
            subject => {
                let owner = self.owners.lock().unwrap().of(&subject);
                match owner {
                    Some(host) => self.on_host(&host, cmd, args).await,
                    None => self.own_call(cmd, args).await,
                }
            }
        }
    }

    /// The state the window is shown: this computer's, with what the daemon
    /// of each host keeps put in. A host's part is what its daemon last
    /// said, so the state never waits on the network.
    async fn state(self: &Arc<Self>) -> Result<Value, String> {
        let state = self.own_json("get_state", json!({})).await.map_err(err)?;
        let hosts: Vec<Host> = serde_json::from_value(state["hosts"].clone()).unwrap_or_default();
        self.sync(&hosts);
        let parts: Vec<(String, Value)> = {
            let satellites = self.satellites.read().unwrap();
            hosts
                .iter()
                .filter_map(|host| {
                    let satellite = satellites.get(&host.id)?;
                    let kept = satellite.state.lock().unwrap();
                    // A link that is still making its first connection has not failed to reach the host.
                    let link = satellite.link.state();
                    let reached = link.connected || (link.error.is_none() && !link.outdated);
                    Some((host.id.clone(), fleet::own(kept.as_ref()?, &host.id, &host.name, reached)))
                })
                .collect()
        };
        Ok(fleet::merge(state, &parts))
    }

    /// A call every daemon answers with a list: the lists, joined. A host
    /// whose daemon is out of reach has nothing to add.
    async fn each(&self, cmd: &str, args: Value) -> Result<Reply, String> {
        let mut asked = tokio::task::JoinSet::new();
        for satellite in self.connected() {
            let (cmd, args) = (cmd.to_string(), args.clone());
            asked.spawn(async move {
                let host = &satellite.host;
                let found = satellite.link.call_json(&cmd, fleet::outbound(&cmd, args, &host.name)).await.ok()?;
                Some(fleet::inbound(&cmd, found, &host.id, &host.name))
            });
        }
        let mut all = match self.own_call(cmd, args).await? {
            Reply::Json(Value::Array(list)) => list,
            _ => Vec::new(),
        };
        while let Some(done) = asked.join_next().await {
            if let Ok(Some(Value::Array(list))) = done {
                all.extend(list);
            }
        }
        Ok(Reply::Json(Value::Array(all)))
    }

    /// A call every daemon is told the same, such as the settings, which
    /// are one for the user and not one per machine. This computer's
    /// answers; a host whose daemon is out of reach misses it.
    async fn told(&self, cmd: &str, args: Value) -> Result<Reply, String> {
        let reply = self.own_call(cmd, args.clone()).await?;
        for satellite in self.connected() {
            let (cmd, args) = (cmd.to_string(), args.clone());
            crate::util::spawn(async move {
                let _ = satellite.link.call(&cmd, args).await;
            });
        }
        Ok(reply)
    }

    /// Sessions' branches from the daemons that keep them, and for the ones
    /// on hosts their pull requests from `gh` on this computer, signed in as
    /// the user, as for this computer's own.
    async fn session_git(&self, ids: Vec<String>, mut args: Value) -> Result<Reply, String> {
        let fresh = args["fresh"].as_bool().unwrap_or(false);
        let mut ours: Vec<String> = Vec::new();
        let mut theirs: HashMap<String, Vec<String>> = HashMap::new();
        {
            let owners = self.owners.lock().unwrap();
            for id in ids {
                match owners.of_session(&id) {
                    Some(host) => theirs.entry(host).or_default().push(id),
                    None => ours.push(id),
                }
            }
        }
        let mut asked = tokio::task::JoinSet::new();
        for (host, ids) in theirs {
            let Some(satellite) = self.satellite(&host).filter(|s| s.link.state().connected) else { continue };
            let forge = self.forge.clone();
            asked.spawn(async move {
                let args = fleet::outbound("session_git", json!({ "ids": ids, "fresh": fresh }), &satellite.host.name);
                let mut found = satellite.link.call_json("session_git", args).await.ok()?;
                let mut looked = tokio::task::JoinSet::new();
                for (id, git) in found.as_object().into_iter().flatten() {
                    let (Some(repo), Some(head)) = (git["repo"].as_str(), git["branch"].as_str()) else { continue };
                    let (forge, id, repo, head) = (forge.clone(), id.clone(), repo.to_string(), head.to_string());
                    looked.spawn(async move { (id, forge.pull_request(&repo, &head, fresh).await) });
                }
                while let Some(done) = looked.join_next().await {
                    if let Ok((id, pr)) = done {
                        found[id.as_str()]["pr"] = json!(pr);
                    }
                }
                Some(found)
            });
        }
        args["ids"] = json!(ours);
        let mut all = match self.own_call("session_git", args).await? {
            Reply::Json(Value::Object(map)) => map,
            _ => Map::new(),
        };
        while let Some(done) = asked.join_next().await {
            if let Ok(Some(Value::Object(map))) = done {
                all.extend(map);
            }
        }
        Ok(Reply::Json(Value::Object(all)))
    }

    /// A file of a session to open on this computer: Oak's copy of an
    /// artifact or a scratch file. From a daemon on a host it is fetched
    /// into a temporary directory first.
    pub async fn local_file(&self, kind: &str, id: &str, file: &str) -> Result<PathBuf> {
        let owner = self.owners.lock().unwrap().of_session(id);
        let link = match (owner, &self.own) {
            (Some(host), _) => self.satellite(&host).ok_or_else(|| anyhow!("its host is no longer set up"))?.link.clone(),
            (None, Own::There(link)) => link.clone(),
            (None, Own::Here(core)) => {
                return match kind {
                    "artifact" => core.hub.artifact_file(id, file),
                    _ => core.hub.scratch_file(id, file).await,
                };
            }
        };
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

    // ------------------------------------------------------------------ links

    /// Keep a link to the daemon of each host that has one, as this
    /// computer's state lists the hosts now.
    fn sync(self: &Arc<Self>, hosts: &[Host]) {
        let wanted: Vec<&Host> = hosts.iter().filter(|h| h.daemon && !h.home.is_empty()).collect();
        let same = |satellite: &Satellite, host: &Host| {
            let was = &satellite.host;
            was.destination == host.destination && was.home == host.home && was.name == host.name
        };
        {
            let satellites = self.satellites.read().unwrap();
            if satellites.len() == wanted.len() && wanted.iter().all(|host| satellites.get(&host.id).is_some_and(|s| same(s, host))) {
                return;
            }
        }
        let mut satellites = self.satellites.write().unwrap();
        let gone: Vec<String> = satellites
            .iter()
            .filter(|(id, satellite)| !wanted.iter().any(|host| &host.id == *id && same(satellite, host)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if let Some(satellite) = satellites.remove(&id) {
                satellite.link.close();
            }
            // A host that is no longer set up: what its daemon keeps is no longer shown here.
            if !wanted.iter().any(|host| host.id == id) {
                self.owners.lock().unwrap().forget(&id);
                let _ = std::fs::remove_file(self.kept_path(&id));
            }
        }
        for host in wanted {
            satellites.entry(host.id.clone()).or_insert_with(|| self.open(host));
        }
        drop(satellites);
        self.changed();
    }

    /// Start connecting to a host's daemon. Until it answers, what it keeps
    /// is what it last said, read from this computer's disk.
    fn open(self: &Arc<Self>, host: &Host) -> Arc<Satellite> {
        let kept: Option<Value> =
            std::fs::read_to_string(self.kept_path(&host.id)).ok().and_then(|text| serde_json::from_str(&text).ok());
        if let Some(kept) = &kept {
            self.owners.lock().unwrap().keep(&host.id, &fleet::own(kept, &host.id, &host.name, false));
        }
        Arc::new(Satellite {
            host: host.clone(),
            link: Link::open(via(host, &self.dir), &whose(host), self.relay(&host.id)),
            state: Mutex::new(kept),
            reading: tokio::sync::Mutex::new(()),
            changed: AtomicBool::new(false),
        })
    }

    /// What a host's daemon tells this app, on its way to the window. The
    /// window reads the state from this app, so a daemon's state is read
    /// again here before the window hears that it changed.
    fn relay(self: &Arc<Self>, host: &str) -> Emit {
        let backend = Arc::downgrade(self);
        let window = emitter(&self.app);
        let host = host.to_string();
        Arc::new(move |event: &str, payload: Value| {
            let Some(backend) = backend.upgrade() else { return };
            match event {
                // Also before the window starts over on what it knows: what it then
                // reads has to be what the daemon says now, not what it said last.
                "oak:state" | "oak:resync" => backend.read_again(&host, event == "oak:resync"),
                // The link went up or down.
                "oak:daemon" => backend.link_changed(&host),
                // A host has no window to bring to the front.
                "oak:show" => {}
                _ => window(event, payload),
            }
        })
    }

    /// Read a host's daemon's state again, then have the window read this
    /// app's, or start over when `resync` says it missed what happened.
    /// Several changes in a row are read once.
    fn read_again(self: &Arc<Self>, host: &str, resync: bool) {
        let Some(satellite) = self.satellite(host) else { return };
        if !resync && satellite.changed.swap(true, Ordering::SeqCst) {
            return;
        }
        let backend = self.clone();
        crate::util::spawn(async move {
            {
                let _reading = satellite.reading.lock().await;
                if !resync {
                    satellite.changed.store(false, Ordering::SeqCst);
                }
                if let Ok(state) = satellite.link.call_json("get_state", json!({})).await {
                    backend.keep(&satellite, state);
                }
            }
            let _ = backend.app.emit(if resync { "oak:resync" } else { "oak:state" }, Value::Null);
        });
    }

    /// Note what a host's daemon keeps, in memory and on this computer's disk.
    fn keep(&self, satellite: &Satellite, state: Value) {
        let host = &satellite.host;
        self.owners.lock().unwrap().keep(&host.id, &fleet::own(&state, &host.id, &host.name, true));
        if let Ok(bytes) = serde_json::to_vec(&state) {
            let path = self.kept_path(&host.id);
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        *satellite.state.lock().unwrap() = Some(state);
    }

    /// The link to a host's daemon went up or down. Once up, a daemon of
    /// another build than this app's is replaced with this app's, when the
    /// app is alone with it and none of its sessions works: its harnesses
    /// carry on under their keepers either way, but nobody is mid-turn then.
    fn link_changed(self: &Arc<Self>, host: &str) {
        self.changed();
        // Whether its projects can be reached shows in the state.
        let _ = self.app.emit("oak:state", Value::Null);
        let Some(satellite) = self.satellite(host) else { return };
        let link = satellite.link.state();
        let Some(hello) = link.hello.as_ref().filter(|_| link.connected || link.outdated) else { return };
        let Some((_, ours)) = daemon_binary().and_then(|path| daemon_build(&path)) else { return };
        let theirs = hello["build"].as_str().unwrap_or_default();
        let differs = link.outdated || (!theirs.is_empty() && theirs != ours);
        let alone = hello["clients"].as_u64() == Some(1) && hello["working"].as_u64() == Some(0);
        if differs && alone && self.freshened.lock().unwrap().insert(host.to_string()) {
            let (backend, host) = (self.clone(), host.to_string());
            crate::util::spawn(async move {
                if let Err(e) = backend.update(&host).await {
                    eprintln!("oak: the daemon on {host} was not updated: {e:#}");
                }
            });
        }
    }

    pub fn status(&self) -> DaemonStatus {
        let build = daemon_binary().and_then(|path| daemon_build(&path));
        let hosts = self
            .satellites
            .read()
            .unwrap()
            .iter()
            .map(|(id, satellite)| {
                let link = satellite.link.state();
                let theirs = link.hello.as_ref().and_then(|h| h["build"].as_str()).unwrap_or_default();
                let stale = link.connected && build.as_ref().is_some_and(|(_, ours)| !theirs.is_empty() && ours != theirs);
                (id.clone(), HostDaemon { connected: link.connected, error: link.error.clone(), outdated: link.outdated, stale })
            })
            .collect();
        DaemonStatus {
            hosts,
            failed: self.failed.lock().unwrap().iter().map(|(host, failed)| (host.clone(), failed.why.clone())).collect(),
            installable: build.map(|(arch, _)| arch.to_string()),
            automatic: adopts_by_itself(),
            busy: self.step.lock().unwrap().clone(),
        }
    }

    // ----------------------------------------------------------- handing over

    /// Give a host its own daemon and hand it the host's sessions, the ones
    /// at work as they are (`handover.rs`). Does nothing for a host that has
    /// one.
    pub async fn adopt(self: &Arc<Self>, host: &str) -> Result<()> {
        let _busy = self.busy.lock().await;
        let mut unfit = false;
        let result = self.set_up(host, &mut unfit).await;
        self.clear_step();
        match &result {
            Ok(()) => {
                self.failed.lock().unwrap().remove(host);
            }
            Err(e) => {
                let again = Instant::now() + if unfit { TRY_UNFIT_AGAIN } else { TRY_AGAIN };
                self.failed.lock().unwrap().insert(host.to_string(), Failed { why: format!("{e:#}"), again });
            }
        }
        self.changed();
        result
    }

    /// A hand-over that was begun and cannot go on is given up, never left:
    /// this computer runs the host's sessions again.
    async fn give_back(&self, host: &Host) {
        if host.ceding {
            let _ = self.own_json("host_release", json!({ "host": host.id })).await;
        }
    }

    /// `unfit` is set when the host cannot run the daemon this app has.
    async fn set_up(self: &Arc<Self>, host_id: &str, unfit: &mut bool) -> Result<()> {
        let state = self.own_json("get_state", json!({})).await?;
        let hosts: Vec<Host> = serde_json::from_value(state["hosts"].clone()).context("the hosts cannot be read")?;
        let host = hosts.into_iter().find(|h| h.id == host_id).ok_or_else(|| anyhow!("{host_id} is not one of the hosts"))?;
        if host.daemon {
            return Ok(());
        }
        let name = host.name.clone();
        if host.home.is_empty() {
            self.give_back(&host).await;
            bail!("Oak does not know the home directory on {name}: check the host again under Hosts");
        }
        let remote = Arc::new(Remote::new(&host.id, &host.destination, &self.dir));
        if let Err(e) = remote.connect().await {
            // Out of reach, the host's daemon cannot be asked whether it has
            // the sessions of a hand-over that was begun: they stay held.
            return Err(e.context(format!("this computer cannot reach {name} ({})", host.destination)));
        }
        let base = Place { machine: Machine::Remote(remote), dir: remote::data_dir(&host.home) };
        let binary = match installable(&base.machine, &name).await {
            Ok(binary) => binary,
            Err(e) => {
                *unfit = true;
                self.give_back(&host).await;
                return Err(e);
            }
        };

        // Nothing is shown before this: a host that cannot have a daemon is tried again quietly.
        self.set_step(host_id, "Letting go of its sessions");
        self.own_json("host_hold", json!({ "host": host_id })).await?;
        let token = new_id();
        match self.hand_over(&host, &base, &binary, &token, &state["settings"]).await {
            Ok(()) => {}
            Err(Undone::Back(e)) => {
                moving::unstage(&base, &token).await;
                let _ = self.own_json("host_release", json!({ "host": host_id })).await;
                return Err(e);
            }
            Err(Undone::Open(e)) => {
                return Err(e.context(format!("the hand-over to {name} is finished once its daemon answers again")));
            }
        }

        // The host keeps its own sessions now: show them from its daemon.
        let _ = self.state().await;
        if let Some(satellite) = self.satellite(host_id) {
            if let Ok(kept) = satellite.link.call_json("get_state", json!({})).await {
                self.keep(&satellite, kept);
            }
        }
        let _ = self.app.emit("oak:resync", Value::Null);
        let _ = self.app.emit("oak:state", Value::Null);
        Ok(())
    }

    /// Put the daemon on the host, start it, and hand it what this computer
    /// keeps for the host. `settings` are this computer's, which a daemon
    /// that starts from nothing takes on.
    async fn hand_over(&self, host: &Host, base: &Place, binary: &Path, token: &str, settings: &Value) -> Result<(), Undone> {
        let (fresh, link) = self.start_daemon(host, base, binary, settings).await.map_err(Undone::Back)?;
        let given = self.give(host, base, &link, token, fresh).await;
        link.close();
        given
    }

    /// Put the daemon on the host where it is not, and start it. Returns
    /// whether it started from nothing, and a connection to it that the
    /// window hears nothing of.
    async fn start_daemon(&self, host: &Host, base: &Place, binary: &Path, settings: &Value) -> Result<(bool, Arc<Link>)> {
        let name = &host.name;
        if !base.machine.exists(&bin_on(&base.dir)).await {
            self.set_step(&host.id, &format!("Installing Oak's daemon on {name}"));
            let bytes = tokio::fs::read(binary).await.context("cannot read the daemon to install")?;
            moving::install(base, &bytes).await?;
        }
        self.set_step(&host.id, &format!("Starting Oak's daemon on {name}"));
        // All a daemon that starts from nothing is told: which host it is on. It
        // finds its Home and its harnesses itself, under the ids they have here.
        let told = json!({
            "here": { "id": host.id, "name": host.name, "destination": host.destination },
            "settings": settings,
        });
        let fresh = moving::begin(base, &serde_json::to_vec_pretty(&told)?).await?;
        // On a connection of its own, which the window hears nothing of.
        let quiet: Emit = Arc::new(|_: &str, _: Value| {});
        let mut link = Link::open(via(host, &self.dir), &whose(host), quiet.clone());
        if link.wait_up().await.is_err() && link.state().outdated {
            // A daemon of another version of Oak lives there, which this app cannot talk to.
            link.close();
            self.set_step(&host.id, &format!("Updating Oak's daemon on {name}"));
            let bytes = tokio::fs::read(binary).await.context("cannot read the daemon to install")?;
            moving::install(base, &bytes).await?;
            moving::stop(base).await?;
            link = Link::open(via(host, &self.dir), &whose(host), quiet);
        }
        if let Err(e) = link.wait_up().await {
            link.close();
            bail!("the daemon did not start on {name}: {e}");
        }
        Ok((fresh, link))
    }

    /// Copy what this computer keeps for the host into its daemon's staging,
    /// have the daemon take it in, and only then let go of it here.
    async fn give(&self, host: &Host, base: &Place, link: &Link, token: &str, fresh: bool) -> Result<(), Undone> {
        let name = &host.name;
        let part = self.own_json("host_part", json!({ "host": host.id })).await.map_err(Undone::Back)?;
        let files: Vec<String> = serde_json::from_value(part["files"].clone()).unwrap_or_default();
        let has = |key: &str| part["state"][key].as_array().is_some_and(|list| !list.is_empty());
        if has("projects") || has("clients") || !files.is_empty() {
            self.set_step(&host.id, &format!("Copying its sessions, logs and brains to {name}"));
            let staged = async {
                let written = [
                    ("state.json", serde_json::to_vec_pretty(&part["state"])?),
                    ("brain/paths.json", serde_json::to_vec_pretty(&part["brain_paths"])?),
                    ("client-info.json", serde_json::to_vec(&part["client_info"])?),
                    ("client-usage.json", serde_json::to_vec(&part["client_usage"])?),
                ];
                let from = Place { machine: Machine::Local, dir: self.dir.clone() };
                moving::stage(&from, base, token, &files, &written).await
            };
            staged.await.map_err(Undone::Back)?;
            match link.ask("daemon_absorb", json!({ "from": token })).await {
                Ok(Ok(_)) => {}
                // It said no, having attached to none of the harnesses.
                Ok(Err(said)) => return Err(Undone::Back(anyhow!("the daemon on {name} did not take its sessions in: {said}"))),
                Err(lost) if !lost.sent => return Err(Undone::Back(anyhow!(lost.why))),
                // It may be looking after them by now.
                Err(lost) => return Err(Undone::Open(anyhow!(lost.why))),
            }
        }
        // A daemon that started from nothing takes the default picked for the host here.
        if let (true, Some(picked)) = (fresh, part["state"]["default_client_id"].as_str()) {
            let _ = link.call_json("set_default_client", json!({ "id": picked })).await;
        }
        self.set_step(&host.id, "Finishing");
        // The sessions are the daemon's now, whatever happens here.
        self.own_json("host_cede", json!({ "host": host.id })).await.map_err(Undone::Open)?;
        Ok(())
    }

    /// Install this app's daemon on a host that has one, and restart it
    /// there. Its harnesses carry on under their keepers, and the daemon
    /// that starts attaches to them again; still, it only goes while none of
    /// its sessions works.
    pub async fn update(self: &Arc<Self>, host: &str) -> Result<()> {
        let _busy = self.busy.lock().await;
        let result = self.bring_up_to_date(host).await;
        self.clear_step();
        result
    }

    async fn bring_up_to_date(&self, host_id: &str) -> Result<()> {
        let satellite = self.satellite(host_id).ok_or_else(|| anyhow!("this host has no daemon of its own yet"))?;
        let host = &satellite.host;
        if satellite.link.state().connected {
            let answer = satellite.link.call_json("daemon_working", Value::Null).await.map_err(|e| anyhow!(e))?;
            if let Some(busy) = answer["message"].as_str() {
                bail!("{busy}");
            }
        }
        let remote = Arc::new(Remote::new(&host.id, &host.destination, &self.dir));
        let base = Place { machine: Machine::Remote(remote), dir: remote::data_dir(&host.home) };
        let binary = installable(&base.machine, &host.name).await?;
        self.set_step(host_id, &format!("Updating Oak's daemon on {}", host.name));
        let bytes = tokio::fs::read(&binary).await.context("cannot read the daemon to install")?;
        moving::install(&base, &bytes).await?;
        // The link connects again on its own, and `oak attach` starts the new build.
        moving::stop(&base).await
    }
}

// ---------------------------------------------------------------- commands

type BackendState<'a> = State<'a, Arc<Backend>>;

/// Run a command on the daemon that keeps what it is about.
#[tauri::command]
pub async fn call(backend: BackendState<'_>, cmd: String, args: Value) -> Result<Value, String> {
    match backend.inner().reply(&cmd, args).await? {
        Reply::Json(value) => Ok(value),
        Reply::Bytes(_) => Err(format!("{cmd} answers with bytes")),
    }
}

/// Run a command that answers with the bytes of a file.
#[tauri::command]
pub async fn call_bytes(backend: BackendState<'_>, cmd: String, args: Value) -> Result<tauri::ipc::Response, String> {
    match backend.inner().reply(&cmd, args).await? {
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

/// Give `host` its own daemon, and hand it the host's sessions.
#[tauri::command]
pub async fn daemon_adopt(backend: BackendState<'_>, host: String) -> Result<(), String> {
    backend.inner().adopt(&host).await.map_err(|e| format!("{e:#}"))
}

/// Install this app's daemon on `host`, which has one, and restart it there.
#[tauri::command]
pub async fn daemon_update(backend: BackendState<'_>, host: String) -> Result<(), String> {
    backend.inner().update(&host).await.map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_of_the_single_daemon_runs_its_own_again() {
        let dir = std::env::temp_dir().join(format!("oak-single-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Nothing of that time: nothing happens.
        leave_single_daemon(&dir);
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        // Its daemon lived on a host, and its own state was set aside.
        std::fs::write(dir.join("daemon.json"), "{\"host\":{\"id\":\"server\"}}").unwrap();
        std::fs::write(dir.join("state.moved.json"), "{\"projects\":[]}").unwrap();
        leave_single_daemon(&dir);
        assert_eq!(std::fs::read_to_string(dir.join("state.json")).unwrap(), "{\"projects\":[]}");
        assert!(!dir.join("daemon.json").exists() && !dir.join("state.moved.json").exists());
        // A state that is there is never replaced.
        std::fs::write(dir.join("daemon.json"), "{}").unwrap();
        std::fs::write(dir.join("state.moved.json"), "old").unwrap();
        leave_single_daemon(&dir);
        assert_eq!(std::fs::read_to_string(dir.join("state.json")).unwrap(), "{\"projects\":[]}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_hosts_daemon_is_reached_in_oaks_data_directory_there() {
        let host = Host {
            id: "server".into(),
            name: "big box".into(),
            destination: "me@server".into(),
            home: "/home/jb".into(),
            uid: Some(1000),
            created_at: 1,
            default_client_id: None,
            daemon: true,
            ceding: false,
        };
        assert_eq!(whose(&host), "the daemon on big box");
        // A test instance's own place for Oak's data on hosts would change both paths.
        if std::env::var_os("OAK_HOST_DATA_DIR").is_none() {
            let Via::Ssh { bin, dir, .. } = via(&host, Path::new("/tmp/oak")) else { panic!("a host is reached over ssh") };
            assert_eq!(dir, "/home/jb/.local/share/oak");
            assert_eq!(bin, "/home/jb/.local/share/oak/bin/oak");
        }
    }
}
