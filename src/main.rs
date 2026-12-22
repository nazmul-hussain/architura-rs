//! The `architura` program.

use std::process::ExitCode;

fn main() -> ExitCode {
    architura::cli::run(std::env::args().skip(1).collect())
}
