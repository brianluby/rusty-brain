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

#[cfg(test)]
mod tests {
    use super::*;
    use decision::finish;

    #[test]
    fn status_distinguishes_promotion_rejection_and_incomplete_execution() {
        for (passed, status) in [(true, 0), (false, 1)] {
            let mut output = Vec::new();
            let report = serde_json::json!({"passed": passed});
            assert_eq!(
                finish("query-qualification", Ok((passed, &report)), &mut output),
                ExitCode::from(status)
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output).ok(),
                Some(report)
            );
        }
        let mut output = Vec::new();
        let incomplete: anyhow::Result<(bool, serde_json::Value)> = Err(anyhow::anyhow!("private"));
        assert_eq!(
            finish("query-qualification", incomplete, &mut output),
            ExitCode::from(2)
        );
        assert!(output.is_empty());
        // A completed comparison is not a usable report if the sink fails.
        let mut full = &mut [][..];
        assert_eq!(
            finish("query-qualification", Ok((true, true)), &mut full),
            ExitCode::from(2)
        );
    }
}
