//! Oak's daemon: the hub without a window, which clients reach through a
//! unix socket in its data directory.
//!
//! The app runs the hub itself while the daemon lives on this computer.
//! Once it lives on a host, the app reaches it over ssh: `oak attach` there
//! joins its stdio to the socket, and starts the daemon first when none
//! runs. The daemon keeps working whether or not a client is connected.
//!
//! Every line is one JSON object. A client sends `{id, cmd, args}`: the
//! commands of `commands::dispatch`, and the daemon's own below. The daemon
//! answers `{id, ok}`, `{id, bytes}` (base64) or `{id, err}`, and sends each
//! event the hub emits as `{event, payload}`. Its first line is `{hello}`.

use anyhow::{bail, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, Notify};

use crate::commands::{self, Core, Reply};
use crate::hub::{Emit, Hub};
use crate::store::{self, Store};

/// What both ends of a connection must agree on. Bumped whenever a command
/// or an event changes in a way the other end would misread.
pub const PROTOCOL: u32 = 2;

pub fn socket_path(dir: &Path) -> PathBuf {
    dir.join("daemon.sock")
}

pub fn pid_path(dir: &Path) -> PathBuf {
    dir.join("daemon.pid")
}

pub fn log_path(dir: &Path) -> PathBuf {
    dir.join("daemon.log")
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join("daemon.lock")
}

/// The data directory `--data-dir` names, else Oak's own.
fn data_dir_arg(args: &[String]) -> PathBuf {
    args.iter()
        .position(|a| a == "--data-dir")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(crate::util::data_dir)
}

/// The fingerprint of a binary, which tells a client whether the daemon runs
/// the build it would install. Empty when the file cannot be read.
pub fn build_of(path: &Path) -> String {
    std::fs::read(path).map(|bytes| crate::util::fingerprint(&bytes)).unwrap_or_default()
}

/// The first line the daemon sends on every connection. `name` is what the
/// user calls the daemon, if they named it.
fn hello(build: &str, name: Option<&str>) -> Value {
    json!({ "hello": {
        "protocol": PROTOCOL,
        "build": build,
        "name": name,
        "home": crate::util::home_dir(),
        // SAFETY: getuid has no preconditions and cannot fail.
        "uid": unsafe { libc::getuid() },
        "pid": std::process::id(),
    }})
}

/// One hub per data directory, the daemon's or the app's: held for as long
/// as it runs. None when another holds it.
pub fn take_lock(dir: &Path) -> Option<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let _ = std::fs::create_dir_all(dir);
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(lock_path(dir)).ok()?;
    // SAFETY: the descriptor belongs to `file`, which outlives the call.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    locked.then_some(file)
}

/// Why there is no daemon to start in `dir`, if there is none.
fn no_state(dir: &Path) -> Option<String> {
    if dir.join("state.json").exists() {
        return None;
    }
    Some(if store::moved_away(dir) {
        format!("Oak's daemon moved from here to another machine ({})", dir.display())
    } else {
        format!("there is no Oak state in {}", dir.display())
    })
}

/// `oak daemon [--data-dir <dir>]`: run the daemon until it is stopped. It
/// only runs where there is a state to keep, so a machine the daemon moved
/// away from does not start an empty one.
pub fn main(args: &[String]) -> i32 {
    let dir = data_dir_arg(args);
    if let Some(why) = no_state(&dir) {
        eprintln!("oak daemon: {why}");
        return 3;
    }
    let Some(lock) = take_lock(&dir) else {
        eprintln!("oak daemon: one is already running on {}", dir.display());
        return 0;
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("oak daemon: {e}");
            return 1;
        }
    };
    #[cfg(not(feature = "desktop"))]
    let _ = crate::util::RUNTIME.set(runtime.handle().clone());
    // Read now: once an update replaces the file, it is gone from that path.
    let build = std::env::current_exe().map(|exe| build_of(&exe)).unwrap_or_default();
    let code = runtime.block_on(run(dir, build));
    drop(lock);
    code
}

async fn run(dir: PathBuf, build: String) -> i32 {
    use tokio::signal::unix::{signal, SignalKind};
    let socket = socket_path(&dir);
    // Before the socket: whoever finds the socket finds whom to stop.
    let _ = std::fs::write(pid_path(&dir), std::process::id().to_string());
    let _ = std::fs::remove_file(&socket);
    let listener = match tokio::net::UnixListener::bind(&socket) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("oak daemon: cannot listen on {}: {e}", socket.display());
            return 1;
        }
    };
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    }
    let daemon = Daemon::start(Store::load(dir.clone()), build);
    eprintln!("oak daemon: pid {} listening on {}", std::process::id(), socket.display());
    let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
        return 1;
    };
    // The connection that started it may end with a hangup; the daemon stays.
    let _hangup = signal(SignalKind::hangup());
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = int.recv() => break,
            _ = daemon.exit.notified() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    tokio::spawn(daemon.clone().serve(stream));
                }
                Err(e) => {
                    eprintln!("oak daemon: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            },
        }
    }
    daemon.core.hub.shutdown();
    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_file(pid_path(&dir));
    eprintln!("oak daemon: stopped");
    0
}

/// The hub, and the clients connected to it.
pub struct Daemon {
    pub core: Arc<Core>,
    events: broadcast::Sender<Arc<str>>,
    dir: PathBuf,
    build: String,
    /// Told when the daemon is to stop, after it moved away.
    exit: Notify,
}

impl Daemon {
    /// A hub for `store` whose events go to every connected client.
    pub fn start(store: Store, build: String) -> Arc<Daemon> {
        let (events, _) = broadcast::channel::<Arc<str>>(4096);
        let sender = events.clone();
        let emit: Emit = Arc::new(move |event: &str, payload: Value| {
            let line = json!({ "event": event, "payload": payload }).to_string();
            // No client is connected: nobody to tell.
            let _ = sender.send(Arc::from(line));
        });
        let dir = store.dir.clone();
        let hub = Hub::new(emit, store);
        hub.serve_tools();
        hub.watch_idle();
        // Harnesses that kept working while no daemon ran.
        hub.reattach_all();
        Arc::new(Daemon { core: Core::new(hub), events, dir, build, exit: Notify::new() })
    }

    /// Talk to one client until it goes.
    pub async fn serve(self: Arc<Self>, stream: tokio::net::UnixStream) {
        let (read, mut write) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let mut events = self.events.subscribe();
        let name = self.core.hub.store.lock().unwrap().data.name.clone();
        let _ = tx.send(hello(&self.build, name.as_deref()).to_string());
        let writer = tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if write.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let forward = {
            let tx = tx.clone();
            tokio::spawn(async move {
                loop {
                    let line = match events.recv().await {
                        Ok(line) => line.to_string(),
                        // Too slow to keep up: the client reads everything again.
                        Err(broadcast::error::RecvError::Lagged(_)) => json!({ "event": "oak:resync", "payload": null }).to_string(),
                        Err(broadcast::error::RecvError::Closed) => break,
                    };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
        };
        let mut lines = BufReader::new(read).lines();
        // This client began a move: if it goes before the move ends, the daemon carries on here.
        let quiesced = Arc::new(std::sync::atomic::AtomicBool::new(false));
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(call) = serde_json::from_str::<Value>(&line) else { continue };
            match call["cmd"].as_str() {
                Some("daemon_quiesce") => quiesced.store(true, std::sync::atomic::Ordering::SeqCst),
                Some("daemon_resume") | Some("daemon_retire") => quiesced.store(false, std::sync::atomic::Ordering::SeqCst),
                _ => {}
            }
            let daemon = self.clone();
            let tx = tx.clone();
            tokio::spawn(async move {
                let id = call["id"].clone();
                let cmd = call["cmd"].as_str().unwrap_or_default().to_string();
                let args = call.get("args").cloned().unwrap_or(Value::Null);
                let reply = match daemon.answer(&cmd, args).await {
                    Ok(Reply::Json(value)) => json!({ "id": id, "ok": value }),
                    Ok(Reply::Bytes(bytes)) => json!({ "id": id, "bytes": base64::engine::general_purpose::STANDARD.encode(bytes) }),
                    Err(e) => json!({ "id": id, "err": e }),
                };
                let _ = tx.send(reply.to_string());
            });
        }
        // The client is gone: nothing more to tell it.
        forward.abort();
        writer.abort();
        if quiesced.load(std::sync::atomic::Ordering::SeqCst) && !self.core.hub.is_retired() {
            eprintln!("oak daemon: the client moving the daemon went away; sessions run here again");
            self.core.hub.resume();
        }
    }

    async fn answer(self: &Arc<Self>, cmd: &str, args: Value) -> Result<Reply, String> {
        let hub = &self.core.hub;
        let done = || Ok(Reply::Json(Value::Null));
        match cmd {
            // The move away begins: refused while a session works, else every
            // harness stops and none starts until it is resumed.
            "daemon_quiesce" => {
                hub.quiesce().await.map_err(|e| e.to_string())?;
                done()
            }
            // The move did not happen.
            "daemon_resume" => {
                hub.resume();
                done()
            }
            // The state is on the machine the daemon moved to.
            "daemon_retire" => {
                self.retire().map_err(|e| e.to_string())?;
                done()
            }
            // A computer joins: what it staged in the data directory becomes
            // part of this daemon's state (`Hub::absorb`).
            "daemon_absorb" => {
                let token = args["from"].as_str().unwrap_or_default().to_string();
                let hub = hub.clone();
                let came = tokio::task::spawn_blocking(move || hub.absorb(&token)).await.map_err(|e| e.to_string())?;
                came.map(Reply::Json).map_err(|e| format!("{e:#}"))
            }
            // The sessions working now, what to tell the user about them, and
            // how many clients are connected, the one asking among them.
            "daemon_working" => {
                let ids = hub.working();
                let message = (!ids.is_empty()).then(|| hub.working_message(&ids));
                Ok(Reply::Json(json!({ "ids": ids, "message": message, "clients": self.events.receiver_count() })))
            }
            _ => commands::dispatch(&self.core, cmd, args).await,
        }
    }

    /// Leave the state here as moved, then stop. The daemon then does not
    /// start here again, and what stays saves nothing.
    fn retire(self: &Arc<Self>) -> Result<()> {
        // Quiet first, so that no save brings the state back after it is set aside.
        self.core.hub.retire();
        let state = self.dir.join("state.json");
        if state.exists() {
            std::fs::rename(&state, self.dir.join(store::MOVED_STATE)).context("cannot set the state aside")?;
        }
        let daemon = self.clone();
        // Long enough for the answer to reach the client.
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            daemon.exit.notify_one();
        });
        Ok(())
    }
}

/// `oak attach [--data-dir <dir>]`: join stdin and stdout to the daemon's
/// socket, starting the daemon when none runs, until either side closes.
pub fn attach(args: &[String]) -> i32 {
    let dir = data_dir_arg(args);
    let socket = socket_path(&dir);
    let stream = match std::os::unix::net::UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(_) => match start_detached(&dir, &socket) {
            Ok(stream) => stream,
            Err(e) => {
                eprintln!("oak attach: {e:#}");
                return 1;
            }
        },
    };
    let Ok(up) = stream.try_clone() else { return 1 };
    std::thread::spawn(move || {
        crate::mcp::pump(std::io::stdin(), &up);
        let _ = up.shutdown(std::net::Shutdown::Write);
    });
    crate::mcp::pump(&stream, std::io::stdout());
    0
}

/// Start the daemon in a session of its own, so that it outlives the
/// connection that started it, and connect to it.
fn start_detached(dir: &Path, socket: &Path) -> Result<std::os::unix::net::UnixStream> {
    use std::os::unix::process::CommandExt;
    if let Some(why) = no_state(dir) {
        bail!("{why}");
    }
    let exe = std::env::current_exe().context("cannot tell where Oak is")?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log_path(dir)).context("cannot write the daemon's log")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon").arg("--data-dir").arg(dir).stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    // SAFETY: setsid is async-signal-safe, so it may run between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("cannot start the daemon")?;
    let until = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(stream) = std::os::unix::net::UnixStream::connect(socket) {
            return Ok(stream);
        }
        if std::time::Instant::now() > until {
            bail!("the daemon did not start; its log is {}", log_path(dir).display());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oak-daemon-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_daemon_starts_only_where_there_is_a_state() {
        let dir = scratch();
        assert!(no_state(&dir).unwrap().starts_with("there is no Oak state"));
        std::fs::write(dir.join(store::MOVED_STATE), "{}").unwrap();
        assert!(no_state(&dir).unwrap().contains("moved from here"));
        std::fs::write(dir.join("state.json"), "{}").unwrap();
        assert_eq!(no_state(&dir), None);
        assert_eq!(data_dir_arg(&["--data-dir".into(), "/srv/oak".into()]), PathBuf::from("/srv/oak"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn one_daemon_holds_a_directory() {
        let dir = scratch();
        let first = take_lock(&dir);
        assert!(first.is_some());
        assert!(take_lock(&dir).is_none());
        drop(first);
        assert!(take_lock(&dir).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A client of a daemon over its socket: what it reads, line by line.
    struct Client {
        lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
        write: tokio::net::unix::OwnedWriteHalf,
    }

    impl Client {
        async fn connect(socket: &Path) -> Client {
            let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
            let (read, write) = stream.into_split();
            Client { lines: BufReader::new(read).lines(), write }
        }

        async fn next(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line()).await.unwrap().unwrap().unwrap();
            serde_json::from_str(&line).unwrap()
        }

        async fn call(&mut self, id: u64, cmd: &str, args: Value) -> Value {
            let line = format!("{}\n", json!({ "id": id, "cmd": cmd, "args": args }));
            self.write.write_all(line.as_bytes()).await.unwrap();
            loop {
                let message = self.next().await;
                if message["id"] == id {
                    return message;
                }
            }
        }
    }

    #[tokio::test]
    async fn clients_call_commands_and_hear_events() {
        let dir = scratch();
        std::fs::write(dir.join("state.json"), "{}").unwrap();
        let daemon = Daemon::start(Store::load(dir.clone()), "b1".into());
        let socket = socket_path(&dir);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = daemon.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(stream));
            }
        });

        let mut one = Client::connect(&socket).await;
        let hello = one.next().await;
        assert_eq!(hello["hello"]["protocol"], PROTOCOL);
        assert_eq!(hello["hello"]["build"], "b1");
        let mut two = Client::connect(&socket).await;
        assert!(two.next().await.get("hello").is_some());

        let state = one.call(1, "get_state", json!({})).await;
        assert_eq!(state["ok"]["data_dir"], dir.to_string_lossy().as_ref());
        assert!(state["ok"]["projects"].as_array().unwrap().iter().any(|p| p["home"] == true));
        let missing = one.call(2, "no_such_command", Value::Null).await;
        assert!(missing["err"].as_str().unwrap().contains("no_such_command"));

        // What one client changes, the other hears about.
        let home = state["ok"]["projects"][0]["id"].as_str().unwrap().to_string();
        let renamed = one.call(3, "rename_project", json!({ "id": home, "name": "Base" })).await;
        assert_eq!(renamed["ok"], Value::Null);
        let heard = two.next().await;
        assert_eq!(heard["event"], "oak:state");

        let working = two.call(4, "daemon_working", Value::Null).await;
        assert_eq!(working["ok"]["ids"], json!([]));
        assert_eq!(working["ok"]["clients"], 2);

        // A client that began a move and went away leaves the daemon working;
        // until then, nothing may change what the move copies.
        let mut three = Client::connect(&socket).await;
        assert!(three.next().await.get("hello").is_some());
        assert_eq!(three.call(1, "daemon_quiesce", Value::Null).await["ok"], Value::Null);
        assert!(daemon.core.hub.is_moving());
        let refused = one.call(7, "rename_project", json!({ "id": home, "name": "Lost" })).await;
        assert!(refused["err"].as_str().unwrap().contains("moving"), "{refused}");
        assert!(one.call(8, "get_state", json!({})).await.get("ok").is_some());
        drop(three);
        for _ in 0..50 {
            if !daemon.core.hub.is_moving() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!daemon.core.hub.is_moving());

        // Moving away: the state is set aside and the daemon stops.
        assert_eq!(one.call(5, "daemon_quiesce", Value::Null).await["ok"], Value::Null);
        assert_eq!(one.call(6, "daemon_retire", Value::Null).await["ok"], Value::Null);
        assert!(store::moved_away(&dir));
        tokio::time::timeout(Duration::from_secs(5), daemon.exit.notified()).await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_named_daemon_takes_in_what_a_joining_computer_staged() {
        let dir = scratch();
        std::fs::write(dir.join("state.json"), "{}").unwrap();
        let daemon = Daemon::start(Store::load(dir.clone()), "b1".into());
        let socket = socket_path(&dir);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = daemon.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(stream));
            }
        });

        // A daemon has no name until it is given one; every client then hears it.
        let mut one = Client::connect(&socket).await;
        assert_eq!(one.next().await["hello"]["name"], Value::Null);
        assert!(one.call(1, "name_daemon", json!({ "name": " \n" })).await["err"].is_string());
        assert_eq!(one.call(2, "name_daemon", json!({ "name": "  the\thome one\n" })).await["ok"], Value::Null);
        assert_eq!(one.call(3, "get_state", json!({})).await["ok"]["daemon_name"], "the home one");
        assert_eq!(std::fs::read_to_string(dir.join(store::NAME_FILE)).unwrap(), "the home one\n");
        let mut two = Client::connect(&socket).await;
        assert_eq!(two.next().await["hello"]["name"], "the home one");

        // A laptop stages its state, a conversation and a brain.
        let staged = dir.join(crate::joining::STAGING).join("t1");
        std::fs::create_dir_all(staged.join("sessions")).unwrap();
        std::fs::create_dir_all(staged.join("brain")).unwrap();
        let state = json!({
            "hosts": [{ "id": "laptop", "name": "laptop", "destination": "me@laptop", "home": "/Users/me", "created_at": 1 }],
            "clients": [{ "id": "laptop-claude", "name": "Claude on laptop", "kind": "claude", "command": "claude", "host_id": "laptop" }],
            "projects": [{ "id": "notes", "name": "notes", "path": "/Users/me/notes", "created_at": 1, "host_id": "laptop" }],
            "sessions": [{
                "id": "t1", "project_id": "notes", "client_id": "laptop-claude", "title": "first",
                "cwd": "/Users/me/notes", "created_at": 1, "updated_at": 1
            }],
        });
        std::fs::write(staged.join("state.json"), state.to_string()).unwrap();
        std::fs::write(staged.join("sessions/t1.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(staged.join("brain/notes.jsonl"), "").unwrap();
        std::fs::write(staged.join("brain/paths.json"), "{\"laptop:/Users/me/notes\": \"notes\"}").unwrap();
        std::fs::write(staged.join("client-info.json"), "{\"laptop-claude\": {\"models\": []}}").unwrap();

        assert!(one.call(4, "daemon_absorb", json!({ "from": "../t1" })).await["err"].is_string());
        let came = one.call(5, "daemon_absorb", json!({ "from": "t1" })).await;
        assert_eq!(came["ok"], json!({ "sessions": 1, "projects": 1, "hosts": 1, "brains": 1 }), "{came}");
        {
            let store = daemon.core.hub.store.lock().unwrap();
            let session = store.session("t1").unwrap();
            assert_eq!((session.project_id.as_str(), session.client_id.as_str()), ("notes", "laptop-claude"));
            assert_eq!(store.project("notes").unwrap().host_id.as_deref(), Some("laptop"));
            // The laptop has its Home, as every host does.
            assert!(store.project("home-laptop").is_some_and(|p| p.home && p.path == "/Users/me"));
        }
        assert_eq!(std::fs::read_to_string(dir.join("sessions/t1.jsonl")).unwrap(), "{\"seq\":1}\n");
        assert!(dir.join("brain/notes.jsonl").exists());
        let paths: std::collections::HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("brain/paths.json")).unwrap()).unwrap();
        assert_eq!(paths["laptop:/Users/me/notes"], "notes");
        assert!(daemon.core.hub.client_info.lock().unwrap().contains_key("laptop-claude"));
        assert!(!staged.exists());
        // What is staged goes once: there is nothing left to take in again.
        assert!(one.call(6, "daemon_absorb", json!({ "from": "t1" })).await["err"].is_string());
        let _ = std::fs::remove_dir_all(dir);
    }
}
