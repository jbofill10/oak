//! What an agent is doing, told from the tool calls it makes: writing code,
//! testing, reviewing, opening a pull request, merging it or building. The
//! sidebar shows it next to what git and the forge say of the session's branch.
//!
//! It is a guess from the command line, so it only names the plain forms of
//! the commands. A call it cannot place leaves the last stage standing.

use serde_json::Value;

/// Every stage, by the name the interface knows it by.
const STAGES: [&str; 6] = ["dev", "test", "review", "pr", "merge", "build"];

/// The stage a name stands for, such as one read back from disk.
pub fn named(name: &str) -> Option<&'static str> {
    STAGES.into_iter().find(|stage| *stage == name)
}

/// The stage one tool call puts the agent in, or None when it says nothing.
/// `tool` is the harness's tool name, `input` its arguments.
pub fn of_call(tool: &str, input: &Value) -> Option<&'static str> {
    match tool {
        "Bash" => input["command"].as_str().and_then(of_command),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Some("dev"),
        "Skill" => {
            let skill = input["skill"].as_str().unwrap_or_default().to_ascii_lowercase();
            (skill.contains("review") || skill.contains("simplify")).then_some("review")
        }
        "Agent" | "Task" => {
            let about = format!(
                "{} {}",
                input["subagent_type"].as_str().unwrap_or_default(),
                input["description"].as_str().unwrap_or_default()
            )
            .to_ascii_lowercase();
            about.contains("review").then_some("review")
        }
        _ => None,
    }
}

/// The stage a shell command puts the agent in. Of several commands chained
/// together, the last one that says something wins.
pub fn of_command(command: &str) -> Option<&'static str> {
    command
        .split(['\n', ';', '&', '|'])
        .filter_map(|part| of_simple(&words(part)))
        .next_back()
}

/// The words of one simple command: quotes dropped, a path reduced to its
/// file name, and leading variable assignments and wrappers skipped.
fn words(part: &str) -> Vec<String> {
    const WRAPPERS: [&str; 9] = ["sudo", "env", "nohup", "setsid", "time", "timeout", "exec", "command", "npx"];
    let mut out: Vec<String> = Vec::new();
    for raw in part.split_whitespace() {
        let raw = raw.trim_matches(|c| c == '"' || c == '\'' || c == '(' || c == ')');
        if raw.is_empty() {
            continue;
        }
        let word = raw.rsplit('/').next().unwrap_or(raw);
        if out.is_empty() {
            // Before the command itself: `FOO=1`, `sudo`, `timeout 600`.
            let assignment = raw.contains('=') && !raw.starts_with('-');
            let duration = word.chars().next().is_some_and(|c| c.is_ascii_digit());
            if assignment || duration || WRAPPERS.contains(&word) {
                continue;
            }
        }
        out.push(word.to_string());
    }
    // A shell that runs a script inline: `bash -lc 'cargo build'`.
    if matches!(out.first().map(String::as_str), Some("sh" | "bash" | "zsh")) && out.get(1).is_some_and(|w| w.starts_with('-')) {
        out.drain(..2);
    }
    out
}

fn of_simple(words: &[String]) -> Option<&'static str> {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    // Only the command itself counts, so `grep 'cargo build'` is no build.
    let starts = |prefix: &[&str]| w.len() >= prefix.len() && w[..prefix.len()] == *prefix;
    if starts(&["gh", "pr", "create"]) {
        return Some("pr");
    }
    if starts(&["gh", "pr", "merge"]) {
        return Some("merge");
    }
    // Scripts named for what they do.
    if let Some(first) = w.first() {
        if first.ends_with(".sh") && (first.contains("install") || first.contains("build") || first.contains("release")) {
            return Some("build");
        }
        if first.ends_with(".sh") && first.contains("test") {
            return Some("test");
        }
    }
    const TEST: [&[&str]; 12] = [
        &["cargo", "test"],
        &["cargo", "nextest"],
        &["npm", "test"],
        &["npm", "run", "test"],
        &["pnpm", "test"],
        &["yarn", "test"],
        &["bun", "test"],
        &["go", "test"],
        &["vitest"],
        &["jest"],
        &["pytest"],
        &["playwright", "test"],
    ];
    const BUILD: [&[&str]; 11] = [
        &["cargo", "build"],
        &["cargo", "install"],
        &["tauri", "build"],
        &["npm", "run", "build"],
        &["pnpm", "build"],
        &["pnpm", "run", "build"],
        &["yarn", "build"],
        &["vite", "build"],
        &["go", "build"],
        &["docker", "build"],
        &["make"],
    ];
    if TEST.iter().any(|run| starts(run)) {
        return Some("test");
    }
    if BUILD.iter().any(|run| starts(run)) {
        return Some("build");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commands() {
        assert_eq!(of_command("gh pr create --title x --body y"), Some("pr"));
        assert_eq!(of_command("git push -u origin b && gh pr create -t x"), Some("pr"));
        assert_eq!(of_command("gh pr merge 22 --squash --subject \"x (#22)\" --body \"\""), Some("merge"));
        assert_eq!(of_command("gh pr view 22 --json state"), None);
        assert_eq!(of_command("cd src-tauri && cargo test 2>&1 | tail -20"), Some("test"));
        assert_eq!(of_command("PATH=/x/bin:$PATH cargo build --release"), Some("build"));
        assert_eq!(of_command("~/.rustup/toolchains/stable/bin/cargo build"), Some("build"));
        assert_eq!(of_command("npx tauri build --debug --no-bundle"), Some("build"));
        assert_eq!(of_command("npm run build"), Some("build"));
        assert_eq!(of_command("make -j4"), Some("build"));
        assert_eq!(of_command("echo make it so"), None);
        assert_eq!(of_command("setsid nohup bash -c \"./scripts/install.sh >> /tmp/l 2>&1; echo done\" >/dev/null &"), Some("build"));
        assert_eq!(of_command("/usr/bin/bash -lc 'cargo test -q'"), Some("test"));
        assert_eq!(of_command("cargo build && cargo test"), Some("test"));
        assert_eq!(of_command("git status && ls"), None);
        assert_eq!(of_command("grep -rn 'cargo build' docs"), None);
    }

    #[test]
    fn calls() {
        assert_eq!(of_call("Edit", &json!({ "file_path": "/a" })), Some("dev"));
        assert_eq!(of_call("Skill", &json!({ "skill": "code-review", "args": "high" })), Some("review"));
        assert_eq!(of_call("Skill", &json!({ "skill": "conventional-commit" })), None);
        assert_eq!(of_call("Agent", &json!({ "description": "Review the diff", "prompt": "…" })), Some("review"));
        assert_eq!(of_call("Agent", &json!({ "description": "Find callers", "prompt": "review nothing" })), None);
        assert_eq!(of_call("Bash", &json!({ "command": "gh pr merge 3 --squash" })), Some("merge"));
        assert_eq!(of_call("Read", &json!({ "file_path": "/a" })), None);
    }
}
