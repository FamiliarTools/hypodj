//! Where the config lives. One rule on Linux and macOS alike, matching the packaged
//! service units: `$XDG_CONFIG_HOME/hypodj/config.toml`, else
//! `$HOME/.config/hypodj/config.toml` (the launchd agent reads the latter on macOS).

use std::path::{Path, PathBuf};

/// The config's file name inside the hypodj config directory.
pub const CONFIG_FILE: &str = "config.toml";
/// The 0600 password file's name, next to the config, for the file store.
pub const PASSWORD_FILE: &str = "password";

/// The default config path, from an environment lookup (a closure so tests never
/// read the real process environment). `None` only when neither variable is usable.
/// A relative or blank `XDG_CONFIG_HOME` is ignored, as the XDG spec requires.
pub fn default_config_path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let base = env("XDG_CONFIG_HOME")
        .filter(|v| Path::new(v).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            env("HOME")
                .filter(|v| Path::new(v).is_absolute())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("hypodj").join(CONFIG_FILE))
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
        assert_eq!(default_config_path(&e), Some(PathBuf::from("/x/cfg/hypodj/config.toml")));
        let e = env_of(&[("HOME", "/home/u")]);
        assert_eq!(default_config_path(&e), Some(PathBuf::from("/home/u/.config/hypodj/config.toml")));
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
