//! `djc support [done|undo]` and `djc feedback`: the Support page, the honour
//! system flag, and the feedback draft. Design: docs/design/support-and-feedback.md.
//!
//! Intercepted BEFORE `route()` like `journal`: route knows neither verb, and a
//! request for money or a message must never reach the NL translator. `support`
//! needs no daemon at all; `feedback` asks the daemon only for its greeting version
//! and, when the person ticks the box, the journal. djc never prints the one
//! unasked mention: a CLI run is a task, not a resting moment.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use hypodj_client::config::Env;
use hypodj_client::feedback::{self, Context};
use hypodj_client::model::parse_journal;
use hypodj_client::mpd::MpdConn;
use hypodj_client::support::{self, copy, Day};

const USAGE: &str = "\
usage:
  djc support        what supporting HypoDJ pays for, with the links
  djc support done   you already support it: say thanks and stop asking
  djc support undo   forget that
  djc feedback       write feedback in $EDITOR, then send it by mail or GitHub
";

fn env_get(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn today() -> Day {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Day::from_unix_secs(secs)
}

fn path() -> Result<PathBuf, String> {
    support::state_path(&Env { get: &env_get })
        .ok_or_else(|| "neither XDG_STATE_HOME nor HOME is set".to_string())
}

/// Run `djc support ...`. `words` follow the leading `support`. False on error.
pub fn run(words: &[String]) -> bool {
    let p = match path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("djc: {e}");
            return false;
        }
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (result, msg) = match words.as_slice() {
        [] => {
            let st = support::update(&p, today(), |_| {});
            (st.as_ref().map(|_| ()).map_err(|e| e.to_string()), support::page(st.as_ref().ok()))
        }
        ["done"] => {
            let t = today();
            let r = support::update(&p, t, |s| s.mark_supporter(t));
            (r.map(|_| ()).map_err(|e| e.to_string()), copy::THANKS)
        }
        ["undo"] => {
            let r = support::update(&p, today(), |s| s.forget_supporter());
            (r.map(|_| ()).map_err(|e| e.to_string()), copy::FORGOTTEN)
        }
        _ => {
            print!("{USAGE}");
            return false;
        }
    };
    println!("{msg}");
    match result {
        Ok(()) => true,
        Err(e) => {
            // The page still printed; only the remembering failed.
            eprintln!("djc: could not write {}: {e}", p.display());
            words.is_empty()
        }
    }
}

/// Run `djc feedback`. `conn` is `None` when the daemon is unreachable.
pub fn feedback(mut conn: Option<MpdConn>, words: &[String]) -> bool {
    if !words.is_empty() {
        print!("{USAGE}");
        return false;
    }
    // Recording the client run is best effort; feedback works without it.
    if let Ok(p) = path() {
        let _ = support::update(&p, today(), |_| {});
    }
    let ctx = Context {
        version: hypodj_build_info::version(
            env!("CARGO_PKG_VERSION"),
            option_env!("HYPODJ_BUILD_INFO"),
        ),
        front_end: "djc".into(),
        daemon: conn.as_ref().map(|c| c.protocol_version().to_string()),
        os: Context::os_name(
            std::fs::read_to_string("/etc/os-release").ok().as_deref(),
            std::env::consts::OS,
        ),
        layout: match (env_get("COLUMNS"), env_get("LINES")) {
            (Some(c), Some(l)) => Some(format!("{c}x{l}")),
            _ => None,
        },
    };
    let Some(editor) = env_get("VISUAL").or_else(|| env_get("EDITOR")).filter(|e| !e.trim().is_empty())
    else {
        eprintln!("djc: set $EDITOR (or $VISUAL) to write feedback");
        return false;
    };
    let draft = match feedback::Draft::create(&feedback::template(&ctx)) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("djc: could not write the draft: {e}");
            return false;
        }
    };
    // Run through sh so an EDITOR with arguments (`code --wait`) works, as git does.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(draft.path())
        .status();
    let saved = draft.read();
    drop(draft);
    let saved = match (status, saved) {
        (Ok(s), Ok(t)) if s.success() => t,
        _ => {
            eprintln!("djc: the editor did not finish; nothing was sent");
            return false;
        }
    };
    let edited = feedback::parse_edited(&saved);
    if edited.is_untouched(&ctx) {
        println!("Nothing written; nothing sent.");
        return true;
    }
    let journal: Vec<String> = match (&mut conn, edited.attach_journal) {
        (Some(c), true) => c
            .command("journal")
            .map(|p| parse_journal(&p).into_iter().map(|e| e.did).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if edited.attach_journal && journal.is_empty() {
        println!("{}", hypodj_client::support::copy::gui::JOURNAL_NONE);
    }
    let text = feedback::final_text(&edited, &journal);
    println!("{text}\n");
    print!("{} > ", copy::SEND_CHOOSER);
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().lock().read_line(&mut answer);
    let url = match answer.trim() {
        "m" => feedback::mailto_url(&text),
        "g" => feedback::issue_url(&text),
        _ => {
            println!("Discarded; nothing sent.");
            return true;
        }
    };
    let opened = std::process::Command::new("xdg-open")
        .arg(&url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if opened {
        println!("Handed to your mail client or browser; send it from there.");
    } else {
        println!("No mail client or browser to hand it to. Open this yourself:\n{url}");
    }
    if feedback::is_cut(&url, &text) {
        // The full text is already on the terminal above; djc touches no clipboard.
        println!("{}", copy::CUT_IN_TERMINAL);
    }
    true
}
