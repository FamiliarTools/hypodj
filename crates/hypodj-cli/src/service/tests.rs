//! Tests for `djc service`: every one runs against a temp dir and [`Fake`], never
//! the real systemctl / launchctl, and never the real ~/.config/systemd/user.

use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

/// A unique temp dir, removed on drop.
struct Tmp(PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "djc-service-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exe(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stateful fake service manager for both platforms.
#[derive(Default)]
struct Fake {
    calls: Vec<Vec<String>>,
    enabled: bool,
    active: bool,
    loaded: bool,
    /// Where the manager says the unit came from (systemd FragmentPath / launchd path).
    source: Option<PathBuf>,
    /// Any call whose argv contains this word fails with exit 1.
    fail_on: Option<&'static str>,
    /// The early lowercase-label job is loaded.
    old_loaded: bool,
    /// After a bootout, this many `print`s still find the job (launchd has not
    /// finished tearing it down); `u32::MAX` never lets it go.
    linger: u32,
    lingering: u32,
    slept: Duration,
}

impl Runner for Fake {
    fn sleep(&mut self, d: Duration) {
        self.slept += d;
    }
    fn run(&mut self, argv: &[String]) -> Result<CmdOut, String> {
        self.calls.push(argv.to_vec());
        if let Some(w) = self.fail_on {
            if argv.iter().any(|a| a == w) {
                return Ok(CmdOut { code: 1, stdout: String::new(), stderr: "boom".into() });
            }
        }
        let a: Vec<&str> = argv.iter().map(String::as_str).collect();
        let ok = |s: String| Ok(CmdOut { code: 0, stdout: s, stderr: String::new() });
        match a.as_slice() {
            ["systemctl", "--user", "show", ..] => ok(format!(
                "LoadState={}\nUnitFileState={}\nActiveState={}\nMainPID={}\nFragmentPath={}\n",
                if self.source.is_some() { "loaded" } else { "not-found" },
                if self.enabled { "enabled" } else if self.source.is_some() { "disabled" } else { "" },
                if self.active { "active" } else { "inactive" },
                if self.active { 4242 } else { 0 },
                self.source.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            )),
            ["systemctl", "--user", "enable", rest @ ..] => {
                self.enabled = true;
                if rest.contains(&"--now") {
                    self.active = true;
                }
                ok(String::new())
            }
            ["systemctl", "--user", "disable", rest @ ..] => {
                self.enabled = false;
                if rest.contains(&"--now") {
                    self.active = false;
                }
                ok(String::new())
            }
            ["systemctl", "--user", "restart", _] => {
                self.active = true;
                ok(String::new())
            }
            ["launchctl", "print", t] if t.ends_with(OLD_LABEL) => {
                if self.old_loaded || self.lingering > 0 {
                    self.lingering = self.lingering.saturating_sub(1);
                    ok(format!("{t} = {{\n\tstate = running\n}}\n"))
                } else {
                    Ok(CmdOut { code: 113, stdout: String::new(), stderr: "Could not find service".into() })
                }
            }
            ["launchctl", "print", _] if self.lingering > 0 => {
                self.lingering = self.lingering.saturating_sub(1);
                ok("state = running\n".into())
            }
            ["launchctl", "print", _] if self.loaded => ok(format!(
                "gui/501/{LABEL} = {{\n\tactive count = 1\n\tpath = {}\n\tstate = {}\n\tpid = 777\n}}\n",
                self.source.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                if self.active { "running" } else { "waiting" }
            )),
            ["launchctl", "print", _] => {
                Ok(CmdOut { code: 113, stdout: String::new(), stderr: "Could not find service".into() })
            }
            ["launchctl", "print-disabled", _] => ok(format!(
                "disabled services = {{\n\t\"{LABEL}\" => {}\n}}\n",
                if self.enabled { "enabled" } else { "disabled" }
            )),
            ["launchctl", "enable", _] => {
                self.enabled = true;
                ok(String::new())
            }
            ["launchctl", "bootstrap", _, p] => {
                self.loaded = true;
                self.active = true;
                self.source = Some(PathBuf::from(p));
                ok(String::new())
            }
            ["launchctl", "bootout", t] if t.ends_with(OLD_LABEL) => {
                self.old_loaded = false;
                self.lingering = self.linger;
                ok(String::new())
            }
            ["launchctl", "bootout", _] => {
                self.lingering = self.linger;
                self.loaded = false;
                self.active = false;
                self.source = None;
                ok(String::new())
            }
            ["launchctl", "kickstart", _] => {
                self.active = true;
                ok(String::new())
            }
            _ => ok(String::new()),
        }
    }
}

/// A world rooted at a temp dir: HOME, XDG_CONFIG_HOME and a daemon binary in it.
struct World {
    t: Tmp,
    env: BTreeMap<String, String>,
}

impl World {
    fn new() -> World {
        let t = Tmp::new();
        let mut env = BTreeMap::new();
        env.insert("HOME".into(), t.0.join("home").display().to_string());
        env.insert("XDG_CONFIG_HOME".into(), t.0.join("home/.config").display().to_string());
        env.insert("PATH".into(), t.0.join("bin").display().to_string());
        exe(&t.0.join("bin/hypodj"));
        World { t, env }
    }
    fn root(&self) -> &Path {
        &self.t.0
    }
    fn with<R>(&self, p: Platform, f: impl FnOnce(&Ctx) -> R) -> R {
        let env = self.env.clone();
        let get = move |k: &str| env.get(k).cloned();
        let ctx = Ctx {
            get: &get,
            platform: p,
            uid: 501,
            exe_dir: None,
            cwd: self.root().to_path_buf(),
            host: "127.0.0.1".into(),
            // A port nothing listens on (the discard port), so status's probe is false.
            port: 9,
        };
        f(&ctx)
    }
    fn unit(&self) -> PathBuf {
        self.root().join("home/.config/systemd/user/hypodj.service")
    }
    fn plist(&self) -> PathBuf {
        self.root().join(format!("home/Library/LaunchAgents/{LABEL}.plist"))
    }
}

fn yes() -> Opts {
    Opts { action: "install".into(), yes: true, ..Default::default() }
}

fn dry() -> Opts {
    Opts { action: "install".into(), ..Default::default() }
}

fn rm_yes() -> Opts {
    Opts { action: "uninstall".into(), yes: true, ..Default::default() }
}

fn runs(steps: &[Step]) -> Vec<String> {
    steps
        .iter()
        .filter_map(|s| match s {
            Step::Run(a) => Some(a.join(" ")),
            _ => None,
        })
        .collect()
}

// ------------------------------------------------------------- rendering

#[test]
fn unit_golden() {
    let got = render_unit(Path::new("/usr/bin/hypodj"));
    let want = "\
# djc-service-marker: written by `djc service install`; `djc service uninstall` removes it.
# systemd user unit for the HypoDJ daemon. This is the canonical template:
# `djc service install` puts the daemon binary it resolved in ExecStart, and a
# package substitutes its own path (for example /usr/bin/hypodj).
[Unit]
Description=HypoDJ daemon (MPD server over your OpenSubsonic library)
Documentation=https://github.com/FamiliarTools/hypodj

[Service]
# A service install is a listening install: real audio output. The daemon's
# own default is the silent null output, which is what tests rely on.
Environment=HYPODJ_AUDIO=device
ExecStart=/usr/bin/hypodj %E/hypodj/config.toml
StateDirectory=hypodj
RuntimeDirectory=hypodj
RuntimeDirectoryMode=0700
TimeoutStopSec=15
KillSignal=SIGTERM
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
";
    assert_eq!(got, want);
}

#[test]
fn unit_quotes_awkward_paths_and_reads_them_back() {
    for p in ["/opt/My Apps/hypodj", "/x/100%/hypodj", "/q/\"odd\"/hypodj", "/usr/bin/hypodj", "/m/$HOME/${X}/h", "/d $x/h"] {
        let u = render_unit(Path::new(p));
        assert_eq!(daemon_in(Platform::Systemd, &u).as_deref(), Some(p), "{u}");
    }
    let u = render_unit(Path::new("/opt/My Apps/hypodj"));
    assert!(u.contains("ExecStart=\"/opt/My Apps/hypodj\" %E/hypodj/config.toml"), "{u}");
    assert!(render_unit(Path::new("/x/100%/h")).contains("ExecStart=/x/100%%/h "));
    // systemd never expands $VAR in the program path, so `$` stays single there
    // (doubled, it would name a file that does not exist).
    assert!(render_unit(Path::new("/m/$HOME/${X}/h")).contains("ExecStart=/m/$HOME/${X}/h "));
}

#[test]
fn plist_golden() {
    let got = render_plist(
        Path::new("/opt/homebrew/bin/hypodj"),
        Path::new("/Users/a/.config/hypodj/config.toml"),
        Path::new("/Users/a/Library/Application Support/hypodj"),
        Path::new("/Users/a/Library/Logs/hypodj.log"),
    );
    let want = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- launchd user agent for the HypoDJ daemon. This is the canonical template:
     `djc service install` fills in the daemon binary, the config file, the
     state directory and the log file, all absolute, and writes it to
     ~/Library/LaunchAgents. -->
<!-- djc-service-marker: written by `djc service install`; `djc service uninstall` removes it. -->
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>tech.familiartools.HypoDJ</string>
  <key>ProgramArguments</key>
  <array>
    <string>/opt/homebrew/bin/hypodj</string>
    <string>/Users/a/.config/hypodj/config.toml</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <!-- launchd's default PATH lacks Homebrew; tape and now-playing
         recognition run ffmpeg/ffprobe by name. -->
    <key>PATH</key>
    <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    <key>HYPODJ_AUDIO</key>
    <string>device</string>
    <!-- Resume and the offline store live here (StateDirectory= on Linux). -->
    <key>STATE_DIRECTORY</key>
    <string>/Users/a/Library/Application Support/hypodj</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>/Users/a/Library/Logs/hypodj.log</string>
  <key>StandardErrorPath</key>
  <string>/Users/a/Library/Logs/hypodj.log</string>
</dict>
</plist>
"#;
    assert_eq!(got, want);
    assert!(got.starts_with("<?xml"));
}

#[test]
fn plist_escapes_xml_and_reads_back() {
    let p = "/Users/a & b/<bin>/hypodj";
    let x = render_plist(Path::new(p), Path::new("/c"), Path::new("/s & t"), Path::new("/l"));
    assert!(x.contains("<string>/s &amp; t</string>"));
    assert!(x.contains("<string>/Users/a &amp; b/&lt;bin&gt;/hypodj</string>"));
    assert_eq!(daemon_in(Platform::Launchd, &x).as_deref(), Some(p));
}

#[test]
fn templates_keep_the_packaging_contract() {
    // Shared with packaging (draft PR #24): label, audio, restart policy, config.
    // The label packaging/macos uses (PR #24), exactly.
    assert!(PLIST_TEMPLATE.contains("<key>Label</key>\n  <string>tech.familiartools.HypoDJ</string>"));
    assert_eq!(LABEL, "tech.familiartools.HypoDJ");
    assert!(LABEL.eq_ignore_ascii_case(OLD_LABEL), "on APFS the two plists are one file");
    assert!(PLIST_TEMPLATE.contains("<key>HYPODJ_AUDIO</key>\n    <string>device</string>"));
    assert!(PLIST_TEMPLATE.contains("<key>SuccessfulExit</key>\n    <false/>"));
    assert!(PLIST_TEMPLATE.contains("<key>STATE_DIRECTORY</key>\n    <string>@STATE@</string>"));
    assert!(PLIST_TEMPLATE.contains(
        "<key>PATH</key>\n    <string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>"
    ));
    assert!(PLIST_TEMPLATE.contains("<key>StandardOutPath</key>\n  <string>@LOG@</string>"));
    assert!(PLIST_TEMPLATE.contains("<key>StandardErrorPath</key>\n  <string>@LOG@</string>"));
    assert!(UNIT_TEMPLATE.contains("StateDirectory=hypodj"));
    assert!(UNIT_TEMPLATE.contains("Environment=HYPODJ_AUDIO=device"));
    assert!(UNIT_TEMPLATE.contains("ExecStart=@HYPODJ@ %E/hypodj/config.toml"));
    assert!(UNIT_TEMPLATE.contains("Restart=on-failure"));
    assert!(!UNIT_TEMPLATE.contains(MARKER) && !PLIST_TEMPLATE.contains(MARKER));
}

// ------------------------------------------------------------- paths

#[test]
fn paths_follow_xdg_and_home() {
    let env: BTreeMap<&str, &str> = [("HOME", "/h"), ("XDG_CONFIG_HOME", "/x")].into();
    let get = |k: &str| env.get(k).map(|s| s.to_string());
    assert_eq!(service_path(Platform::Systemd, &get).unwrap(), Path::new("/x/systemd/user/hypodj.service"));
    assert_eq!(config_path(Platform::Systemd, &get).unwrap(), Path::new("/x/hypodj/config.toml"));
    assert_eq!(
        service_path(Platform::Launchd, &get).unwrap(),
        Path::new("/h/Library/LaunchAgents/tech.familiartools.HypoDJ.plist")
    );
    // macOS reads ~/.config regardless of XDG_CONFIG_HOME, as the packaging does.
    assert_eq!(config_path(Platform::Launchd, &get).unwrap(), Path::new("/h/.config/hypodj/config.toml"));
    assert_eq!(log_path(&get).unwrap(), Path::new("/h/Library/Logs/hypodj.log"));
    assert_eq!(state_path(&get).unwrap(), Path::new("/h/Library/Application Support/hypodj"));

    let env2: BTreeMap<&str, &str> = [("HOME", "/h"), ("XDG_CONFIG_HOME", "")].into();
    let get2 = |k: &str| env2.get(k).map(|s| s.to_string());
    assert_eq!(service_path(Platform::Systemd, &get2).unwrap(), Path::new("/h/.config/systemd/user/hypodj.service"));
    let none = |_: &str| None;
    assert!(service_path(Platform::Systemd, &none).is_err());
}

#[test]
fn platform_override_and_default() {
    let l = |k: &str| (k == "HYPODJ_SERVICE_PLATFORM").then(|| "launchd".to_string());
    assert_eq!(platform(&l), Some(Platform::Launchd));
    let none = |_: &str| None;
    #[cfg(target_os = "linux")]
    assert_eq!(platform(&none), Some(Platform::Systemd));
    #[cfg(target_os = "macos")]
    assert_eq!(platform(&none), Some(Platform::Launchd));
    let _ = none;
}

#[test]
fn daemon_resolution_order() {
    let t = Tmp::new();
    let cwd = t.0.clone();
    exe(&t.0.join("flag/hypodj"));
    exe(&t.0.join("beside/hypodj"));
    exe(&t.0.join("onpath/hypodj"));
    std::fs::write(t.0.join("notexec"), "x").unwrap();
    let path = format!("{}:{}", t.0.join("empty").display(), t.0.join("onpath").display());
    let beside = t.0.join("beside");

    // The flag wins, and a relative flag is made absolute against cwd.
    assert_eq!(resolve_daemon(Some("flag/hypodj"), Some(&beside), Some(&path), &cwd).unwrap(), t.0.join("flag/hypodj"));
    assert!(resolve_daemon(Some("notexec"), Some(&beside), Some(&path), &cwd).is_err());
    assert!(resolve_daemon(Some("missing"), Some(&beside), Some(&path), &cwd).is_err());
    // Then the one next to djc.
    assert_eq!(resolve_daemon(None, Some(&beside), Some(&path), &cwd).unwrap(), t.0.join("beside/hypodj"));
    // Then PATH.
    assert_eq!(resolve_daemon(None, Some(&t.0.join("empty")), Some(&path), &cwd).unwrap(), t.0.join("onpath/hypodj"));
    assert!(resolve_daemon(None, None, None, &cwd).is_err());
}

#[test]
fn exe_dir_keeps_the_invoked_directory() {
    let t = Tmp::new();
    exe(&t.0.join("bin/djc"));
    let path = t.0.join("bin").display().to_string();
    assert_eq!(exe_dir("djc", Some(&path), &t.0), Some(t.0.join("bin")));
    assert_eq!(exe_dir("./bin/djc", None, &t.0), Some(t.0.join("./bin")));
    assert_eq!(exe_dir("/opt/homebrew/bin/djc", None, &t.0), Some(PathBuf::from("/opt/homebrew/bin")));
}

#[test]
fn parse_flags() {
    let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    let o = parse(&w("install --yes --no-start --daemon /a/b --json --port 6601")).unwrap();
    assert_eq!((o.action.as_str(), o.yes, o.no_start, o.json), ("install", true, true, true));
    assert_eq!((o.daemon.as_deref(), o.port), (Some("/a/b"), Some(6601)));
    assert_eq!(parse(&w("install --daemon=/x")).unwrap().daemon.as_deref(), Some("/x"));
    // A path with spaces stays one argument (argv is kept verbatim).
    let o = parse(&["install".into(), "--daemon".into(), "/a b/hypodj".into()]).unwrap();
    assert_eq!(o.daemon.as_deref(), Some("/a b/hypodj"));
    assert!(parse(&w("status --yes")).is_err());
    assert!(parse(&w("uninstall --no-start")).is_err());
    assert!(parse(&w("install --force")).is_err());
    assert!(parse(&w("install status")).is_err());
    assert!(parse(&[]).is_err());
    assert!(parse(&w("--help")).unwrap().help);
}

#[test]
fn usage_error_action_is_parsed_or_null() {
    let w = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    let r = parse_or_report(&w("--daemon /x status --json")).unwrap_err();
    assert_eq!((r.exit, r.error), (EXIT_USAGE, Some("usage")));
    assert_eq!(r.json()["action"], "status");
    let r = parse_or_report(&w("--daemon /x --json")).unwrap_err();
    assert_eq!(r.json()["action"], Value::Null, "not the --daemon path");
    let r = parse_or_report(&w("install --bogus")).unwrap_err();
    assert_eq!(r.json()["action"], "install");
    assert_eq!(keys(&r.json()), KEYS);
}

// ------------------------------------------------------------- systemd flows

#[test]
fn systemd_install_echoes_then_arms() {
    let w = World::new();
    let mut f = Fake::default();
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &dry()));
    assert_eq!((rep.exit, rep.armed, rep.changed), (0, Some(false), Some(false)));
    assert!(!w.unit().exists(), "a plan must change nothing");
    assert_eq!(
        runs(&rep.steps),
        ["systemctl --user daemon-reload", "systemctl --user enable --now hypodj.service"]
    );
    assert!(matches!(&rep.steps[0], Step::Write { path, .. } if *path == w.unit()));
    // Only the read-only query ran.
    assert!(f.calls.iter().all(|c| c[2] == "show"), "{:?}", f.calls);
    let h = rep.human();
    assert!(h.contains("would:") && h.contains("--yes") && h.contains("ExecStart="), "{h}");
    assert!(h.contains("does not exist yet"), "missing config is named: {h}");

    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    assert_eq!((rep.exit, rep.armed, rep.changed), (0, Some(true), Some(true)));
    let body = std::fs::read_to_string(w.unit()).unwrap();
    assert!(body.contains(MARKER));
    assert!(body.contains(&format!("ExecStart={} ", w.root().join("bin/hypodj").display())));
    assert!(f.enabled && f.active);
    assert_eq!(rep.daemon, Some(w.root().join("bin/hypodj").display().to_string()));

    // Idempotent: a second install changes nothing.
    f.source = Some(w.unit());
    let n = f.calls.len();
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(false)));
    assert!(rep.steps.is_empty());
    assert_eq!(f.calls.len(), n + 1, "only the query: {:?}", &f.calls[n..]);
}

#[test]
fn systemd_no_start_enables_without_starting() {
    let w = World::new();
    let mut f = Fake::default();
    let o = Opts { no_start: true, ..yes() };
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &o));
    assert_eq!(rep.exit, 0);
    assert_eq!(runs(&rep.steps), ["systemctl --user daemon-reload", "systemctl --user enable hypodj.service"]);
    assert!(f.enabled && !f.active);
}

#[test]
fn systemd_changed_unit_restarts_a_running_service() {
    let w = World::new();
    let mut f = Fake::default();
    w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    f.source = Some(w.unit());
    exe(&w.root().join("other/hypodj"));
    let o = Opts { daemon: Some("other/hypodj".into()), ..yes() };
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &o));
    assert_eq!(rep.exit, 0);
    assert_eq!(runs(&rep.steps), ["systemctl --user daemon-reload", "systemctl --user restart hypodj.service"]);
    assert_eq!(
        daemon_in(Platform::Systemd, &std::fs::read_to_string(w.unit()).unwrap()),
        Some(w.root().join("other/hypodj").display().to_string())
    );
}

#[test]
fn foreign_unit_is_refused_and_left_alone() {
    let w = World::new();
    std::fs::create_dir_all(w.unit().parent().unwrap()).unwrap();
    // A plain file without the marker.
    std::fs::write(w.unit(), "[Service]\nExecStart=/nix/store/x/bin/hypodj\n").unwrap();
    let mut f = Fake::default();
    for o in [dry(), yes(), Opts { no_start: true, ..yes() }] {
        let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &o));
        assert_eq!((rep.exit, rep.error), (EXIT_FOREIGN, Some("refused-foreign")));
        assert!(rep.message.contains("was not written by djc"), "{}", rep.message);
    }
    let rep = w.with(Platform::Systemd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!(rep.exit, EXIT_FOREIGN);
    assert!(f.calls.iter().all(|c| c[2] == "show"), "nothing but queries ran: {:?}", f.calls);
    assert_eq!(std::fs::read_to_string(w.unit()).unwrap(), "[Service]\nExecStart=/nix/store/x/bin/hypodj\n");

    // Status still reports it, as not ours, with exit 0.
    let rep = w.with(Platform::Systemd, |c| status(c, &mut f));
    assert_eq!((rep.exit, rep.installed, rep.owned), (0, true, Some(false)));
    assert_eq!(rep.daemon.as_deref(), Some("/nix/store/x/bin/hypodj"));
}

#[test]
fn foreign_symlink_is_refused_even_with_the_marker() {
    // The home-manager unit is a symlink into /nix/store; whatever it says, it is not ours.
    let w = World::new();
    let target = w.root().join("store-unit");
    std::fs::write(&target, render_unit(Path::new("/x"))).unwrap();
    std::fs::create_dir_all(w.unit().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, w.unit()).unwrap();
    let mut f = Fake::default();
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    assert_eq!(rep.exit, EXIT_FOREIGN);
    let rep = w.with(Platform::Systemd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!(rep.exit, EXIT_FOREIGN);
    assert!(std::fs::symlink_metadata(w.unit()).unwrap().file_type().is_symlink());
}

#[test]
fn unit_loaded_from_elsewhere_is_refused() {
    // A packaged /usr/lib/systemd/user unit or the NixOS module: ours would shadow it.
    let w = World::new();
    let mut f = Fake { source: Some(PathBuf::from("/usr/lib/systemd/user/hypodj.service")), ..Default::default() };
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    assert_eq!(rep.exit, EXIT_FOREIGN);
    assert!(rep.message.contains("/usr/lib/systemd/user/hypodj.service"), "{}", rep.message);
    assert!(!w.unit().exists());
    let rep = w.with(Platform::Systemd, |c| status(c, &mut f));
    assert!(rep.message.contains("loaded from /usr/lib"), "{}", rep.message);
}

#[test]
fn uninstall_is_idempotent() {
    let w = World::new();
    let mut f = Fake::default();
    // Absent: success, nothing changed, nothing run.
    let rep = w.with(Platform::Systemd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(false)));
    assert!(f.calls.is_empty());

    w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    f.source = Some(w.unit());
    // Unarmed uninstall: a plan, the file stays.
    let rep = w.with(Platform::Systemd, |c| uninstall(c, &mut f, &Opts { yes: false, ..rm_yes() }));
    assert_eq!((rep.exit, rep.armed, rep.changed), (0, Some(false), Some(false)));
    assert!(w.unit().exists());
    let rep = w.with(Platform::Systemd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(true)));
    assert_eq!(runs(&rep.steps), ["systemctl --user disable --now hypodj.service", "systemctl --user daemon-reload"]);
    assert!(!w.unit().exists());
    assert!(!f.enabled && !f.active);
    f.source = None;
    let rep = w.with(Platform::Systemd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(false)));
}

#[test]
fn activation_failure_has_its_own_exit() {
    let w = World::new();
    let mut f = Fake { fail_on: Some("enable"), ..Default::default() };
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    assert_eq!((rep.exit, rep.error), (EXIT_ACTIVATION, Some("activation-failed")));
    assert!(rep.message.contains("boom"));
    // What did happen is reported: the write, the reload, and the failed enable last.
    assert_eq!(rep.steps.len(), 3);
    assert_eq!(rep.changed, Some(true));
}

#[test]
fn missing_daemon_has_its_own_exit() {
    let w = World::new();
    let mut f = Fake::default();
    let o = Opts { daemon: Some("/nonexistent/hypodj".into()), ..yes() };
    let rep = w.with(Platform::Systemd, |c| install(c, &mut f, &o));
    assert_eq!((rep.exit, rep.error), (EXIT_NO_DAEMON, Some("daemon-not-found")));
    assert!(!w.unit().exists());
}

#[test]
fn status_reports_the_installed_service() {
    let w = World::new();
    let mut f = Fake::default();
    std::fs::create_dir_all(w.root().join("home/.config/hypodj")).unwrap();
    std::fs::write(w.root().join("home/.config/hypodj/config.toml"), "").unwrap();
    let rep = w.with(Platform::Systemd, |c| status(c, &mut f));
    assert_eq!((rep.exit, rep.installed, rep.owned), (0, false, None));
    w.with(Platform::Systemd, |c| install(c, &mut f, &yes()));
    f.source = Some(w.unit());
    let rep = w.with(Platform::Systemd, |c| status(c, &mut f));
    assert_eq!((rep.installed, rep.owned, rep.enabled, rep.active, rep.pid), (true, Some(true), Some(true), Some(true), Some(4242)));
    assert_eq!(rep.port_answers, Some(false));
    assert!(rep.config_exists);
    let h = rep.human();
    assert!(h.contains("written by djc") && h.contains("pid 4242") && h.contains("does not answer"), "{h}");
}

#[test]
fn status_with_no_service_manager_says_unknown() {
    struct Dead;
    impl Runner for Dead {
        fn run(&mut self, _: &[String]) -> Result<CmdOut, String> {
            Err("no bus".into())
        }
    }
    let w = World::new();
    let rep = w.with(Platform::Systemd, |c| status(c, &mut Dead));
    assert_eq!((rep.exit, rep.enabled, rep.active), (0, None, None));
    assert!(rep.human().contains("enabled:   unknown"));
}

// ------------------------------------------------------------- launchd flows

#[test]
fn launchd_install_status_uninstall() {
    let w = World::new();
    let mut f = Fake::default();
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &dry()));
    assert_eq!(rep.exit, 0);
    let state = w.root().join("home/Library/Application Support/hypodj");
    let logs = w.root().join("home/Library/Logs");
    assert_eq!(rep.steps[0], Step::Mkdir(state.clone()));
    assert_eq!(rep.steps[1], Step::Mkdir(logs.clone()));
    assert!(!state.exists(), "a plan creates nothing");
    assert_eq!(
        runs(&rep.steps),
        [
            format!("launchctl enable gui/501/{LABEL}"),
            format!("launchctl bootstrap gui/501 {}", w.plist().display()),
            format!("launchctl kickstart gui/501/{LABEL}"),
        ]
    );
    assert!(!w.plist().exists());

    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(true)));
    let body = std::fs::read_to_string(w.plist()).unwrap();
    assert!(body.contains(MARKER));
    assert!(state.is_dir() && logs.is_dir(), "the state and log directories exist before bootstrap");
    assert!(body.contains(&format!("<key>STATE_DIRECTORY</key>\n    <string>{}</string>", state.display())));
    assert!(body.contains(&format!("<string>{}</string>", w.root().join("home/Library/Logs/hypodj.log").display())));
    assert!(body.contains(&format!("<string>{}</string>", w.root().join("home/.config/hypodj/config.toml").display())));
    assert!(f.loaded && f.active && f.enabled);

    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(false)), "{:?}", rep.steps);

    let rep = w.with(Platform::Launchd, |c| status(c, &mut f));
    assert_eq!((rep.installed, rep.owned, rep.enabled, rep.active, rep.pid), (true, Some(true), Some(true), Some(true), Some(777)));

    let rep = w.with(Platform::Launchd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!(rep.exit, 0);
    assert_eq!(runs(&rep.steps), [format!("launchctl bootout gui/501/{LABEL}")]);
    assert!(!w.plist().exists() && !f.loaded);
    let rep = w.with(Platform::Launchd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!((rep.exit, rep.changed), (0, Some(false)));
}

#[test]
fn launchd_no_start_only_enables() {
    let w = World::new();
    let mut f = Fake::default();
    let o = Opts { no_start: true, ..yes() };
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &o));
    assert_eq!(runs(&rep.steps), [format!("launchctl enable gui/501/{LABEL}")]);
    assert!(w.plist().exists() && !f.loaded);
}

/// A daemon path the changed plist must carry.
fn other_daemon(w: &World) -> Opts {
    let d = w.root().join("bin2/hypodj");
    exe(&d);
    Opts { daemon: Some(d.display().to_string()), ..yes() }
}

#[test]
fn launchd_changed_plist_waits_for_bootout_before_bootstrap() {
    let w = World::new();
    let mut f = Fake::default();
    assert_eq!(w.with(Platform::Launchd, |c| install(c, &mut f, &yes())).exit, 0);
    // launchd keeps answering `print` for a while after bootout returns.
    f.linger = 3;
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &other_daemon(&w)));
    assert_eq!(rep.exit, 0, "{}", rep.message);
    let t = format!("gui/501/{LABEL}");
    let order: Vec<String> = rep
        .steps
        .iter()
        .filter_map(|s| match s {
            Step::Run(a) => Some(a[1].clone()),
            Step::WaitGone(_) => Some("wait".into()),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["bootout", "wait", "bootstrap", "kickstart"]);
    assert!(rep.steps.contains(&Step::WaitGone(t.clone())));
    // The bootstrap ran only after `print` stopped finding the job.
    let i_boot = f.calls.iter().rposition(|c| c[1] == "bootstrap").unwrap();
    let i_gone = f.calls[..i_boot].iter().rposition(|c| c[1] == "print" && c[2] == t).unwrap();
    assert!(f.calls[..i_boot].iter().filter(|c| c[1] == "print" && c[2] == t).count() >= 4);
    assert!(i_gone < i_boot && f.slept == WAIT_TICK * 3);
    assert!(f.loaded && f.active);
    assert_eq!(rep.json()["steps"].as_array().unwrap().iter().filter(|s| s["wait_gone"] == t).count(), 1);
}

#[test]
fn launchd_bootout_that_never_finishes_fails_without_bootstrapping() {
    let w = World::new();
    let mut f = Fake::default();
    assert_eq!(w.with(Platform::Launchd, |c| install(c, &mut f, &yes())).exit, 0);
    f.linger = u32::MAX;
    let before = f.calls.len();
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &other_daemon(&w)));
    assert_eq!((rep.exit, rep.error), (EXIT_ACTIVATION, Some("activation-failed")));
    assert!(rep.message.contains("still loaded 10 s after bootout"), "{}", rep.message);
    assert!(matches!(rep.steps.last(), Some(Step::WaitGone(_))));
    assert!(!f.calls[before..].iter().any(|c| c[1] == "bootstrap"));
    assert!(f.slept >= WAIT_GONE && f.slept <= WAIT_GONE + WAIT_TICK);
}

#[test]
fn launchd_no_start_never_stops_a_running_agent() {
    let w = World::new();
    let mut f = Fake::default();
    assert_eq!(w.with(Platform::Launchd, |c| install(c, &mut f, &yes())).exit, 0);
    let o = Opts { no_start: true, ..other_daemon(&w) };
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &o));
    assert_eq!(rep.exit, 0, "{}", rep.message);
    assert!(runs(&rep.steps).is_empty(), "{:?}", rep.steps);
    assert!(f.loaded && f.active, "the running daemon was left running");
    assert!(std::fs::read_to_string(w.plist()).unwrap().contains("bin2/hypodj"));
    assert!(rep.message.contains("keeps its old definition until your next login"), "{}", rep.message);
}

/// An early djc-written plist under the old lowercase label.
fn old_plist(w: &World) -> (PathBuf, String) {
    let old = w.root().join(format!("home/Library/LaunchAgents/{OLD_LABEL}.plist"));
    let st = w.root().join("s");
    let body = render_plist(&w.root().join("bin/hypodj"), Path::new("/c"), &st, Path::new("/l"))
        .replace(LABEL, OLD_LABEL);
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, &body).unwrap();
    (old, body)
}

#[test]
fn launchd_replaces_an_early_lowercase_agent_djc_wrote() {
    // Case-sensitive volume: two files.
    let w = World::new();
    let (old, _) = old_plist(&w);
    let mut f = Fake { old_loaded: true, linger: 2, ..Default::default() };
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &yes()));
    assert_eq!(rep.exit, 0, "{}", rep.message);
    let t_old = format!("gui/501/{OLD_LABEL}");
    assert!(rep.steps.contains(&Step::Run(launchctl(&["bootout", &t_old]))));
    assert!(rep.steps.contains(&Step::WaitGone(t_old)));
    assert!(rep.steps.contains(&Step::Remove(old.clone())));
    assert!(!old.exists() && w.plist().exists() && !f.old_loaded && f.loaded);

    // Uninstall also takes an old one djc left behind.
    let (old, _) = old_plist(&w);
    f.old_loaded = true;
    let rep = w.with(Platform::Launchd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!(rep.exit, 0);
    assert!(!old.exists() && !w.plist().exists() && !f.old_loaded && !f.loaded);
}

#[test]
fn launchd_same_file_lowercase_agent_is_ours_when_marked() {
    // Case-insensitive APFS: both names are one file (a hard link stands in).
    let w = World::new();
    let (old, _) = old_plist(&w);
    std::fs::hard_link(&old, w.plist()).unwrap();
    let mut f = Fake { old_loaded: true, ..Default::default() };
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &yes()));
    assert_eq!(rep.exit, 0, "{}", rep.message);
    assert!(!rep.steps.iter().any(|s| matches!(s, Step::Remove(_))), "never delete the file just written");
    assert!(!f.old_loaded && f.loaded);
    assert!(std::fs::read_to_string(w.plist()).unwrap().contains(&format!("<string>{LABEL}</string>")));
}

#[test]
fn launchd_foreign_lowercase_agent_is_left_alone() {
    let w = World::new();
    let old = w.root().join(format!("home/Library/LaunchAgents/{OLD_LABEL}.plist"));
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    let foreign = PLIST_TEMPLATE.replace(LABEL, OLD_LABEL);
    std::fs::write(&old, &foreign).unwrap();
    let mut f = Fake { old_loaded: true, ..Default::default() };
    let rep = w.with(Platform::Launchd, |c| install(c, &mut f, &yes()));
    assert_eq!(rep.exit, 0, "{}", rep.message);
    assert!(f.old_loaded, "not ours to boot out");
    assert_eq!(std::fs::read_to_string(&old).unwrap(), foreign);
    let rep = w.with(Platform::Launchd, |c| uninstall(c, &mut f, &rm_yes()));
    assert_eq!(rep.exit, 0);
    assert!(f.old_loaded && old.exists());
}

#[test]
fn launchd_foreign_plist_is_refused() {
    // What packaging's install-launchd.sh writes carries no marker: not ours.
    let w = World::new();
    std::fs::create_dir_all(w.plist().parent().unwrap()).unwrap();
    std::fs::write(w.plist(), PLIST_TEMPLATE).unwrap();
    let mut f = Fake::default();
    assert_eq!(w.with(Platform::Launchd, |c| install(c, &mut f, &yes())).exit, EXIT_FOREIGN);
    assert_eq!(w.with(Platform::Launchd, |c| uninstall(c, &mut f, &rm_yes())).exit, EXIT_FOREIGN);
    assert_eq!(std::fs::read_to_string(w.plist()).unwrap(), PLIST_TEMPLATE);
}

#[test]
fn launchd_parsers() {
    let p = "gui/501/x = {\n\tpath = /a/b.plist\n\tstate = running\n\tpid = 12\n\tprogram = /x\n}\n";
    let st = parse_launchd_print(p);
    assert_eq!((st.source, st.active, st.pid), (Some(PathBuf::from("/a/b.plist")), Some(true), Some(12)));
    let d = "disabled services = {\n\t\"a.b\" => disabled\n\t\"tech.familiartools.HypoDJ\" => enabled\n}\n";
    assert!(!launchd_disabled(d, LABEL));
    assert!(launchd_disabled(d, "a.b"));
    assert!(launchd_disabled("\t\"tech.familiartools.HypoDJ\" => true\n", LABEL));
}

// ------------------------------------------------------------- JSON

const KEYS: &[&str] = &[
    "action", "active", "armed", "changed", "config", "config_exists", "daemon", "enabled", "error", "exit",
    "host", "installed", "message", "ok", "owned", "path", "pid", "platform", "port", "port_answers",
    "schema", "steps", "unit",
];

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

#[test]
fn json_shape_is_stable() {
    let w = World::new();
    let mut f = Fake::default();
    let mut reps = vec![
        w.with(Platform::Systemd, |c| status(c, &mut f)),
        w.with(Platform::Systemd, |c| install(c, &mut f, &dry())),
        w.with(Platform::Systemd, |c| install(c, &mut f, &yes())),
        w.with(Platform::Systemd, |c| uninstall(c, &mut f, &rm_yes())),
        w.with(Platform::Launchd, |c| status(c, &mut f)),
    ];
    reps.push(dispatch(None, &mut f, &dry(), "127.0.0.1", 6600));
    for r in &reps {
        let v = r.json();
        assert_eq!(keys(&v), KEYS, "{v}");
        assert_eq!(v["schema"], "hypodj.service.v1");
        assert_eq!(v["ok"], v["exit"] == 0);
    }
    let v = reps[1].json();
    assert_eq!((v["armed"].as_bool(), v["changed"].as_bool()), (Some(false), Some(false)));
    assert_eq!(v["platform"], "systemd");
    assert_eq!(v["unit"], "hypodj.service");
    assert!(v["steps"][0]["write"].is_string() && v["steps"][0]["content"].is_string());
    assert_eq!(v["steps"][1]["run"], json!(["systemctl", "--user", "daemon-reload"]));
    let s = reps[0].json();
    assert!(s["armed"].is_null() && s["changed"].is_null() && s["owned"].is_null());
    assert_eq!(s["port_answers"], false);
    let u = reps[5].json();
    assert_eq!((u["exit"].as_i64(), u["error"].as_str()), (Some(4), Some("unsupported-platform")));
    assert!(u["platform"].is_null() && u["unit"].is_null());
    assert_eq!(reps[4].json()["unit"], LABEL);
}

#[test]
fn exit_codes_are_the_documented_ones() {
    assert_eq!(
        [EXIT_OK, EXIT_IO, EXIT_USAGE, EXIT_FOREIGN, EXIT_UNSUPPORTED, EXIT_ACTIVATION, EXIT_NO_DAEMON],
        [0, 1, 2, 3, 4, 5, 6]
    );
    for line in ["0 ok", "1 io error", "2 usage", "3 refused", "4 unsupported", "5 the service manager failed", "6 daemon binary not found"] {
        assert!(USAGE.replace('\n', " ").contains(line), "{line}");
    }
}

#[test]
fn placeholders_appear_only_where_they_are_filled() {
    // A placeholder named in a comment would be rewritten along with the real one.
    assert_eq!(UNIT_TEMPLATE.matches("@HYPODJ@").count(), 1);
    for (p, n) in [("@HYPODJ@", 1), ("@CONFIG@", 1), ("@STATE@", 1), ("@LOG@", 2)] {
        assert_eq!(PLIST_TEMPLATE.matches(p).count(), n, "{p}");
    }
    assert!(!render_unit(Path::new("/b")).contains('@'));
    assert!(!render_plist(Path::new("/b"), Path::new("/c"), Path::new("/s"), Path::new("/l")).contains('@'));
}
