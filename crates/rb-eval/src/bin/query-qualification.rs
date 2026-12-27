//! Development comparison only. No overrides for strategy, sources or recordings.
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("query-qualification accepts no arguments");
        return ExitCode::from(2);
    }
    let result = rb_eval::evidence::qualification_report().await;
    finish(result, std::io::stdout().lock())
}

fn finish(
    result: anyhow::Result<(bool, impl serde::Serialize)>,
    mut output: impl std::io::Write,
) -> ExitCode {
    match result.and_then(|(passed, report)| {
        let json = serde_json::to_string_pretty(&report)?;
        writeln!(output, "{json}")?;
        Ok(passed)
    }) {
        Ok(passed) => ExitCode::from(u8::from(!passed)),
        Err(_) => {
            eprintln!(
                "query-qualification: invalid inputs, incomplete comparison or output failure"
            );
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_distinguishes_promotion_rejection_and_incomplete_execution() {
        for (passed, status) in [(true, 0), (false, 1)] {
            let mut output = Vec::new();
            let report = serde_json::json!({"passed": passed});
            assert_eq!(
                finish(Ok((passed, &report)), &mut output),
                ExitCode::from(status)
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output).ok(),
                Some(report)
            );
        }
        let mut output = Vec::new();
        let incomplete: anyhow::Result<(bool, serde_json::Value)> = Err(anyhow::anyhow!("private"));
        assert_eq!(finish(incomplete, &mut output), ExitCode::from(2));
        assert!(output.is_empty());
        // A completed comparison is not a usable report if the sink fails.
        let mut full = &mut [][..];
        assert_eq!(finish(Ok((true, true)), &mut full), ExitCode::from(2));
    }
}
