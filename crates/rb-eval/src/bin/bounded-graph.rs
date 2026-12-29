//! Offline graph discovery, admission and combined trials. No external inputs.
use std::process::ExitCode;
mod decision;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("bounded-graph accepts no arguments");
        return ExitCode::from(2);
    }
    let result = rb_eval::evidence::graph_report().await;
    decision::finish("bounded-graph", result, std::io::stdout().lock())
}
