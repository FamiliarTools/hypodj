//! Is this a first run? The one rule every front asks before it opens on setup.
//!
//! A front only knows the MPD address; the daemon's config may live anywhere the
//! daemon was told to read it. So "no file at the default path" is not enough: the
//! Nix module renders it to `$XDG_RUNTIME_DIR/hypodj/config.toml` (wiped while the
//! service is stopped, so it is absent exactly during a deploy), `hypodj PATH` reads
//! any path, and a dev checkout reads `./hypodj.toml`. Setup opens only when every
//! config source the daemon or an installed service could read is absent, and every
//! installed hypodj service reads the very path setup would write. Anything this
//! cannot read with certainty (a unit that takes its path from a variable, a
//! drop-in, a system unit, an unparsable agent) means NOT a first run: the front
//! falls back to the ordinary disconnected jukebox, which is never wrong, while a
//! setup screen on an installed system writes a config nothing reads.

use std::path::{Path, PathBuf};

use crate::paths;

/// Where the rule looks: the environment, the current directory, and the
/// filesystem root (`/` in production; a temp dir in tests, so a test never sees
/// the real machine's units).
pub struct Host<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub cwd: Option<PathBuf>,
    pub root: PathBuf,
    pub macos: bool,
}

impl Host<'_> {
    /// `p` as seen under `root`.
    fn at(&self, p: &Path) -> PathBuf {
        match p.strip_prefix("/") {
            Ok(rel) => self.root.join(rel),
            Err(_) => self.root.join(p),
        }
    }
    fn exists(&self, p: &Path) -> bool {
        // symlink_metadata: a dangling or masked (-> /dev/null) entry still counts.
        std::fs::symlink_metadata(self.at(p)).is_ok()
    }
    fn var(&self, k: &str) -> Option<PathBuf> {
        (self.env)(k).filter(|v| Path::new(v).is_absolute()).map(PathBuf::from)
    }
}

/// The config path setup would write, when this is a first run; else why not.
pub fn decide(h: &Host) -> Result<PathBuf, String> {
    let target = paths::config_path_for(h.macos, h.env).ok_or("neither HOME nor XDG_CONFIG_HOME is usable")?;
    for c in known_configs(h, &target) {
        if h.exists(&c) {
            return Err(format!("a config exists at {}", c.display()));
        }
    }
    if h.macos {
        check_launchd(h, &target)?;
    } else {
        check_systemd(h, &target)?;
    }
    Ok(target)
}

/// Every config file the daemon could be reading, by any route we know.
fn known_configs(h: &Host, target: &Path) -> Vec<PathBuf> {
    let mut v = vec![target.to_path_buf()];
    // The daemon's own default when no path is given starts with ./hypodj.toml.
    if let Some(cwd) = &h.cwd {
        v.push(cwd.join("hypodj.toml"));
    }
    // The other platform's rule (XDG on a Mac, or HOME/.config under an XDG).
    if let Some(p) = paths::config_path_for(!h.macos, h.env) {
        v.push(p);
    }
    // The Nix module renders the config here (user and system flavours).
    if let Some(rt) = h.var("XDG_RUNTIME_DIR") {
        v.push(rt.join("hypodj/config.toml"));
    }
    v.push(PathBuf::from("/run/hypodj/config.toml"));
    if let Some(rc) = h.var("RUNTIME_CONFIG") {
        v.push(rc);
    }
    v
}

const UNIT: &str = "hypodj.service";

/// Every systemd user unit directory (the user manager's search path) that could
/// hold `hypodj.service`.
fn user_unit_dirs(h: &Host) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let home = h.var("HOME");
    if let Some(x) = h.var("XDG_CONFIG_HOME") {
        v.push(x.join("systemd/user"));
    }
    if let Some(home) = &home {
        v.push(home.join(".config/systemd/user"));
        v.push(home.join(".local/share/systemd/user"));
    }
    if let Some(x) = h.var("XDG_DATA_HOME") {
        v.push(x.join("systemd/user"));
    }
    if let Some(rt) = h.var("XDG_RUNTIME_DIR") {
        v.push(rt.join("systemd/user"));
    }
    if let Some(dirs) = (h.env)("XDG_DATA_DIRS") {
        v.extend(dirs.split(':').filter(|d| Path::new(d).is_absolute()).map(|d| Path::new(d).join("systemd/user")));
    }
    for d in ["/etc/systemd/user", "/run/systemd/user", "/usr/local/lib/systemd/user", "/usr/lib/systemd/user", "/lib/systemd/user"] {
        v.push(PathBuf::from(d));
    }
    v
}

const SYSTEM_UNIT_DIRS: [&str; 5] =
    ["/etc/systemd/system", "/run/systemd/system", "/usr/local/lib/systemd/system", "/usr/lib/systemd/system", "/lib/systemd/system"];

fn check_systemd(h: &Host, target: &Path) -> Result<(), String> {
    for d in SYSTEM_UNIT_DIRS.iter().map(PathBuf::from) {
        let u = d.join(UNIT);
        if h.exists(&u) || h.exists(&d.join(format!("{UNIT}.d"))) {
            return Err(format!("a system service is installed at {}", u.display()));
        }
    }
    for d in user_unit_dirs(h) {
        let dropin = d.join(format!("{UNIT}.d"));
        if h.exists(&dropin) {
            return Err(format!("a drop-in at {} may change the config path", dropin.display()));
        }
        let u = d.join(UNIT);
        if !h.exists(&u) {
            continue;
        }
        let text = std::fs::read_to_string(h.at(&u)).map_err(|e| format!("cannot read {} ({e})", u.display()))?;
        match unit_config(&text, h) {
            Some(p) if p == target => {}
            Some(p) => return Err(format!("{} reads {}", u.display(), p.display())),
            None => return Err(format!("cannot tell which config {} reads", u.display())),
        }
    }
    Ok(())
}

/// The config path the unit's (last) `ExecStart=` hands the daemon, with the user
/// manager's specifiers expanded. `None` for anything not a plain literal: a
/// variable, an unknown specifier, no argument, more than one argument.
pub fn unit_config(text: &str, h: &Host) -> Option<PathBuf> {
    let line = text.lines().filter_map(|l| l.trim().strip_prefix("ExecStart=")).next_back()?;
    let line = line.trim_start_matches(['-', '@', '+', '!', ':']);
    let words = split_words(line)?;
    let [_, arg] = words.as_slice() else { return None };
    if arg.contains('$') {
        return None;
    }
    let mut out = String::new();
    let mut chars = arg.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let rep = match chars.next()? {
            '%' => "%".to_string(),
            'h' => h.var("HOME")?.display().to_string(),
            'E' => h.var("XDG_CONFIG_HOME").or_else(|| h.var("HOME").map(|p| p.join(".config")))?.display().to_string(),
            't' => h.var("XDG_RUNTIME_DIR")?.display().to_string(),
            _ => return None,
        };
        out.push_str(&rep);
    }
    Path::new(&out).is_absolute().then(|| PathBuf::from(out))
}

/// systemd's word splitting, enough of it: whitespace, double and single quotes,
/// backslash escapes inside double quotes. `None` on an unterminated quote.
fn split_words(s: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut chars = s.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else { return Some(words) };
        let mut w = String::new();
        if first == '"' || first == '\'' {
            chars.next();
            loop {
                match chars.next()? {
                    '\\' if first == '"' => w.push(chars.next()?),
                    c if c == first => break,
                    c => w.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                w.push(c);
                chars.next();
            }
        }
        words.push(w);
    }
}

fn check_launchd(h: &Host, target: &Path) -> Result<(), String> {
    let mut dirs = vec![PathBuf::from("/Library/LaunchAgents"), PathBuf::from("/Library/LaunchDaemons")];
    if let Some(home) = h.var("HOME") {
        dirs.insert(0, home.join("Library/LaunchAgents"));
    }
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(h.at(&d)) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.contains("hypodj") || !name.ends_with(".plist") || name.contains("searchprovider") {
                continue;
            }
            let p = d.join(e.file_name());
            let text = std::fs::read_to_string(e.path()).map_err(|err| format!("cannot read {} ({err})", p.display()))?;
            match plist_config(&text) {
                Some(c) if c == target => {}
                Some(c) => return Err(format!("{} reads {}", p.display(), c.display())),
                None => return Err(format!("cannot tell which config {} reads", p.display())),
            }
        }
    }
    Ok(())
}

/// The second `ProgramArguments` string of a launchd plist (the daemon's config
/// argument), unescaped. `None` when there is not exactly a program and one path.
pub fn plist_config(text: &str) -> Option<PathBuf> {
    let after = text.split("<key>ProgramArguments</key>").nth(1)?;
    let array = after.split("<array>").nth(1)?.split("</array>").next()?;
    let args: Vec<String> = array
        .split("<string>")
        .skip(1)
        .filter_map(|s| s.split("</string>").next())
        .map(|s| s.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&apos;", "'").replace("&amp;", "&"))
        .collect();
    let [_, arg] = args.as_slice() else { return None };
    Path::new(arg).is_absolute().then(|| PathBuf::from(arg))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T {
        dir: PathBuf,
        env: Vec<(String, String)>,
    }

    impl T {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("hypodj-firstrun-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            T { dir, env: vec![("HOME".into(), "/home/u".into())] }
        }
        fn set(mut self, k: &str, v: &str) -> Self {
            self.env.push((k.into(), v.into()));
            self
        }
        fn put(&self, p: &str, body: &str) {
            let f = self.dir.join(p.trim_start_matches('/'));
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, body).unwrap();
        }
        fn decide(&self, macos: bool) -> Result<PathBuf, String> {
            let env = |k: &str| self.env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            decide(&Host { env: &env, cwd: Some(PathBuf::from("/home/u/src")), root: self.dir.clone(), macos })
        }
    }

    impl Drop for T {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const MINE: &str = "/home/u/.config/hypodj/config.toml";

    #[test]
    fn a_bare_machine_is_a_first_run_at_the_default_path() {
        let t = T::new("bare");
        assert_eq!(t.decide(false), Ok(PathBuf::from(MINE)));
        assert_eq!(t.decide(true), Ok(PathBuf::from(MINE)));
    }

    #[test]
    fn any_known_config_means_not_a_first_run() {
        for p in [
            MINE,
            "/home/u/src/hypodj.toml",
            "/run/user/1000/hypodj/config.toml",
            "/run/hypodj/config.toml",
            "/x/cfg/hypodj/config.toml",
        ] {
            let t = T::new("known").set("XDG_RUNTIME_DIR", "/run/user/1000").set("XDG_CONFIG_HOME", "/x/cfg");
            t.put(p, "[server]\n");
            assert!(t.decide(false).is_err(), "{p} should block setup");
        }
    }

    #[test]
    fn the_nix_module_unit_blocks_setup_while_its_runtime_config_is_gone() {
        // Guilherme's machine during a deploy: the service is stopped, so the
        // RuntimeDirectory (and the rendered config) is wiped; only the unit remains.
        let t = T::new("nix").set("XDG_RUNTIME_DIR", "/run/user/1000");
        t.put(
            "/etc/systemd/user/hypodj.service",
            "[Service]\nEnvironment=\"RUNTIME_CONFIG=%t/hypodj/config.toml\"\nExecStart=/nix/store/x-hypodj/bin/hypodj \"$RUNTIME_CONFIG\"\n",
        );
        let why = t.decide(false).unwrap_err();
        assert!(why.contains("cannot tell which config"), "{why}");
        // The home-manager flavour on the dev workstation, verbatim in shape.
        let t = T::new("hm").set("XDG_RUNTIME_DIR", "/run/user/1000");
        t.put(
            "/home/u/.config/systemd/user/hypodj.service",
            "[Service]\nExecStart=/nix/store/b-bash/bin/bash -c '/nix/store/h-hypodj/bin/hypodj \"$RUNTIME_CONFIG\"'\nExecStartPre=/nix/store/r/bin/hypodj-render-config\n",
        );
        assert!(t.decide(false).is_err());
    }

    #[test]
    fn a_unit_reading_the_default_path_keeps_setup_open() {
        // The AUR package and `djc service install` both ship `%E/hypodj/config.toml`.
        let t = T::new("aur");
        t.put("/usr/lib/systemd/user/hypodj.service", "[Service]\nExecStart=/usr/bin/hypodj %E/hypodj/config.toml\n");
        t.put("/home/u/.config/systemd/user/hypodj.service", "[Service]\nExecStart=\"/opt/hypo dj/hypodj\" %h/.config/hypodj/config.toml\n");
        assert_eq!(t.decide(false), Ok(PathBuf::from(MINE)));
    }

    #[test]
    fn a_unit_reading_another_path_or_a_drop_in_or_a_system_unit_blocks_setup() {
        let t = T::new("other");
        t.put("/home/u/.config/systemd/user/hypodj.service", "[Service]\nExecStart=/usr/bin/hypodj /srv/hypodj.toml\n");
        assert!(t.decide(false).unwrap_err().contains("/srv/hypodj.toml"));

        let t = T::new("dropin");
        t.put("/usr/lib/systemd/user/hypodj.service", "[Service]\nExecStart=/usr/bin/hypodj %E/hypodj/config.toml\n");
        t.put("/etc/systemd/user/hypodj.service.d/override.conf", "[Service]\nExecStart=\nExecStart=/usr/bin/hypodj /srv/x.toml\n");
        assert!(t.decide(false).unwrap_err().contains("drop-in"));

        let t = T::new("system");
        t.put("/etc/systemd/system/hypodj.service", "[Service]\nExecStart=/usr/bin/hypodj %E/hypodj/config.toml\n");
        assert!(t.decide(false).unwrap_err().contains("system service"));

        let t = T::new("noarg");
        t.put("/usr/lib/systemd/user/hypodj.service", "[Service]\nExecStart=/usr/bin/hypodj\n");
        assert!(t.decide(false).is_err());
    }

    #[test]
    fn a_launchd_agent_must_read_the_default_path() {
        let plist = |cfg: &str| {
            format!("<plist><dict><key>ProgramArguments</key><array><string>/opt/homebrew/bin/hypodj</string><string>{cfg}</string></array></dict></plist>")
        };
        let t = T::new("brew");
        t.put("/home/u/Library/LaunchAgents/homebrew.mxcl.hypodj.plist", &plist(MINE));
        assert_eq!(t.decide(true), Ok(PathBuf::from(MINE)));

        let t = T::new("brew-other");
        t.put("/home/u/Library/LaunchAgents/tech.familiartools.HypoDJ.plist", &plist("/Users/u/music/hypodj.toml"));
        assert!(t.decide(true).is_err());

        let t = T::new("brew-bad");
        t.put("/home/u/Library/LaunchAgents/tech.familiartools.HypoDJ.plist", "<plist>garbage");
        assert!(t.decide(true).is_err());
    }

    #[test]
    fn no_home_fails_closed() {
        let mut t = T::new("nohome");
        t.env.clear();
        assert!(t.decide(false).is_err());
    }
}
