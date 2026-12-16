//! Moving Oak's daemon from one machine to another.
//!
//! What moves is the part of the daemon's data directory that is not about
//! one machine: the state (projects, sessions, hosts, clients), the session
//! logs, artifacts and brains (`PARTS`). Worktrees and snapshot indexes stay
//! where their projects are, which the daemon reaches wherever it runs.
//!
//! The state is rewritten for where it now is (`Data::relocate`): to the
//! daemon, the machine it runs on is this machine and every other one is a
//! host, so the machine it moves to stops being a host and the one it
//! leaves becomes one. The copy lands beside the target's data in
//! `.incoming` and takes its place in one step at the end, its state last,
//! so a copy cut short never looks like a daemon's state. What the move
//! leaves behind is set aside as `state.moved.json`: no daemon starts there
//! again, and the next move back replaces it.
//!
//! A machine can hold more than one daemon. The first keeps its data in
//! Oak's data directory there, each other one in a directory of its own
//! under `daemons` in it (`daemon_dir`), and their names tell them apart
//! (`daemons`). A computer that joins a daemon instead of moving its own
//! copies the same parts into a directory of that daemon's (`stage`), which
//! the daemon then takes in (`joining.rs`).

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

use crate::joining::STAGING;
use crate::remote::{path_word, quote, Machine};
use crate::store::{daemon_name, Data, Here, Host, MOVED_STATE, NAME_FILE};
use crate::util::slugify;

/// What moves with the daemon besides `state.json`, as named in its data directory.
pub const PARTS: [&str; 5] = ["sessions", "artifacts", "brain", "client-info.json", "client-usage.json"];

/// Where `hub::brain_key` keeps which project owns a directory's brain.
const BRAIN_PATHS: &str = "brain/paths.json";

/// A machine, and Oak's data directory there.
pub struct Place {
    pub machine: Machine,
    pub dir: PathBuf,
}

impl Place {
    fn word(&self, rest: &str) -> String {
        let path = if rest.is_empty() { self.dir.clone() } else { self.dir.join(rest) };
        path_word(&path.to_string_lossy())
    }

    /// Run a script there and fail with what it said when it fails.
    async fn run(&self, script: &str) -> Result<Vec<u8>> {
        let out = self.machine.sh(script).await?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            bail!("{}", said.trim().lines().last().unwrap_or("a command failed"));
        }
        Ok(out.stdout)
    }

    /// Whether a daemon's state is there.
    pub async fn has_state(&self) -> bool {
        self.machine.exists(&self.dir.join("state.json")).await
    }
}

impl Data {
    /// The state as the daemon keeps it once it runs on the host `to`: that
    /// host becomes this machine, and the machine the daemon leaves becomes
    /// the host `left`. Sessions keep their directories, which are on their
    /// projects' machines wherever the daemon runs.
    pub fn relocate(&mut self, to: &str, mut left: Host) -> Result<()> {
        let at = self.hosts.iter().position(|h| h.id == to).ok_or_else(|| anyhow!("{to} is not one of the hosts"))?;
        if left.id.is_empty() || left.id == to || self.hosts.iter().any(|h| h.id == left.id) {
            bail!("the machine the daemon leaves cannot go by \"{}\": a host has that name", left.id);
        }
        let target = self.hosts.remove(at);
        for project in &mut self.projects {
            project.host_id = match project.host_id.take() {
                None => Some(left.id.clone()),
                Some(host) if host == to => None,
                other => other,
            };
        }
        // Each machine keeps its default client: the one left keeps it as a host.
        let left_default = self
            .default_client_id
            .take()
            .and_then(|id| self.clients.iter().find(|c| c.id == id))
            .filter(|c| c.host_id.is_none())
            .map(|c| (c.id.clone(), c.kind.clone()));
        // A host's clients are named for it ("Claude on server"), as `clients_from` names them.
        let (on_left, on_target) = (format!(" on {}", left.name), format!(" on {}", target.name));
        for client in &mut self.clients {
            client.host_id = match client.host_id.take() {
                None => {
                    client.name.push_str(&on_left);
                    Some(left.id.clone())
                }
                Some(host) if host == to => {
                    if let Some(base) = client.name.strip_suffix(&on_target).map(str::to_string) {
                        client.name = base;
                    }
                    None
                }
                other => other,
            };
        }
        // The machine moved to keeps the default picked there, else takes one of
        // the same kind as the machine left had.
        let local = |id: &str| self.clients.iter().any(|c| c.id == id && c.host_id.is_none());
        self.default_client_id = match target.default_client_id.as_deref().filter(|id| local(id)) {
            Some(id) => Some(id.to_string()),
            None => left_default
                .as_ref()
                .and_then(|(_, kind)| self.clients.iter().find(|c| c.host_id.is_none() && &c.kind == kind))
                .map(|c| c.id.clone()),
        };
        left.default_client_id = left_default.map(|(id, _)| id);
        self.hosts.push(left);
        self.here = Some(Here { id: target.id, name: target.name, destination: target.destination });
        Ok(())
    }
}

/// A key of `brain/paths.json` once the daemon runs on `to`, having left the
/// machine now called `left`. See `hub::brain_key`: a directory on the
/// daemon's machine is its path, one on a host `<host>:<path>`.
pub fn relocate_brain_key(key: &str, to: &str, left: &str) -> String {
    if key.starts_with('/') {
        return format!("{left}:{key}");
    }
    match key.split_once(':') {
        Some((host, path)) if host == to => path.to_string(),
        _ => key.to_string(),
    }
}

/// The id the machine the daemon leaves goes by among the hosts: from its
/// name, unless that is taken or would read as this machine.
pub fn left_id(name: &str, data: &Data) -> String {
    let base = slugify(name);
    let taken = |id: &str| {
        id == "local" || data.hosts.iter().any(|h| h.id == id) || data.projects.iter().any(|p| p.id == format!("home-{id}"))
    };
    if base.is_empty() || taken(&base) {
        format!("host-{}", &crate::util::new_id()[..6])
    } else {
        base
    }
}

/// The state and brain paths of `from`, rewritten for the daemon on `to`,
/// which goes by `name` from then on if one is given.
pub fn rewrite(state: &[u8], brain_paths: Option<&[u8]>, to: &str, left: Host, name: Option<&str>) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    let mut data: Data = serde_json::from_slice(state).context("the daemon's state cannot be read")?;
    let left_id = left.id.clone();
    data.relocate(to, left)?;
    if let Some(name) = name.and_then(daemon_name) {
        data.name = Some(name);
    }
    let state = serde_json::to_vec_pretty(&data)?;
    let paths = match brain_paths.and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(b).ok()) {
        Some(paths) => {
            let moved: BTreeMap<String, String> =
                paths.into_iter().map(|(key, project)| (relocate_brain_key(&key, to, &left_id), project)).collect();
            Some(serde_json::to_vec_pretty(&moved)?)
        }
        None => None,
    };
    Ok((state, paths))
}

/// The state file and the brain paths of the daemon at `from`.
pub async fn read_state(from: &Place) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    let state = from.run(&format!("cat {}", from.word("state.json"))).await.context("cannot read the daemon's state")?;
    let paths = from.machine.sh(&format!("cat {} 2>/dev/null", from.word(BRAIN_PATHS))).await?;
    let paths = (paths.status.success() && !paths.stdout.is_empty()).then_some(paths.stdout);
    Ok((state, paths))
}

/// Write `bytes` to a file at `place`.
async fn put(place: &Place, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut cmd = place.machine.command(&format!("cat > {}", path_word(&path.to_string_lossy()))).await?;
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn().context("cannot start writing")?;
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("nothing to write to"))?;
    let wrote = stdin.write_all(bytes).await;
    drop(stdin);
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        bail!("cannot write {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    wrote.with_context(|| format!("cannot write {}", path.display()))
}

/// Run `read` at one place with its output going into `write` at another.
async fn pipe(from: &Place, read: &str, to: &Place, write: &str) -> Result<()> {
    let mut source = from.machine.command(read).await?;
    source.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut sink = to.machine.command(write).await?;
    sink.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut source = source.spawn().context("cannot start reading")?;
    let mut sink = sink.spawn().context("cannot start writing")?;
    let mut output = source.stdout.take().ok_or_else(|| anyhow!("nothing to read"))?;
    let mut input = sink.stdin.take().ok_or_else(|| anyhow!("nothing to write to"))?;
    // Read while copying: a tar with much to say would otherwise fill its
    // stderr pipe and stop, and the copy with it.
    let errors = |stderr: Option<tokio::process::ChildStderr>| async move {
        let mut text = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut text).await;
        }
        String::from_utf8_lossy(&text).trim().lines().last().unwrap_or("").to_string()
    };
    let copy = async {
        let copied = tokio::io::copy(&mut output, &mut input).await;
        drop(input);
        copied
    };
    let (copied, read_said, write_said) = tokio::join!(copy, errors(source.stderr.take()), errors(sink.stderr.take()));
    let (read, written) = tokio::join!(source.wait(), sink.wait());
    if !written?.success() {
        bail!("writing the copy failed: {write_said}");
    }
    if !read?.success() {
        bail!("reading the copy failed: {read_said}");
    }
    copied.context("the copy was cut short")?;
    Ok(())
}

/// Copy the daemon's parts from `from` into the directory `into` at `to`,
/// emptied first, with `state` and the brain paths as they were rewritten.
async fn ship(from: &Place, to: &Place, into: &Path, state: &[u8], brain_paths: Option<&[u8]>) -> Result<()> {
    let word = path_word(&into.to_string_lossy());
    to.run(&format!("rm -rf {word} && mkdir -p {word}")).await?;
    let parts: Vec<String> = PARTS.iter().map(|p| quote(p)).collect();
    // COPYFILE_DISABLE keeps macOS's tar from adding `._` files of metadata.
    let pack = format!(
        "cd {} || exit 3\nset --\nfor p in {}; do [ -e \"$p\" ] && set -- \"$@\" \"$p\"; done\nexport COPYFILE_DISABLE=1\nexec tar -czf - \"$@\"",
        from.word(""),
        parts.join(" ")
    );
    let unpack = format!("exec tar -xzf - -C {word}");
    pipe(from, &pack, to, &unpack).await?;
    put(to, &into.join("state.json"), state).await?;
    if let Some(paths) = brain_paths {
        to.run(&format!("mkdir -p {}", path_word(&into.join("brain").to_string_lossy()))).await?;
        put(to, &into.join(BRAIN_PATHS), paths).await?;
    }
    Ok(())
}

/// Copy the daemon's parts from `from` to `to`, with the rewritten `state`
/// and brain paths, and put them in place there. Fails, leaving what is at
/// `to` as it was, when a daemon's state is there already.
pub async fn transfer(from: &Place, to: &Place, state: &[u8], brain_paths: Option<&[u8]>) -> Result<()> {
    to.run(&format!("mkdir -p {}", to.word(""))).await?;
    ship(from, to, &to.dir.join(".incoming"), state, brain_paths).await?;
    settle(to).await
}

/// Copy the parts of the daemon at `from` into a directory of the daemon at
/// `to` named by `token`, for that daemon to take in (`Hub::absorb`). The
/// state and brain paths are the ones rewritten for that daemon's machine.
pub async fn stage(from: &Place, to: &Place, token: &str, state: &[u8], brain_paths: Option<&[u8]>) -> Result<()> {
    ship(from, to, &to.dir.join(STAGING).join(token), state, brain_paths).await
}

/// Take away what `stage` copied to `to` under `token`.
pub async fn unstage(to: &Place, token: &str) {
    let dir = to.dir.join(STAGING).join(token);
    let _ = to.machine.sh(&format!("rm -rf {}", path_word(&dir.to_string_lossy()))).await;
}

/// A daemon found on a machine.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Found {
    /// Its data directory there.
    pub dir: String,
    /// What the user called it, if they did.
    pub name: Option<String>,
}

/// Where a daemon that is not the first on its machine keeps its data: under
/// `daemons` in Oak's data directory there, by its name. None for a name
/// that leaves nothing to call a directory by.
pub fn daemon_dir(base: &Path, name: &str) -> Option<PathBuf> {
    let slug = slugify(name);
    (!slug.is_empty()).then(|| base.join("daemons").join(slug))
}

/// The daemons living on a machine whose Oak data directory is `base`: the
/// one in it, then the ones under `daemons`. A daemon lives where its state is.
pub async fn daemons(machine: &Machine, base: &Path) -> Result<Vec<Found>> {
    let script = format!(
        r#"b={base}
for d in "$b" "$b"/daemons/*; do
  [ -f "$d/state.json" ] || continue
  printf 'daemon\t%s\t%s\n' "$d" "$(head -n 1 "$d/{name}" 2>/dev/null)"
done
exit 0
"#,
        base = path_word(&base.to_string_lossy()),
        name = NAME_FILE
    );
    let out = machine.sh(&script).await?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        bail!("{}", said.trim().lines().last().unwrap_or("cannot look for daemons there"));
    }
    Ok(read_found(&String::from_utf8_lossy(&out.stdout)))
}

/// What the script of `daemons` printed, one daemon a line.
fn read_found(text: &str) -> Vec<Found> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            if fields.next() != Some("daemon") {
                return None;
            }
            let dir = fields.next().filter(|dir| !dir.is_empty())?.to_string();
            Some(Found { dir, name: fields.next().and_then(daemon_name) })
        })
        .collect()
}

/// Put the copy in `.incoming` in place, the state last. What is there
/// besides a daemon's state was left by an earlier move away, and goes.
async fn settle(to: &Place) -> Result<()> {
    let parts: Vec<String> = PARTS.iter().map(|p| quote(p)).collect();
    let script = format!(
        r#"cd {dir} || exit 3
if [ -e state.json ]; then echo "Oak already keeps a daemon's state in {shown}" >&2; exit 4; fi
[ -e .incoming/state.json ] || {{ echo "the copy is incomplete" >&2; exit 5; }}
for p in {parts}; do
  rm -rf "./$p"
  if [ -e ".incoming/$p" ]; then mv ".incoming/$p" "./$p" || exit 6; fi
done
mv .incoming/state.json state.json || exit 6
rm -rf .incoming
"#,
        dir = to.word(""),
        shown = to.dir.display(),
        parts = parts.join(" ")
    );
    to.run(&script).await.map(|_| ())
}

/// Take away what a move that failed copied to `to`.
pub async fn abandon(to: &Place) {
    let _ = to.machine.sh(&format!("rm -rf {}", to.word(".incoming"))).await;
}

/// Set the state at `place` aside as moved, and stop the daemon running on
/// it, if its pid file names a process that is one.
pub async fn retire(place: &Place) -> Result<()> {
    let script = format!(
        r#"cd {dir} || exit 3
if [ -e state.json ]; then mv state.json {moved} || exit 4; fi
p=$(cat daemon.pid 2>/dev/null)
case "$(tr '\0' ' ' < /proc/"$p"/cmdline 2>/dev/null)" in
  *" daemon "*) kill "$p" 2>/dev/null ;;
esac
exit 0
"#,
        dir = place.word(""),
        moved = MOVED_STATE
    );
    place.run(&script).await.map(|_| ())
}

/// Stop the daemon running on the data directory at `place`, if its pid
/// file names a process that is one, and wait for it to go (10 s at most).
pub async fn stop(place: &Place) -> Result<()> {
    let script = format!(
        r#"cd {dir} || exit 3
p=$(cat daemon.pid 2>/dev/null)
case "$(tr '\0' ' ' < /proc/"$p"/cmdline 2>/dev/null)" in
  *" daemon "*) kill "$p" 2>/dev/null ;;
  *) exit 0 ;;
esac
i=0
while kill -0 "$p" 2>/dev/null && [ "$i" -lt 50 ]; do sleep 0.2; i=$((i + 1)); done
exit 0
"#,
        dir = place.word("")
    );
    place.run(&script).await.map(|_| ())
}

/// The operating system and processor of a machine, as `uname -sm` names them.
pub async fn platform(machine: &Machine) -> Result<(String, String)> {
    let out = machine.sh("uname -sm").await?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (os, arch) = text.split_once(' ').ok_or_else(|| anyhow!("cannot tell what system it runs"))?;
    Ok((os.to_string(), arch.to_string()))
}

/// The processor a Linux binary is built for, as `uname -m` names it. None
/// for anything else.
pub fn elf_arch(head: &[u8]) -> Option<&'static str> {
    if head.len() < 20 || &head[..4] != b"\x7fELF" {
        return None;
    }
    let machine = u16::from_le_bytes([head[18], head[19]]);
    match machine {
        0x3e => Some("x86_64"),
        0xb7 => Some("aarch64"),
        _ => None,
    }
}

/// Install the daemon's binary in the data directory at `place`, replacing
/// one already there in a single step. Returns where it is.
pub async fn install(place: &Place, binary: &[u8]) -> Result<String> {
    let bin = place.dir.join("bin");
    place.machine.mkdir_p(&bin).await?;
    let new = bin.join(".oak.new");
    put(place, &new, binary).await?;
    let target = bin.join("oak");
    let (new, target) = (path_word(&new.to_string_lossy()), path_word(&target.to_string_lossy()));
    place.run(&format!("chmod 755 {new} && mv -f {new} {target}")).await.context("cannot install the daemon")?;
    Ok(bin.join("oak").to_string_lossy().into_owned())
}

/// Which of `destinations` ssh reaches from `machine`, each with what ssh
/// said when it did not.
pub async fn reach_from(machine: &Machine, destinations: &[String]) -> Vec<(String, Option<String>)> {
    if destinations.is_empty() {
        return Vec::new();
    }
    let words: Vec<String> = destinations.iter().map(|d| quote(d)).collect();
    let script = format!(
        r#"set -- {}
for d in "$@"; do
  if out=$(ssh -T -o BatchMode=yes -o ConnectTimeout=8 -o StrictHostKeyChecking=accept-new -- "$d" true 2>&1 </dev/null); then
    printf 'ok\t%s\n' "$d"
  else
    printf 'no\t%s\t%s\n' "$d" "$(printf '%s' "$out" | tr '\t\n' '  ' | tail -c 200)"
  fi
done
"#,
        words.join(" ")
    );
    let out = machine.sh(&script).await;
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    destinations
        .iter()
        .map(|d| {
            let line = text.lines().find(|l| l.split('\t').nth(1) == Some(d.as_str()));
            let said = match line.map(|l| l.split('\t').collect::<Vec<_>>()) {
                Some(fields) if fields[0] == "ok" => None,
                Some(fields) => Some(fields.get(2).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "ssh failed".into())),
                None => Some("could not try".into()),
            };
            (d.clone(), said)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn data() -> Data {
        serde_json::from_value(json!({
            "clients": [
                { "id": "claude", "name": "Claude", "kind": "claude", "command": "claude" },
                { "id": "server-claude", "name": "Claude on server", "kind": "claude", "command": "claude", "host_id": "server" },
                { "id": "pi-codex", "name": "Codex on pi", "kind": "codex", "command": "codex", "host_id": "pi" }
            ],
            "default_client_id": "claude",
            "hosts": [
                { "id": "server", "name": "server", "destination": "server", "home": "/home/jb", "uid": 1000, "created_at": 1 },
                { "id": "pi", "name": "pi", "destination": "pi@pi", "home": "/home/pi", "created_at": 2 }
            ],
            "projects": [
                { "id": "home", "name": "Home", "path": "/home/me", "home": true, "created_at": 1 },
                { "id": "home-server", "name": "Home", "path": "/home/jb", "home": true, "host_id": "server", "created_at": 2 },
                { "id": "oak", "name": "oak", "path": "/home/me/oak", "created_at": 3 },
                { "id": "app", "name": "app", "path": "/home/jb/app", "host_id": "server", "created_at": 4 },
                { "id": "pix", "name": "pix", "path": "/home/pi/pix", "host_id": "pi", "created_at": 5 }
            ],
            "sessions": [
                { "id": "s1", "project_id": "oak", "client_id": "claude", "title": "t", "cwd": "/home/me/.local/share/oak/worktrees/oak/x", "created_at": 1, "updated_at": 1 }
            ]
        }))
        .unwrap()
    }

    fn me() -> Host {
        Host { id: "desk".into(), name: "desk".into(), destination: "me@desk".into(), home: "/home/me".into(), uid: Some(1001), created_at: 9, default_client_id: None }
    }

    fn host_of<'a>(data: &'a Data, project: &str) -> Option<&'a str> {
        data.projects.iter().find(|p| p.id == project).unwrap().host_id.as_deref()
    }

    #[test]
    fn the_new_machine_is_here_and_the_old_one_a_host() {
        let mut moved = data();
        moved.relocate("server", me()).unwrap();
        assert_eq!(moved.here, Some(Here { id: "server".into(), name: "server".into(), destination: "server".into() }));
        assert_eq!(moved.hosts.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["pi", "desk"]);
        assert_eq!(host_of(&moved, "home"), Some("desk"));
        assert_eq!(host_of(&moved, "oak"), Some("desk"));
        assert_eq!(host_of(&moved, "home-server"), None);
        assert_eq!(host_of(&moved, "app"), None);
        assert_eq!(host_of(&moved, "pix"), Some("pi"));
        let client = |id: &str| moved.clients.iter().find(|c| c.id == id).map(|c| (c.name.as_str(), c.host_id.as_deref())).unwrap();
        assert_eq!(client("claude"), ("Claude on desk", Some("desk")));
        assert_eq!(client("server-claude"), ("Claude", None));
        assert_eq!(client("pi-codex"), ("Codex on pi", Some("pi")));
        assert_eq!(moved.default_client_id.as_deref(), Some("server-claude"));
        let default_on = |data: &Data, host: &str| data.hosts.iter().find(|h| h.id == host).unwrap().default_client_id.clone();
        assert_eq!(default_on(&moved, "desk").as_deref(), Some("claude"));
        // Sessions keep their directories, which are on their machines.
        assert_eq!(moved.sessions[0].cwd, "/home/me/.local/share/oak/worktrees/oak/x");

        // And back: the machine left is here again, as it was.
        let server = Host { id: "server".into(), name: "server".into(), destination: "server".into(), home: "/home/jb".into(), uid: Some(1000), created_at: 1, default_client_id: None };
        moved.relocate("desk", server).unwrap();
        assert_eq!(moved.here.as_ref().map(|h| h.id.as_str()), Some("desk"));
        for (project, host) in [("home", None), ("oak", None), ("home-server", Some("server")), ("app", Some("server")), ("pix", Some("pi"))] {
            assert_eq!(host_of(&moved, project), host, "{project}");
        }
        let names: Vec<(&str, Option<&str>)> = moved.clients.iter().map(|c| (c.name.as_str(), c.host_id.as_deref())).collect();
        assert_eq!(names, [("Claude", None), ("Claude on server", Some("server")), ("Codex on pi", Some("pi"))]);
        assert_eq!(moved.default_client_id.as_deref(), Some("claude"));
        assert_eq!(default_on(&moved, "server").as_deref(), Some("server-claude"));
    }

    #[test]
    fn the_machine_moved_to_keeps_the_default_picked_there() {
        let mut data = data();
        data.clients.push(serde_json::from_value(json!({ "id": "server-work", "name": "Claude · work on server", "kind": "claude", "command": "claude", "host_id": "server" })).unwrap());
        data.hosts[0].default_client_id = Some("server-work".into());
        data.relocate("server", me()).unwrap();
        assert_eq!(data.default_client_id.as_deref(), Some("server-work"));
    }

    #[test]
    fn a_move_needs_a_host_and_a_free_name() {
        assert!(data().relocate("nowhere", me()).is_err());
        assert!(data().relocate("server", Host { id: "pi".into(), ..me() }).is_err());
        assert!(data().relocate("server", Host { id: String::new(), ..me() }).is_err());
        assert_eq!(left_id("My Desk", &data()), "my-desk");
        for taken in ["pi", "local", ""] {
            assert!(left_id(taken, &data()).starts_with("host-"), "{taken}");
        }
    }

    #[test]
    fn brain_keys_follow_their_machine() {
        assert_eq!(relocate_brain_key("/home/me/oak", "server", "desk"), "desk:/home/me/oak");
        assert_eq!(relocate_brain_key("server:/home/jb/app", "server", "desk"), "/home/jb/app");
        assert_eq!(relocate_brain_key("pi:/home/pi/pix", "server", "desk"), "pi:/home/pi/pix");
    }

    #[test]
    fn linux_binaries_say_their_processor() {
        let mut head = vec![0u8; 64];
        head[..4].copy_from_slice(b"\x7fELF");
        head[18] = 0x3e;
        assert_eq!(elf_arch(&head), Some("x86_64"));
        head[18] = 0xb7;
        assert_eq!(elf_arch(&head), Some("aarch64"));
        assert_eq!(elf_arch(b"\xcf\xfa\xed\xfe not elf at all, a mach-o"), None);
        assert_eq!(elf_arch(b"\x7fELF"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_state_moves_and_what_was_left_before_goes() {
        let root = std::env::temp_dir().join(format!("oak-move-{}", crate::util::new_id()));
        let (from_dir, to_dir) = (root.join("from"), root.join("to dir"));
        std::fs::create_dir_all(from_dir.join("sessions")).unwrap();
        std::fs::create_dir_all(from_dir.join("artifacts/s1")).unwrap();
        std::fs::create_dir_all(from_dir.join("brain")).unwrap();
        std::fs::create_dir_all(from_dir.join("worktrees/oak")).unwrap();
        std::fs::write(from_dir.join("state.json"), serde_json::to_vec(&data()).unwrap()).unwrap();
        std::fs::write(from_dir.join("sessions/s1.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(from_dir.join("artifacts/s1/plan.md"), "# plan").unwrap();
        std::fs::write(from_dir.join("brain/oak.jsonl"), "{}\n").unwrap();
        std::fs::write(from_dir.join("brain/paths.json"), "{\"/home/me/oak\": \"oak\"}").unwrap();
        std::fs::write(from_dir.join("client-info.json"), "{}").unwrap();
        // What an earlier move away left at the target.
        std::fs::create_dir_all(to_dir.join("sessions")).unwrap();
        std::fs::write(to_dir.join("sessions/old.jsonl"), "stale").unwrap();
        std::fs::write(to_dir.join(MOVED_STATE), "{}").unwrap();
        std::fs::create_dir_all(to_dir.join("worktrees/app")).unwrap();

        let from = Place { machine: Machine::Local, dir: from_dir.clone() };
        let to = Place { machine: Machine::Local, dir: to_dir.clone() };
        assert!(from.has_state().await && !to.has_state().await);
        let (state, paths) = read_state(&from).await.unwrap();
        let (state, paths) = rewrite(&state, paths.as_deref(), "server", me(), Some(" home ")).unwrap();
        transfer(&from, &to, &state, paths.as_deref()).await.unwrap();

        let moved: Data = serde_json::from_slice(&std::fs::read(to_dir.join("state.json")).unwrap()).unwrap();
        assert_eq!(moved.name.as_deref(), Some("home"));
        assert_eq!(moved.here.map(|h| h.id), Some("server".into()));
        assert_eq!(std::fs::read_to_string(to_dir.join("sessions/s1.jsonl")).unwrap(), "{\"seq\":1}\n");
        assert!(!to_dir.join("sessions/old.jsonl").exists());
        assert_eq!(std::fs::read_to_string(to_dir.join("artifacts/s1/plan.md")).unwrap(), "# plan");
        let paths: BTreeMap<String, String> = serde_json::from_slice(&std::fs::read(to_dir.join("brain/paths.json")).unwrap()).unwrap();
        assert_eq!(paths.get("desk:/home/me/oak").map(String::as_str), Some("oak"));
        assert!(to_dir.join("brain/oak.jsonl").exists() && to_dir.join("client-info.json").exists());
        // Worktrees belong to their machine: none came, none went.
        assert!(!to_dir.join("worktrees/oak").exists() && to_dir.join("worktrees/app").exists());
        assert!(!to_dir.join(".incoming").exists());

        // A daemon's state already there is never replaced.
        let err = transfer(&from, &to, &state, None).await.unwrap_err().to_string();
        assert!(err.contains("already keeps"), "{err}");
        assert!(to_dir.join("sessions/s1.jsonl").exists());
        abandon(&to).await;

        retire(&from).await.unwrap();
        assert!(crate::store::moved_away(&from_dir));
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_joining_computer_stages_its_parts_beside_the_daemons_found() {
        let root = std::env::temp_dir().join(format!("oak-stage-{}", crate::util::new_id()));
        let (from_dir, base) = (root.join("from"), root.join("host data"));
        std::fs::create_dir_all(from_dir.join("sessions")).unwrap();
        std::fs::write(from_dir.join("state.json"), serde_json::to_vec(&data()).unwrap()).unwrap();
        std::fs::write(from_dir.join("sessions/s1.jsonl"), "{\"seq\":1}\n").unwrap();
        // The host holds a first daemon with no name, a second with one, and what an ssh session left there.
        let second = daemon_dir(&base, "Work stuff").unwrap();
        assert_eq!(second, base.join("daemons/work-stuff"));
        assert_eq!(daemon_dir(&base, " ?! "), None);
        std::fs::create_dir_all(base.join("worktrees")).unwrap();
        std::fs::create_dir_all(base.join("daemons/empty")).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let here = Place { machine: Machine::Local, dir: base.clone() };
        assert!(daemons(&here.machine, &base).await.unwrap().is_empty());
        std::fs::write(base.join("state.json"), "{}").unwrap();
        std::fs::write(second.join("state.json"), "{}").unwrap();
        std::fs::write(second.join(NAME_FILE), "Work stuff\n").unwrap();
        let found = daemons(&here.machine, &base).await.unwrap();
        assert_eq!(
            found,
            [
                Found { dir: base.to_string_lossy().into_owned(), name: None },
                Found { dir: second.to_string_lossy().into_owned(), name: Some("Work stuff".into()) },
            ]
        );

        let from = Place { machine: Machine::Local, dir: from_dir.clone() };
        let to = Place { machine: Machine::Local, dir: second.clone() };
        let (state, paths) = read_state(&from).await.unwrap();
        let (state, paths) = rewrite(&state, paths.as_deref(), "server", me(), None).unwrap();
        stage(&from, &to, "t0k3n", &state, paths.as_deref()).await.unwrap();
        let staged = second.join(STAGING).join("t0k3n");
        let theirs: Data = serde_json::from_slice(&std::fs::read(staged.join("state.json")).unwrap()).unwrap();
        assert_eq!((theirs.here.map(|h| h.id), theirs.name), (Some("server".into()), None));
        assert_eq!(std::fs::read_to_string(staged.join("sessions/s1.jsonl")).unwrap(), "{\"seq\":1}\n");
        // The daemon's own state is as it was.
        assert_eq!(std::fs::read_to_string(second.join("state.json")).unwrap(), "{}");
        unstage(&to, "t0k3n").await;
        assert!(!staged.exists() && second.join("state.json").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn what_the_listing_of_daemons_says_is_read() {
        let found = read_found("daemon\t/home/jb/.local/share/oak\t\nnoise\ndaemon\t/home/jb/.local/share/oak/daemons/work\twork\ndaemon\t\tx\n");
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].dir.as_str(), found[0].name.as_deref()), ("/home/jb/.local/share/oak", None));
        assert_eq!((found[1].dir.as_str(), found[1].name.as_deref()), ("/home/jb/.local/share/oak/daemons/work", Some("work")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_binary_is_installed_in_one_step() {
        let dir = std::env::temp_dir().join(format!("oak-install-{}", crate::util::new_id()));
        let place = Place { machine: Machine::Local, dir: dir.clone() };
        let at = install(&place, b"#!/bin/sh\necho daemon\n").await.unwrap();
        assert_eq!(at, dir.join("bin/oak").to_string_lossy());
        let out = std::process::Command::new(&at).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "daemon\n");
        assert!(!dir.join("bin/.oak.new").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
