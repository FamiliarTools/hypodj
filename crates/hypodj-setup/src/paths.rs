//! Where the config lives, matching the service that will read it: on Linux the
//! systemd unit's `%E/hypodj/config.toml` (`$XDG_CONFIG_HOME`, else `~/.config`);
//! on macOS always `~/.config/hypodj/config.toml`, the path the launchd agents
//! (`djc service`, Homebrew) hard-code, so `$XDG_CONFIG_HOME` is ignored there.
//! [`config_path_for`] is the one function for this rule; `djc service`'s
//! `config_path` agrees with it (a test in hypodj-cli pins that) and can adopt it.

use std::path::{Path, PathBuf};

/// The config's file name inside the hypodj config directory.
pub const CONFIG_FILE: &str = "config.toml";
/// The 0600 password file for the file store: next to the config, named after the
/// config's stem (`config.toml` -> `config.password`), so a config written into a
/// shared directory never claims a generic name like `password` that something
/// else may own, and two configs in one directory never share a secret.
pub fn password_file_for(config_path: &Path) -> PathBuf {
    let stem = config_path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("hypodj");
    config_path.parent().unwrap_or(Path::new("/")).join(format!("{stem}.password"))
}

/// The config path for a platform, from an environment lookup (a closure so tests
/// never read the real process environment). `None` only when no variable is
/// usable. A relative or blank `XDG_CONFIG_HOME` is ignored, as the XDG spec requires.
pub fn config_path_for(macos: bool, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let home = || env("HOME").filter(|v| Path::new(v).is_absolute()).map(|h| PathBuf::from(h).join(".config"));
    let base = if macos {
        home()?
    } else {
        env("XDG_CONFIG_HOME").filter(|v| Path::new(v).is_absolute()).map(PathBuf::from).or_else(home)?
    };
    Some(base.join("hypodj").join(CONFIG_FILE))
}

/// The default config path on this platform (see [`config_path_for`]).
pub fn default_config_path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    config_path_for(cfg!(target_os = "macos"), env)
}

/// The default config path from the real process environment.
pub fn default_config_path_from_env() -> Option<PathBuf> {
    default_config_path(&|k| std::env::var(k).ok())
}

/// Make `p` absolute against the current directory, without touching the disk
/// (the file may not exist yet, so `canonicalize` is not an option).
pub fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn xdg_config_home_wins_then_home_dot_config() {
        let e = env_of(&[("XDG_CONFIG_HOME", "/x/cfg"), ("HOME", "/home/u")]);
        assert_eq!(config_path_for(false, &e), Some(PathBuf::from("/x/cfg/hypodj/config.toml")));
        let e = env_of(&[("HOME", "/home/u")]);
        assert_eq!(config_path_for(false, &e), Some(PathBuf::from("/home/u/.config/hypodj/config.toml")));
    }

    #[test]
    fn macos_ignores_xdg_config_home_like_the_launchd_agent() {
        let e = env_of(&[("XDG_CONFIG_HOME", "/x/cfg"), ("HOME", "/Users/u")]);
        assert_eq!(config_path_for(true, &e), Some(PathBuf::from("/Users/u/.config/hypodj/config.toml")));
        let e = env_of(&[("XDG_CONFIG_HOME", "/x/cfg")]);
        assert_eq!(config_path_for(true, &e), None);
    }

    #[test]
    fn the_password_file_is_named_after_the_config() {
        assert_eq!(password_file_for(Path::new("/c/hypodj/config.toml")), PathBuf::from("/c/hypodj/config.password"));
        assert_eq!(password_file_for(Path::new("/home/u/notes/hypodj.toml")), PathBuf::from("/home/u/notes/hypodj.password"));
    }

    #[test]
    fn a_relative_or_blank_xdg_value_is_ignored() {
        let e = env_of(&[("XDG_CONFIG_HOME", "rel/cfg"), ("HOME", "/home/u")]);
        assert_eq!(default_config_path(&e), Some(PathBuf::from("/home/u/.config/hypodj/config.toml")));
        let e = env_of(&[("XDG_CONFIG_HOME", ""), ("HOME", "/home/u")]);
        assert_eq!(default_config_path(&e), Some(PathBuf::from("/home/u/.config/hypodj/config.toml")));
        let e = env_of(&[]);
        assert_eq!(default_config_path(&e), None);
    }
}
