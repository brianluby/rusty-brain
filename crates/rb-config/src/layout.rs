//! Static installer layouts. Inspection never interprets a shell command or loads an extension.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct JsonHost {
    pub agent: &'static str,
    pub file: &'static str,
    pub events: &'static [&'static str],
    pub tool: &'static str,
}

pub const CLAUDE: JsonHost = JsonHost {
    agent: "claude-code",
    file: ".claude/settings.json",
    events: &[
        "SessionStart",
        "UserPromptSubmit",
        "PostToolUse",
        "Stop",
        "SessionEnd",
        "PreCompact",
    ],
    tool: "PostToolUse",
};
pub const GEMINI: JsonHost = JsonHost {
    agent: "gemini",
    file: ".gemini/settings.json",
    events: &["SessionStart", "AfterTool", "SessionEnd", "PreCompress"],
    tool: "AfterTool",
};
pub const CODEX: JsonHost = JsonHost {
    agent: "codex",
    file: ".codex/hooks.json",
    events: &["SessionStart", "PostToolUse", "Stop", "PreCompact"],
    tool: "PostToolUse",
};
pub const MARKER: &str = "rusty-brain";
pub const MATCHER: &str = "*";
pub const OMP_FILE: &str = ".omp/extensions/rusty-brain.ts";
pub const OMP_SOURCE: &str = include_str!("../../rb-install/assets/omp-extension.ts");
pub const HOOKS_DECLARATION: &str = "const INSTALLED_HOOKS_BINARY = \"rusty-brain-hooks\";";

#[cfg(not(windows))]
pub fn shell_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', r"'\''"))
}
#[cfg(windows)]
pub fn shell_quote(path: &str) -> String {
    format!("\"{}\"", path.replace('"', "\"\""))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Groups {
    Absent,
    Drift,
    Unknown,
    Target(PathBuf),
}

pub fn inspect_groups(settings: &Value, host: JsonHost) -> Groups {
    let Some(hooks) = settings.get("hooks") else {
        return Groups::Absent;
    };
    let Some(events) = hooks.as_object() else {
        return Groups::Unknown;
    };
    let mut seen = 0;
    let mut command = None;
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else {
            return Groups::Unknown;
        };
        let mut found = false;
        for group in groups {
            if !group.is_object() {
                return Groups::Unknown;
            }
            if group.get(MARKER).is_none() {
                continue;
            }
            let tool = event == host.tool;
            if found
                || !host.events.contains(&event.as_str())
                || group[MARKER] != true
                || group.as_object().map(|g| g.len()) != Some(2 + usize::from(tool))
                || (tool && group["matcher"] != MATCHER)
            {
                return Groups::Drift;
            }
            found = true;
            seen += 1;
            let Some([entry]) = group["hooks"].as_array().map(Vec::as_slice) else {
                return Groups::Drift;
            };
            let Some(cmd) = entry["command"].as_str() else {
                return Groups::Drift;
            };
            if entry["type"] != "command"
                || entry.as_object().map(|e| e.len()) != Some(2)
                || command.is_some_and(|prev| prev != cmd)
            {
                return Groups::Drift;
            }
            command = Some(cmd);
        }
    }
    let Some(command) = command else {
        return Groups::Absent;
    };
    if seen != host.events.len() {
        return Groups::Drift;
    }
    let Some((quoted, agent)) = command.rsplit_once(" --agent ") else {
        return Groups::Unknown;
    };
    if agent != host.agent {
        return Groups::Drift;
    }
    #[cfg(not(windows))]
    let target = quoted
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map(|s| s.replace(r"'\''", "'"));
    #[cfg(windows)]
    let target = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(|s| s.replace("\"\"", "\""));
    match target {
        Some(path) if !path.is_empty() && shell_quote(&path) == quoted => {
            Groups::Target(path.into())
        }
        _ => Groups::Unknown,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Asset {
    Unowned,
    Drift,
    Stale,
    Target(PathBuf),
}

pub fn inspect_omp(root: &Path) -> io::Result<Asset> {
    let source = crate::file::read_inspection_file(&root.join(OMP_FILE))?;
    if !source.starts_with("// rusty-brain-owned-asset:") {
        return Ok(Asset::Unowned);
    }
    let Some((header, body)) = source.split_once('\n') else {
        return Ok(Asset::Drift);
    };
    if header
        != format!(
            "// rusty-brain-owned-asset:v1 sha256={:x}",
            Sha256::digest(body)
        )
    {
        return Ok(Asset::Drift);
    }
    let Some((before, after)) = OMP_SOURCE.split_once(HOOKS_DECLARATION) else {
        return Ok(Asset::Stale);
    };
    let literal = body
        .strip_prefix(before)
        .and_then(|s| s.strip_suffix(after))
        .and_then(|s| s.strip_prefix("const INSTALLED_HOOKS_BINARY = "))
        .and_then(|s| s.strip_suffix(';'));
    let Some(path) = literal.and_then(|s| serde_json::from_str::<String>(s).ok()) else {
        return Ok(Asset::Stale);
    };
    if !Path::new(&path).is_absolute() || serde_json::to_string(&path).ok().as_deref() != literal {
        return Ok(Asset::Drift);
    }
    Ok(Asset::Target(path.into()))
}
