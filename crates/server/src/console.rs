//! The output of the server and of the commands on the terminal.

use std::fmt;
use std::io::{self, Write as _};
use std::time::Duration;

/// A duration as a person reads it: `1.5ms`.
pub struct Elapsed(pub Duration);

impl fmt::Display for Elapsed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `Duration` has no `Display`: its `Debug` gives the readable form.
        return fmt::Debug::fmt(&self.0, f);
    }
}

/// Writes a line on the standard error. There is no other place to report a failure of this write.
pub fn error(message: &str) {
    writeln!(io::stderr(), "{message}").unwrap_or_default();
}

/// Writes a line on the standard output.
///
/// # Errors
///
/// When the standard output is closed or full.
pub fn print(message: &str) -> io::Result<()> {
    return writeln!(io::stdout(), "{message}");
}
