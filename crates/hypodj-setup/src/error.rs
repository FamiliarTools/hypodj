//! The stable failure vocabulary: one code string and one exit code per way setup
//! can fail. An agent branches on these, so they never change meaning; a new way to
//! fail gets a new code.

use serde::Serialize;

/// Why setup (or `--check`) did not arm. The `as_str` form is the JSON `error.code`
/// and the exit code is the process status `djc setup` ends with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A flag or an answer is malformed (bad URL, empty user, bad bind address).
    InvalidInput,
    /// A config is already there and `--replace` was not given.
    ConfigExists,
    /// The chosen secret store cannot hold the password (no keyring reachable,
    /// keyring locked, the password file cannot be written).
    SecretStore,
    /// The config file (or its directory) could not be written.
    WriteFailed,
    /// `--check` found no config to check.
    NoConfig,
    /// `--check` found a config but could not resolve its password.
    PasswordUnresolved,
    /// This machine cannot run the connection test at all (the HTTP client does
    /// not start: no TLS roots, no resources). Local, not the server's fault.
    LocalFailure,
    /// Nothing answered at the URL (DNS, refused, timeout).
    Unreachable,
    /// Something answered but the TLS handshake or certificate was refused.
    Tls,
    /// The server is a Subsonic server and rejected the username or password.
    AuthFailed,
    /// Something answered, but not as a Subsonic server.
    NotSubsonic,
    /// The server's Subsonic API predates token authentication (1.13.0).
    TooOld,
    /// The server does not accept salted-token sign-in for this account.
    AuthUnsupported,
    /// The server answered as Subsonic but failed in a way none of the above names.
    ServerError,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidInput => "invalid_input",
            ErrorCode::ConfigExists => "config_exists",
            ErrorCode::SecretStore => "secret_store",
            ErrorCode::WriteFailed => "write_failed",
            ErrorCode::NoConfig => "no_config",
            ErrorCode::PasswordUnresolved => "password_unresolved",
            ErrorCode::LocalFailure => "local_failure",
            ErrorCode::Unreachable => "unreachable",
            ErrorCode::Tls => "tls",
            ErrorCode::AuthFailed => "auth_failed",
            ErrorCode::NotSubsonic => "not_subsonic",
            ErrorCode::TooOld => "too_old",
            ErrorCode::AuthUnsupported => "auth_unsupported",
            ErrorCode::ServerError => "server_error",
        }
    }

    /// The process exit status. 0 is success, 1 is an unexpected internal failure,
    /// 2 is a usage error the CLI parser raises before this crate is reached.
    /// Local refusals are 3..=9, server-side ones 10..=19.
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::InvalidInput => 2,
            ErrorCode::ConfigExists => 3,
            ErrorCode::SecretStore => 4,
            ErrorCode::WriteFailed => 5,
            ErrorCode::NoConfig => 6,
            ErrorCode::PasswordUnresolved => 7,
            ErrorCode::LocalFailure => 8,
            ErrorCode::Unreachable => 10,
            ErrorCode::Tls => 11,
            ErrorCode::AuthFailed => 12,
            ErrorCode::NotSubsonic => 13,
            ErrorCode::TooOld => 14,
            ErrorCode::AuthUnsupported => 15,
            ErrorCode::ServerError => 16,
        }
    }

    /// Every code, for the documentation table and its test.
    pub const ALL: [ErrorCode; 14] = [
        ErrorCode::InvalidInput,
        ErrorCode::ConfigExists,
        ErrorCode::SecretStore,
        ErrorCode::WriteFailed,
        ErrorCode::NoConfig,
        ErrorCode::PasswordUnresolved,
        ErrorCode::LocalFailure,
        ErrorCode::Unreachable,
        ErrorCode::Tls,
        ErrorCode::AuthFailed,
        ErrorCode::NotSubsonic,
        ErrorCode::TooOld,
        ErrorCode::AuthUnsupported,
        ErrorCode::ServerError,
    ];
}

/// A refusal: the stable code plus the one human sentence every front shows verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct SetupError {
    pub code: ErrorCode,
    pub message: String,
}

impl SetupError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    /// The message as a sentence: a capital first letter (unless it opens with an
    /// address, which keeps its case) and a full stop.
    pub fn sentence(&self) -> String {
        sentence(&self.message)
    }

    /// What every front shows for a refusal, word for word.
    pub fn spoken(&self) -> hypodj_style::Spoken {
        hypodj_style::Spoken::new(hypodj_style::State::Refused, vec![self.sentence(), "Nothing was written.".into()])
    }
}

/// Capitalise and end with a full stop; an opening URL keeps its case.
pub fn sentence(msg: &str) -> String {
    let lower = msg.to_ascii_lowercase();
    let mut out = if lower.starts_with("http://") || lower.starts_with("https://") {
        msg.to_string()
    } else {
        let mut c = msg.chars();
        match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => String::new(),
        }
    };
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_keeps_an_opening_address_as_typed() {
        assert_eq!(sentence("http://m refused it"), "http://m refused it.");
        assert_eq!(sentence("the keyring is locked"), "The keyring is locked.");
        assert_eq!(sentence("done."), "Done.");
    }

    #[test]
    fn codes_and_exit_statuses_are_distinct_and_never_collide_with_success_or_usage() {
        let mut names = std::collections::HashSet::new();
        let mut exits = std::collections::HashSet::new();
        for c in ErrorCode::ALL {
            assert!(names.insert(c.as_str()), "duplicate code {}", c.as_str());
            // invalid_input deliberately shares 2 with the parser's usage error: both
            // mean "what you typed is wrong", and an agent treats them the same.
            if c != ErrorCode::InvalidInput {
                assert!(exits.insert(c.exit_code()), "duplicate exit {}", c.exit_code());
                assert!(c.exit_code() > 2);
            }
            // The serde name and as_str agree, so JSON and text never disagree.
            assert_eq!(serde_json::to_value(c).unwrap(), serde_json::json!(c.as_str()));
        }
    }
}
