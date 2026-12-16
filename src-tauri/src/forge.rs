//! Pull requests, asked of GitHub through the user's own `gh`. Oak holds no
//! token: a repository `gh` is not signed in for, or one on another forge,
//! simply has no pull requests here.
//!
//! `gh` runs on this machine also for sessions on a host, naming the
//! repository by its remote's URL, so a host needs no `gh` of its own.

use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::process::Command;

use crate::store::resolve_binary;

/// A pull request as the sidebar shows it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// The commit the pull request ends at.
    pub head: String,
    /// "open" | "merged" | "closed"
    pub state: &'static str,
    pub draft: bool,
    /// "approved" | "changes" | "required", None when the repository asks for no review.
    pub review: Option<&'static str>,
    /// Its checks taken together: "pending" | "passed" | "failed". None without checks.
    pub checks: Option<&'static str>,
}

/// How long an answer is used before `gh` is asked again.
const KEEP: Duration = Duration::from_secs(90);
/// `gh` that has not answered by then is given up on.
const WAIT: Duration = Duration::from_secs(20);

/// A repository (`host/owner/name`) and a branch in it.
type Head = (String, String);

#[derive(Default)]
pub struct Forge {
    /// Last answer per branch, with when it came.
    known: Mutex<HashMap<Head, (Instant, Option<PullRequest>)>>,
}

impl Forge {
    /// The latest pull request from `branch` in `repo` (`host/owner/name`),
    /// open or not. `fresh` asks again even when the last answer is recent.
    pub async fn pull_request(&self, repo: &str, branch: &str, fresh: bool) -> Option<PullRequest> {
        let key = (repo.to_string(), branch.to_string());
        if !fresh {
            if let Some((at, pr)) = self.known.lock().unwrap().get(&key) {
                if at.elapsed() < KEEP {
                    return pr.clone();
                }
            }
        }
        let pr = ask_gh(repo, branch).await;
        self.known.lock().unwrap().insert(key, (Instant::now(), pr.clone()));
        pr
    }
}

async fn ask_gh(repo: &str, branch: &str) -> Option<PullRequest> {
    let gh = resolve_binary("gh")?;
    let mut cmd = Command::new(gh);
    cmd.args(["pr", "list", "--repo", repo, "--head", branch, "--state", "all", "--limit", "1", "--json"])
        .arg("number,title,url,headRefOid,state,isDraft,reviewDecision,statusCheckRollup")
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(WAIT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let list: Value = serde_json::from_slice(&out.stdout).ok()?;
    parse(list.as_array()?.first()?)
}

fn parse(pr: &Value) -> Option<PullRequest> {
    Some(PullRequest {
        number: pr["number"].as_u64()?,
        title: pr["title"].as_str().unwrap_or_default().to_string(),
        url: pr["url"].as_str().unwrap_or_default().to_string(),
        head: pr["headRefOid"].as_str().unwrap_or_default().to_string(),
        state: match pr["state"].as_str()? {
            "MERGED" => "merged",
            "CLOSED" => "closed",
            _ => "open",
        },
        draft: pr["isDraft"].as_bool().unwrap_or(false),
        review: match pr["reviewDecision"].as_str() {
            Some("APPROVED") => Some("approved"),
            Some("CHANGES_REQUESTED") => Some("changes"),
            Some("REVIEW_REQUIRED") => Some("required"),
            _ => None,
        },
        checks: checks(&pr["statusCheckRollup"]),
    })
}

/// The checks of a pull request as one: any failed fails them, else any
/// still running keeps them pending.
fn checks(rollup: &Value) -> Option<&'static str> {
    let runs = rollup.as_array().filter(|a| !a.is_empty())?;
    let mut pending = false;
    for run in runs {
        // A check run has a status and, once done, a conclusion; a commit status has a state.
        let done = run["status"].as_str().map_or(true, |s| s == "COMPLETED");
        let result = run["conclusion"].as_str().filter(|c| !c.is_empty()).or(run["state"].as_str()).unwrap_or("");
        match result {
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => return Some("failed"),
            "PENDING" | "EXPECTED" | "QUEUED" | "IN_PROGRESS" => pending = true,
            _ if !done => pending = true,
            _ => {}
        }
    }
    Some(if pending { "pending" } else { "passed" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_a_pull_request() {
        let pr = json!({
            "number": 22, "title": "feat: x", "url": "https://github.com/a/b/pull/22",
            "state": "OPEN", "isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
            "statusCheckRollup": [
                { "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS" },
                { "__typename": "CheckRun", "status": "IN_PROGRESS", "conclusion": "" },
            ],
        });
        let got = parse(&pr).unwrap();
        assert_eq!((got.number, got.state, got.review, got.checks), (22, "open", Some("required"), Some("pending")));

        let merged = json!({ "number": 3, "state": "MERGED", "isDraft": false, "reviewDecision": "", "statusCheckRollup": [] });
        let got = parse(&merged).unwrap();
        assert_eq!((got.state, got.review, got.checks), ("merged", None, None));
    }

    #[test]
    fn sums_up_checks() {
        let failed = json!([{ "status": "COMPLETED", "conclusion": "SUCCESS" }, { "state": "FAILURE" }]);
        assert_eq!(checks(&failed), Some("failed"));
        let passed = json!([{ "status": "COMPLETED", "conclusion": "SKIPPED" }, { "state": "SUCCESS" }]);
        assert_eq!(checks(&passed), Some("passed"));
        assert_eq!(checks(&json!([{ "state": "PENDING" }])), Some("pending"));
        assert_eq!(checks(&json!(null)), None);
    }
}
