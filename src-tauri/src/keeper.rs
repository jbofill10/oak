//! Keepers: what lets a harness outlive Oak.
//!
//! A harness does not run as Oak's child. It runs under a keeper, a small
//! shell script in a session of its own on the machine the session works
//! on, which holds the harness's input open while no one is attached,
//! appends everything it says to a file and, once it ends, adds a last line
//! saying how. Oak attaches to the keeper: one process whose stdin goes to
//! the harness and whose stdout is the harness's output from a given byte
//! on, so it speaks the harness's own wire protocol as a child would.
//!
//! When Oak quits, crashes or is updated, only the attachment ends. The
//! harness carries on, and the next Oak attaches again from the byte it had
//! read up to, so it hears what was said meanwhile. On a host the same
//! scripts run over ssh, so a dropped connection loses nothing either.
//!
//! A run's directory holds `in` (a fifo, the harness's stdin), `out` and
//! `err` (what it wrote), `keep.sh` and `keeper` (the keeper's pid, which is
//! also its process group).

use anyhow::{bail, Result};
use serde_json::Value;
use std::path::Path;
use tokio::process::Command;

use crate::remote::{self, Lease, Machine};

/// The keeper, as `sh keep.sh <dir> <harness command...>`, started in the
/// harness's working directory and environment. TERM is caught and does
/// nothing, so that a stop meant for the harness leaves the keeper to say
/// how the harness ended. Caught signals are reset when the harness starts,
/// so it gets TERM as usual. While no one is attached, `sleep` holds the
/// fifo open for writing, so the harness never reads an end of its input.
const KEEP: &str = r#"d=$1
shift
trap : TERM
echo $$ >"$d/keeper.new" && mv "$d/keeper.new" "$d/keeper"
sleep 2147483647 >"$d/in" &
h=$!
"$@" <"$d/in" >>"$d/out" 2>>"$d/err"
c=$?
kill $h 2>/dev/null
printf '\n{"oak_keeper":"exited","code":%s}\n' "$c" >>"$d/out"
"#;

/// Starts the keeper for the command in `$@`, with the run's directory in
/// `$d`, and waits until it is there. It runs in a session of its own:
/// `setsid -f` on Linux, Perl elsewhere (macOS has no setsid). A keeper
/// started with `&` would leave the harness ignoring Ctrl-C, which a
/// non-interactive shell cannot undo. Without either, it shares the
/// launching shell's session. What the harness says is the user's alone,
/// so the run's directory is too.
const LAUNCH: &str = r#"rm -rf "$d" && mkdir -p "$d" && chmod 700 "$d" && mkfifo "$d/in" || exit 126
: >"$d/out" && : >"$d/err" || exit 126
cat >"$d/keep.sh" <<'OAK_KEEP'
@KEEP@
OAK_KEEP
if setsid -f true >/dev/null 2>&1; then
  setsid -f sh "$d/keep.sh" "$d" "$@" </dev/null >/dev/null 2>&1
elif command -v perl >/dev/null 2>&1; then
  perl -MPOSIX -e '$SIG{INT} = $SIG{QUIT} = "DEFAULT"; fork and exit; POSIX::setsid(); exec @ARGV or exit 127' \
    sh "$d/keep.sh" "$d" "$@" </dev/null >/dev/null 2>&1
else
  sh "$d/keep.sh" "$d" "$@" </dev/null >/dev/null 2>&1 &
fi
n=0
while [ ! -s "$d/keeper" ]; do
  n=$((n + 1))
  [ $n -gt 100 ] && exit 126
  sleep 0.1 2>/dev/null || sleep 1
done
o=0
"#;

/// Attaches to the run in `$d` from byte `$o` of its output. The first line
/// says whether its keeper still runs (`HEADER`), so that a run that ended
/// while no one was attached is read to its end at once. A pid can be taken
/// by another process after a restart, so the keeper is the process with
/// that pid only if its command line names the run; where `ps` cannot say,
/// it is taken to be.
///
/// While attached, stdin goes to the fifo and both files are followed. It
/// ends when stdin closes (exit 0: the harness carries on) or when the
/// keeper is gone (exit 125, after a moment for the last of its output).
/// Exit 124: there is no such run.
const ATTACH: &str = r#"k=$(cat "$d/keeper" 2>/dev/null)
[ -n "$k" ] || exit 124
r=false
if kill -0 "$k" 2>/dev/null; then
  a=$(ps -p "$k" -o args= 2>/dev/null) || a=$d
  case $a in *"$d"*) r=true ;; esac
fi
printf '{"oak_keeper":"attached","running":%s}\n' $r
if [ $r = false ]; then
  tail -c +$((o + 1)) "$d/out"
  tail -n 40 "$d/err" >&2
  exit 125
fi
c= t= e=
trap 'kill $c $t $e 2>/dev/null; exit 0' TERM INT HUP
exec 3<&0
cat <&3 >"$d/in" &
c=$!
exec 3<&-
tail -c +$((o + 1)) -f "$d/out" &
t=$!
tail -n 40 -f "$d/err" >&2 &
e=$!
while kill -0 $c 2>/dev/null && kill -0 "$k" 2>/dev/null; do sleep 1; done
sleep 1
kill $c $t $e 2>/dev/null
kill -0 "$k" 2>/dev/null && exit 0
exit 125
"#;

/// Signals the keeper's process group: the keeper, the harness and what the
/// harness started. A keeper that could not get a group of its own is
/// signalled with its children.
const SIGNAL: &str = r#"k=$(cat "$d/keeper" 2>/dev/null) || exit 0
[ -n "$k" ] || exit 0
kill -$s -"$k" 2>/dev/null || { pkill -$s -P "$k" 2>/dev/null; kill -$s "$k" 2>/dev/null; }
exit 0
"#;

/// The attach script's exit when the run is not there.
pub const NO_RUN: i32 = 124;
/// The attach script's exit when the keeper is gone.
pub const GONE: i32 = 125;

/// What a line the attach script sends, other than the harness's own, says.
#[derive(Debug, PartialEq)]
pub enum Said {
    /// The first line: whether the keeper still runs.
    Attached { running: bool },
    /// The harness ended with this code (a signal is 128 plus its number).
    Exited(i32),
}

/// Reads a line of the attach script's own, None for a line of the harness.
pub fn said(line: &str) -> Option<Said> {
    if !line.starts_with("{\"oak_keeper\"") {
        return None;
    }
    let value: Value = serde_json::from_str(line).ok()?;
    match value["oak_keeper"].as_str()? {
        "attached" => Some(Said::Attached { running: value["running"] == true }),
        "exited" => Some(Said::Exited(value["code"].as_i64().unwrap_or(-1) as i32)),
        _ => None,
    }
}

/// One harness under a keeper: where its directory is, on which machine.
#[derive(Clone)]
pub struct Run {
    pub machine: Machine,
    /// The run's directory on that machine.
    pub dir: String,
}

impl Run {
    pub fn new(machine: Machine, dir: &Path) -> Run {
        Run { machine, dir: dir.to_string_lossy().into_owned() }
    }

    /// The command that starts `harness` under a keeper and attaches to it.
    /// Its working directory and environment go with it. On a host it stays
    /// for as long as Oak is attached, so it goes over the connection `place`
    /// is on (`Machine::hold`).
    pub fn launch(&self, harness: &Command, place: Option<&Lease>) -> Command {
        let body = format!("{}{ATTACH}", LAUNCH.replace("@KEEP@", KEEP.trim_end()));
        match &self.machine {
            Machine::Local => {
                let std = harness.as_std();
                let mut cmd = Command::new("sh");
                cmd.arg("-c").arg(format!("d=$1\nshift\n{body}")).arg("oak-keep").arg(&self.dir);
                cmd.arg(std.get_program()).args(std.get_args());
                if let Some(dir) = std.get_current_dir() {
                    cmd.current_dir(dir);
                }
                for (key, value) in std.get_envs() {
                    match value {
                        Some(value) => cmd.env(key, value),
                        None => cmd.env_remove(key),
                    };
                }
                cmd
            }
            Machine::Remote(host) => {
                let (cd, words) = remote::carried(harness);
                host.held(place, &format!("{cd}set -- {words}\nd={}\n{body}", remote::path_word(&self.dir)))
            }
        }
    }

    /// The command that attaches to the run from byte `offset` of its output,
    /// over the connection `place` is on.
    pub fn attach(&self, offset: u64, place: Option<&Lease>) -> Command {
        match &self.machine {
            Machine::Local => {
                let mut cmd = Command::new("sh");
                cmd.arg("-c").arg(format!("d=$1\no=$2\n{ATTACH}")).arg("oak-attach").arg(&self.dir).arg(offset.to_string());
                cmd
            }
            Machine::Remote(host) => host.held(place, &format!("d={}\no={offset}\n{ATTACH}", remote::path_word(&self.dir))),
        }
    }

    /// Send `signal` ("TERM", "KILL") to the harness and everything it started.
    pub async fn signal(&self, signal: &str) -> Result<()> {
        if !signal.chars().all(|c| c.is_ascii_alphanumeric()) {
            bail!("not a signal: {signal}");
        }
        let script = format!("d={}\ns={signal}\n{SIGNAL}", remote::path_word(&self.dir));
        let out = self.machine.sh(&script).await?;
        if !out.status.success() {
            bail!("cannot signal the harness: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    /// Remove what the run left behind.
    pub async fn remove(&self) {
        match &self.machine {
            Machine::Local => {
                let _ = tokio::fs::remove_dir_all(&self.dir).await;
            }
            Machine::Remote(_) => {
                let _ = self.machine.sh(&format!("rm -rf {}", remote::path_word(&self.dir))).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::process::{Child, ChildStdout};

    /// A harness that answers each line, takes a while over `slow`, and
    /// ends with code 7 on `quit`.
    const FAKE: &str = r#"echo '{"type":"init"}'
while IFS= read -r line; do
  case $line in
    slow) echo '{"type":"working"}'; sleep 2; echo '{"type":"done"}' ;;
    quit) echo bye >&2; exit 7 ;;
    *) printf '{"type":"echo","got":"%s"}\n' "$line" ;;
  esac
done
"#;

    struct Attached {
        child: Child,
        lines: tokio::io::Lines<BufReader<ChildStdout>>,
        read: u64,
    }

    impl Attached {
        fn start(mut cmd: Command) -> Attached {
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
            let mut child = cmd.spawn().unwrap();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            Attached { child, lines, read: 0 }
        }

        async fn line(&mut self) -> Option<String> {
            let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line()).await.unwrap().unwrap()?;
            if said(&line).is_none() {
                self.read += line.len() as u64 + 1;
            }
            Some(line)
        }

        async fn send(&mut self, text: &str) {
            let stdin = self.child.stdin.as_mut().unwrap();
            stdin.write_all(format!("{text}\n").as_bytes()).await.unwrap();
            stdin.flush().await.unwrap();
        }
    }

    fn harness(dir: &Path) -> Command {
        let script = dir.join("fake.sh");
        std::fs::write(&script, FAKE).unwrap();
        let mut cmd = Command::new("sh");
        cmd.arg(&script).current_dir(dir).env("OAK_KEEPER_TEST", "1");
        cmd
    }

    #[test]
    fn the_scripts_say_what_they_mean() {
        assert_eq!(said(r#"{"oak_keeper":"attached","running":true}"#), Some(Said::Attached { running: true }));
        assert_eq!(said(r#"{"oak_keeper":"exited","code":143}"#), Some(Said::Exited(143)));
        assert_eq!(said(r#"{"type":"assistant"}"#), None);
        for script in [KEEP, LAUNCH, ATTACH, SIGNAL] {
            let out = std::process::Command::new("sh").arg("-n").arg("-c").arg(script).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }

    #[tokio::test]
    async fn a_harness_outlives_its_attachment_and_is_found_again() {
        let tmp = std::env::temp_dir().join(format!("oak-keeper-{}", crate::util::new_id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let run = Run::new(Machine::Local, &tmp.join("run"));

        let mut one = Attached::start(run.launch(&harness(&tmp), None));
        assert_eq!(one.line().await.map(|l| said(&l)), Some(Some(Said::Attached { running: true })));
        assert_eq!(one.line().await.unwrap(), r#"{"type":"init"}"#);
        one.send("hello").await;
        assert_eq!(one.line().await.unwrap(), r#"{"type":"echo","got":"hello"}"#);
        one.send("slow").await;
        assert_eq!(one.line().await.unwrap(), r#"{"type":"working"}"#);

        // Oak goes away mid-turn: the harness carries on without it.
        let read = one.read;
        drop(one.child.stdin.take());
        let code = tokio::time::timeout(Duration::from_secs(10), one.child.wait()).await.unwrap().unwrap();
        assert_eq!(code.code(), Some(0));
        tokio::time::sleep(Duration::from_millis(2500)).await;

        // Attached again, it hears what was said meanwhile, and nothing twice.
        let mut two = Attached::start(run.attach(read, None));
        assert_eq!(two.line().await.map(|l| said(&l)), Some(Some(Said::Attached { running: true })));
        assert_eq!(two.line().await.unwrap(), r#"{"type":"done"}"#);
        two.send("again").await;
        assert_eq!(two.line().await.unwrap(), r#"{"type":"echo","got":"again"}"#);
        two.send("quit").await;
        assert_eq!(two.line().await.unwrap(), "");
        assert_eq!(two.line().await.map(|l| said(&l)), Some(Some(Said::Exited(7))));
        drop(two.child.stdin.take());
        assert_eq!(two.line().await, None);
        let mut err = String::new();
        tokio::io::AsyncReadExt::read_to_string(two.child.stderr.as_mut().unwrap(), &mut err).await.unwrap();
        assert!(err.contains("bye"), "{err}");
        let _ = two.child.wait().await;

        // A run that ended while no one was attached is read to its end at once.
        let mut three = Attached::start(run.attach(read, None));
        assert_eq!(three.line().await.map(|l| said(&l)), Some(Some(Said::Attached { running: false })));
        assert_eq!(three.line().await.unwrap(), r#"{"type":"done"}"#);
        let status = three.child.wait().await.unwrap();
        assert_eq!(status.code(), Some(GONE));

        run.remove().await;
        let mut four = Attached::start(run.attach(0, None));
        assert_eq!(four.line().await, None);
        assert_eq!(four.child.wait().await.unwrap().code(), Some(NO_RUN));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn a_stopped_harness_says_how_it_ended() {
        let tmp = std::env::temp_dir().join(format!("oak-keeper-{}", crate::util::new_id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let run = Run::new(Machine::Local, &tmp.join("run"));
        let mut one = Attached::start(run.launch(&harness(&tmp), None));
        assert!(matches!(one.line().await.map(|l| said(&l)), Some(Some(Said::Attached { running: true }))));
        assert_eq!(one.line().await.unwrap(), r#"{"type":"init"}"#);
        run.signal("TERM").await.unwrap();
        assert_eq!(one.line().await.unwrap(), "");
        assert_eq!(one.line().await.map(|l| said(&l)), Some(Some(Said::Exited(143))));
        drop(one.child.stdin.take());
        assert_eq!(one.line().await, None);
        let _ = one.child.wait().await;
        assert!(run.signal("TERM; rm").await.is_err());
        run.remove().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
