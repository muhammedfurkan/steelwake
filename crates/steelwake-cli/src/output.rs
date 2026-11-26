//! Human and JSON output. Machine output goes to stdout, diagnostics to stderr.

use std::process::ExitCode;

use serde_json::{Value, json};

/// A failure with a stable exit code: 1 operation failed, 2 invalid arguments/config, 3 validation failed.
#[derive(Debug)]
pub(crate) struct CliError {
    pub(crate) exit: u8,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl CliError {
    pub(crate) fn operation(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit: 1,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn usage(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit: 2,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn validation(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit: 3,
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Out {
    pub(crate) json: bool,
    pub(crate) quiet: bool,
}

impl Out {
    /// Prints a success result: the JSON envelope on stdout, or `human` text unless `--quiet`.
    pub(crate) fn success(self, command: &str, data: &Value, human: &str) -> ExitCode {
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &json!({"ok": true, "command": command, "data": data})
                )
                .unwrap_or_default()
            );
        } else if !self.quiet && !human.is_empty() {
            println!("{human}");
        }
        ExitCode::SUCCESS
    }

    /// Prints a failure: the JSON envelope on stdout (JSON mode) and the message on stderr.
    pub(crate) fn failure(self, command: &str, error: &CliError) -> ExitCode {
        if self.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"ok": false, "command": command, "error": {"code": error.code, "message": error.message}})).unwrap_or_default()
            );
        }
        eprintln!("error[{}]: {}", error.code, error.message);
        ExitCode::from(error.exit)
    }

    /// A progress/diagnostic line on stderr, suppressed by `--quiet`.
    pub(crate) fn note(self, text: &str) {
        if !self.quiet {
            eprintln!("{text}");
        }
    }
}
