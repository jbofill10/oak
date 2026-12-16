//! Git plumbing: repo detection, worktrees, and working-tree snapshots.
//!
//! Snapshots never touch the user's index, HEAD or branches. Each session has a
//! private index file; `git add -A` into it plus `write-tree` captures the
//! working tree (tracked and untracked, honouring .gitignore) as a tree object.
//! Snapshot commits are chained under `refs/oak/<session>` so the objects stay
//! reachable, and a turn's diff is simply `git diff <before> <after>`.
//!
//! Every call names the machine it runs on: a session on a host has its
//! repository, and its snapshot index, there.

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

use crate::remote::{path_word, quote, Machine, SSH_FAILED};

pub struct Out {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    /// The connection to the host failed, so git gave no answer at all.
    pub lost: bool,
}

async fn run(m: &Machine, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<Out> {
    // On a host, git calls share one connection, a few at a time.
    let _turn = match m {
        Machine::Local => None,
        Machine::Remote(remote) => remote.turn().await,
    };
    let mut cmd = match m {
        Machine::Local => {
            let mut cmd = Command::new("git");
            cmd.current_dir(cwd)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE");
            for (k, v) in envs {
                cmd.env(k, v);
            }
            cmd
        }
        Machine::Remote(remote) => {
            remote.connect().await?;
            let mut script = format!(
                "cd {} || exit 128\nexec env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE GIT_TERMINAL_PROMPT=0 GIT_OPTIONAL_LOCKS=0",
                path_word(&cwd.to_string_lossy())
            );
            for (k, v) in envs {
                script.push_str(&format!(" {k}={}", quote(v)));
            }
            script.push_str(" git");
            for arg in args {
                script.push(' ');
                script.push_str(&quote(arg));
            }
            remote.script(&script)
        }
    };
    cmd.stdin(Stdio::null());
    // A git call over ssh that is dropped should not go on running there.
    if m.is_remote() {
        cmd.kill_on_drop(true);
    }
    let out = cmd.output().await.context("failed to run git")?;
    // ssh failing, not git: check the connection again next time.
    let lost = m.is_remote() && out.status.code() == Some(SSH_FAILED);
    if let (Machine::Remote(remote), true) = (m, lost) {
        remote.reset().await;
    }
    Ok(Out {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        lost,
    })
}

async fn ok(m: &Machine, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<String> {
    let out = run(m, cwd, args, envs).await?;
    if !out.ok {
        let msg = out.stderr.trim();
        return Err(anyhow!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            if msg.is_empty() { "unknown error" } else { msg }
        ));
    }
    Ok(out.stdout)
}

/// The top of the repository `path` is in, or None when it is in none.
/// Fails when the machine could not be asked, a host that is down or a
/// connection that dropped: that says nothing of the directory, and must
/// not be taken for one git does not track.
pub async fn find_root(m: &Machine, path: &Path) -> Result<Option<String>> {
    // On a host, a directory that is not there fails the command instead.
    if !m.is_remote() && !path.is_dir() {
        return Ok(None);
    }
    let args = ["rev-parse", "--show-toplevel"];
    let mut out = run(m, path, &args, &[]).await?;
    if out.lost {
        // The connection is made anew for the next command: ask once more.
        out = run(m, path, &args, &[]).await?;
    }
    if let (true, Machine::Remote(remote)) = (out.lost, m) {
        let said = out.stderr.trim().lines().last().unwrap_or("the connection dropped");
        bail!("cannot reach {}: {said}", remote.destination());
    }
    Ok(out.ok.then(|| out.stdout.trim().to_string()).filter(|s| !s.is_empty()))
}

/// The same for callers that have nothing to do without a repository,
/// whatever the reason there is none to be had.
pub async fn repo_root(m: &Machine, path: &Path) -> Option<String> {
    find_root(m, path).await.ok().flatten()
}

pub async fn current_branch(m: &Machine, path: &Path) -> Option<String> {
    let out = run(m, path, &["branch", "--show-current"], &[]).await.ok()?;
    let name = out.stdout.trim();
    if out.ok && !name.is_empty() {
        return Some(name.to_string());
    }
    // Detached HEAD: fall back to the short commit.
    let out = run(m, path, &["rev-parse", "--short", "HEAD"], &[]).await.ok()?;
    out.ok.then(|| out.stdout.trim().to_string()).filter(|s| !s.is_empty())
}

async fn valid_commit(m: &Machine, cwd: &Path, rev: &str) -> bool {
    run(m, cwd, &["cat-file", "-e", &format!("{rev}^{{commit}}")], &[])
        .await
        .map(|o| o.ok)
        .unwrap_or(false)
}

const IDENT: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Oak"),
    ("GIT_AUTHOR_EMAIL", "oak@localhost"),
    ("GIT_COMMITTER_NAME", "Oak"),
    ("GIT_COMMITTER_EMAIL", "oak@localhost"),
];

/// Capture the working tree as a commit and return its id. Returns `prev`
/// unchanged when nothing differs from it.
pub async fn snapshot(m: &Machine, cwd: &Path, index: &Path, prev: Option<&str>, ref_name: &str) -> Result<String> {
    match m {
        Machine::Local if !index.exists() => {
            if let Some(parent) = index.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            // Seed from the real index so unchanged files keep their stat cache
            // and the first `add -A` does not rehash the whole tree.
            if let Ok(p) = ok(m, cwd, &["rev-parse", "--git-path", "index"], &[]).await {
                let p = cwd.join(p.trim());
                if p.is_file() {
                    let _ = tokio::fs::copy(&p, index).await;
                }
            }
        }
        Machine::Local => {}
        // The same, in one round trip.
        Machine::Remote(_) => {
            let idx = path_word(&index.to_string_lossy());
            let dir = path_word(&index.parent().unwrap_or(Path::new("/")).to_string_lossy());
            let script = format!(
                "[ -f {idx} ] && exit 0\nmkdir -p {dir} && cd {} && p=$(git rev-parse --git-path index) && [ -f \"$p\" ] && cp \"$p\" {idx}\nexit 0",
                path_word(&cwd.to_string_lossy())
            );
            let _ = m.sh(&script).await;
        }
    }
    let idx = index.to_string_lossy().into_owned();
    let env = [("GIT_INDEX_FILE", idx.as_str())];
    // Unreadable files must not sink the whole snapshot.
    let _ = run(m, cwd, &["add", "-A", "--ignore-errors"], &env).await?;
    let tree = ok(m, cwd, &["write-tree"], &env).await?.trim().to_string();

    let head = ok(m, cwd, &["rev-parse", "--verify", "-q", "HEAD^{commit}"], &[])
        .await
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());

    let mut parent: Option<String> = None;
    if let Some(prev) = prev {
        if let Some(info) = commit_info(m, cwd, prev).await {
            // A commit, merge or checkout moves HEAD without touching the tree.
            if info.tree == tree && info.snapshot_head() == head {
                return Ok(prev.to_string());
            }
            parent = Some(prev.to_string());
        }
    }
    if parent.is_none() {
        parent = head.clone();
    }
    // The message names HEAD, so a diff between two snapshots can tell what
    // came in with it (see `came_in`).
    let message = match head.as_deref() {
        Some(h) => format!("{SNAPSHOT}\n\nhead {h}"),
        None => SNAPSHOT.to_string(),
    };
    let mut args = vec!["commit-tree", tree.as_str(), "--no-gpg-sign", "-m", message.as_str()];
    if let Some(p) = parent.as_deref() {
        args.push("-p");
        args.push(p);
    }
    let commit = ok(m, cwd, &args, &IDENT).await?.trim().to_string();
    ok(m, cwd, &["update-ref", ref_name, &commit], &[]).await?;
    Ok(commit)
}

pub async fn delete_ref(m: &Machine, cwd: &Path, ref_name: &str) {
    let _ = run(m, cwd, &["update-ref", "-d", ref_name], &[]).await;
}

/// First line of every snapshot commit's message.
const SNAPSHOT: &str = "oak snapshot";

#[derive(Debug, Default, PartialEq)]
struct CommitInfo {
    tree: String,
    parents: Vec<String>,
    /// Committer time, in Unix seconds.
    time: u64,
    message: String,
}

impl CommitInfo {
    fn is_snapshot(&self) -> bool {
        self.message.lines().next() == Some(SNAPSHOT)
    }

    /// The HEAD a snapshot names in its message. Snapshots taken before
    /// Oak wrote it there name none.
    fn snapshot_head(&self) -> Option<String> {
        if !self.is_snapshot() {
            return None;
        }
        self.message.lines().find_map(|l| l.strip_prefix("head ")).map(|h| h.trim().to_string())
    }
}

/// Read `git cat-file commit` output.
fn parse_commit(raw: &str) -> Option<CommitInfo> {
    let (header, message) = raw.split_once("\n\n").unwrap_or((raw, ""));
    let mut info = CommitInfo { message: message.trim_end().to_string(), ..Default::default() };
    for line in header.lines() {
        if let Some(tree) = line.strip_prefix("tree ") {
            info.tree = tree.to_string();
        } else if let Some(parent) = line.strip_prefix("parent ") {
            info.parents.push(parent.to_string());
        } else if let Some(who) = line.strip_prefix("committer ") {
            // "Name <email> 1795969117 +0000"
            info.time = who.rsplit(' ').nth(1).and_then(|t| t.parse().ok()).unwrap_or(0);
        }
    }
    (!info.tree.is_empty()).then_some(info)
}

async fn commit_info(m: &Machine, cwd: &Path, rev: &str) -> Option<CommitInfo> {
    parse_commit(&ok(m, cwd, &["cat-file", "commit", rev], &[]).await.ok()?)
}

/// The commit checked out when a snapshot was taken. A snapshot from before
/// Oak named it in the message has it as its parent if it is the first of
/// its chain, and else in the reflog: where HEAD was at the snapshot's time.
async fn snapshot_head(m: &Machine, cwd: &Path, info: &CommitInfo, reflog: &[(u64, String)]) -> Option<String> {
    if let Some(head) = info.snapshot_head() {
        return Some(head);
    }
    if !info.is_snapshot() {
        return None;
    }
    if let [parent] = info.parents.as_slice() {
        if !commit_info(m, cwd, parent).await?.is_snapshot() {
            return Some(parent.clone());
        }
    }
    head_at(reflog, info.time)
}

/// HEAD's reflog as (Unix seconds, commit), newest first. Empty without one.
async fn read_reflog(m: &Machine, cwd: &Path) -> Vec<(u64, String)> {
    parse_reflog(&ok(m, cwd, &["log", "-g", "--date=unix", "--format=%gd %H", "HEAD"], &[]).await.unwrap_or_default())
}

/// Read `git log -g --date=unix --format="%gd %H"`: "HEAD@{1795969117} <sha>".
fn parse_reflog(out: &str) -> Vec<(u64, String)> {
    out.lines()
        .filter_map(|line| {
            let (selector, sha) = line.split_once(' ')?;
            let time = selector.rsplit_once("@{")?.1.strip_suffix('}')?.parse().ok()?;
            Some((time, sha.trim().to_string()))
        })
        .collect()
}

/// Where HEAD pointed at `time`, by the newest reflog entry no later than it.
fn head_at(reflog: &[(u64, String)], time: u64) -> Option<String> {
    reflog.iter().find(|(t, _)| *t <= time).map(|(_, sha)| sha.clone())
}

async fn merge_base(m: &Machine, cwd: &Path, a: &str, b: &str) -> Option<String> {
    let out = ok(m, cwd, &["merge-base", a, b], &[]).await.ok()?;
    Some(out.trim().to_string()).filter(|s| !s.is_empty())
}

/// Each path changed between two revisions, with its `--raw` change line
/// (modes and blobs before and after), which is equal for equal changes.
async fn raw_changes(m: &Machine, cwd: &Path, from: &str, to: &str) -> Result<Vec<(String, String)>> {
    let out = ok(m, cwd, &["diff", "--raw", "-z", "--no-renames", "--no-abbrev", from, to], &[]).await?;
    Ok(parse_raw(&out))
}

/// Files that differ between two revisions, from the repository root. A
/// rename is its old path and its new one.
pub async fn changed_paths(m: &Machine, cwd: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    Ok(raw_changes(m, cwd, from, to).await?.into_iter().map(|(path, _)| path).collect())
}

/// Read `git diff --raw -z --no-renames`: ":old new blob blob M\0path\0".
fn parse_raw(out: &str) -> Vec<(String, String)> {
    let mut changes = Vec::new();
    let mut fields = out.split('\0');
    while let Some(change) = fields.next() {
        let Some(change) = change.trim_start_matches('\n').strip_prefix(':') else { continue };
        let Some(path) = fields.next() else { break };
        changes.push((path.to_string(), change.to_string()));
    }
    changes
}

/// Files that commits of the session's own touched: commits HEAD has
/// pointed at since `since` (Unix seconds), and `head`, with what they build
/// on that `base` does not have. Merges are left out, so what a merge of
/// the base brought in does not count.
async fn own_paths(m: &Machine, cwd: &Path, reflog: &[(u64, String)], since: u64, head: &str, base: &str) -> Option<HashSet<String>> {
    let mut commits = vec![head.to_string()];
    for (_, sha) in reflog.iter().take_while(|(t, _)| *t >= since) {
        if !commits.contains(sha) {
            commits.push(sha.clone());
        }
    }
    let mut args = vec!["log", "--no-merges", "--no-renames", "--format=", "--name-only", "-z"];
    args.extend(commits.iter().map(String::as_str));
    args.extend(["--not", base]);
    let out = ok(m, cwd, &args, &[]).await.ok()?;
    Some(out.split('\0').map(|p| p.trim_matches('\n')).filter(|p| !p.is_empty()).map(str::to_string).collect())
}

/// Files whose change between two snapshots came in from the base branch.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct CameIn {
    /// The ref they came from, such as `origin/main`.
    pub base: String,
    pub paths: Vec<String>,
}

/// What a merge, rebase, pull or checkout of the base branch brought in
/// between snapshots `from` and `to`: HEAD crossed the base between them,
/// and these files changed exactly as the base did. A file that one of the
/// session's own commits touched in that time stays out of it, so work of
/// its own that landed on the base and was pulled back still counts as its
/// own. None when HEAD did not cross the base, or it cannot be told.
pub async fn came_in(m: &Machine, cwd: &Path, from: &str, to: &str, base: Option<&str>) -> Option<CameIn> {
    let (f, t, reflog) = tokio::join!(commit_info(m, cwd, from), commit_info(m, cwd, to), read_reflog(m, cwd));
    let (f, t) = (f?, t?);
    let (head_f, head_t) = tokio::join!(snapshot_head(m, cwd, &f, &reflog), snapshot_head(m, cwd, &t, &reflog));
    let (head_f, head_t) = (head_f?, head_t?);
    if head_f == head_t {
        return None;
    }
    let base = base_ref(m, cwd, base).await?;
    let (up_f, up_t) = tokio::join!(merge_base(m, cwd, &head_f, &base), merge_base(m, cwd, &head_t, &base));
    let (up_f, up_t) = (up_f?, up_t?);
    if up_f == up_t {
        return None;
    }
    let (ours, theirs) = tokio::join!(raw_changes(m, cwd, from, to), raw_changes(m, cwd, &up_f, &up_t));
    let theirs: HashMap<String, String> = theirs.ok()?.into_iter().collect();
    let mut paths: Vec<String> = ours.ok()?.into_iter().filter(|(p, c)| theirs.get(p) == Some(c)).map(|(p, _)| p).collect();
    if paths.is_empty() {
        return None;
    }
    let own = own_paths(m, cwd, &reflog, f.time, &head_t, &base).await?;
    paths.retain(|p| !own.contains(p));
    (!paths.is_empty()).then_some(CameIn { base, paths })
}

/// Pathspec for the whole tree, or only the files in `only`, but those in
/// `exclude`. Both hold paths from the repository root. Empty when it is the
/// whole tree. `only` must not be empty: that would be the whole tree too.
fn pathspec(only: Option<&[String]>, exclude: &[String]) -> Vec<String> {
    if only.is_none() && exclude.is_empty() {
        return vec![];
    }
    let mut spec = vec!["--".to_string()];
    match only {
        Some(only) => spec.extend(only.iter().map(|p| format!(":(top,literal){p}"))),
        None => spec.push(":/".to_string()),
    }
    spec.extend(exclude.iter().map(|p| format!(":(top,literal,exclude){p}")));
    spec
}

#[derive(Serialize, Clone, Debug)]
pub struct FileStat {
    pub path: String,
    pub old_path: Option<String>,
    /// "added" | "modified" | "deleted" | "renamed"
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    pub binary: bool,
}

const DIFF_BASE: [&str; 5] = ["-c", "core.quotepath=off", "diff", "--no-ext-diff", "-M"];

/// Per-file summary of the changes between two revisions, of the paths in
/// `only` if given, but for those in `exclude`.
pub async fn diff_files(m: &Machine, cwd: &Path, from: &str, to: &str, only: Option<&[String]>, exclude: &[String]) -> Result<Vec<FileStat>> {
    let spec = pathspec(only, exclude);
    let mut a: Vec<&str> = DIFF_BASE.to_vec();
    a.extend(["--numstat", "-z", from, to]);
    a.extend(spec.iter().map(String::as_str));
    let mut b: Vec<&str> = DIFF_BASE.to_vec();
    b.extend(["--name-status", "-z", from, to]);
    b.extend(spec.iter().map(String::as_str));
    let (numstat, names) = tokio::join!(ok(m, cwd, &a, &[]), ok(m, cwd, &b, &[]));
    let (numstat, names) = (numstat?, names?);

    // name-status -z: "M\0path\0" or "R100\0old\0new\0"
    let mut statuses: Vec<(String, Option<String>, String)> = Vec::new();
    let mut it = names.split('\0').filter(|s| !s.is_empty());
    while let Some(code) = it.next() {
        let first = it.next().unwrap_or("").to_string();
        let letter = code.chars().next().unwrap_or('M');
        if letter == 'R' || letter == 'C' {
            let second = it.next().unwrap_or("").to_string();
            statuses.push((second, Some(first), "renamed".into()));
        } else {
            let status = match letter {
                'A' => "added",
                'D' => "deleted",
                _ => "modified",
            };
            statuses.push((first, None, status.into()));
        }
    }

    // numstat -z: "a\td\tpath\0" or "a\td\t\0old\0new\0"
    let mut out = Vec::new();
    let mut it = numstat.split('\0');
    let mut i = 0;
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.splitn(3, '\t');
        let adds = parts.next().unwrap_or("0");
        let dels = parts.next().unwrap_or("0");
        let mut path = parts.next().unwrap_or("").to_string();
        if path.is_empty() {
            let _old = it.next();
            path = it.next().unwrap_or("").to_string();
        }
        let binary = adds == "-";
        let (old_path, status) = match statuses.get(i) {
            Some((p, old, st)) if *p == path => (old.clone(), st.clone()),
            _ => statuses
                .iter()
                .find(|(p, _, _)| *p == path)
                .map(|(_, old, st)| (old.clone(), st.clone()))
                .unwrap_or((None, "modified".into())),
        };
        out.push(FileStat {
            path,
            old_path,
            status,
            additions: adds.parse().unwrap_or(0),
            deletions: dels.parse().unwrap_or(0),
            binary,
        });
        i += 1;
    }
    Ok(out)
}

/// Unified patch between two revisions, but for the paths in `exclude`.
pub async fn diff_patch(m: &Machine, cwd: &Path, from: &str, to: &str, only: Option<&[String]>, exclude: &[String]) -> Result<String> {
    let spec = pathspec(only, exclude);
    let mut args: Vec<&str> = DIFF_BASE.to_vec();
    args.extend(["--no-color", "-U3", from, to]);
    args.extend(spec.iter().map(String::as_str));
    ok(m, cwd, &args, &[]).await
}

/// Contents of `path` at `rev`, or None when it does not exist there.
pub async fn show_file(m: &Machine, cwd: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    let out = run(m, cwd, &["cat-file", "-p", &format!("{rev}:{path}")], &[]).await?;
    Ok(out.ok.then_some(out.stdout))
}

/// Every file in the tree of `rev`, relative to the repository root.
pub async fn tree_files(m: &Machine, cwd: &Path, rev: &str) -> Option<Vec<String>> {
    let out = run(m, cwd, &["-c", "core.quotepath=off", "ls-tree", "-r", "-z", "--name-only", "--full-tree", rev], &[])
        .await
        .ok()?;
    out.ok.then(|| out.stdout.split('\0').filter(|s| !s.is_empty()).map(str::to_string).collect())
}

pub async fn branches(m: &Machine, repo: &Path) -> Vec<String> {
    let out = run(
        m,
        repo,
        &["for-each-ref", "--sort=-committerdate", "--format=%(refname:short)", "refs/heads"],
        &[],
    )
    .await;
    match out {
        Ok(o) if o.ok => o.stdout.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect(),
        _ => vec![],
    }
}

/// The branch new work normally starts from: the remote's default branch when
/// there is a local copy of it, else `main` or `master`, else the current one.
pub async fn default_branch(m: &Machine, repo: &Path) -> Option<String> {
    if let Ok(out) = run(m, repo, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"], &[]).await {
        let name = out.stdout.trim().trim_start_matches("origin/");
        if out.ok && !name.is_empty() && branch_exists(m, repo, name).await {
            return Some(name.to_string());
        }
    }
    for name in ["main", "master"] {
        if branch_exists(m, repo, name).await {
            return Some(name.to_string());
        }
    }
    let out = run(m, repo, &["branch", "--show-current"], &[]).await.ok()?;
    Some(out.stdout.trim().to_string()).filter(|name| out.ok && !name.is_empty())
}

/// Whether git accepts `name` as a branch name.
pub async fn valid_branch_name(m: &Machine, repo: &Path, name: &str) -> bool {
    !name.is_empty()
        && run(m, repo, &["check-ref-format", "--branch", name], &[]).await.map(|o| o.ok).unwrap_or(false)
}

pub async fn branch_exists(m: &Machine, repo: &Path, branch: &str) -> bool {
    run(m, repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")], &[])
        .await
        .map(|o| o.ok)
        .unwrap_or(false)
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct WorktreeEntry {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub main: bool,
}

pub async fn worktree_list(m: &Machine, repo: &Path) -> Vec<WorktreeEntry> {
    let Ok(out) = ok(m, repo, &["worktree", "list", "--porcelain"], &[]).await else {
        return vec![];
    };
    let mut list = Vec::new();
    let mut cur: Option<WorktreeEntry> = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(c) = cur.take() {
                list.push(c);
            }
            cur = Some(WorktreeEntry { path: p.to_string(), main: list.is_empty(), ..Default::default() });
        } else if let Some(c) = cur.as_mut() {
            if let Some(h) = line.strip_prefix("HEAD ") {
                c.head = Some(h.to_string());
            } else if let Some(b) = line.strip_prefix("branch ") {
                c.branch = Some(b.trim_start_matches("refs/heads/").to_string());
            }
        }
    }
    if let Some(c) = cur {
        list.push(c);
    }
    list
}

/// Create a worktree at `path`. Creates `branch` from `base` unless it exists.
pub async fn worktree_add(m: &Machine, repo: &Path, path: &Path, branch: &str, base: Option<&str>) -> Result<()> {
    if let Some(parent) = path.parent() {
        m.mkdir_p(parent).await.ok();
    }
    let path_s = path.to_string_lossy().into_owned();
    if branch_exists(m, repo, branch).await {
        ok(m, repo, &["worktree", "add", &path_s, branch], &[]).await?;
    } else {
        let mut args = vec!["worktree", "add", "-b", branch, path_s.as_str()];
        if let Some(b) = base.filter(|b| !b.is_empty()) {
            args.push(b);
        }
        ok(m, repo, &args, &[]).await?;
    }
    Ok(())
}

pub async fn worktree_remove(m: &Machine, repo: &Path, path: &Path, force: bool) -> Result<()> {
    let path_s = path.to_string_lossy().into_owned();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path_s);
    ok(m, repo, &args, &[]).await?;
    Ok(())
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Status {
    pub is_git: bool,
    pub root: Option<String>,
    pub branch: Option<String>,
    pub dirty: u32,
}

pub async fn status(m: &Machine, path: &Path) -> Status {
    let Some(root) = repo_root(m, path).await else {
        return Status::default();
    };
    let branch = current_branch(m, path).await;
    let dirty = run(m, path, &["status", "--porcelain"], &[])
        .await
        .map(|o| o.stdout.lines().filter(|l| !l.is_empty()).count() as u32)
        .unwrap_or(0);
    Status { is_git: true, root: Some(root), branch, dirty }
}

/// The main checkout that owns `path` (differs from `repo_root` inside a linked worktree).
pub async fn main_worktree(m: &Machine, path: &Path) -> Option<PathBuf> {
    worktree_list(m, path).await.into_iter().find(|w| w.main).map(|w| PathBuf::from(w.path))
}

/// What a session's branch holds against the branch it started from, its
/// working tree included. Counts are of files.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Branch {
    pub branch: Option<String>,
    /// The commit checked out. None before the first commit.
    pub head: Option<String>,
    /// The ref the changes are counted from, such as `origin/main`. None when
    /// the branch has none, and then only uncommitted changes are counted.
    pub base: Option<String>,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    /// Files that differ from HEAD: staged, unstaged or untracked.
    pub uncommitted: u32,
    /// Commits on the branch that the base does not have.
    pub ahead: u32,
    /// Commits on the base that the branch does not have.
    pub behind: u32,
    /// Where the branch is pushed to, once it is.
    pub upstream: Option<String>,
    /// Commits not pushed to the upstream yet.
    pub unpushed: u32,
    /// The repository on its forge, as `host/owner/name`.
    pub repo: Option<String>,
    /// A checkout the session shares, as a discovery session works in: the
    /// counts are of files the session changed itself that are not
    /// committed, and the branch, its commits and its pull request are not
    /// the session's to count.
    pub shared: bool,
}

/// The ref a branch's work is counted from. `base` is the branch it started
/// from; left out, the repository's default branch. None when there is none.
pub async fn base_ref(m: &Machine, path: &Path, base: Option<&str>) -> Option<String> {
    let base = match base.filter(|b| !b.is_empty()) {
        Some(b) => b.to_string(),
        None => default_branch(m, path).await?,
    };
    // Counted from the base as last fetched: the local branch lags behind it
    // once other work lands upstream and the session's branch takes that in.
    let up = run(m, path, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", &format!("{base}@{{upstream}}")], &[]).await;
    match up {
        Ok(o) if o.ok && !o.stdout.trim().is_empty() => Some(o.stdout.trim().to_string()),
        _ => valid_commit(m, path, &base).await.then_some(base),
    }
}

/// `base` is the branch the work started from; left out, the repository's
/// default branch. None when `path` is not in a repository.
pub async fn branch(m: &Machine, path: &Path, base: Option<&str>) -> Option<Branch> {
    repo_root(m, path).await?;
    let status = run(m, path, &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"], &[]).await.ok()?;
    if !status.ok {
        return None;
    }
    let local = parse_status(&status.stdout);
    let mut out = Branch { branch: local.head.clone(), head: local.oid.clone(), upstream: local.upstream.clone(), unpushed: local.unpushed, ..Default::default() };
    out.uncommitted = local.changed + local.untracked;

    let base = base_ref(m, path, base).await;
    let remote = match local.head.as_deref() {
        Some(head) => run(m, path, &["config", &format!("branch.{head}.remote")], &[])
            .await
            .ok()
            .map(|o| o.stdout.trim().to_string())
            .filter(|r| !r.is_empty() && r != "."),
        None => None,
    }
    .unwrap_or_else(|| "origin".to_string());
    let url = run(m, path, &["remote", "get-url", &remote], &[]).await.ok().filter(|o| o.ok);
    out.repo = url.and_then(|o| forge_repo(o.stdout.trim()));

    let from = match base.as_deref() {
        Some(b) => {
            let counts = ok(m, path, &["rev-list", "--left-right", "--count", &format!("{b}...HEAD")], &[]).await.unwrap_or_default();
            let mut counts = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
            out.behind = counts.next().unwrap_or(0);
            out.ahead = counts.next().unwrap_or(0);
            ok(m, path, &["merge-base", b, "HEAD"], &[]).await.ok().map(|s| s.trim().to_string())
        }
        None => None,
    };
    out.base = base;
    let from = from.unwrap_or_else(|| "HEAD".to_string());
    // A repository without a commit yet has nothing to compare with.
    if valid_commit(m, path, &from).await {
        let names = ok(m, path, &["-c", "core.quotepath=off", "diff", "--name-status", "-z", "-M", &from], &[]).await.unwrap_or_default();
        let (added, modified, deleted) = count_names(&names);
        out.added = added;
        out.modified = modified;
        out.deleted = deleted;
    }
    out.added += local.untracked;
    Some(out)
}

/// A checkout the session shares with others, as a discovery session works
/// in: only what is not committed and is in `own`, the files the session's
/// turns changed, from the repository root, counts. Neither the branch's
/// commits nor what others left uncommitted are the session's work.
pub async fn shared(m: &Machine, path: &Path, own: &HashSet<String>) -> Option<Branch> {
    repo_root(m, path).await?;
    let status = run(m, path, &["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"], &[]).await.ok()?;
    if !status.ok {
        return None;
    }
    let local = parse_status(&status.stdout);
    let mut out = Branch { branch: local.head, head: local.oid, shared: true, ..Default::default() };
    for change in parse_changes(&status.stdout) {
        if !change.paths.iter().any(|p| own.contains(p)) {
            continue;
        }
        match change.kind {
            Kind::Added => out.added += 1,
            Kind::Modified => out.modified += 1,
            Kind::Deleted => out.deleted += 1,
        }
        out.uncommitted += 1;
    }
    Some(out)
}

#[derive(Debug, PartialEq)]
enum Kind {
    Added,
    Modified,
    Deleted,
}

/// A file that differs from HEAD, with its paths from the repository root:
/// a rename has its old path too.
#[derive(Debug, PartialEq)]
struct Change {
    kind: Kind,
    paths: Vec<String>,
}

/// The files `git status --porcelain=v2 -z` lists, as they differ from HEAD.
/// A rename or copy is one file modified, as in `count_names`.
fn parse_changes(out: &str) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut fields = out.split('\0');
    while let Some(field) = fields.next() {
        let mut words = field.splitn(2, ' ');
        let (Some(tag), Some(rest)) = (words.next(), words.next()) else { continue };
        let mut xy = rest.chars();
        let (x, y) = (xy.next().unwrap_or('.'), xy.next().unwrap_or('.'));
        let change = match tag {
            "?" => Change { kind: Kind::Added, paths: vec![rest.to_string()] },
            // "1 XY sub mH mI mW hH hI path"
            "1" => {
                let Some(path) = rest.splitn(8, ' ').nth(7) else { continue };
                let kind = match (x, y) {
                    // Added, then deleted before it was committed: nothing to HEAD.
                    ('A', 'D') => continue,
                    ('A', _) => Kind::Added,
                    ('D', _) | (_, 'D') => Kind::Deleted,
                    _ => Kind::Modified,
                };
                Change { kind, paths: vec![path.to_string()] }
            }
            // "2 XY sub mH mI mW hH hI Xscore path\0origPath"
            "2" => {
                let Some(path) = rest.splitn(9, ' ').nth(8) else { continue };
                let old = fields.next().unwrap_or_default();
                Change { kind: Kind::Modified, paths: vec![path.to_string(), old.to_string()] }
            }
            // "u XY sub m1 m2 m3 mW h1 h2 h3 path"
            "u" => {
                let Some(path) = rest.splitn(10, ' ').nth(9) else { continue };
                Change { kind: Kind::Modified, paths: vec![path.to_string()] }
            }
            _ => continue,
        };
        changes.push(change);
    }
    changes
}

#[derive(Default, Debug, PartialEq)]
struct Local {
    head: Option<String>,
    oid: Option<String>,
    upstream: Option<String>,
    unpushed: u32,
    changed: u32,
    untracked: u32,
}

/// Read `git status --porcelain=v2 --branch -z`.
fn parse_status(out: &str) -> Local {
    let mut local = Local::default();
    let mut fields = out.split('\0');
    while let Some(field) = fields.next() {
        if let Some(oid) = field.strip_prefix("# branch.oid ") {
            local.oid = (oid != "(initial)").then(|| oid.to_string());
        } else if let Some(head) = field.strip_prefix("# branch.head ") {
            local.head = (head != "(detached)").then(|| head.to_string());
        } else if let Some(up) = field.strip_prefix("# branch.upstream ") {
            local.upstream = Some(up.to_string());
        } else if let Some(ab) = field.strip_prefix("# branch.ab ") {
            local.unpushed = ab.split_whitespace().next().and_then(|a| a.trim_start_matches('+').parse().ok()).unwrap_or(0);
        } else if field.starts_with("1 ") || field.starts_with("u ") {
            local.changed += 1;
        } else if field.starts_with("2 ") {
            local.changed += 1;
            // A rename carries the old path as a field of its own.
            fields.next();
        } else if field.starts_with("? ") {
            local.untracked += 1;
        }
    }
    local
}

/// Count `git diff --name-status -z` as files added, modified and deleted. A
/// rename or copy is one file modified.
fn count_names(out: &str) -> (u32, u32, u32) {
    let (mut added, mut modified, mut deleted) = (0, 0, 0);
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    while let Some(status) = fields.next() {
        let paths = if status.starts_with('R') || status.starts_with('C') { 2 } else { 1 };
        for _ in 0..paths {
            fields.next();
        }
        match status.chars().next() {
            Some('A') => added += 1,
            Some('D') => deleted += 1,
            Some(_) => modified += 1,
            None => {}
        }
    }
    (added, modified, deleted)
}

/// `host/owner/name` of a remote's URL, in any of the forms git takes:
/// `git@host:owner/name.git`, `ssh://git@host:22/owner/name`, `https://host/owner/name`.
pub fn forge_repo(url: &str) -> Option<String> {
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        (host.split(':').next()?, path)
    } else {
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (authority.rsplit('@').next()?, path)
    };
    let path = path.trim_matches('/').trim_end_matches(".git");
    let mut parts = path.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    (!host.is_empty() && !owner.is_empty() && !name.is_empty() && parts.next().is_none()).then(|| format!("{host}/{owner}/{name}"))
}

#[cfg(test)]
mod branch_tests {
    use super::*;

    fn sh(dir: &Path, script: &str) {
        let ok = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
            .success();
        assert!(ok, "{script}");
    }

    #[tokio::test]
    async fn sums_up_a_branch() {
        let dir = std::env::temp_dir().join(format!("oak-branch-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = Machine::Local;
        sh(&dir, "git init -q -b main && printf 'a\\n' > keep && printf 'b\\n' > gone && printf 'c\\n' > old && git add -A && git commit -qm one");
        // Not a branch of anything yet: nothing to count.
        let fresh = branch(&m, &dir, None).await.unwrap();
        assert_eq!((fresh.branch.as_deref(), fresh.base.as_deref()), (Some("main"), Some("main")));
        assert_eq!((fresh.added, fresh.modified, fresh.deleted, fresh.ahead, fresh.uncommitted), (0, 0, 0, 0, 0));
        assert!(fresh.head.is_some() && fresh.upstream.is_none() && fresh.repo.is_none());

        sh(&dir, "git checkout -qb feat && printf 'a2\\n' >> keep && git rm -q gone && git mv old renamed && git commit -qam two");
        sh(&dir, "printf 'n\\n' > new.txt && mkdir -p d && printf 'x\\n' > d/deep.txt && printf 'more\\n' >> keep");
        sh(&dir, "git remote add origin git@github.com:someone/thing.git");
        let feat = branch(&m, &dir, Some("main")).await.unwrap();
        assert_eq!(feat.branch.as_deref(), Some("feat"));
        assert_eq!(feat.base.as_deref(), Some("main"));
        // keep and the rename are modified, gone deleted, two untracked files added.
        assert_eq!((feat.added, feat.modified, feat.deleted), (2, 2, 1));
        assert_eq!((feat.ahead, feat.behind, feat.uncommitted), (1, 0, 3));
        assert_eq!(feat.repo.as_deref(), Some("github.com/someone/thing"));
        assert_eq!(feat.unpushed, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn leaves_out_what_came_in_from_the_base() {
        let dir = std::env::temp_dir().join(format!("oak-came-in-{}", crate::util::new_id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let index = dir.join("index");
        let m = Machine::Local;
        let snap = |prev: Option<String>| {
            let (repo, index) = (repo.clone(), index.clone());
            async move { snapshot(&Machine::Local, &repo, &index, prev.as_deref(), "refs/oak/test").await.unwrap() }
        };
        sh(&repo, "git init -q -b main && printf 'a\\n' > a.txt && git add -A && git commit -qm one && git checkout -qb feat");
        let s0 = snap(None).await;
        let head0 = ok(&m, &repo, &["rev-parse", "HEAD"], &[]).await.unwrap();
        assert_eq!(commit_info(&m, &repo, &s0).await.unwrap().snapshot_head(), Some(head0.trim().to_string()));

        // Other work lands on main; the session commits its own and merges main in.
        sh(&repo, "git checkout -q main && printf 'up\\n' > up.txt && printf 'a\\nb\\n' > a.txt && git add -A && git commit -qm theirs && git checkout -q feat");
        sh(&repo, "printf 'own\\n' > own.txt && git add -A && git commit -qm own && git merge -q --no-edit main");
        let s1 = snap(Some(s0.clone())).await;
        let came = came_in(&m, &repo, &s0, &s1, Some("main")).await.unwrap();
        assert_eq!(came, CameIn { base: "main".into(), paths: vec!["a.txt".into(), "up.txt".into()] });
        let files = diff_files(&m, &repo, &s0, &s1, None, &came.paths).await.unwrap();
        assert_eq!(files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["own.txt"]);
        let patch = diff_patch(&m, &repo, &s0, &s1, None, &came.paths).await.unwrap();
        assert!(patch.contains("own.txt") && !patch.contains("up.txt"), "{patch}");

        // A snapshot from before Oak named HEAD in it: HEAD is found in the reflog.
        let tree = format!("{s1}^{{tree}}");
        let old = ok(&m, &repo, &["commit-tree", &tree, "-p", &s0, "-m", "oak snapshot"], &IDENT).await.unwrap();
        assert_eq!(came_in(&m, &repo, &s0, old.trim(), Some("main")).await, Some(came.clone()));

        // A commit moves HEAD without touching the tree: a new snapshot all the same.
        sh(&repo, "git commit -q --allow-empty -m empty");
        let s2 = snap(Some(s1.clone())).await;
        assert_ne!(s2, s1);
        assert_eq!(snap(Some(s2.clone())).await, s2);

        // The session's own work is squashed onto main and pulled back: still its own.
        sh(&repo, "printf 'mine\\n' > mine.txt && git add -A && git commit -qm mine");
        sh(&repo, "git checkout -q main && printf 'mine\\n' > mine.txt && git add -A && git commit -qm squash && git checkout -q feat && git reset -q --hard main");
        let s3 = snap(Some(s2.clone())).await;
        assert_eq!(came_in(&m, &repo, &s2, &s3, Some("main")).await, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_commits_and_raw_diffs() {
        let raw = "tree t1\nparent p1\nparent p2\nauthor Oak <oak@localhost> 1700000000 +0000\ncommitter Oak <oak@localhost> 1795969117 -0500\n\noak snapshot\n\nhead abc\n";
        let info = parse_commit(raw).unwrap();
        assert_eq!((info.tree.as_str(), info.parents.len(), info.time), ("t1", 2, 1795969117));
        assert_eq!(info.snapshot_head().as_deref(), Some("abc"));
        let old = parse_commit("tree t1\nparent p1\ncommitter Oak <oak@localhost> 1 +0000\n\noak snapshot\n").unwrap();
        assert!(old.is_snapshot() && old.snapshot_head().is_none());
        assert!(!parse_commit("tree t\n\nfeat: head start\n\nhead abc").unwrap().is_snapshot());

        let changes = parse_raw(":100644 100644 aaa bbb M\0src/a b.rs\0:000000 100644 000 ccc A\0new.txt\0");
        assert_eq!(changes, [("src/a b.rs".to_string(), "100644 100644 aaa bbb M".to_string()), ("new.txt".to_string(), "000000 100644 000 ccc A".to_string())]);
        let reflog = parse_reflog("HEAD@{300} c3\nHEAD@{200} c2\nnot a line\nHEAD@{100} c1\n");
        assert_eq!(reflog, [(300, "c3".to_string()), (200, "c2".to_string()), (100, "c1".to_string())]);
        assert_eq!(head_at(&reflog, 250).as_deref(), Some("c2"));
        assert_eq!(head_at(&reflog, 300).as_deref(), Some("c3"));
        assert_eq!(head_at(&reflog, 99), None);
        assert!(pathspec(None, &[]).is_empty());
        assert_eq!(pathspec(None, &["a.rs".into()]), ["--", ":/", ":(top,literal,exclude)a.rs"]);
        assert_eq!(
            pathspec(Some(&["a.rs".into(), "b c.rs".into()]), &["a.rs".into()]),
            ["--", ":(top,literal)a.rs", ":(top,literal)b c.rs", ":(top,literal,exclude)a.rs"]
        );
    }

    #[test]
    fn reads_status() {
        let out = "# branch.oid abc\0# branch.head feat\0# branch.upstream origin/feat\0# branch.ab +2 -0\0\
1 .M N... 100644 100644 100644 a b src/a.rs\0\
2 R. N... 100644 100644 100644 a b R100 src/new.rs\0src/old.rs\0\
? notes.md\0? img/x.png\0";
        assert_eq!(
            parse_status(out),
            Local { head: Some("feat".into()), oid: Some("abc".into()), upstream: Some("origin/feat".into()), unpushed: 2, changed: 2, untracked: 2 }
        );
        let detached = parse_status("# branch.oid abc\0# branch.head (detached)\0");
        assert_eq!(detached.head, None);
        assert_eq!(detached.upstream, None);
    }

    #[test]
    fn reads_changes_against_head() {
        let out = "# branch.oid abc\0# branch.head main\0\
1 .M N... 100644 100644 100644 a b src/a.rs\0\
1 A. N... 000000 100644 100644 0 b new file.txt\0\
1 AD N... 000000 100644 000000 0 b gone again.txt\0\
1 .D N... 100644 100644 000000 a a removed.rs\0\
1 D. N... 100644 000000 000000 a 0 staged gone.rs\0\
2 R. N... 100644 100644 100644 a b R100 src/new.rs\0src/old.rs\0\
u UU N... 100644 100644 100644 100644 a b c clash.rs\0\
? notes.md\0";
        let changes = parse_changes(out);
        let seen: Vec<(&Kind, Vec<&str>)> = changes.iter().map(|c| (&c.kind, c.paths.iter().map(String::as_str).collect())).collect();
        assert_eq!(
            seen,
            [
                (&Kind::Modified, vec!["src/a.rs"]),
                (&Kind::Added, vec!["new file.txt"]),
                (&Kind::Deleted, vec!["removed.rs"]),
                (&Kind::Deleted, vec!["staged gone.rs"]),
                (&Kind::Modified, vec!["src/new.rs", "src/old.rs"]),
                (&Kind::Modified, vec!["clash.rs"]),
                (&Kind::Added, vec!["notes.md"]),
            ]
        );
    }

    #[tokio::test]
    async fn a_shared_checkout_counts_only_what_the_session_left_uncommitted() {
        let dir = std::env::temp_dir().join(format!("oak-shared-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m = Machine::Local;
        sh(&dir, "git init -q -b main && printf 'a\\n' > keep && printf 'b\\n' > gone && printf 'c\\n' > old && git add -A && git commit -qm one");
        sh(&dir, "git remote add origin git@github.com:someone/thing.git");
        // Commits on the branch and files others changed are not the session's.
        sh(&dir, "printf 'a2\\n' >> keep && git commit -qam two && printf 'more\\n' >> keep && printf 'o\\n' > theirs.txt");
        sh(&dir, "printf 'n\\n' > new.txt && git rm -q gone && git mv old renamed");
        let own: HashSet<String> = ["new.txt", "gone", "old", "renamed", "committed.rs"].into_iter().map(String::from).collect();

        let mine = shared(&m, &dir, &own).await.unwrap();
        assert_eq!((mine.added, mine.modified, mine.deleted, mine.uncommitted), (1, 1, 1, 3));
        assert_eq!(mine.branch.as_deref(), Some("main"));
        assert!(mine.shared && mine.head.is_some());
        // The branch, its commits and its pull request are not the session's.
        assert_eq!((mine.base, mine.ahead, mine.upstream, mine.unpushed, mine.repo), (None, 0, None, 0, None));

        let none = shared(&m, &dir, &HashSet::new()).await.unwrap();
        assert_eq!((none.added, none.modified, none.deleted, none.uncommitted), (0, 0, 0, 0));

        // Once the session's work is committed, nothing of it is left to count.
        sh(&dir, "git add -A && git commit -qm three");
        let done = shared(&m, &dir, &own).await.unwrap();
        assert_eq!(done.uncommitted, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn counts_names() {
        assert_eq!(count_names("M\0a.rs\0A\0b.rs\0D\0c.rs\0R087\0d.rs\0e.rs\0A\0f.rs\0"), (2, 2, 1));
        assert_eq!(count_names(""), (0, 0, 0));
    }

    #[test]
    fn forge_repos() {
        assert_eq!(forge_repo("git@github.com:jb/oak.git").as_deref(), Some("github.com/jb/oak"));
        assert_eq!(forge_repo("https://github.com/jb/oak").as_deref(), Some("github.com/jb/oak"));
        assert_eq!(forge_repo("https://tok@github.com/jb/oak.git/").as_deref(), Some("github.com/jb/oak"));
        assert_eq!(forge_repo("ssh://git@git.corp.io:2222/team/app.git").as_deref(), Some("git.corp.io/team/app"));
        assert_eq!(forge_repo("/srv/git/oak.git"), None);
        assert_eq!(forge_repo("../oak"), None);
        assert_eq!(forge_repo("https://gitlab.com/group/sub/app.git"), None);
    }
}
