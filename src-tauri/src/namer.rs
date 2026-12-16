//! Names the model picks: the branch a new session works on, what it branches
//! off, and session titles.
//!
//! Oak still never calls a model API. The question goes to the session's own
//! harness as a one-off call with no tools (`harness::ask`). The answer is a
//! suggestion: it is cleaned up, checked against the repository, and replaced
//! by a plain fallback when it is missing or unusable.

use serde_json::{json, Value};
use std::path::Path;

use crate::git;
use crate::harness::{self, Question};
use crate::remote::Machine;
use crate::store::Client;
use crate::util::{branch_name, prompt_subject, slugify, title_from};

/// How much of a prompt the model gets to read. The start says what the work is.
const PROMPT_CHARS: usize = 1500;
/// How many existing branches are listed for it.
const BRANCHES: usize = 40;

pub struct Named {
    pub branch: String,
    /// None when the repository has no branch to start from; git then uses HEAD.
    pub base: Option<String>,
    pub title: Option<String>,
    /// False when the harness gave no usable name and Oak made one from the prompt.
    pub by_model: bool,
}

fn excerpt(prompt: &str) -> String {
    let subject = prompt_subject(prompt).unwrap_or(prompt.trim());
    let mut text: String = subject.chars().take(PROMPT_CHARS).collect();
    if subject.chars().count() > PROMPT_CHARS {
        text.push('…');
    }
    text
}

fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().find(|l| !l.trim().is_empty())?;
    let line = line.trim().trim_matches(['"', '\'', '`']).trim_end_matches('.');
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = title_from(&line);
    (!title.is_empty()).then_some(title)
}

/// A name made from the prompt's first words, for when the model has none.
fn fallback_branch(prompt: &str, unique: &str) -> String {
    let subject = prompt_subject(prompt).unwrap_or(prompt);
    let words: Vec<&str> = subject.split_whitespace().take(5).collect();
    let mut slug = slugify(&words.join(" "));
    slug.truncate(40);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        format!("session-{unique}")
    } else {
        slug.to_string()
    }
}

/// Pick the branch for a session that starts with `prompt`, and the branch it
/// starts from. `unique` is a short id used only when a name cannot be made.
pub async fn branch(client: &Client, machine: &Machine, scratch: &Path, repo: &Path, prompt: &str, prefix: &str, unique: &str) -> Named {
    let branches = git::branches(machine, repo).await;
    let default = git::default_branch(machine, repo).await;
    let current = git::current_branch(machine, repo).await;

    let mut listing = String::new();
    for name in branches.iter().take(BRANCHES) {
        let mark = if Some(name) == default.as_ref() { " (default)" } else { "" };
        listing.push_str(&format!("- {name}{mark}\n"));
    }
    let start = default.as_deref().or(current.as_deref()).unwrap_or("HEAD");
    let naming = if prefix.is_empty() {
        "If the existing branches share a naming pattern, such as a \"feat/\" or \"fix/\" prefix, follow it."
    } else {
        "Do not add a prefix such as \"feat/\"; one is added for you."
    };
    let question = format!(
        "A user is about to start this task in a git repository:\n\n<task>\n{task}\n</task>\n\n\
         Existing branches, most recently used first:\n{listing}\n\
         Checked out now: {current}\n\n\
         Choose:\n\
         - branch: a new branch for this work. Two to five lowercase words joined by dashes, naming the change. \
         {naming} It must not be an existing branch.\n\
         - base: the existing branch the work starts from. Use \"{start}\" unless the task plainly builds on \
         another branch in the list.\n\
         - title: a title for the session, three to seven plain words, no quotes, no period at the end.",
        task = excerpt(prompt),
        current = current.as_deref().unwrap_or("(detached)"),
    );
    let schema = json!({
        "type": "object",
        "properties": {
            "branch": { "type": "string" },
            "base": { "type": "string" },
            "title": { "type": "string" },
        },
        "required": ["branch", "base", "title"],
        "additionalProperties": false,
    });
    let answer = harness::ask(&Question {
        client,
        machine,
        dir: scratch,
        system: "You name git branches for a coding tool. Answer with JSON only.",
        prompt: &question,
        schema: &schema,
    })
    .await
    .unwrap_or(Value::Null);

    let prefixed = |name: &str| if name.starts_with(prefix) { name.to_string() } else { format!("{prefix}{name}") };
    let suggested = prefixed(&branch_name(answer["branch"].as_str().unwrap_or(""), false));
    let by_model = git::valid_branch_name(machine, repo, &suggested).await && suggested.len() > prefix.len();
    let wanted = if by_model { suggested } else { prefixed(&fallback_branch(prompt, unique)) };

    // Never reuse a branch: the session gets its own.
    let mut name = wanted.clone();
    let mut n = 2;
    while git::branch_exists(machine, repo, &name).await {
        name = if n <= 20 { format!("{wanted}-{n}") } else { format!("{wanted}-{unique}") };
        n += 1;
    }

    let base = answer["base"]
        .as_str()
        .map(|b| b.trim().trim_start_matches("origin/").to_string())
        .filter(|b| branches.contains(b))
        .or(default)
        .or(current.filter(|c| branches.contains(c)));
    let title = answer["title"].as_str().and_then(clean_title);
    Named { branch: name, base, title, by_model }
}

/// A short title for a session that starts with `prompt`.
pub async fn title(client: &Client, machine: &Machine, scratch: &Path, prompt: &str) -> Option<String> {
    let question = format!(
        "Write a title for a coding session that starts with this request. Three to seven plain words, \
         no quotes, no period at the end.\n\n<request>\n{}\n</request>",
        excerpt(prompt),
    );
    let schema = json!({
        "type": "object",
        "properties": { "title": { "type": "string" } },
        "required": ["title"],
        "additionalProperties": false,
    });
    let answer = harness::ask(&Question {
        client,
        machine,
        dir: scratch,
        system: "You title coding sessions. Answer with JSON only.",
        prompt: &question,
        schema: &schema,
    })
    .await
    .ok()?;
    clean_title(answer["title"].as_str()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_tidied() {
        assert_eq!(clean_title("\"Add settings page.\"").as_deref(), Some("Add settings page"));
        assert_eq!(clean_title("  Fix   login\nsecond line").as_deref(), Some("Fix login"));
        assert_eq!(clean_title("  \n "), None);
    }

    #[test]
    fn fallback_names_come_from_the_prompt() {
        assert_eq!(fallback_branch("Fix the flaky login test on CI please now", "ab12"), "fix-the-flaky-login-test");
        assert_eq!(fallback_branch("/goal add a settings page", "ab12"), "add-a-settings-page");
        assert_eq!(fallback_branch("!!!", "ab12"), "session-ab12");
    }
}
