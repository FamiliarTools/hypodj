//! A scripted driver for the desktop apps' announcement row, for the live proof
//! (`scripts/announce-live-proof`). It runs the SAME worker djg and djq run
//! ([`hypodj_app::worker::spawn`], declared a listening surface) and folds its
//! messages into the SAME [`Strip`] their row draws from; only the widgets are
//! missing. Each argument is one step:
//!
//! - `ask:<words>`      what a person types in the ask entry
//! - `cmd:<line>`       one MPD command line, as a transport button sends
//! - `cancel`           the Cancel button on the newest live row
//! - `go`               the Go now button on the newest live row
//! - `foreign`          wait until a row appears that this app did not make
//! - `wait:<state>`     wait until the row last asked about reaches `state`
//!
//! Every change to the row is printed as `ROW <id> [live|settled] | <line>`, so the
//! proof shows the countdown and the terminal line in the shared formatter's words.
//!
//!   announce_pump <host> <port> <djg|djq> <step>...

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use hypodj_app::announce::Strip;
use hypodj_app::worker::{self, Msg, Req};
use hypodj_client::announce::Announcement;

const LIMIT: Duration = Duration::from_secs(40);

struct Pump {
    strip: Strip,
    rx: async_channel::Receiver<Msg>,
    tx: std::sync::mpsc::Sender<Req>,
    own: HashSet<String>,
    states: HashMap<String, String>,
    /// The id the next `wait`, `cancel` or `go` is about.
    current: Option<String>,
    shown: Vec<String>,
}

impl Pump {
    fn fold(&mut self, recs: &[Announcement], own: bool) {
        for r in recs {
            self.states.insert(r.id.clone(), r.state.clone());
            if own {
                self.own.insert(r.id.clone());
                self.current = Some(r.id.clone());
            }
        }
    }

    /// Drain messages for one short beat, tick the strip, print the row if it changed.
    fn beat(&mut self) {
        let end = Instant::now() + Duration::from_millis(100);
        while Instant::now() < end {
            match self.rx.try_recv() {
                Ok(Msg::Announced { recs, own }) => {
                    self.fold(&recs, own);
                    self.strip.absorb(recs, own, false, Instant::now());
                }
                Ok(Msg::AnnounceSync(recs)) => {
                    self.fold(&recs, false);
                    self.strip.absorb(recs, false, true, Instant::now());
                }
                Ok(Msg::Say(s)) => println!("SAY {s}"),
                Ok(Msg::Down(s)) => println!("DOWN {s}"),
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        if self.strip.tick(Instant::now()) {
            let _ = self.tx.send(Req::AnnounceStatus);
        }
        let rows: Vec<String> = self
            .strip
            .rows(Instant::now())
            .iter()
            .map(|r| format!("ROW {} [{}] | {}", r.id, if r.live { "live" } else { "settled" }, r.line))
            .collect();
        if rows != self.shown {
            for r in &rows {
                println!("{r}");
            }
            self.shown = rows;
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Pump) -> bool) -> bool {
        let end = Instant::now() + LIMIT;
        while Instant::now() < end {
            self.beat();
            if done(self) {
                println!("OK {what}");
                return true;
            }
        }
        println!("TIMEOUT {what}");
        false
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [host, port, kind, steps @ ..] = args.as_slice() else {
        eprintln!("usage: announce_pump <host> <port> <djg|djq> <step>...");
        std::process::exit(2);
    };
    let kind: &'static str = match kind.as_str() {
        "djg" => "djg",
        "djq" => "djq",
        _ => {
            eprintln!("kind is djg or djq");
            std::process::exit(2);
        }
    };
    let (out, rx) = async_channel::unbounded();
    let handles = worker::spawn(host.clone(), port.parse().expect("port"), kind, out);
    let mut p = Pump {
        strip: Strip::default(),
        rx,
        tx: handles.cmd,
        own: HashSet::new(),
        states: HashMap::new(),
        current: None,
        shown: Vec::new(),
    };
    let mut ok = true;
    for step in steps {
        println!("STEP {step}");
        let (verb, arg) = step.split_once(':').unwrap_or((step.as_str(), ""));
        match verb {
            "ask" => {
                let before = p.current.clone();
                let _ = p.tx.send(Req::Ask(arg.to_string()));
                ok &= p.until("announced", |p| p.current != before);
            }
            "cmd" => {
                let _ = p.tx.send(Req::Command(arg.to_string()));
                p.beat();
            }
            "cancel" | "go" => match p.strip.newest_live() {
                Some(id) => {
                    p.current = Some(id.clone());
                    let _ = p.tx.send(if verb == "go" { Req::Go(id) } else { Req::CancelAnnouncement(id) });
                    p.beat();
                }
                None => {
                    println!("NOTHING LIVE for {verb}");
                    ok = false;
                }
            },
            "foreign" => {
                let found = p.until("a row from another connection", |p| {
                    p.states.iter().any(|(id, s)| !p.own.contains(id) && s == "announced")
                });
                if found {
                    p.current = p.strip.newest_live();
                }
                ok &= found;
            }
            "wait" => {
                let want = arg.to_string();
                ok &= p.until(&format!("state {want}"), move |p| {
                    p.current.as_ref().and_then(|id| p.states.get(id)) == Some(&want)
                });
                // Show the settled line once more.
                for _ in 0..3 {
                    p.beat();
                }
            }
            _ => {
                println!("unknown step {step}");
                ok = false;
            }
        }
    }
    std::process::exit(if ok { 0 } else { 1 });
}
