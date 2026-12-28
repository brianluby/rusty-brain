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
