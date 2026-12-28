use std::process::ExitCode;

pub(super) fn finish(
    command: &str,
    result: anyhow::Result<(bool, impl serde::Serialize)>,
    mut output: impl std::io::Write,
) -> ExitCode {
    match result.and_then(|(passed, report)| {
        let json = serde_json::to_string_pretty(&report)?;
        writeln!(output, "{json}")?;
        output.flush()?;
        Ok(passed)
    }) {
        Ok(passed) => ExitCode::from(u8::from(!passed)),
        Err(_) => {
            eprintln!("{command}: invalid inputs, incomplete comparison or output failure");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_distinguishes_promotion_rejection_and_incomplete_execution() {
        let command = env!("CARGO_BIN_NAME");
        for (passed, status) in [(true, 0), (false, 1)] {
            let mut output = Vec::new();
            let report = serde_json::json!({"passed": passed});
            assert_eq!(
                finish(command, Ok((passed, &report)), &mut output),
                ExitCode::from(status)
            );
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output).ok(),
                Some(report)
            );
        }
        let mut output = Vec::new();
        let incomplete: anyhow::Result<(bool, serde_json::Value)> = Err(anyhow::anyhow!("private"));
        assert_eq!(finish(command, incomplete, &mut output), ExitCode::from(2));
        assert!(output.is_empty());
    }

    #[test]
    fn output_failure_overrides_both_completed_verdicts() {
        for passed in [true, false] {
            let mut full = &mut [][..];
            let command = env!("CARGO_BIN_NAME");
            assert_eq!(
                finish(command, Ok((passed, true)), &mut full),
                ExitCode::from(2)
            );
            // The buffer accepts the entire report; only the final flush fails.
            let buffered = std::io::BufWriter::with_capacity(64, full);
            assert_eq!(
                finish(command, Ok((passed, true)), buffered),
                ExitCode::from(2)
            );
        }
    }
}
