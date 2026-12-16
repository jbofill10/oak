use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// An ISO 8601 moment (`2026-11-30T11:00:00.576999+00:00`, `…Z`) in ms since
/// the epoch. None when the text is not one.
pub fn iso_ms(text: &str) -> Option<u64> {
    let (date, rest) = text.trim().split_once(['T', ' '])?;
    let mut ymd = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (ymd.next()??, ymd.next()??, ymd.next()??);
    // The offset starts at the first sign or Z after the time; without one it is UTC.
    let cut = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (time, zone) = rest.split_at(cut);
    let mut hms = time.splitn(3, ':');
    let hour = hms.next()?.parse::<i64>().ok()?;
    let minute = hms.next()?.parse::<i64>().ok()?;
    let seconds = hms.next().unwrap_or("0").parse::<f64>().ok()?;
    let offset_min = match zone.chars().next() {
        None | Some('Z') | Some('z') => 0,
        Some(sign) => {
            let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let (h, m) = (digits.get(..2)?.parse::<i64>().ok()?, digits.get(2..4).unwrap_or("0").parse::<i64>().ok()?);
            (h * 60 + m) * if sign == '-' { -1 } else { 1 }
        }
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    // Days since the epoch for a civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let ms = ((days * 86_400 + hour * 3600 + minute * 60 - offset_min * 60) as f64 + seconds) * 1000.0;
    (ms >= 0.0).then_some(ms as u64)
}

/// The runtime the headless daemon runs on, for tasks started off it.
#[cfg(not(feature = "desktop"))]
pub static RUNTIME: std::sync::OnceLock<tokio::runtime::Handle> = std::sync::OnceLock::new();

/// Run a task in the background: on the runtime of the caller when it has
/// one, else on the app's (or the daemon's).
pub fn spawn<F>(task: F)
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(task);
        return;
    }
    #[cfg(feature = "desktop")]
    {
        tauri::async_runtime::spawn(task);
    }
    #[cfg(not(feature = "desktop"))]
    {
        match RUNTIME.get() {
            Some(handle) => {
                handle.spawn(task);
            }
            None => eprintln!("oak: no runtime to run a task on"),
        }
    }
}

/// This machine's name on the network, or None when it has none.
#[cfg(feature = "desktop")]
pub fn hostname() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer outlives the call and its length is passed with it.
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0;
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..end]).trim().to_string();
        // "box.local" and "box.lan" are the same machine to the user.
        let name = name.split('.').next().unwrap_or_default().to_string();
        if ok && !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// A fingerprint of some bytes (64-bit FNV-1a). The same on every build and
/// machine, which tells two copies of a binary apart; not for security.
pub fn fingerprint(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Where Oak keeps its state. `OAK_DATA_DIR` overrides the default.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("OAK_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("oak");
    }
    home_dir().join(".local/share/oak")
}

/// Lowercase, dash-separated, safe for branch and directory names.
pub fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    out.chars().take(48).collect::<String>().trim_end_matches('-').to_string()
}

/// Short display title from the first line of a prompt.
pub fn title_from(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut title: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        title.push('…');
    }
    title
}

/// What a prompt is about: the prompt itself, or the arguments of a slash
/// command when they read like a request (`/goal fix the flaky test`).
pub fn prompt_subject(text: &str) -> Option<&str> {
    let text = text.trim();
    let subject = match text.strip_prefix('/') {
        Some(rest) => {
            let args = rest.split_once(char::is_whitespace).map(|(_, args)| args.trim()).unwrap_or("");
            if args.split_whitespace().count() < 3 {
                return None;
            }
            args
        }
        None => text,
    };
    (!subject.is_empty()).then_some(subject)
}

/// Reduce `input` to something git accepts as a branch name. With `prefix`
/// the result is the start of a name and keeps a separator at its end.
pub fn branch_name(input: &str, prefix: bool) -> String {
    let input = input.trim();
    let mut parts: Vec<String> = Vec::new();
    for raw in input.split('/') {
        let mut part = String::new();
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                part.push(ch);
            } else if ch == '.' || ch == '-' {
                // Git rejects "..", and doubled dashes only come from stripped characters.
                if !part.ends_with(ch) {
                    part.push(ch);
                }
            } else if !part.is_empty() && !part.ends_with('-') {
                part.push('-');
            }
        }
        let part = part.trim_matches(['-', '.']);
        let part = part.strip_suffix(".lock").unwrap_or(part);
        if !part.is_empty() {
            parts.push(part.to_string());
        }
    }
    let mut out = parts.join("/");
    out.truncate(60);
    let mut out = out.trim_end_matches(['-', '.', '/']).to_string();
    if prefix && !out.is_empty() {
        out.push(if input.ends_with('-') { '-' } else { '/' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_are_made_valid() {
        assert_eq!(branch_name("feat/settings-page", false), "feat/settings-page");
        assert_eq!(branch_name("  Fix the  login bug! ", false), "Fix-the-login-bug");
        assert_eq!(branch_name("refs..heads/-x-/.hidden/y.lock", false), "refs.heads/x/hidden/y");
        assert_eq!(branch_name("//", false), "");
        assert_eq!(branch_name("a".repeat(80).as_str(), false).len(), 60);
    }

    #[test]
    fn iso_moments_are_read_with_their_offset() {
        assert_eq!(iso_ms("1970-01-01T00:00:00Z"), Some(0));
        // 1796036400 is what the same reset reads as in epoch seconds.
        assert_eq!(iso_ms("2026-11-30T11:00:00.576999+00:00"), Some(1_796_036_400_576));
        assert_eq!(iso_ms("2026-11-30T08:00:00-03:00"), Some(1_796_036_400_000));
        assert_eq!(iso_ms("2026-11-30T12:30:00+0130"), Some(1_796_036_400_000));
        assert_eq!(iso_ms("2024-02-29T23:59:59Z"), Some(1_709_251_199_000));
        assert_eq!(iso_ms("2026-11-30 11:00"), Some(1_796_036_400_000));
        assert_eq!(iso_ms("next monday"), None);
        assert_eq!(iso_ms("2026-13-01T00:00:00Z"), None);
        assert_eq!(iso_ms(""), None);
    }

    #[test]
    fn fingerprints_are_fnv1a() {
        // The published FNV-1a 64 test vectors.
        assert_eq!(fingerprint(b""), "cbf29ce484222325");
        assert_eq!(fingerprint(b"a"), "af63dc4c8601ec8c");
        assert_eq!(fingerprint(b"foobar"), "85944171f73967e8");
    }

    #[test]
    fn prefixes_keep_a_separator() {
        assert_eq!(branch_name("sam", true), "sam/");
        assert_eq!(branch_name("sam/", true), "sam/");
        assert_eq!(branch_name("wip-", true), "wip-");
        assert_eq!(branch_name("  ", true), "");
    }

    #[test]
    fn subjects_skip_bare_commands() {
        assert_eq!(prompt_subject("fix it"), Some("fix it"));
        assert_eq!(prompt_subject("/goal fix the flaky test"), Some("fix the flaky test"));
        assert_eq!(prompt_subject("/model opus"), None);
        assert_eq!(prompt_subject("/compact"), None);
        assert_eq!(prompt_subject("   "), None);
    }
}
