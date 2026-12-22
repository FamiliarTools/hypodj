//! Feedback: the draft the person reads and edits in full, and the two hand-offs
//! (mailto, prefilled GitHub issue) that their OWN mail client or browser sends.
//! The app never transmits. Design: `docs/design/support-and-feedback.md`.
//!
//! The context is built from a closed set of fields - version, front end, daemon
//! protocol version, OS name, layout - and there is deliberately no field a server
//! URL, user name, library, queue or track could ride in on. The DJ's last actions
//! join the draft only when the person ticks the box, and then as the daemon's own
//! `PlanOutcome::render` sentences (the journal's `jdid`), which they see before
//! anything is sent.

use crate::support::copy;

/// The editor draft on disk: a file made exclusively (`O_EXCL`, so a pre-planted
/// file or symlink is refused, never followed), mode 0600, with an unpredictable
/// name, in `$XDG_RUNTIME_DIR` (per-user, 0700) when that is set and usable, else the
/// system temp dir. Removed when dropped, whatever the editor did.
#[derive(Debug)]
pub struct Draft {
    path: std::path::PathBuf,
}

impl Draft {
    /// Write `contents` to a fresh draft file in the per-user runtime dir (or temp dir).
    pub fn create(contents: &str) -> std::io::Result<Draft> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.is_absolute() && d.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        Self::create_in(&dir, contents)
    }

    /// As [`Draft::create`], in `dir`.
    pub fn create_in(dir: &std::path::Path, contents: &str) -> std::io::Result<Draft> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut last = None;
        for _ in 0..16 {
            let path = dir.join(format!("hypodj-feedback-{:016x}{:016x}.txt", random_u64(), random_u64()));
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
                Ok(mut f) => {
                    let draft = Draft { path };
                    // On a write failure `draft` drops and removes the empty file.
                    f.write_all(contents.as_bytes())?;
                    return Ok(draft);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("no free draft file name")))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The draft as the editor left it.
    pub fn read(&self) -> std::io::Result<String> {
        std::fs::read_to_string(&self.path)
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Eight unpredictable bytes: the kernel's entropy, else a clock-and-address mix
/// (the name only has to be hard to guess; `O_EXCL` is what makes a clash harmless).
fn random_u64() -> u64 {
    use std::io::Read;
    let mut b = [0u8; 8];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok() {
        return u64::from_le_bytes(b);
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    t ^ (&b as *const _ as u64).rotate_left(32) ^ u64::from(std::process::id())
}

/// URLs longer than this are truncated by mail clients and GitHub alike.
pub const URL_CAP: usize = 6_000;
/// How many journal entries the opt-in attaches.
pub const JOURNAL_LINES: usize = 5;

/// The text of the template's opt-in header line, after its `# [ ] ` box.
const ATTACH_LABEL: &str = "attach the DJ's last 5 actions";

/// The context lines the app fills in. Every field is public knowledge about the
/// software, never about the person's server or listening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub version: String,
    pub front_end: String,
    /// The daemon's MPD greeting version, or `None` when it was unreachable.
    pub daemon: Option<String>,
    pub os: String,
    /// Terminal size or window layout, e.g. `120x40`.
    pub layout: Option<String>,
}

impl Context {
    /// The OS name from `/etc/os-release` text (`NAME=`), else `fallback`.
    pub fn os_name(os_release: Option<&str>, fallback: &str) -> String {
        os_release
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("NAME="))
                    .map(|v| v.trim().trim_matches('"').to_string())
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    }

    /// The single context line of the draft.
    pub fn line(&self) -> String {
        let mut parts = vec![format!("hypodj {}", self.version), self.front_end.clone()];
        parts.push(match &self.daemon {
            Some(v) => format!("daemon {v}"),
            None => "daemon unreachable".to_string(),
        });
        parts.push(self.os.clone());
        if let Some(l) = &self.layout {
            parts.push(l.clone());
        }
        parts.join(" · ")
    }
}

/// The editable template: header, context, the journal opt-in box, the prompt.
pub fn template(ctx: &Context) -> String {
    format!(
        "{}\n{}\n{}\n{}\n\n",
        copy::DRAFT_HEADER,
        ctx.line(),
        copy::DRAFT_JOURNAL_BOX,
        copy::DRAFT_PROMPT
    )
}

/// What the person left in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edited {
    /// Every non-`#` line, trimmed at both ends.
    pub text: String,
    /// The journal box was ticked (`[x]` or `[X]`).
    pub attach_journal: bool,
}

impl Edited {
    /// True when the person wrote nothing beyond what the app filled in.
    pub fn is_untouched(&self, ctx: &Context) -> bool {
        let rest = self.text.replace(&ctx.line(), "").replace(copy::DRAFT_PROMPT, "");
        rest.trim().is_empty()
    }
}

pub fn parse_edited(saved: &str) -> Edited {
    // Only the header line itself ticks the box; a `[x]` in the body is text.
    let attach_journal = saved.lines().any(|l| {
        let l = l.trim();
        l.strip_prefix('#')
            .map(str::trim_start)
            .and_then(|r| r.strip_prefix("[x]").or_else(|| r.strip_prefix("[X]")))
            .is_some_and(|r| r.trim_start().starts_with(ATTACH_LABEL))
    });
    let text = saved
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    Edited { text, attach_journal }
}

/// The final text: the person's text, then the journal lines only if they chose
/// them, each scrubbed of paths and server addresses here so no front end can skip it. `journal` is the daemon's own sentences, newest first.
pub fn final_text(edited: &Edited, journal: &[String]) -> String {
    let mut s = edited.text.clone();
    if edited.attach_journal && !journal.is_empty() {
        s.push_str("\n\nThe DJ's last actions (newest first):\n");
        for l in journal.iter().take(JOURNAL_LINES) {
            s.push_str(&format!("- {}\n", scrub(l)));
        }
    }
    s
}

/// Replace every word of a journal line that could name the server or the
/// library on disk: anything with a scheme (`http://`, `https://`, any `://`),
/// an absolute or home path, or a `host:port`. Generic on purpose, so it holds
/// without knowing the configured server.
pub fn scrub(line: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for w in line.split(' ') {
        let t = w.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '<' | '>' | '[' | ']' | ',' | ';'));
        if t.starts_with('/') || t.starts_with("~/") {
            // A path may hold spaces: everything after its start is dropped.
            out.push("[redacted]");
            break;
        }
        let host_port = t.rsplit_once(':').is_some_and(|(h, port)| {
            !h.is_empty()
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                && h.bytes().any(|b| b.is_ascii_alphabetic() || b == b'.')
        });
        out.push(if t.contains("://") || host_port { "[redacted]" } else { w });
    }
    out.join(" ")
}

/// RFC 3986 percent-encoding of everything but the unreserved set.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `prefix` + encoded `body`, shortened on a char boundary with a visible cut
/// line so the whole URL stays within [`URL_CAP`].
fn capped(prefix: String, body: &str) -> String {
    let full = encode(body);
    if prefix.len() + full.len() <= URL_CAP {
        return prefix + &full;
    }
    let tail = encode(&format!("\n\n{}", copy::CUT));
    let room = URL_CAP.saturating_sub(prefix.len() + tail.len());
    let mut kept = String::new();
    let mut used = 0;
    for c in body.chars() {
        let e = encode(c.encode_utf8(&mut [0; 4]));
        if used + e.len() > room {
            break;
        }
        used += e.len();
        kept.push_str(&e);
    }
    prefix + &kept + &tail
}

pub fn mailto_url(text: &str) -> String {
    capped(
        format!("mailto:{}?subject={}&body=", copy::MAIL_TO, encode(copy::MAIL_SUBJECT)),
        text,
    )
}

pub fn issue_url(text: &str) -> String {
    capped(
        format!(
            "https://github.com/{}/issues/new?title={}&body=",
            copy::ISSUE_REPO,
            encode(copy::ISSUE_TITLE)
        ),
        text,
    )
}

/// The hand-off URL `url` (from [`mailto_url`] or [`issue_url`]) dropped part of
/// `text` to stay under [`URL_CAP`]. Only then does a front end offer to copy the
/// full text, and only when the person asks for it.
pub fn is_cut(url: &str, text: &str) -> bool {
    !url.ends_with(&encode(text))
}

#[cfg(test)]
mod tests {
    #[test]
    fn draft_is_private_exclusive_and_removed_on_drop() {
        use super::Draft;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hypodj-draft-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = Draft::create_in(&dir, "hello").unwrap();
        let b = Draft::create_in(&dir, "other").unwrap();
        assert_ne!(a.path(), b.path());
        assert_eq!(a.read().unwrap(), "hello");
        let mode = std::fs::metadata(a.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // A pre-planted symlink at a name is never followed (create_new refuses it).
        let target = dir.join("victim");
        std::fs::write(&target, "keep").unwrap();
        let link = dir.join("planted");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let r = std::fs::OpenOptions::new().write(true).create_new(true).open(&link);
        assert!(r.is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        let (pa, pb) = (a.path().to_path_buf(), b.path().to_path_buf());
        drop(a);
        drop(b);
        assert!(!pa.exists() && !pb.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }


    #[test]
    fn final_text_scrubs_every_attached_journal_line() {
        // djc once passed raw journal lines here; the scrub now lives in the
        // one function every front end must call.
        let e = Edited { text: "hi".into(), attach_journal: true };
        let line = "queued 3 songs from /home/u/Music/private and https://nd.example.net:4533/rest".to_string();
        let out = final_text(&e, &[line, "played nd.example.net:4533 radio".into()]);
        assert!(!out.contains("/home/"), "{out}");
        assert!(!out.contains("example.net"), "{out}");
        assert!(out.contains("- queued 3 songs from [redacted]"), "{out}");
    }
    use super::*;

    const SERVER: &str = "https://navidrome.example.net:4533";

    fn ctx() -> Context {
        Context {
            version: "0.31.0+12".into(),
            front_end: "djc".into(),
            daemon: Some("0.24.0".into()),
            os: Context::os_name(Some("NAME=NixOS\nID=nixos\n"), "linux"),
            layout: Some("120x40".into()),
        }
    }

    fn untouched() -> String {
        template(&ctx())
    }

    #[test]
    fn context_line_has_the_five_fields() {
        assert_eq!(ctx().line(), "hypodj 0.31.0+12 · djc · daemon 0.24.0 · NixOS · 120x40");
        let c = Context { daemon: None, layout: None, ..ctx() };
        assert_eq!(c.line(), "hypodj 0.31.0+12 · djc · daemon unreachable · NixOS");
        assert_eq!(Context::os_name(None, "linux"), "linux");
        assert_eq!(Context::os_name(Some("NAME=\"Arch Linux\""), "linux"), "Arch Linux");
    }

    /// The default draft, every rendering of it, and both URLs never carry the
    /// server URL or any journal line, whatever is in the environment.
    #[test]
    fn draft_never_contains_the_server_url_or_journal_by_default() {
        let journal = vec!["played Track From The Library by Someone".to_string()];
        let saved = untouched().replace(copy::DRAFT_PROMPT, "it skipped twice");
        let e = parse_edited(&saved);
        assert!(!e.attach_journal);
        let text = final_text(&e, &journal);
        for out in [untouched(), text.clone(), mailto_url(&text), issue_url(&text)] {
            assert!(!out.contains("navidrome"), "{out}");
            assert!(!out.contains("4533"), "{out}");
            assert!(!out.contains("Track From The Library"), "{out}");
            assert!(!out.contains("Track%20From"), "{out}");
        }
    }

    #[test]
    fn ticked_box_attaches_at_most_five_journal_lines() {
        let saved = untouched().replace("# [ ]", "# [x]") + "the fade was abrupt\n";
        let e = parse_edited(&saved);
        assert!(e.attach_journal);
        let journal: Vec<String> = (1..=8).map(|i| format!("action {i}")).collect();
        let t = final_text(&e, &journal);
        assert!(t.contains("- action 5\n") && !t.contains("action 6"), "{t}");
        assert!(t.starts_with("hypodj 0.31.0+12"), "{t}");
        assert!(!t.contains('#'), "comment lines are stripped: {t}");
    }

    #[test]
    fn untouched_draft_is_detected() {
        assert!(parse_edited(&untouched()).is_untouched(&ctx()));
        let saved = untouched() + "hello\n";
        assert!(!parse_edited(&saved).is_untouched(&ctx()));
    }

    #[test]
    fn urls_are_encoded() {
        let m = mailto_url("a b&c=d\né");
        assert_eq!(
            m,
            "mailto:hello@familiartools.tech?subject=HypoDJ%20feedback&body=a%20b%26c%3Dd%0A%C3%A9"
        );
        let g = issue_url("x");
        assert_eq!(g, "https://github.com/FamiliarTools/hypodj/issues/new?title=Feedback&body=x");
    }

    #[test]
    fn long_bodies_are_capped_with_a_visible_cut() {
        let long = "é".repeat(10_000);
        for u in [mailto_url(&long), issue_url(&long)] {
            assert!(u.len() <= URL_CAP, "{}", u.len());
            assert!(u.ends_with(&encode(&format!("\n\n{}", copy::CUT))));
            // Cut on a whole char: every %C3 is followed by its %A9.
            assert_eq!(u.matches("%C3").count(), u.matches("%A9").count());
        }
        assert!(!mailto_url("short").contains(&encode(copy::CUT)));
    }

    #[test]
    fn is_cut_only_when_the_url_dropped_text() {
        let long = "word ".repeat(3_000);
        for (u, t) in [(mailto_url(&long), &long), (issue_url(&long), &long)] {
            assert!(is_cut(&u, t));
        }
        for t in ["short", "", "a line\nand (cut here, paste the rest)"] {
            assert!(!is_cut(&mailto_url(t), t), "{t}");
            assert!(!is_cut(&issue_url(t), t), "{t}");
        }
    }
}

#[cfg(test)]
mod rev51 { use super::*;
 #[test] fn rev51_a_body_checkbox_does_not_attach_the_journal(){
  let saved="# [ ] attach the DJ's last 5 actions\nWhat happened:\n[x] skip worked\n[ ] fade was abrupt\n";
  let e=parse_edited(saved); assert!(!e.attach_journal,"journal attached without ticking the box"); } }
