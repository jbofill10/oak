//! Hosts: other machines sessions run on, reached over SSH.
//!
//! Oak itself stays on this machine. For a session on a host it runs the
//! harness and git there through `ssh`, with stdio carried over the
//! connection, so a harness speaks the same wire protocol as a local child
//! process. Commands for a host share master connections (`ControlMaster`),
//! so a git call costs a round trip, not a handshake.
//!
//! sshd carries only so many sessions over one connection (`MaxSessions`, 10
//! unless the host says otherwise) and refuses the rest; ssh then makes a
//! connection of its own for the refused command, and sshd drops some of
//! those when many arrive at once (`MaxStartups`). So Oak counts: commands
//! that come and go share the first connection, a few at a time (`turn`),
//! and each one that stays, such as the attachment to a harness, takes a
//! place on a further connection (`hold`), of which Oak starts as many as
//! it needs.
//!
//! Authentication is the user's own: keys, an agent and `~/.ssh/config`
//! apply as they do for `ssh` in a terminal. Oak never asks for a password
//! (`BatchMode`), and accepts the key of a host it has not met before
//! (`StrictHostKeyChecking=accept-new`), as adding the host is the user saying
//! which machine it is.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, SemaphorePermit};

/// Where tools commonly get installed. A command run over ssh gets the PATH
/// of a non-interactive shell, which often lacks them. Local lookups search
/// the same places (`store::resolve_binary`).
const PATH_DIRS: &str =
    "$HOME/.local/bin:$HOME/.claude/local:$HOME/.bun/bin:$HOME/.npm-global/bin:$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin";

/// How long a master connection known to be up is trusted before it is checked again.
const TRUSTED_FOR: Duration = Duration::from_secs(20);

/// How long a host that could not be reached is taken to be down, so the
/// calls that follow fail at once instead of each waiting out a connect.
const DOWN_FOR: Duration = Duration::from_secs(10);

/// How long a master connection stays after its last command ends.
const PERSIST_SECS: u32 = 600;

/// How many commands Oak runs at once over one connection: under sshd's
/// default `MaxSessions` of 10, with room left for the few that are not
/// counted (the link to a host's daemon, the copies of a hand-over).
const PER_CONNECTION: usize = 8;

/// ssh's own exit code: the connection failed, whatever the command was.
pub const SSH_FAILED: i32 = 255;

/// Where Oak keeps what it needs on a host (worktrees, snapshot indexes,
/// and the host's own daemon), given the home directory there.
/// `OAK_HOST_DATA_DIR`, a path on the hosts, overrides it, so that a test
/// instance leaves the hosts' own Oak data alone.
pub fn data_dir(home: &str) -> PathBuf {
    match std::env::var_os("OAK_HOST_DATA_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(home).join(".local/share/oak"),
    }
}

/// Quote a word for a POSIX shell.
pub fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:@%+,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// A path on a host as a shell word. A leading `~` is the home directory there.
pub fn path_word(path: &str) -> String {
    if path == "~" {
        return "\"$HOME\"".into();
    }
    match path.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", quote(rest)),
        None => quote(path),
    }
}

/// What is known of a host's master connection.
#[derive(Default)]
struct Link {
    /// When it was last seen up.
    up: Option<Instant>,
    /// When connecting last failed, and what ssh said.
    down: Option<(Instant, String)>,
}

/// One host's connections.
pub struct Remote {
    /// What `ssh` connects to: a name from `~/.ssh/config`, `user@host`, or `ssh://user@host:port`.
    destination: String,
    /// The socket of the first master connection, which commands that come
    /// and go share. Those that carry the commands that stay have its name
    /// with this process and a number (`further`).
    control: PathBuf,
    /// Held while the first master connection is checked or started.
    link: AsyncMutex<Link>,
    /// Lets `PER_CONNECTION` commands at a time onto the first connection.
    turns: Semaphore,
    /// How many places are taken on each further connection.
    held: Arc<Mutex<Vec<usize>>>,
    /// Held while one of those is checked or started, so that commands
    /// attaching at the same moment start it once, and one after another.
    /// True once those an Oak before this one left behind are cleared away.
    carrying: AsyncMutex<bool>,
}

/// A place on one of a host's further connections, taken by a command that
/// stays (`Remote::hold`). Dropping it gives the place back.
pub struct Lease {
    held: Arc<Mutex<Vec<usize>>>,
    /// Which of those connections, from 0.
    at: usize,
    /// That connection's socket.
    control: PathBuf,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(taken) = self.held.lock().unwrap().get_mut(self.at) {
            *taken = taken.saturating_sub(1);
        }
    }
}

/// Take a place on the first connection that has room, adding one when all
/// are full. Returns which.
fn take_place(held: &mut Vec<usize>) -> usize {
    let at = held.iter().position(|taken| *taken < PER_CONNECTION).unwrap_or(held.len());
    if at == held.len() {
        held.push(0);
    }
    held[at] += 1;
    at
}

/// Whether a process with this id runs on this machine.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 sends nothing; kill only reports whether the process is there.
    let sent = unsafe { libc::kill(pid as i32, 0) };
    // One that may not be signalled is there all the same.
    sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn alive(_pid: u32) -> bool {
    true
}

/// The Oak process that made the further connection whose socket, or log,
/// is named `rest` after the first connection's name and a dash: `<pid>-<n>`.
/// 0 for the names of a build that did not put the process in them.
fn maker(rest: &str) -> Option<u32> {
    let mut parts = rest.strip_suffix(".log").unwrap_or(rest).split('-');
    let first: u32 = parts.next()?.parse().ok()?;
    match parts.next() {
        Some(n) if n.parse::<u32>().is_ok() && parts.next().is_none() => Some(first),
        Some(_) => None,
        None => Some(0),
    }
}

/// The path beside `control` whose name has `suffix` added. Not
/// `with_extension`: a host's name may hold a dot.
fn beside(control: &Path, suffix: &str) -> PathBuf {
    let mut name = control.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    control.with_file_name(name)
}

impl Remote {
    pub fn new(host_id: &str, destination: &str, data_dir: &Path) -> Self {
        use std::hash::{Hash, Hasher};
        let destination = destination.trim().to_string();
        // One socket per place connected to: a host whose address changed must
        // not reuse the connection to where it was. A unix socket path has to
        // stay short (104 bytes on macOS).
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        destination.hash(&mut hasher);
        let short: String = host_id.chars().take(8).collect();
        let name = format!("{short}-{:08x}", hasher.finish() as u32);
        Remote {
            destination,
            control: data_dir.join("ssh").join(name),
            link: AsyncMutex::new(Link::default()),
            turns: Semaphore::new(PER_CONNECTION),
            held: Arc::new(Mutex::new(Vec::new())),
            carrying: AsyncMutex::new(false),
        }
    }

    pub fn destination(&self) -> &str {
        &self.destination
    }

    /// `ssh` with the options every command for this host uses, over the
    /// master connection whose socket is `control`.
    fn ssh(&self, control: &Path) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=4",
            "-o",
            "LogLevel=ERROR",
        ]);
        cmd.arg("-o").arg(format!("ControlPath=\"{}\"", control.display()));
        cmd
    }

    /// Make sure the first master connection is up, starting it when it is
    /// not. Fails with what ssh said when the host cannot be reached.
    pub async fn connect(&self) -> Result<()> {
        if self.destination.is_empty() || self.destination.starts_with('-') {
            bail!("\"{}\" is not something ssh can connect to", self.destination);
        }
        let mut link = self.link.lock().await;
        if link.up.is_some_and(|at| at.elapsed() < TRUSTED_FOR) {
            return Ok(());
        }
        if let Some((_, said)) = link.down.as_ref().filter(|(at, _)| at.elapsed() < DOWN_FOR) {
            bail!("{said}");
        }
        match self.start(&self.control).await {
            Ok(()) => {
                *link = Link { up: Some(Instant::now()), down: None };
                Ok(())
            }
            Err(e) => {
                *link = Link { up: None, down: Some((Instant::now(), e.to_string())) };
                Err(e)
            }
        }
    }

    /// Wait for a turn on the first connection. Whatever runs a command
    /// that comes and goes there keeps the turn until the command is done.
    pub async fn turn(&self) -> Option<SemaphorePermit<'_>> {
        self.turns.acquire().await.ok()
    }

    /// Take a place for a command that stays, such as the attachment to a
    /// harness, on a further connection that has room, starting the
    /// connection when it is not up. The command is made with `held`, and
    /// the lease kept for as long as it runs.
    pub async fn hold(&self) -> Result<Lease> {
        let at = take_place(&mut self.held.lock().unwrap());
        let lease = Lease { held: self.held.clone(), at, control: self.further(at) };
        let mut swept = self.carrying.lock().await;
        // A host known to be down fails here at once, also for those that waited.
        self.connect().await?;
        if !*swept {
            *swept = true;
            self.sweep().await;
        }
        if let Err(e) = self.start(&lease.control).await {
            *self.link.lock().await = Link { up: None, down: Some((Instant::now(), e.to_string())) };
            return Err(e);
        }
        Ok(lease)
    }

    /// The socket of further connection `at`, from 0. It names this process:
    /// what an Oak before this one ran over its connections goes on there
    /// for a moment after that Oak is gone, and sshd counts it, so a new Oak
    /// starts connections of its own.
    fn further(&self, at: usize) -> PathBuf {
        beside(&self.control, &format!("-{}-{}", std::process::id(), at + 1))
    }

    /// End the further connections of Oaks that are gone, and clear away
    /// their sockets and logs. Nothing would use them again; left alone they
    /// end ten minutes after their last command, or stay behind for good
    /// when the machine went down under them.
    async fn sweep(&self) {
        let (Some(dir), Some(name)) = (self.control.parent(), self.control.file_name().and_then(|n| n.to_str())) else { return };
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let prefix = format!("{name}-");
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(rest) = file.to_str().and_then(|f| f.strip_prefix(prefix.as_str())) else { continue };
            let Some(pid) = maker(rest) else { continue };
            if pid == std::process::id() || alive(pid) {
                continue;
            }
            let path = entry.path();
            if !rest.ends_with(".log") {
                let mut exit = self.ssh(&path);
                exit.args(["-O", "exit", "--", &self.destination]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                let _ = tokio::time::timeout(Duration::from_secs(5), exit.status()).await;
            }
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Check the master connection whose socket is `control`, and start one
    /// when there is none.
    async fn start(&self, control: &Path) -> Result<()> {
        let mut check = self.ssh(control);
        check.args(["-O", "check", "--", &self.destination]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if check.status().await.is_ok_and(|s| s.success()) {
            return Ok(());
        }
        let dir = control.parent().ok_or_else(|| anyhow!("no place for the ssh socket"))?;
        std::fs::create_dir_all(dir).context("cannot create the directory for ssh sockets")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        // A socket left by a master that died without cleaning up answers
        // nothing, and a new master would not take its place.
        let _ = std::fs::remove_file(control);
        // ssh -f keeps running in the background. Its stderr goes to a file:
        // a pipe the background process still held would never close.
        let log = beside(control, ".log");
        let file = std::fs::File::create(&log).context("cannot write the ssh log")?;
        let mut start = self.ssh(control);
        start
            .args(["-f", "-N", "-o", "ControlMaster=yes", "-o", &format!("ControlPersist={PERSIST_SECS}"), "--", &self.destination])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(file));
        let status = tokio::time::timeout(Duration::from_secs(40), start.status())
            .await
            .map_err(|_| anyhow!("{} did not answer in time", self.destination))?
            .context("failed to run ssh")?;
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        // Read only here, and each further connection would leave one behind.
        let _ = std::fs::remove_file(&log);
        if !status.success() {
            bail!("cannot reach {}: {}", self.destination, said.trim().lines().last().unwrap_or("ssh failed"));
        }
        Ok(())
    }

    /// Forget that the connection was up, so the next command checks it.
    pub async fn reset(&self) {
        self.link.lock().await.up = None;
    }

    /// A command that runs `script` with `sh` on the host, over the first
    /// connection. The script travels base64-encoded, so it reaches `sh` as
    /// written whatever the login shell there is, and stdin and stdout stay
    /// the connection's.
    pub fn script(&self, script: &str) -> Command {
        self.script_over(&self.control, script)
    }

    /// The same for a command that stays, over the connection its `lease`
    /// has a place on. Without one it goes over the first connection.
    pub fn held(&self, lease: Option<&Lease>, script: &str) -> Command {
        self.script_over(lease.map_or(self.control.as_path(), |l| l.control.as_path()), script)
    }

    fn script_over(&self, control: &Path, script: &str) -> Command {
        let full = format!("PATH=\"{PATH_DIRS}:$PATH\"; export PATH\n{script}");
        let encoded = base64::engine::general_purpose::STANDARD.encode(full);
        let mut cmd = self.ssh(control);
        cmd.args(["-o", "ControlMaster=no", "--", &self.destination]);
        cmd.arg(format!("exec sh -c 'eval \"$(echo {encoded} | base64 -d)\"'"));
        cmd
    }

    /// Run `script` on the host and wait for it.
    pub async fn run(&self, script: &str) -> Result<Output> {
        let _turn = self.turn().await;
        self.connect().await?;
        let mut cmd = self.script(script);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let out = tokio::time::timeout(Duration::from_secs(120), cmd.output())
            .await
            .map_err(|_| anyhow!("{} took too long to answer", self.destination))?
            .context("failed to run ssh")?;
        // ssh's own failure: the connection, not the command.
        if out.status.code() == Some(SSH_FAILED) {
            self.reset().await;
        }
        Ok(out)
    }

    /// The same command, run on the host: its program, arguments, working
    /// directory and the environment it sets or removes. Options of the
    /// local process (stdio, process group) are set on the result.
    pub fn wrap(&self, local: &Command) -> Command {
        let (cd, words) = carried(local);
        self.script(&format!("{cd}exec {words}"))
    }

    /// What is on the host: its home directory, its user and which harnesses it has.
    pub async fn probe(&self) -> Result<Probe> {
        let out = self.run(PROBE).await?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            bail!("cannot look around {}: {}", self.destination, said.trim().lines().last().unwrap_or("ssh failed"));
        }
        Ok(Probe::read(&String::from_utf8_lossy(&out.stdout)))
    }
}

/// The working directory and the command line of a local command, for a shell on a host.
pub(crate) fn carried(local: &Command) -> (String, String) {
    let std = local.as_std();
    let cd = match std.get_current_dir() {
        Some(dir) => format!("cd {} || exit 127\n", path_word(&dir.to_string_lossy())),
        None => String::new(),
    };
    let mut unset = String::new();
    let mut set = String::new();
    for (key, value) in std.get_envs() {
        let key = key.to_string_lossy();
        match value {
            Some(value) => set.push_str(&format!(" {}", quote(&format!("{key}={}", value.to_string_lossy())))),
            None => unset.push_str(&format!(" -u {}", quote(&key))),
        }
    }
    let mut words = format!("env{unset}{set} {}", quote(&std.get_program().to_string_lossy()));
    for arg in std.get_args() {
        words.push(' ');
        words.push_str(&quote(&arg.to_string_lossy()));
    }
    (cd, words)
}

/// Reports, one tab-separated line each, what Oak needs to know of a host.
/// Claude Code config directories are found the way `store::discover_clients`
/// finds them on this machine.
const PROBE: &str = r#"printf 'home\t%s\n' "$HOME"
printf 'uid\t%s\n' "$(id -u)"
for c in git claude codex; do command -v "$c" >/dev/null 2>&1 && printf 'has\t%s\n' "$c"; done
for d in "$HOME"/.claude-* "$HOME"/.claude_*; do
  [ -d "$d" ] || continue
  for f in .claude.json .credentials.json projects settings.json; do
    if [ -e "$d/$f" ]; then printf 'config\t%s\n' "$d"; break; fi
  done
done
"#;

#[derive(Debug, Default, PartialEq)]
pub struct Probe {
    pub home: String,
    pub uid: Option<u32>,
    pub git: bool,
    pub claude: bool,
    pub codex: bool,
    /// Extra Claude Code config directories.
    pub configs: Vec<String>,
}

impl Probe {
    fn read(text: &str) -> Probe {
        let mut probe = Probe::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('\t') else { continue };
            match (key, value) {
                ("home", home) => probe.home = home.to_string(),
                ("uid", uid) => probe.uid = uid.trim().parse().ok(),
                ("has", "git") => probe.git = true,
                ("has", "claude") => probe.claude = true,
                ("has", "codex") => probe.codex = true,
                ("config", dir) => probe.configs.push(dir.to_string()),
                _ => {}
            }
        }
        probe.configs.sort();
        probe
    }
}

/// One folder in a listing.
#[derive(Serialize, Debug, PartialEq)]
pub struct Folder {
    pub name: String,
    pub path: String,
    /// It holds a git repository of its own.
    pub git: bool,
}

/// The folders in a directory, for picking a project.
#[derive(Serialize, Debug)]
pub struct Listing {
    /// The directory, with links resolved.
    pub path: String,
    pub parent: Option<String>,
    /// The home directory of the machine.
    pub home: String,
    pub folders: Vec<Folder>,
}

/// The most folders a listing holds.
const MAX_FOLDERS: usize = 5000;

/// Lists a directory on a host: where it is, the home directory, then one
/// line per folder, marked 1 when it holds a git repository. Hidden folders
/// are listed too; the interface decides whether to show them.
const LIST: &str = r#"[ -d "$1" ] || exit 3
cd "$1" || exit 3
pwd -P
printf '%s
' "$HOME"
for d in * .[!.]* ..?*; do
  [ -d "$d" ] || continue
  if [ -e "$d/.git" ]; then g=1; else g=0; fi
  printf '%s	%s
' "$g" "$d"
done
"#;

fn sort_folders(folders: &mut Vec<Folder>) {
    folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    folders.truncate(MAX_FOLDERS);
}

fn parent_of(path: &str) -> Option<String> {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned())
}

/// Read what `LIST` printed.
fn read_listing(out: &str) -> Option<Listing> {
    let mut lines = out.split('\n');
    let path = lines.next()?.to_string();
    let home = lines.next()?.to_string();
    let base = path.trim_end_matches('/');
    let mut folders: Vec<Folder> = lines
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, name)| !name.is_empty())
        .map(|(git, name)| Folder { name: name.to_string(), path: format!("{base}/{name}"), git: git == "1" })
        .collect();
    sort_folders(&mut folders);
    Some(Listing { parent: parent_of(&path), path, home, folders })
}

/// Where a command runs: this machine or a host.
#[derive(Clone)]
pub enum Machine {
    Local,
    Remote(Arc<Remote>),
}

impl Machine {
    pub fn is_remote(&self) -> bool {
        matches!(self, Machine::Remote(_))
    }

    /// Run a shell script and wait for it.
    pub async fn sh(&self, script: &str) -> Result<Output> {
        match self {
            Machine::Local => {
                let mut cmd = Command::new("sh");
                cmd.arg("-c").arg(script).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
                cmd.output().await.context("failed to run sh")
            }
            Machine::Remote(remote) => remote.run(script).await,
        }
    }

    /// A command running a shell script, its stdio left for the caller to set.
    #[cfg(feature = "desktop")]
    pub async fn command(&self, script: &str) -> Result<Command> {
        match self {
            Machine::Local => {
                let mut cmd = Command::new("sh");
                cmd.arg("-c").arg(script);
                Ok(cmd)
            }
            Machine::Remote(remote) => {
                remote.connect().await?;
                Ok(remote.script(script))
            }
        }
    }

    /// A place for a command that stays on this machine (`Remote::hold`).
    /// This computer has no connections to share out, so none is needed here.
    pub async fn hold(&self) -> Result<Option<Lease>> {
        match self {
            Machine::Local => Ok(None),
            Machine::Remote(remote) => remote.hold().await.map(Some),
        }
    }

    /// Whether `path` is a directory. On a host that could not be asked it
    /// counts as not there; `find_dir` tells the two apart.
    pub async fn is_dir(&self, path: &Path) -> bool {
        self.find_dir(path).await.unwrap_or(false)
    }

    /// Whether `path` is a directory, or None when the machine could not be
    /// asked, which says nothing of the path.
    pub async fn find_dir(&self, path: &Path) -> Option<bool> {
        match self {
            Machine::Local => Some(path.is_dir()),
            Machine::Remote(_) => self.test("-d", path).await,
        }
    }

    /// Fails unless `path` is a directory: `what` it is no longer exists, or
    /// the machine could not be asked, which is not the same thing.
    pub async fn need_dir(&self, path: &Path, what: &str) -> Result<()> {
        match (self.find_dir(path).await, self) {
            (Some(true), _) => Ok(()),
            (None, Machine::Remote(remote)) => {
                // What ssh says of a host that is down is worth more.
                remote.connect().await?;
                bail!("cannot reach {}: the connection dropped", remote.destination())
            }
            _ => bail!("{what} no longer exists: {}", path.display()),
        }
    }

    /// Whether anything is at `path`.
    pub async fn exists(&self, path: &Path) -> bool {
        match self {
            Machine::Local => path.exists(),
            Machine::Remote(_) => self.test("-e", path).await.unwrap_or(false),
        }
    }

    /// The answer of `test` on a host, or None when it could not be asked.
    async fn test(&self, flag: &str, path: &Path) -> Option<bool> {
        let script = format!("test {flag} {}", path_word(&path.to_string_lossy()));
        // A connection that dropped is made anew for the next command: ask once more.
        for _ in 0..2 {
            let out = self.sh(&script).await.ok()?;
            if out.status.code() != Some(SSH_FAILED) {
                return Some(out.status.success());
            }
        }
        None
    }

    /// Create a directory and its parents.
    pub async fn mkdir_p(&self, path: &Path) -> Result<()> {
        match self {
            Machine::Local => tokio::fs::create_dir_all(path).await.map_err(Into::into),
            Machine::Remote(_) => {
                let out = self.sh(&format!("mkdir -p {}", path_word(&path.to_string_lossy()))).await?;
                if !out.status.success() {
                    bail!("cannot create {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim());
                }
                Ok(())
            }
        }
    }

    /// Remove a file, if it is there.
    pub async fn remove_file(&self, path: &Path) {
        match self {
            Machine::Local => {
                let _ = tokio::fs::remove_file(path).await;
            }
            Machine::Remote(_) => {
                let _ = self.sh(&format!("rm -f {}", path_word(&path.to_string_lossy()))).await;
            }
        }
    }

    /// The folders in `path`, the home directory when it is None. A leading
    /// `~` is the home directory of the machine.
    pub async fn list_dir(&self, path: Option<&str>) -> Result<Listing> {
        let path = path.map(str::trim).filter(|p| !p.is_empty()).unwrap_or("~");
        match self {
            Machine::Local => {
                let home = crate::util::home_dir();
                let wanted = match path.strip_prefix('~') {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
                    _ => PathBuf::from(path),
                };
                let dir = std::fs::canonicalize(&wanted).with_context(|| format!("cannot open {path}"))?;
                if !dir.is_dir() {
                    bail!("{path} is not a directory");
                }
                let mut folders = Vec::new();
                for entry in std::fs::read_dir(&dir).with_context(|| format!("cannot read {path}"))?.flatten() {
                    let at = entry.path();
                    if at.is_dir() {
                        let git = at.join(".git").exists();
                        folders.push(Folder { name: entry.file_name().to_string_lossy().into_owned(), path: at.to_string_lossy().into_owned(), git });
                    }
                }
                sort_folders(&mut folders);
                let path = dir.to_string_lossy().into_owned();
                Ok(Listing { parent: parent_of(&path), path, home: home.to_string_lossy().into_owned(), folders })
            }
            Machine::Remote(remote) => {
                // The path goes in as an argument, so nothing in it is read as code.
                let target = match path {
                    "~" => "\"$HOME\"".to_string(),
                    _ => path_word(path),
                };
                let script = format!("unset CDPATH\nset -- {target}\n{LIST}");
                let out = self.sh(&script).await?;
                if !out.status.success() {
                    bail!("there is no directory {path} on {}", remote.destination());
                }
                read_listing(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| anyhow!("{} gave no listing", remote.destination()))
            }
        }
    }

    /// The directory `path` names, with links resolved. A leading `~` on a host is its home.
    pub async fn canonical_dir(&self, path: &str) -> Result<String> {
        match self {
            Machine::Local => {
                let canonical = std::fs::canonicalize(path).with_context(|| format!("cannot open {path}"))?;
                if !canonical.is_dir() {
                    bail!("{path} is not a directory");
                }
                Ok(canonical.to_string_lossy().into_owned())
            }
            Machine::Remote(remote) => {
                if path.trim().is_empty() {
                    bail!("say which directory on {}", remote.destination());
                }
                // A CDPATH there would make cd print where it went as well.
                let out = self.sh(&format!("unset CDPATH; cd {} && pwd -P", path_word(path.trim()))).await?;
                let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !out.status.success() || dir.is_empty() {
                    bail!("there is no directory {} on {}", path.trim(), remote.destination());
                }
                Ok(dir)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_reach_the_shell_as_they_are() {
        assert_eq!(quote("claude"), "claude");
        assert_eq!(quote("/home/me/a-b_c.d"), "/home/me/a-b_c.d");
        assert_eq!(quote(""), "''");
        assert_eq!(quote("two words"), "'two words'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote("--mcp-config={\"a\":1}"), "'--mcp-config={\"a\":1}'");
        assert_eq!(quote("$HOME"), "'$HOME'");
        assert_eq!(path_word("~"), "\"$HOME\"");
        assert_eq!(path_word("~/code/my app"), "\"$HOME\"/'code/my app'");
        assert_eq!(path_word("/srv/~x"), "'/srv/~x'");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_listing_shows_the_folders_and_which_are_repositories() {
        let dir = std::env::temp_dir().join(format!("oak-list-{}", crate::util::new_id()));
        for sub in ["b-repo/.git", "a plain", ".hidden", "it's here", "Zed"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("file.txt"), "not a folder").unwrap();
        let names = |l: &Listing| l.folders.iter().map(|f| (f.name.clone(), f.git)).collect::<Vec<_>>();
        let expected = vec![
            (".hidden".to_string(), false),
            ("a plain".into(), false),
            ("b-repo".into(), true),
            ("it's here".into(), false),
            ("Zed".into(), false),
        ];
        let here = Machine::Local.list_dir(Some(&dir.to_string_lossy())).await.unwrap();
        assert_eq!(names(&here), expected);
        assert_eq!(here.parent.as_deref(), dir.parent().map(|p| p.to_str().unwrap()));
        // What a host's sh prints for the same directory reads the same.
        let out = std::process::Command::new("sh").arg("-c").arg(format!("set -- {}\n{LIST}", path_word(&dir.to_string_lossy()))).output().unwrap();
        let there = read_listing(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(names(&there), expected);
        assert_eq!(there.path, here.path);
        assert_eq!(there.folders[2].path, format!("{}/b-repo", here.path));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_probe_reads_what_the_host_reported() {
        let text = "home\t/home/me\nuid\t1000\nhas\tgit\nhas\tclaude\nconfig\t/home/me/.claude-work\nconfig\t/home/me/.claude-alt\nnoise\n";
        let probe = Probe::read(text);
        assert_eq!(
            probe,
            Probe {
                home: "/home/me".into(),
                uid: Some(1000),
                git: true,
                claude: true,
                codex: false,
                configs: vec!["/home/me/.claude-alt".into(), "/home/me/.claude-work".into()],
            }
        );
    }

    #[test]
    fn commands_that_stay_fill_one_connection_before_the_next() {
        let remote = Remote::new("abcdef1234567890", "me@box", Path::new("/data"));
        let take = || take_place(&mut remote.held.lock().unwrap());
        let places: Vec<usize> = (0..PER_CONNECTION + 2).map(|_| take()).collect();
        assert!(places[..PER_CONNECTION].iter().all(|at| *at == 0));
        assert_eq!(places[PER_CONNECTION..], [1, 1]);
        assert_eq!(*remote.held.lock().unwrap(), [PER_CONNECTION, 2]);
        // A place given back is the next one taken, so connections stay as few as they can.
        let lease = Lease { held: remote.held.clone(), at: 0, control: beside(&remote.control, "-1") };
        drop(lease);
        assert_eq!(*remote.held.lock().unwrap(), [PER_CONNECTION - 1, 2]);
        assert_eq!(take(), 0);
        assert_eq!(take(), 1);
    }

    #[test]
    fn a_command_that_stays_goes_over_the_connection_it_has_a_place_on() {
        let remote = Remote::new("abcdef1234567890", "me@box", Path::new("/data"));
        let socket = |cmd: &Command| {
            let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            args.iter().find_map(|a| a.strip_prefix("ControlPath=").map(|p| p.trim_matches('"').to_string())).unwrap()
        };
        let first = socket(&remote.script("true"));
        assert_eq!(socket(&remote.held(None, "true")), first);
        let lease = Lease { held: remote.held.clone(), at: 1, control: beside(&remote.control, "-2") };
        assert_eq!(socket(&remote.held(Some(&lease), "true")), format!("{first}-2"));
        // A further connection is this process's own: one left by an Oak before it is not used again.
        let own = remote.further(1);
        let name = own.file_name().unwrap().to_str().unwrap();
        let rest = name.strip_prefix(first.rsplit('/').next().unwrap()).unwrap().strip_prefix('-').unwrap();
        assert_eq!(rest, format!("{}-2", std::process::id()));
        assert_eq!(maker(rest), Some(std::process::id()));
        assert_eq!(maker(&format!("{rest}.log")), Some(std::process::id()));
        // Names from before the process was in them have no maker that could still run.
        assert_eq!(maker("2"), Some(0));
        assert_eq!(maker("2.log"), Some(0));
        #[cfg(unix)]
        assert!(!alive(0) && alive(std::process::id()));
        // Anything else beside the socket is not a connection's.
        assert_eq!(maker("x-1"), None);
        assert_eq!(maker("12-x"), None);
        assert_eq!(maker("12-1-1"), None);
        // A dot in a host's name is part of the name, not an extension to replace.
        assert_eq!(beside(Path::new("/data/ssh/my.box-0a1b2c3d"), ".log"), Path::new("/data/ssh/my.box-0a1b2c3d.log"));
        assert_eq!(beside(Path::new("/data/ssh/my.box-0a1b2c3d"), "-1"), Path::new("/data/ssh/my.box-0a1b2c3d-1"));
    }

    /// Decode the script a command for a host carries.
    fn decoded(cmd: &Command) -> String {
        let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let last = args.last().unwrap();
        let encoded = last.split("echo ").nth(1).unwrap().split(' ').next().unwrap();
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(encoded).unwrap()).unwrap()
    }

    #[test]
    fn a_local_command_is_carried_over_whole() {
        let remote = Remote::new("abcdef1234567890", "me@box", Path::new("/data"));
        let mut local = Command::new("claude");
        local.current_dir("/home/me/my project").args(["-p", "--append-system-prompt", "it's the brain"]);
        local.env("CLAUDE_CONFIG_DIR", "/home/me/.claude-work").env_remove("CLAUDECODE");
        let cmd = remote.wrap(&local);
        let args: Vec<String> = cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.iter().any(|a| a.starts_with("ControlPath=\"/data/ssh/abcdef12-") && a.len() == "ControlPath=\"/data/ssh/abcdef12-01234567\"".len()));
        // Another address for the same host is another connection.
        let moved = Remote::new("abcdef1234567890", "me@elsewhere", Path::new("/data"));
        assert_ne!(moved.control, remote.control);
        let at = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[at + 1], "me@box");
        // The login shell only ever sees base64 inside single quotes.
        assert!(args[at + 2].starts_with("exec sh -c 'eval \"$(echo ") && args[at + 2].ends_with(" | base64 -d)\"'"));
        let script = decoded(&cmd);
        assert!(script.starts_with("PATH=\"$HOME/.local/bin:"));
        assert!(script.contains("cd '/home/me/my project' || exit 127\n"));
        let line = "env -u CLAUDECODE 'CLAUDE_CONFIG_DIR=/home/me/.claude-work' claude -p --append-system-prompt 'it'\\''s the brain'";
        assert!(script.ends_with(&format!("exec {line}")));
        // A harness under a keeper there carries the same command line.
        let run = crate::keeper::Run::new(Machine::Remote(Arc::new(remote)), Path::new("/data/runs/s 1"));
        let kept = decoded(&run.launch(&local, None));
        assert!(kept.contains(&format!("cd '/home/me/my project' || exit 127\nset -- {line}\nd='/data/runs/s 1'\n")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_harness_kept_on_a_host_runs_as_written() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        // What the host's sh does with the keeper's scripts, run here.
        let remote = Arc::new(Remote::new("h", "me@box", Path::new("/data")));
        let tmp = std::env::temp_dir().join(format!("oak-kept-{}", crate::util::new_id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let run = crate::keeper::Run::new(Machine::Remote(remote), &tmp.join("it's a run"));
        let mut local = Command::new("sh");
        local.current_dir(&tmp).args(["-c", "read l; echo \"got $l in $(basename \"$PWD\")\"; exit 3"]);
        let mut sh = Command::new("sh");
        sh.arg("-c").arg(decoded(&run.launch(&local, None))).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = sh.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"x\n").await.unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut heard = Vec::new();
        while heard.len() < 4 {
            let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line()).await.unwrap().unwrap();
            heard.push(line.unwrap_or_default());
        }
        let place = tmp.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            heard,
            [
                r#"{"oak_keeper":"attached","running":true}"#.to_string(),
                format!("got x in {place}"),
                String::new(),
                r#"{"oak_keeper":"exited","code":3}"#.to_string(),
            ]
        );
        drop(stdin);
        let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_carried_script_runs_as_written() {
        // What the host's sh does with it, run here.
        let remote = Remote::new("h", "me@box", Path::new("/data"));
        let mut local = Command::new("printf");
        local.current_dir("/").args(["%s|%s|%s", "it's", "$HOME", "a b"]).env("X", "1");
        let script = decoded(&remote.wrap(&local));
        let out = Machine::Local.sh(&script).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "it's|$HOME|a b");
    }
}
