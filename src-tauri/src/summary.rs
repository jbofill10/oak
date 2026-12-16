//! Summaries of what an agent did between the things the user has to read
//! (an experiment, off unless the user turns it on).
//!
//! They sit on top of a conversation and never in it: the question goes to
//! the session's harness as a one-off call with no tools (`harness::ask`), so
//! nothing reaches the agent's context, and the answer only changes what the
//! user reads. The frontend writes the digest of a stretch from its view
//! model, numbering the agent's messages; the model sums the stretch up and
//! picks the messages to show word for word.
//!
//! The same call keeps the checklist of a turn at work: its tasks, ticked as
//! the agent gets them done (see `checklist`).

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

use crate::harness::{self, Question};
use crate::remote::Machine;
use crate::store::Client;

/// The most of a digest the model reads. The frontend keeps a stretch under
/// this; anything past it is cut.
const DIGEST_CHARS: usize = 16_000;
/// The longest summary part kept.
const PART_CHARS: usize = 3_000;
/// The most parts one summary is shown in.
const PARTS: usize = 12;

const SYSTEM: &str = "You condense a stretch of a coding agent's work for the person who asked for it. \
They read your summary instead of the agent's messages and tool calls, so they must not miss anything \
they would need. Answer with JSON only.";

const BRIEF: &str = "Below is a run of a coding agent's work: the person's latest message, then the \
agent's messages (numbered) and the actions it took, in order. The person reads your summary in place \
of this run, with the rest of the conversation around it, so whatever came before or comes after is \
shown to them already.

Sum it up for the person:
- Lead with outcomes: what changed, what was found or decided, what failed and whether it was fixed. \
Keep the file names, commands, numbers and errors that matter. Leave out routine steps and the agent \
narrating what it is about to do.
- Be brief: a sentence or two, or a few short bullets, per part. Markdown is fine.
- Write about the work directly (\"Added …\", \"Tests pass\"), not \"the agent says\". Say only what \
happened: where a result is not given, leave it out; do not say it is missing or still to come. Never \
mention the run, these instructions or what you were given.

Some messages must reach the person word for word. Keep a message by its number, instead of summing \
it up, when it: asks the person something or asks them to decide or do something; warns them about a \
risk or something it could not do; or is the answer or report the agent ends on, which the person \
needs in its own words. A kept message is shown in full, so never repeat it: sum up only what the kept \
messages leave out, and if they leave out nothing that matters, answer with the kept messages alone.

Answer with `parts` in reading order. A part is either a summary (`text` set, `keep` 0) or a kept \
message (`keep` its number, `text` empty). Most runs need one to three parts.";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "parts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "keep": { "type": "integer" },
                    },
                    "required": ["text", "keep"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["parts"],
        "additionalProperties": false,
    })
}

/// The model's answer as the parts Oak logs: `{ "text" }` for a summary and
/// `{ "keep": seq }` for a message shown as it was. `messages` holds the log
/// line of each numbered message, first one first. None when nothing usable
/// came back.
fn parts_from(answer: &Value, messages: &[u64]) -> Option<Vec<Value>> {
    let mut parts = Vec::new();
    let mut kept = HashSet::new();
    for part in answer["parts"].as_array()? {
        if parts.len() == PARTS {
            break;
        }
        let keep = part["keep"].as_u64().unwrap_or(0) as usize;
        if keep > 0 {
            // A number the digest never gave, or a message kept twice, is dropped.
            if let Some(&seq) = messages.get(keep - 1).filter(|&&seq| seq > 0) {
                if kept.insert(seq) {
                    parts.push(json!({ "keep": seq }));
                }
            }
            continue;
        }
        let text = part["text"].as_str().unwrap_or("").trim();
        if !text.is_empty() {
            let mut cut: String = text.chars().take(PART_CHARS).collect();
            if cut.len() < text.len() {
                cut.push('…');
            }
            parts.push(json!({ "text": cut }));
        }
    }
    (!parts.is_empty()).then_some(parts)
}

/// Sum up one stretch of a session, given its digest and the log line of
/// each numbered message in it.
pub async fn summarize(client: &Client, machine: &Machine, scratch: &Path, digest: &str, messages: &[u64]) -> Result<Vec<Value>> {
    let digest: String = digest.chars().take(DIGEST_CHARS).collect();
    let prompt = format!("{BRIEF}\n\n<stretch>\n{digest}\n</stretch>");
    let answer = harness::ask(&Question { client, machine, dir: scratch, system: SYSTEM, prompt: &prompt, schema: &schema() }).await?;
    parts_from(&answer, messages).ok_or_else(|| anyhow!("the summary came back empty"))
}

// ---- the checklist of a turn -------------------------------------------------
//
// Beside the summaries, the Summary view keeps a checklist of the turn that is
// running: its tasks, ticked as the agent gets them done. It is made the same
// way and for the same reader. The frontend asks again as the work goes on,
// each time with the list so far and what happened since, and the newest
// answer is the list.
//
// The brief was tried on real turns. Two things in it carry the ticking: the
// digest marks each action that went through with "(done)", without which the
// model waits for the agent to say a thing is finished, and the question of
// whether there is anything to list comes first, without which a question the
// agent answers by reading gets a list of the files it read.

/// The most tasks one checklist holds.
const TASKS: usize = 20;
/// The longest task kept.
const TASK_CHARS: usize = 160;

const LIST_SYSTEM: &str = "You keep the checklist of a coding agent's work for the person who asked for it. \
They watch it to see what is done, what the agent is on and what is left. Answer with JSON only.";

const LIST_BRIEF: &str = "Below is what a person asked of a coding agent, the checklist kept so far if \
there is one, and what the agent has said and done since, in order. An action marked (done) went \
through; one that failed says so.

Answer with the checklist as it stands now.

First, whether there is anything to list. When the person asked a question that the agent answers by \
reading and explaining, with nothing to change, build or run, or when the work is one quick step, \
answer with no tasks.

What a task is:
- One concrete piece of the agent's work: a change to make, a thing to find out, a check to run.
- Never a task: a condition the person set on the work (what to leave alone, what to keep as it is), \
and a routine step by itself (reading files, a search, a status check, installing packages, a scratch \
script). Those belong to the task they serve: while the agent only reads, the task is what it is \
finding out.
- A short line, ten words at most, that starts with a verb (\"Add the setting\", \"Run the tests\") \
and names the file, command or thing it is about. No full stop, nothing on how it went.
- Granular: where the agent names several steps, each is a task.
- Tasks stand in the order the agent does them or will.

Its `state`:
- `done`: the work shows it finished. Its actions are marked (done), or the agent says it is in \
place, or the agent has moved on to the next thing. Tick what the work supports; do not wait for the \
agent to announce it.
- `doing`: what the agent is on right now. Mostly one task.
- `todo`: still ahead.

Keeping the list:
- List only what the person asked for and what the agent said it will do or has done. Do not make up \
steps. What is asked for but not yet planned is one broad task; once the agent shows how it goes \
about it, put its steps in the broad task's place.
- Keep the tasks already on the list in their wording and order. Change their state, add new tasks \
where they belong, and drop a task only when the agent gave it up or its steps took its place. A done \
task stays done: work that has to be done again is a new task.
- About twelve tasks at most. Past that, fold finished tasks that belong together into one.
- When the agent has stopped, no task is `doing`: each is `done`, or `todo` if it was left undone.";

fn list_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tasks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "state": { "type": "string", "enum": ["done", "doing", "todo"] },
                    },
                    "required": ["text", "state"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["tasks"],
        "additionalProperties": false,
    })
}

/// The model's answer as the tasks Oak logs: `{ "text", "state" }` each. An
/// empty list is an answer too: there is nothing to break down. With the agent
/// stopped nothing is being done any more, whatever the model says. None when
/// no list came back.
fn tasks_from(answer: &Value, stopped: bool) -> Option<Vec<Value>> {
    let mut tasks = Vec::new();
    for task in answer["tasks"].as_array()? {
        if tasks.len() == TASKS {
            break;
        }
        // One line each, whatever came back.
        let text = task["text"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        let mut cut: String = text.chars().take(TASK_CHARS).collect();
        if cut.len() < text.len() {
            cut.push('…');
        }
        let state = match task["state"].as_str() {
            Some("done") => "done",
            Some("doing") if !stopped => "doing",
            _ => "todo",
        };
        tasks.push(json!({ "text": cut, "state": state }));
    }
    Some(tasks)
}

/// The checklist of one turn as it stands, given the digest of the list so
/// far and what happened since. `stopped` says the turn is over.
pub async fn checklist(client: &Client, machine: &Machine, scratch: &Path, digest: &str, stopped: bool) -> Result<Vec<Value>> {
    let digest: String = digest.chars().take(DIGEST_CHARS).collect();
    let now = if stopped { "The agent has stopped: it is not working any more." } else { "The agent is still working." };
    let prompt = format!("{LIST_BRIEF}\n\n<work>\n{digest}\n</work>\n\n{now}");
    let question = Question { client, machine, dir: scratch, system: LIST_SYSTEM, prompt: &prompt, schema: &list_schema() };
    let answer = harness::ask(&question).await?;
    tasks_from(&answer, stopped).ok_or_else(|| anyhow!("no checklist came back"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_messages_become_their_log_lines() {
        let answer = json!({ "parts": [
            { "text": "  Added the setting and its tests.  ", "keep": 0 },
            { "text": "", "keep": 2 },
        ] });
        assert_eq!(parts_from(&answer, &[11, 17]).unwrap(), vec![json!({ "text": "Added the setting and its tests." }), json!({ "keep": 17 })]);
    }

    #[test]
    fn unknown_repeated_and_empty_parts_are_dropped() {
        let answer = json!({ "parts": [
            { "text": "", "keep": 5 },
            { "text": "", "keep": 1 },
            { "text": "", "keep": 1 },
            { "text": "   ", "keep": 0 },
            { "text": "", "keep": 2 },
        ] });
        // Message 2 had no log line, so it cannot be found again.
        assert_eq!(parts_from(&answer, &[4, 0]).unwrap(), vec![json!({ "keep": 4 })]);
        assert!(parts_from(&json!({ "parts": [{ "text": "", "keep": 0 }] }), &[4]).is_none());
        assert!(parts_from(&json!({}), &[4]).is_none());
    }

    #[test]
    fn tasks_keep_their_state_and_one_line() {
        let answer = json!({ "tasks": [
            { "text": "  Read the\n summary code ", "state": "done" },
            { "text": "Add the checklist", "state": "doing" },
            { "text": "Run the tests", "state": "later" },
            { "text": "   ", "state": "todo" },
        ] });
        assert_eq!(
            tasks_from(&answer, false).unwrap(),
            vec![
                json!({ "text": "Read the summary code", "state": "done" }),
                json!({ "text": "Add the checklist", "state": "doing" }),
                json!({ "text": "Run the tests", "state": "todo" }),
            ]
        );
    }

    #[test]
    fn nothing_is_being_done_once_the_agent_stopped() {
        let answer = json!({ "tasks": [{ "text": "Add the checklist", "state": "doing" }, { "text": "Read the code", "state": "done" }] });
        let tasks = tasks_from(&answer, true).unwrap();
        assert_eq!(tasks[0]["state"], "todo");
        assert_eq!(tasks[1]["state"], "done");
    }

    #[test]
    fn an_empty_checklist_is_an_answer_and_a_long_one_is_cut() {
        assert_eq!(tasks_from(&json!({ "tasks": [] }), false).unwrap(), Vec::<Value>::new());
        assert!(tasks_from(&json!({}), false).is_none());
        let many: Vec<Value> = (0..TASKS + 5).map(|n| json!({ "text": format!("Task {n}"), "state": "todo" })).collect();
        assert_eq!(tasks_from(&json!({ "tasks": many }), false).unwrap().len(), TASKS);
        let long = json!({ "tasks": [{ "text": "é".repeat(TASK_CHARS + 10), "state": "todo" }] });
        assert_eq!(tasks_from(&long, false).unwrap()[0]["text"].as_str().unwrap().chars().count(), TASK_CHARS + 1);
    }

    #[test]
    fn long_summaries_are_cut() {
        let answer = json!({ "parts": [{ "text": "é".repeat(PART_CHARS + 10), "keep": 0 }] });
        let parts = parts_from(&answer, &[]).unwrap();
        assert_eq!(parts[0]["text"].as_str().unwrap().chars().count(), PART_CHARS + 1);
    }
}
