//! @layer workspace tooling
//! @purpose Offline architecture, contract and release checks
//! @invariants Checks are read-only and fail on missing inputs
//! @public-surface cargo xtask arch [--no-hygiene] | contracts [check|generate [--check]] | schema <ref> <cur> | package [--artifacts] | cef package [...] | linux-payload [--verify-elf [<path>]] | release linux [...] | release check-staging <dir> [...]

mod arch;
mod arch_hygiene;
mod arch_lex;
mod cef_package;
mod cef_package_cli;
mod contracts;
mod contracts_gen;
mod linux_payload;
mod linux_release;
mod package;
mod release_staging;
mod schema;
mod tar_zst;
#[cfg(test)]
mod tests;

use std::{env, fs, path::Path, process::ExitCode};
use thiserror::Error;

#[derive(Debug, Error)]
enum Error {
    #[error("{0}")]
    Check(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Regex(#[from] regex::Error),
}

type Result<T> = std::result::Result<T, Error>;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|dir| dir.join("core/xtask/Cargo.toml").is_file())
        .unwrap_or(Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn read(path: &str) -> Result<String> {
    fs::read_to_string(root().join(path)).map_err(|e| Error::Check(format!("{path}: {e}")))
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["schema", reference, current] => schema::check(Path::new(reference), Path::new(current)),
        ["arch"] => arch::check(true),
        ["arch", "--no-hygiene"] => arch::check(false),
        ["contracts"] | ["contracts", "check"] => contracts::check(),
        ["contracts", "generate"] => contracts_gen::run(false),
        ["contracts", "generate", "--check"] => contracts_gen::run(true),
        ["package"] => package::check(false),
        ["package", "--artifacts"] => package::check(true),
        ["cef", "package", ..] => cef_package::run(&args[2..]),
        ["linux-payload", ..] => linux_payload::run(&args[1..]),
        ["release", "linux", ..] => linux_release::run(&args[2..]),
        ["release", "check-staging", ..] => release_staging::run(&args[2..]),
        _ => Err(Error::Check(
            "usage: cargo xtask arch [--no-hygiene] | contracts [check|generate [--check]] | schema <reference> <current> | package [--artifacts] | cef package [...] | linux-payload [--verify-elf [<path>]] | release linux [...] | release check-staging <dir> [...]".into(),
        )),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}
