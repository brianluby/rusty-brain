//! `rusty-brain` binary entry point: init logging, parse, resolve namespace OFF
//! the async runtime, then dispatch on the runtime, and map the exit code.

use clap::Parser;
use rusty_brain::cli::Cli;
use rusty_brain::logging::init_logging;
use rusty_brain::namespace_detect::resolve_for_cli;
use rusty_brain::run::run;
use std::process::ExitCode;

fn main() -> ExitCode {
    if let Some(exit_code) = rusty_brain::client::run_internal_startup_log_collector() {
        return exit_code;
    }
    let cli = Cli::try_parse().unwrap_or_else(|err| {
        // Clap diagnostics can echo invalid values, including secrets and escapes.
        if err.use_stderr() && std::env::args_os().any(|arg| arg == "--project") {
            eprintln!("Invalid project arguments. See 'init --help' or 'doctor --help'.");
            std::process::exit(2);
        }
        err.exit()
    });
    if let Some(result) = rusty_brain::run::project_command(&cli) {
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    }
    init_logging();

    // Resolve the namespace synchronously BEFORE the runtime exists: detection
    // shells out to git and reads `CLAUDE.md`, which must not run on a tokio
    // worker thread (P1 should-fix). It never fails (degrades to Global).
    // `--namespace` short-circuits detection; `--accept-namespace-override`
    // pins an unpinned CLAUDE.md frontmatter override (W0.3).
    let namespace = resolve_for_cli(cli.namespace.as_deref(), cli.accept_namespace_override);

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to start tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(run(cli, namespace)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use rusty_brain::namespace_detect::resolve_for_cli;

    #[test]
    fn namespace_resolution_runs_without_a_tokio_runtime() {
        // This test has NO #[tokio::test] and no runtime: resolution must be a
        // plain synchronous call. It does spawn a `git` subprocess (no network)
        // and read files, which is exactly why it must run BEFORE block_on and
        // never on a tokio worker thread. A clean return here (it never fails;
        // it degrades to Global) proves it is runtime-free.
        let _ns = resolve_for_cli(None, false);
    }
}
