//! The app's connection to a daemon that is not the app itself: the daemon
//! of a host that keeps its own sessions, one link per host.
//!
//! Over ssh, `oak attach` on the host joins the connection to the daemon's
//! socket (`daemon.rs`). A call waits for its answer, and events go to the
//! window as they come. When the connection drops, the calls waiting fail
//! and the link connects again, waiting longer between tries; once back it
//! has the window read everything anew, since it missed what happened. The
//! daemon and its sessions carry on meanwhile.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch, Notify};

use crate::commands::Reply;
use crate::daemon::PROTOCOL;
use crate::hub::Emit;
use crate::remote::{path_word, quote, Remote};

/// How a link reaches its daemon.
pub enum Via {
    /// Over ssh, running `bin attach --data-dir dir` on the host.
    Ssh { remote: Arc<Remote>, bin: String, dir: String },
    /// Its socket, on this machine: an `oak daemon` running here.
    Socket(PathBuf),
}

/// Where the link stands, as the window is shown it.
#[derive(Serialize, Clone, Debug, Default)]
pub struct LinkState {
    pub connected: bool,
    /// Why the last try to connect failed, or that the connection dropped.
    pub error: Option<String>,
    /// The daemon speaks another protocol than this app: it needs updating.
    pub outdated: bool,
    /// What the daemon said about itself when it answered.
    pub hello: Option<Value>,
}

type Answer = Result<Reply, String>;

/// A call the daemon did not answer. When it was `sent`, the daemon may
/// have acted on it all the same.
pub struct Unanswered {
    pub sent: bool,
    pub why: String,
}

pub struct Link {
    via: Via,
    /// Which daemon this is, as a sentence names it: "the daemon on server".
    whose: String,
    emit: Emit,
    /// The connection's way out while there is one, with the connection's number.
    tx: Mutex<Option<(u64, mpsc::UnboundedSender<String>)>>,
    /// Counts connections, so that a call knows whether its own is still up.
    connections: AtomicU64,
    /// Calls waiting for their answer, by id.
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Answer, String>>>>,
    next: AtomicU64,
    state: watch::Sender<LinkState>,
    closed: AtomicBool,
    /// Told when the link closes, to end the connection there is or is coming.
    stop: Notify,
}

/// How long a call waits for the link to be up before it fails.
const WAIT_UP: Duration = Duration::from_secs(20);

/// How long it waits when the last try to connect failed: the host is most
/// likely off or out of reach, and whoever asked should hear so soon.
const WAIT_DOWN: Duration = Duration::from_secs(4);

impl Link {
    /// Start connecting, and keep connected until `close`. `whose` names the
    /// daemon in what a failed call says.
    pub fn open(via: Via, whose: &str, emit: Emit) -> Arc<Link> {
        let (state, _) = watch::channel(LinkState::default());
        let link = Arc::new(Link {
            via,
            whose: whose.to_string(),
            emit,
            tx: Mutex::new(None),
            connections: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            state,
            closed: AtomicBool::new(false),
            stop: Notify::new(),
        });
        let run = link.clone();
        crate::util::spawn(async move { run.run().await });
        link
    }

    pub fn state(&self) -> LinkState {
        self.state.borrow().clone()
    }

    /// Stop connecting and drop the connection. The daemon keeps running.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.tx.lock().unwrap().take();
        // Kept until the connection takes it, even if it is not waiting yet.
        self.stop.notify_one();
        self.fail_pending("the app left this daemon");
    }

    /// Wait until the link is up, or `WAIT_UP` has passed: `WAIT_DOWN` when
    /// it is down after a try that failed.
    pub async fn wait_up(&self) -> Result<(), String> {
        let mut state = self.state.subscribe();
        let limit = if self.state.borrow().error.is_some() { WAIT_DOWN } else { WAIT_UP };
        let up = matches!(tokio::time::timeout(limit, state.wait_for(|s| s.connected || s.outdated)).await, Ok(Ok(_)));
        if up && self.state.borrow().connected {
            Ok(())
        } else {
            Err(self.why_down())
        }
    }

    /// Run one command on the daemon and wait for its answer.
    pub async fn call(&self, cmd: &str, args: Value) -> Answer {
        self.ask(cmd, args).await.unwrap_or_else(|lost| Err(lost.why))
    }

    /// Run one command on the daemon and wait for its answer, telling a
    /// daemon that said no from one that was not heard from: a call that left
    /// and got no answer may have been acted on.
    pub async fn ask(&self, cmd: &str, args: Value) -> Result<Answer, Unanswered> {
        let unsent = |why: String| Unanswered { sent: false, why };
        if self.closed.load(Ordering::SeqCst) {
            return Err(unsent("the app left this daemon".into()));
        }
        self.wait_up().await.map_err(unsent)?;
        let (connection, tx) = self.tx.lock().unwrap().clone().ok_or_else(|| unsent(self.why_down()))?;
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (done, answer) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, done);
        // The connection may have dropped since, after the calls waiting on it
        // were failed: this one would wait for an answer that never comes.
        let same = self.tx.lock().unwrap().as_ref().is_some_and(|(n, _)| *n == connection);
        let line = json!({ "id": id, "cmd": cmd, "args": args }).to_string();
        if !same || tx.send(line).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(unsent(self.why_down()));
        }
        let lost = |why: String| Unanswered { sent: true, why };
        match answer.await {
            Ok(heard) => heard.map_err(lost),
            Err(_) => Err(lost(format!("lost the connection to {}", self.whose))),
        }
    }

    /// A call that answers a value.
    pub async fn call_json(&self, cmd: &str, args: Value) -> Result<Value, String> {
        match self.call(cmd, args).await? {
            Reply::Json(value) => Ok(value),
            Reply::Bytes(_) => Err(format!("{cmd} answered bytes")),
        }
    }

    fn why_down(&self) -> String {
        let state = self.state.borrow();
        match &state.error {
            Some(error) => format!("Oak cannot reach {}: {error}", self.whose),
            None => format!("Oak is still connecting to {}", self.whose),
        }
    }

    fn fail_pending(&self, why: &str) {
        let waiting: Vec<_> = self.pending.lock().unwrap().drain().collect();
        for (_, done) in waiting {
            let _ = done.send(Err(why.to_string()));
        }
    }

    /// The window hears that the link changed and asks where it stands.
    fn changed(&self) {
        (self.emit)("oak:daemon", Value::Null);
    }

    async fn run(self: Arc<Self>) {
        let mut wait = 1;
        while !self.closed.load(Ordering::SeqCst) {
            let result = self.connection().await;
            self.tx.lock().unwrap().take();
            self.fail_pending(&format!("lost the connection to {}", self.whose));
            let error = match result {
                Ok(()) => {
                    wait = 1;
                    "the connection dropped".to_string()
                }
                Err(e) => format!("{e:#}"),
            };
            self.state.send_modify(|s| {
                s.connected = false;
                s.error = Some(error);
            });
            self.changed();
            if self.closed.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
            wait = (wait * 2).min(15);
        }
    }

    /// Connect, and read until the connection ends. Fails when it could not
    /// be made; ends well when a connection that was up drops.
    async fn connection(self: &Arc<Self>) -> Result<()> {
        type Read = Box<dyn AsyncRead + Unpin + Send>;
        type Write = Box<dyn AsyncWrite + Unpin + Send>;
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let mut child = None;
        let (read, mut write): (Read, Write) = match &self.via {
            Via::Ssh { remote, bin, dir } => {
                remote.connect().await?;
                // A test instance's own place for Oak's data on hosts goes for the daemon too.
                let carry = std::env::var("OAK_HOST_DATA_DIR")
                    .ok()
                    .filter(|d| !d.is_empty())
                    .map(|d| format!("export OAK_HOST_DATA_DIR={}\n", quote(&d)))
                    .unwrap_or_default();
                let mut cmd = remote.script(&format!("{carry}exec {} attach --data-dir {}", path_word(bin), path_word(dir)));
                cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
                let mut spawned = cmd.spawn().context("failed to run ssh")?;
                let stdout = spawned.stdout.take().ok_or_else(|| anyhow!("ssh gave no output"))?;
                let stdin = spawned.stdin.take().ok_or_else(|| anyhow!("ssh took no input"))?;
                if let Some(stderr) = spawned.stderr.take() {
                    let tail = tail.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let mut t = tail.lock().unwrap();
                            if t.len() >= 20 {
                                t.pop_front();
                            }
                            t.push_back(line);
                        }
                    });
                }
                child = Some(spawned);
                let (read, write): (Read, Write) = (Box::new(stdout), Box::new(stdin));
                (read, write)
            }
            Via::Socket(path) => {
                let stream = tokio::net::UnixStream::connect(path).await.with_context(|| format!("cannot connect to {}", path.display()))?;
                let (read, write) = stream.into_split();
                let (read, write): (Read, Write) = (Box::new(read), Box::new(write));
                (read, write)
            }
        };
        let mut lines = BufReader::new(read).lines();
        // Starting the daemon first can take a moment.
        let first = tokio::select! {
            line = tokio::time::timeout(Duration::from_secs(40), lines.next_line()) => line,
            _ = self.stop.notified() => bail!("the app left this daemon"),
        };
        let hello = match first {
            Ok(Ok(Some(line))) => serde_json::from_str::<Value>(&line).ok().and_then(|v| v.get("hello").cloned()),
            Ok(_) => None,
            Err(_) => bail!("the daemon did not answer in time"),
        };
        if self.closed.load(Ordering::SeqCst) {
            bail!("the app left this daemon");
        }
        let Some(hello) = hello else {
            // What `oak attach` or ssh said on the way out.
            if let Some(child) = child.as_mut() {
                let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            }
            let said = tail.lock().unwrap().iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
            let said = said.strip_prefix("oak attach: ").unwrap_or(&said).to_string();
            bail!("{}", if said.is_empty() { "the daemon did not answer".to_string() } else { said });
        };
        if hello["protocol"].as_u64() != Some(PROTOCOL as u64) {
            self.state.send_modify(|s| {
                s.outdated = true;
                s.hello = Some(hello.clone());
            });
            bail!("the daemon runs another version of Oak; update it");
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if write.write_all(line.as_bytes()).await.is_err() || write.flush().await.is_err() {
                    break;
                }
            }
        });
        let number = self.connections.fetch_add(1, Ordering::SeqCst) + 1;
        *self.tx.lock().unwrap() = Some((number, tx));
        self.state.send_replace(LinkState { connected: true, error: None, outdated: false, hello: Some(hello) });
        self.changed();
        // What happened while the link was down, or before it first came up,
        // never reached the window.
        (self.emit)("oak:resync", Value::Null);
        (self.emit)("oak:state", Value::Null);
        loop {
            let line = tokio::select! {
                line = lines.next_line() => line,
                _ = self.stop.notified() => break,
            };
            let Ok(Some(line)) = line else { break };
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(event) = message.get("event").and_then(Value::as_str) {
                (self.emit)(event, message.get("payload").cloned().unwrap_or(Value::Null));
                continue;
            }
            let Some(id) = message.get("id").and_then(Value::as_u64) else { continue };
            let reply = if let Some(error) = message.get("err") {
                Err(error.as_str().unwrap_or("the daemon failed").to_string())
            } else if let Some(bytes) = message.get("bytes").and_then(Value::as_str) {
                base64::engine::general_purpose::STANDARD.decode(bytes).map(Reply::Bytes).map_err(|e| e.to_string())
            } else {
                Ok(Reply::Json(message.get("ok").cloned().unwrap_or(Value::Null)))
            };
            if let Some(done) = self.pending.lock().unwrap().remove(&id) {
                let _ = done.send(Ok(reply));
            }
        }
        writer.abort();
        drop(child);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{socket_path, Daemon};
    use crate::store::Store;

    #[tokio::test]
    async fn a_link_calls_the_daemon_and_passes_its_events_on() {
        let dir = std::env::temp_dir().join(format!("oak-link-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), "{}").unwrap();
        let daemon = Daemon::start(Store::load(dir.clone()), "b".into());
        let socket = socket_path(&dir);
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(daemon.clone().serve(stream));
            }
        });

        let heard: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ears = heard.clone();
        let emit: Emit = Arc::new(move |event: &str, _payload: Value| ears.lock().unwrap().push(event.to_string()));
        let link = Link::open(Via::Socket(socket.clone()), "the daemon", emit);
        link.wait_up().await.unwrap();
        assert!(link.state().connected);
        assert_eq!(link.state().hello.unwrap()["protocol"], PROTOCOL);

        let state = link.call_json("get_state", json!({})).await.unwrap();
        let home = state["projects"][0]["id"].as_str().unwrap().to_string();
        assert!(link.call("no_such_command", Value::Null).await.is_err());
        link.call_json("rename_project", json!({ "id": home, "name": "Base" })).await.unwrap();
        let state = link.call_json("get_state", json!({})).await.unwrap();
        assert_eq!(state["projects"][0]["name"], "Base");
        // Connected (oak:daemon) and told to read the state, then the rename's,
        // which may come after its answer.
        let states = || heard.lock().unwrap().iter().filter(|e| *e == "oak:state").count();
        for _ in 0..50 {
            if states() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(states() >= 2, "{:?}", heard.lock().unwrap());
        assert_eq!(heard.lock().unwrap()[0], "oak:daemon");

        link.close();
        assert!(link.call("get_state", json!({})).await.unwrap_err().contains("left"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
