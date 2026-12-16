//! Oak's daemon: the hub without a window, which clients reach through a
//! unix socket in its data directory.
//!
//! Every machine keeps its own sessions. On a computer the app runs the hub
//! itself. A host runs this daemon, which the apps of the computers that
//! added the host reach over ssh: `oak attach` there joins its stdio to the
//! socket, and starts the daemon first when none runs. The daemon keeps
//! working whether or not a client is connected, so a host's sessions carry
//! on while every computer is off.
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
use tokio::sync::{broadcast, mpsc};

use crate::commands::{self, Core, Reply};
use crate::hub::{Emit, Hub};
use crate::store::Store;

/// What both ends of a connection must agree on. Bumped whenever a command
/// or an event changes in a way the other end would misread.
pub const PROTOCOL: u32 = 3;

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

/// The first line the daemon sends on every connection. `clients` counts
/// the connections it has, this one among them, and `working` the sessions at
/// work: an app replaces the daemon's build only when it is alone with an
/// idle one.
fn hello(build: &str, clients: usize, working: usize) -> Value {
    json!({ "hello": {
        "protocol": PROTOCOL,
        "build": build,
        "clients": clients,
        "working": working,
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
    (!dir.join("state.json").exists()).then(|| format!("there is no Oak state in {}", dir.display()))
}

/// `oak daemon [--data-dir <dir>]`: run the daemon until it is stopped. It
/// only runs where there is a state to keep, which the app that gives a host
/// its daemon writes first, so a connection to a host that has none does not
/// start an empty one.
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
    build: String,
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
        let hub = Hub::new(emit, store);
        hub.serve_tools();
        hub.watch_idle();
        // Harnesses that kept working while no daemon ran.
        hub.reattach_all();
        Arc::new(Daemon { core: Core::new(hub), events, build })
    }

    /// Talk to one client until it goes.
    pub async fn serve(self: Arc<Self>, stream: tokio::net::UnixStream) {
        let (read, mut write) = stream.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let mut events = self.events.subscribe();
        let _ = tx.send(hello(&self.build, self.events.receiver_count(), self.core.hub.working().len()).to_string());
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
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(call) = serde_json::from_str::<Value>(&line) else { continue };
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
    }

    async fn answer(self: &Arc<Self>, cmd: &str, args: Value) -> Result<Reply, String> {
        let hub = &self.core.hub;
        match cmd {
            // What a computer kept for this host comes home: what it staged in the
            // data directory becomes part of this daemon's state (`Hub::absorb`).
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
    use crate::store::Data;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oak-daemon-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_daemon_starts_only_where_there_is_a_state() {
        let dir = scratch();
        assert!(no_state(&dir).unwrap().starts_with("there is no Oak state"));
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

    /// A daemon on the state in `dir`, serving its socket.
    fn serve(dir: &Path) -> (Arc<Daemon>, PathBuf) {
        let daemon = Daemon::start(Store::load(dir.to_path_buf()), "b1".into());
        let socket = socket_path(dir);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let serving = daemon.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(stream));
            }
        });
        (daemon, socket)
    }

    #[tokio::test]
    async fn clients_call_commands_and_hear_events() {
        let dir = scratch();
        std::fs::write(dir.join("state.json"), "{}").unwrap();
        let (_daemon, socket) = serve(&dir);

        // Each client hears how many the daemon has, itself among them, and that none of its sessions works.
        let mut one = Client::connect(&socket).await;
        let hello = one.next().await;
        assert_eq!(hello["hello"]["protocol"], PROTOCOL);
        assert_eq!(hello["hello"]["build"], "b1");
        assert_eq!((hello["hello"]["clients"].as_u64(), hello["hello"]["working"].as_u64()), (Some(1), Some(0)));
        let mut two = Client::connect(&socket).await;
        assert_eq!(two.next().await["hello"]["clients"], 2);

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
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A desktop's state: its own project and session, and the ones it keeps for the host `server`.
    fn desktop() -> Value {
        json!({
            "clients": [
                { "id": "claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "server-claude", "name": "Claude on server", "kind": "claude", "command": "claude", "host_id": "server" },
            ],
            "hosts": [{ "id": "server", "name": "server", "destination": "me@server", "home": "/home/jb", "created_at": 1 }],
            "projects": [
                { "id": "home", "name": "Home", "path": "/home/me", "home": true, "created_at": 1 },
                { "id": "home-server", "name": "Home", "path": "/home/jb", "home": true, "created_at": 1, "host_id": "server" },
                { "id": "app", "name": "app", "path": "/home/jb/app", "created_at": 1, "host_id": "server" },
            ],
            "sessions": [
                { "id": "s1", "project_id": "home", "client_id": "claude", "title": "here", "cwd": "/home/me", "created_at": 1, "updated_at": 1 },
                // Its log counts as read for artifacts, so that loading it asks nothing of the host.
                { "id": "t1", "project_id": "app", "client_id": "server-claude", "title": "there", "cwd": "/home/jb/app", "created_at": 1, "updated_at": 1,
                  "artifacts_scanned": true },
            ],
            // No session is archived for its age while a test runs.
            "settings": { "archive_after_days": 0 },
        })
    }

    #[tokio::test]
    async fn a_computer_hands_a_hosts_sessions_to_the_hosts_own_daemon() {
        // The computer: what it keeps for the host has a conversation, an artifact and a brain.
        let ours = scratch();
        for sub in ["sessions", "artifacts/t1", "brain"] {
            std::fs::create_dir_all(ours.join(sub)).unwrap();
        }
        std::fs::write(ours.join("state.json"), desktop().to_string()).unwrap();
        std::fs::write(ours.join("sessions/s1.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(ours.join("sessions/t1.jsonl"), "{\"seq\":2}\n").unwrap();
        std::fs::write(ours.join("artifacts/t1/plan.md"), "# plan").unwrap();
        std::fs::write(ours.join("brain/app.jsonl"), "").unwrap();
        std::fs::write(ours.join("brain/paths.json"), "{\"server:/home/jb/app\": \"app\", \"/home/me/oak\": \"oak\"}").unwrap();
        std::fs::write(ours.join("client-info.json"), "{\"server-claude\": {\"models\": []}, \"claude\": {\"models\": []}}").unwrap();
        let (computer, socket) = serve(&ours);
        let mut app = Client::connect(&socket).await;
        assert!(app.next().await.get("hello").is_some());

        // Held, the host's sessions take no changes, while this computer's own go on. The hold
        // is noted in the state, and holding again, as an app that was restarted does, is no error.
        assert_eq!(app.call(1, "host_hold", json!({ "host": "server" })).await["ok"], Value::Null);
        assert!(std::fs::read_to_string(ours.join("state.json")).unwrap().contains("\"ceding\": true"));
        assert_eq!(app.call(2, "host_hold", json!({ "host": "server" })).await["ok"], Value::Null);
        // A harness of the host's that is running: how far this computer got with it.
        std::fs::create_dir_all(ours.join("runs")).unwrap();
        std::fs::write(ours.join("runs/t1.json"), "{\"dir\": \"/nonexistent/oak-run\", \"kind\": \"claude\", \"offset\": 7}").unwrap();
        let refused = app.call(3, "rename_session", json!({ "id": "t1", "title": "lost" })).await;
        assert!(refused["err"].as_str().unwrap().contains("own daemon"), "{refused}");
        assert!(app.call(4, "add_project", json!({ "path": "/tmp", "hostId": "server" })).await["err"].is_string());
        assert_eq!(app.call(5, "rename_session", json!({ "id": "s1", "title": "kept" })).await["ok"], Value::Null);
        assert!(app.call(6, "load_session", json!({ "id": "t1" })).await.get("ok").is_some());

        // What goes: its part of the state, as its own machine's, with the files that belong to it.
        let part = app.call(7, "host_part", json!({ "host": "server" })).await["ok"].clone();
        let mut files: Vec<String> = serde_json::from_value(part["files"].clone()).unwrap();
        files.sort();
        assert_eq!(files, ["artifacts/t1", "brain/app.jsonl", "runs/t1.json", "sessions/t1.jsonl"]);
        assert_eq!(part["brain_paths"], json!({ "/home/jb/app": "app" }));
        assert_eq!(part["client_info"], json!({ "server-claude": { "models": [] } }));
        assert_eq!(part["state"]["here"]["id"], "server");
        assert_eq!(part["state"]["sessions"].as_array().unwrap().len(), 1);

        // The host's daemon, as an app starts it there: only told which host it is on.
        let theirs = scratch();
        let told = json!({ "here": { "id": "server", "name": "server", "destination": "me@server" }, "settings": { "archive_after_days": 0 } });
        std::fs::write(theirs.join("state.json"), told.to_string()).unwrap();
        let (host, host_socket) = serve(&theirs);
        let mut link = Client::connect(&host_socket).await;
        assert!(link.next().await.get("hello").is_some());
        let before = link.call(1, "get_state", json!({})).await["ok"].clone();
        assert_eq!(before["machine"]["id"], "server");
        assert!(before["projects"].as_array().unwrap().iter().any(|p| p["id"] == "home-server" && p["host_id"].is_null()));

        // The files are copied into its staging (here by hand; over ssh in the app), and it takes them in.
        let staged = theirs.join(crate::joining::STAGING).join("t0k3n");
        for file in &files {
            let (from, to) = (ours.join(file), staged.join(file));
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            if from.is_dir() {
                std::fs::create_dir_all(&to).unwrap();
                for entry in std::fs::read_dir(&from).unwrap().flatten() {
                    std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
                }
            } else {
                std::fs::copy(&from, &to).unwrap();
            }
        }
        std::fs::write(staged.join("state.json"), part["state"].to_string()).unwrap();
        std::fs::write(staged.join("brain/paths.json"), part["brain_paths"].to_string()).unwrap();
        std::fs::write(staged.join("client-info.json"), part["client_info"].to_string()).unwrap();
        assert!(link.call(2, "daemon_absorb", json!({ "from": "../t0k3n" })).await["err"].is_string());
        let came = link.call(3, "daemon_absorb", json!({ "from": "t0k3n" })).await;
        assert_eq!(came["ok"]["sessions"], 1, "{came}");
        {
            let store = host.core.hub.store.lock().unwrap();
            let session = store.session("t1").unwrap();
            assert_eq!((session.project_id.as_str(), session.client_id.as_str()), ("app", "server-claude"));
            assert!(store.project("app").is_some_and(|p| p.host_id.is_none() && p.path == "/home/jb/app"));
            assert!(store.project("home-server").is_some_and(|p| p.home && p.host_id.is_none()));
            assert!(store.client("server-claude").is_some_and(|c| c.host_id.is_none() && c.name == "Claude"));
            assert!(store.data.hosts.is_empty());
        }
        assert!(std::fs::read_to_string(theirs.join("sessions/t1.jsonl")).unwrap().starts_with("{\"seq\":2}\n"));
        assert_eq!(std::fs::read_to_string(theirs.join("artifacts/t1/plan.md")).unwrap(), "# plan");
        assert!(theirs.join("brain/app.jsonl").exists());
        // It took the note of the running harness and went to attach where the computer left
        // off. This one is not there, so it reads as ended, which the conversation then says.
        for _ in 0..100 {
            if !theirs.join("runs/t1.json").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!theirs.join("runs/t1.json").exists());
        assert!(std::fs::read_to_string(theirs.join("sessions/t1.jsonl")).unwrap().contains("\"exited\""));
        let paths: std::collections::HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(theirs.join("brain/paths.json")).unwrap()).unwrap();
        assert_eq!(paths["/home/jb/app"], "app");
        assert!(host.core.hub.client_info.lock().unwrap().contains_key("server-claude"));
        assert!(!staged.exists());
        // What is staged goes once: there is nothing left to take in again.
        assert!(link.call(4, "daemon_absorb", json!({ "from": "t0k3n" })).await["err"].is_string());

        // Only now does the computer let go: the host keeps its own sessions, and a copy is set aside here.
        assert_eq!(app.call(8, "host_cede", json!({ "host": "server" })).await["ok"], Value::Null);
        {
            let store = computer.core.hub.store.lock().unwrap();
            assert!(store.session("t1").is_none() && store.session("s1").is_some());
            assert!(store.project("app").is_none() && store.project("home-server").is_none() && store.project("home").is_some());
            assert!(store.client("server-claude").is_none() && store.client("claude").is_some());
            assert!(store.host("server").is_some_and(|h| h.daemon && !h.ceding));
        }
        assert!(!ours.join("sessions/t1.jsonl").exists() && ours.join("sessions/s1.jsonl").exists());
        assert!(!ours.join("runs/t1.json").exists());
        assert!(!ours.join("artifacts/t1").exists() && !ours.join("brain/app.jsonl").exists());
        let aside = std::fs::read_dir(ours.join(crate::handover::ASIDE)).unwrap().flatten().next().unwrap().path();
        assert_eq!(std::fs::read_to_string(aside.join("sessions/t1.jsonl")).unwrap(), "{\"seq\":2}\n");
        assert_eq!(std::fs::read_to_string(aside.join("artifacts/t1/plan.md")).unwrap(), "# plan");
        let kept: Data = serde_json::from_str(&std::fs::read_to_string(aside.join("state.json")).unwrap()).unwrap();
        assert_eq!(kept.sessions.len(), 1);
        let paths: std::collections::HashMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(ours.join("brain/paths.json")).unwrap()).unwrap();
        assert_eq!(paths.keys().collect::<Vec<_>>(), ["/home/me/oak"]);
        assert!(!computer.core.hub.client_info.lock().unwrap().contains_key("server-claude"));
        // The hold is over, the host is no longer run from here, and reloading the state keeps it so.
        assert_eq!(app.call(9, "rename_session", json!({ "id": "s1", "title": "after" })).await["ok"], Value::Null);
        assert!(app.call(10, "add_project", json!({ "path": "/tmp", "hostId": "server" })).await["err"].as_str().unwrap().contains("keeps its own"));
        assert!(app.call(11, "host_hold", json!({ "host": "server" })).await["err"].as_str().unwrap().contains("keeps its own"));
        let reloaded = Store::load(ours.clone());
        assert!(reloaded.project("home-server").is_none() && reloaded.host("server").is_some_and(|h| h.daemon));
        let _ = std::fs::remove_dir_all(ours);
        let _ = std::fs::remove_dir_all(theirs);
    }

    #[tokio::test]
    async fn a_hold_that_is_released_changes_nothing() {
        let dir = scratch();
        std::fs::write(dir.join("state.json"), desktop().to_string()).unwrap();
        let (daemon, socket) = serve(&dir);
        let mut app = Client::connect(&socket).await;
        assert!(app.next().await.get("hello").is_some());
        assert!(app.call(1, "host_hold", json!({ "host": "nowhere" })).await["err"].is_string());
        assert_eq!(app.call(2, "host_hold", json!({ "host": "server" })).await["ok"], Value::Null);
        assert!(app.call(3, "rename_project", json!({ "id": "app", "name": "x" })).await["err"].is_string());
        assert_eq!(app.call(4, "host_release", json!({ "host": "server" })).await["ok"], Value::Null);
        assert_eq!(app.call(5, "rename_project", json!({ "id": "app", "name": "renamed" })).await["ok"], Value::Null);
        let store = daemon.core.hub.store.lock().unwrap();
        assert_eq!(store.project("app").unwrap().name, "renamed");
        assert!(store.session("t1").is_some());
        assert!(store.host("server").is_some_and(|h| !h.daemon && !h.ceding));
        drop(store);
        assert!(!std::fs::read_to_string(dir.join("state.json")).unwrap().contains("ceding"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_hand_over_an_app_stopped_in_the_middle_of_is_still_under_way() {
        // The state as an app left it: the host held, and a note of a harness it had let go of.
        let dir = scratch();
        let mut state = desktop();
        state["hosts"][0]["ceding"] = json!(true);
        std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
        std::fs::create_dir_all(dir.join("runs")).unwrap();
        std::fs::write(dir.join("runs/t1.json"), "{\"dir\": \"/nonexistent/oak-run\", \"kind\": \"claude\", \"offset\": 7}").unwrap();
        let (daemon, socket) = serve(&dir);
        let mut app = Client::connect(&socket).await;
        assert!(app.next().await.get("hello").is_some());
        // The next daemon does not attach to that harness, which the host's own daemon may have
        // by now, and still takes no changes for the host.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(dir.join("runs/t1.json").exists());
        assert!(!daemon.core.hub.statuses().contains_key("t1"));
        assert!(app.call(1, "send_message", json!({ "id": "t1", "text": "go" })).await["err"].as_str().unwrap().contains("own daemon"));
        // The hand-over goes on from where it was: held again, listed with the note, and let go of.
        assert_eq!(app.call(2, "host_hold", json!({ "host": "server" })).await["ok"], Value::Null);
        let part = app.call(3, "host_part", json!({ "host": "server" })).await["ok"].clone();
        assert!(part["files"].as_array().unwrap().iter().any(|f| f == "runs/t1.json"), "{part}");
        assert_eq!(app.call(4, "host_cede", json!({ "host": "server" })).await["ok"], Value::Null);
        let store = daemon.core.hub.store.lock().unwrap();
        assert!(store.session("t1").is_none() && store.host("server").is_some_and(|h| h.daemon && !h.ceding));
        drop(store);
        assert!(!dir.join("runs/t1.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
