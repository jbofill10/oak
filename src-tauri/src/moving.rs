//! Moving what a computer keeps for a host to that host's own daemon, and
//! putting the daemon there.
//!
//! The pieces of a hand-over (`handover.rs`) that cross machines: installing
//! the daemon's binary on the host, giving the daemon a state to start from
//! where it has none, copying the conversations, artifacts and brains this
//! computer kept for the host into a directory of that daemon's (`stage`),
//! which the daemon then takes in (`Hub::absorb`), and stopping a daemon so
//! that the next connection starts the build just installed. Everything is
//! a shell command at a `Place`, so the same code serves this computer and a
//! host over ssh. Worktrees and snapshot indexes are not copied: they were
//! on the host all along.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

use crate::joining::STAGING;
use crate::remote::{path_word, Machine};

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

/// Give the daemon at `place` the state in `bytes` to start from, unless it
/// has one. Returns whether it did: a daemon that was there keeps its own.
pub async fn begin(place: &Place, bytes: &[u8]) -> Result<bool> {
    place.machine.mkdir_p(&place.dir).await?;
    put(place, &place.dir.join("state.json.new"), bytes).await?;
    // `ln` fails when a state is there, so two computers setting the same
    // host up at once leave one state, whole.
    let script = format!(
        "cd {} || exit 3\nif ln state.json.new state.json 2>/dev/null; then echo made; else echo kept; fi\nrm -f state.json.new",
        place.word("")
    );
    let said = place.run(&script).await.context("cannot give the daemon a state to start from")?;
    Ok(String::from_utf8_lossy(&said).trim() == "made")
}

/// Copy `files`, paths in the data directory at `from`, into the directory
/// `token` names in the staging of the daemon at `to`, emptied first, and
/// write each of `written` (a path there, and what it holds) beside them.
/// The daemon takes the directory in with `Hub::absorb`.
pub async fn stage(from: &Place, to: &Place, token: &str, files: &[String], written: &[(&str, Vec<u8>)]) -> Result<()> {
    let into = to.dir.join(STAGING).join(token);
    let word = path_word(&into.to_string_lossy());
    to.run(&format!("rm -rf {word} && mkdir -p {word}")).await?;
    if !files.is_empty() {
        // The names go in a file: together they can be longer than a command line may be.
        let list = from.dir.join(format!(".handing-over-{token}"));
        put(from, &list, format!("{}\n", files.join("\n")).as_bytes()).await?;
        let list_word = path_word(&list.to_string_lossy());
        // COPYFILE_DISABLE keeps macOS's tar from adding `._` files of metadata.
        let pack = format!("cd {} || exit 3\nexport COPYFILE_DISABLE=1\nexec tar -czf - -T {list_word}", from.word(""));
        let unpack = format!("exec tar -xzf - -C {word}");
        let copied = pipe(from, &pack, to, &unpack).await;
        let _ = from.machine.sh(&format!("rm -f {list_word}")).await;
        copied?;
    }
    for (name, bytes) in written {
        let path = into.join(name);
        if let Some(parent) = path.parent() {
            to.run(&format!("mkdir -p {}", path_word(&parent.to_string_lossy()))).await?;
        }
        put(to, &path, bytes).await?;
    }
    Ok(())
}

/// Take away what `stage` copied to `to` under `token`.
pub async fn unstage(to: &Place, token: &str) {
    let dir = to.dir.join(STAGING).join(token);
    let _ = to.machine.sh(&format!("rm -rf {}", path_word(&dir.to_string_lossy()))).await;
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

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn a_daemon_gets_a_state_to_start_from_only_where_it_has_none() {
        let dir = std::env::temp_dir().join(format!("oak-begin-{}", crate::util::new_id())).join("host data");
        let place = Place { machine: Machine::Local, dir: dir.clone() };
        assert!(begin(&place, b"{\"here\":{\"id\":\"server\",\"name\":\"server\"}}").await.unwrap());
        assert!(std::fs::read_to_string(dir.join("state.json")).unwrap().contains("server"));
        // The one that is there stays, whoever comes next.
        assert!(!begin(&place, b"{}").await.unwrap());
        assert!(std::fs::read_to_string(dir.join("state.json")).unwrap().contains("server"));
        assert!(!dir.join("state.json.new").exists());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn what_goes_to_a_hosts_daemon_is_staged_beside_its_state() {
        let root = std::env::temp_dir().join(format!("oak-stage-{}", crate::util::new_id()));
        let (from_dir, to_dir) = (root.join("from"), root.join("host data"));
        std::fs::create_dir_all(from_dir.join("sessions")).unwrap();
        std::fs::create_dir_all(from_dir.join("artifacts/t1/v1")).unwrap();
        std::fs::create_dir_all(from_dir.join("brain")).unwrap();
        std::fs::write(from_dir.join("sessions/t1.jsonl"), "{\"seq\":1}\n").unwrap();
        std::fs::write(from_dir.join("sessions/s1.jsonl"), "stays").unwrap();
        std::fs::write(from_dir.join("artifacts/t1/v1/plan.md"), "# plan").unwrap();
        std::fs::write(from_dir.join("brain/app.jsonl"), "{}\n").unwrap();
        std::fs::create_dir_all(&to_dir).unwrap();
        std::fs::write(to_dir.join("state.json"), "{\"theirs\":true}").unwrap();

        let from = Place { machine: Machine::Local, dir: from_dir.clone() };
        let to = Place { machine: Machine::Local, dir: to_dir.clone() };
        let files: Vec<String> = ["sessions/t1.jsonl", "artifacts/t1", "brain/app.jsonl"].iter().map(|f| f.to_string()).collect();
        let written = [("state.json", b"{\"ours\":true}".to_vec()), ("brain/paths.json", b"{}".to_vec())];
        stage(&from, &to, "t0k3n", &files, &written).await.unwrap();
        let staged = to_dir.join(STAGING).join("t0k3n");
        assert_eq!(std::fs::read_to_string(staged.join("sessions/t1.jsonl")).unwrap(), "{\"seq\":1}\n");
        assert_eq!(std::fs::read_to_string(staged.join("artifacts/t1/v1/plan.md")).unwrap(), "# plan");
        assert_eq!(std::fs::read_to_string(staged.join("brain/app.jsonl")).unwrap(), "{}\n");
        assert_eq!(std::fs::read_to_string(staged.join("brain/paths.json")).unwrap(), "{}");
        assert_eq!(std::fs::read_to_string(staged.join("state.json")).unwrap(), "{\"ours\":true}");
        // Only what was named came, the daemon's own state is as it was, and nothing is left behind where it came from.
        assert!(!staged.join("sessions/s1.jsonl").exists());
        assert_eq!(std::fs::read_to_string(to_dir.join("state.json")).unwrap(), "{\"theirs\":true}");
        assert!(from_dir.join("sessions/t1.jsonl").exists());
        assert!(std::fs::read_dir(&from_dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".handing-over")));

        // With no files to copy, what is written still arrives; and a staging can be taken away.
        stage(&from, &to, "bare", &[], &[("state.json", b"{}".to_vec())]).await.unwrap();
        assert_eq!(std::fs::read_to_string(to_dir.join(STAGING).join("bare/state.json")).unwrap(), "{}");
        unstage(&to, "t0k3n").await;
        assert!(!staged.exists() && to_dir.join("state.json").exists());
        let _ = std::fs::remove_dir_all(root);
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
