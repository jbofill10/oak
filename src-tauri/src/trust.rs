//! Whether the user trusts the folder a conversation works in.
//!
//! A harness that keeps such a record (Claude Code) asks about a folder in
//! its terminal, the first time it is started there. Under Oak it has no
//! terminal to ask in: it starts anyway and leaves out the parts of the
//! folder's setup that run or allow something (a helper script of an MCP
//! server, permission rules), saying so beside its protocol. Oak asks in the
//! harness's place, in the conversation that was told, and has the harness
//! record a yes itself (`harness::trust`).
//!
//! Where a conversation stands is kept in its log, which is how it reads the
//! same after a restart and on every client:
//!   oak `trust_ask` {directory, held}: the harness held something back;
//!   in `trust_answer` {trusted, directory}: what the user said;
//!   oak `trust_recorded` {directory, recorded, restart?, error?}: whether
//!     the harness took a yes.
//! A question is one process's: a harness started later says again what it
//! holds back, so `process` `started` withdraws a question still open. A no
//! is the conversation's, and stands. The interface follows the same events
//! (reducer.ts).

use serde_json::{json, Value};

/// Where a conversation stands on trusting its folder.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub enum Standing {
    /// Its harness has held nothing back.
    #[default]
    Unasked,
    /// The user is being asked.
    Asked,
    /// The user said no: nothing asks again in this conversation.
    Declined,
    /// The harness has recorded the folder as trusted.
    Trusted,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Trust {
    pub standing: Standing,
    /// The folder the harness keeps trust for: a repository's root for
    /// everything in it, its worktrees included.
    pub directory: Option<String>,
    /// What the harness said it held back, one line each.
    pub held: Vec<String>,
}

impl Trust {
    /// Follow one logged event of the conversation.
    pub fn note(&mut self, kind: &str, data: &Value) {
        match (kind, data["type"].as_str().unwrap_or_default()) {
            ("oak", "trust_ask") => {
                if self.standing != Standing::Declined {
                    self.standing = Standing::Asked;
                }
                self.directory = data["directory"].as_str().map(str::to_string);
                self.held = data["held"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(str::to_string)).collect();
            }
            ("in", "trust_answer") if data["trusted"] == false => self.standing = Standing::Declined,
            ("oak", "trust_recorded") if data["recorded"] == true => {
                self.standing = Standing::Trusted;
                self.held.clear();
            }
            ("oak", "process") if data["state"] == "started" && self.standing == Standing::Asked => {
                self.standing = Standing::Unasked;
                self.held.clear();
            }
            _ => {}
        }
    }

    /// The event to log when the harness says it held `held` back for want
    /// of trust in `directory`. None when the log says so already, or the
    /// user has said no.
    pub fn report(&self, directory: Option<&str>, held: &str) -> Option<Value> {
        let held = held.trim();
        if held.is_empty() || self.standing == Standing::Declined {
            return None;
        }
        let directory = directory.or(self.directory.as_deref());
        // What it holds back comes a line at a time: one question lists them all.
        let same = self.standing == Standing::Asked && self.directory.as_deref() == directory;
        let mut all = if same { self.held.clone() } else { Vec::new() };
        if all.iter().any(|h| h == held) {
            return None;
        }
        all.push(held.to_string());
        Some(json!({ "type": "trust_ask", "directory": directory, "held": all }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Log what the harness reported, as the hub does.
    fn told(trust: &mut Trust, directory: Option<&str>, held: &str) -> bool {
        match trust.report(directory, held) {
            Some(event) => {
                trust.note("oak", &event);
                true
            }
            None => false,
        }
    }

    #[test]
    fn what_a_harness_holds_back_is_one_question() {
        let mut trust = Trust::default();
        assert!(told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run"));
        assert!(told(&mut trust, Some("/repo"), "Ignoring 1 permissions.allow entry from .claude/settings.json"));
        assert_eq!(trust.standing, Standing::Asked);
        assert_eq!(trust.directory.as_deref(), Some("/repo"));
        assert_eq!(trust.held.len(), 2);
        // Said again, as when Oak attaches to the harness anew, it is not logged again.
        assert!(!told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run"));
        // A line that names no folder is about the one already asked about.
        assert!(told(&mut trust, None, "MCP server 'wiki': headersHelper not run"));
        assert_eq!((trust.directory.as_deref(), trust.held.len()), (Some("/repo"), 3));
        assert!(!told(&mut trust, None, "  "));
    }

    #[test]
    fn a_yes_the_harness_recorded_settles_it_and_a_refusal_asks_on() {
        let mut trust = Trust::default();
        told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run");
        trust.note("in", &json!({ "type": "trust_answer", "trusted": true, "directory": "/repo" }));
        // Until the harness has it on record, the question stands.
        assert_eq!(trust.standing, Standing::Asked);
        trust.note("oak", &json!({ "type": "trust_recorded", "directory": "/repo", "recorded": false, "error": "no" }));
        assert_eq!(trust.standing, Standing::Asked);
        trust.note("oak", &json!({ "type": "trust_recorded", "directory": "/repo", "recorded": true }));
        assert_eq!((trust.standing, trust.held.len()), (Standing::Trusted, 0));
        // A harness that still holds something back afterwards is asked about again.
        assert!(told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run"));
        assert_eq!(trust.standing, Standing::Asked);
    }

    #[test]
    fn a_question_is_one_process_s_and_a_no_is_the_conversation_s() {
        let mut trust = Trust::default();
        told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run");
        // The next harness says again what it holds back, if it still does.
        trust.note("oak", &json!({ "type": "process", "state": "started" }));
        assert_eq!((trust.standing, trust.held.len()), (Standing::Unasked, 0));
        assert!(told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run"));

        trust.note("in", &json!({ "type": "trust_answer", "trusted": false, "directory": "/repo" }));
        assert_eq!(trust.standing, Standing::Declined);
        trust.note("oak", &json!({ "type": "process", "state": "started" }));
        assert!(!told(&mut trust, Some("/repo"), "MCP server 'tracker': headersHelper not run"));
        assert_eq!(trust.standing, Standing::Declined);
        // Only the user's own events count as theirs.
        let mut other = Trust::default();
        other.note("oak", &json!({ "type": "trust_answer", "trusted": false }));
        assert_eq!(other.standing, Standing::Unasked);
    }
}
