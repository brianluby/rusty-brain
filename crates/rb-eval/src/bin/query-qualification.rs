//! Development comparison only. No overrides for strategy, sources or recordings.
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("query-qualification accepts no arguments");
        return ExitCode::from(2);
    }
    match rb_eval::evidence::qualification_report()
        .await
        .and_then(|(passed, report)| Ok((passed, serde_json::to_string_pretty(&report)?)))
    {
        Ok((passed, json)) => {
            println!("{json}");
            ExitCode::from(u8::from(!passed))
        }
        Err(_) => {
            eprintln!("query-qualification: invalid inputs or incomplete comparison");
            ExitCode::from(2)
        }
    }
}
