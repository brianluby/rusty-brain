//! Development comparison only. No overrides for strategy, sources or recordings.
use std::process::ExitCode;
mod decision;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("query-qualification accepts no arguments");
        return ExitCode::from(2);
    }
    let result = rb_eval::evidence::qualification_report().await;
    decision::finish("query-qualification", result, std::io::stdout().lock())
}
