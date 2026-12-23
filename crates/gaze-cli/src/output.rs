// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use console::Term;
use std::io::{ErrorKind, Result};

/// Standard output for results. A reader that stops early, such as `head`, is not an error, so
/// the command still finishes with its own exit status.
pub struct PlainOutput(Term);

impl PlainOutput {
    pub fn stdout() -> Self {
        Self(Term::stdout())
    }

    pub fn write_line(&self, text: &str) -> Result<()> {
        ignore_closed_pipe(self.0.write_line(text))
    }

    pub fn write_str(&self, text: &str) -> Result<()> {
        ignore_closed_pipe(self.0.write_str(text))
    }
}

fn ignore_closed_pipe(result: Result<()>) -> Result<()> {
    match result {
        Err(err) if err.kind() == ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

pub fn is_closed_pipe(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|err| err.kind() == ErrorKind::BrokenPipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_closed_reader_is_ignored() {
        assert!(ignore_closed_pipe(Err(ErrorKind::BrokenPipe.into())).is_ok());
        assert!(ignore_closed_pipe(Err(ErrorKind::StorageFull.into())).is_err());
        assert!(is_closed_pipe(
            &std::io::Error::from(ErrorKind::BrokenPipe).into()
        ));
        assert!(!is_closed_pipe(
            &std::io::Error::from(ErrorKind::StorageFull).into()
        ));
        assert!(!is_closed_pipe(&anyhow::anyhow!("daemon went away")));
    }
}
