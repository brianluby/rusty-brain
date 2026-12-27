//! Paired development evidence only. No source, path or recording overrides.
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("retrieval-evidence accepts no arguments: committed development fixtures only");
        return ExitCode::from(2);
    }
    let result = rb_eval::evidence::paired_report()
        .await
        .and_then(|report| Ok(serde_json::to_string_pretty(&report)?));
    match result {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("retrieval-evidence: invalid inputs, incomplete execution or parity failure");
            ExitCode::from(2)
        }
    }
}
