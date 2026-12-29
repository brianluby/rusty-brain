//! A single local observation. Never open SQLite here, even in read-only mode.
use super::{Report, Status};
use rb_config::EffectiveConfig;
use rb_types::{Namespace, ProjectReadiness};
use serde_json::json;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::UnixStream;

const VERIFY: &str =
    "Check the selected database and socket in this shell. Do not migrate on conflicting evidence.";
const RESTART: &str="Check the daemon build and restart it explicitly on a verified profile after rollback preparation.";

fn uid() -> u32 {
    // SAFETY: geteuid is infallible and takes no arguments.
    #[allow(unsafe_code)]
    unsafe {
        libc::geteuid()
    }
}
fn private(md: &fs::Metadata, mode: u32) -> bool {
    md.uid() == uid() && md.mode() & 0o7777 == mode
}

#[derive(PartialEq)]
struct Database {
    path: PathBuf,
    identity: (u64, u64),
}
fn database(path: &Path) -> Option<Database> {
    let path = path.canonicalize().ok()?;
    let md = path.symlink_metadata().ok()?;
    (md.is_file() && private(&md, 0o600)).then(|| Database {
        path,
        identity: (md.dev(), md.ino()),
    })
}
fn private_socket(socket: &Path) -> bool {
    let parent = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    parent
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir() && private(&m, 0o700))
        && socket
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket() && private(&m, 0o600))
}

async fn request(
    report: &mut Report,
    socket: &Path,
    ns: &Namespace,
) -> Result<Option<ProjectReadiness>, &'static str> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|_| "unreachable")?;
    if !stream.peer_cred().is_ok_and(|c| c.uid() == uid()) {
        return Err("unverified_peer");
    }
    let mut client = rb_proto::Client::handshake(stream, ns.clone(), None)
        .await
        .map_err(|_| "handshake_rejected")?;
    let supported = client.supports_project_readiness();
    let decisions = client.advertises_agent_decisions();
    let anchors = client.supports_anchors();
    report.add(
        "protocol",
        "service",
        if supported && anchors && decisions {
            Status::Ok
        } else {
            Status::Warn
        },
        "handshake",
        if !supported {
            "legacy_peer"
        } else if !anchors || !decisions {
            "decision_unavailable"
        } else {
            "compatible"
        },
        json!({"anchors":anchors,"agent_decisions":decisions,"project_readiness":supported}),
        RESTART,
    );
    if !supported {
        return Ok(None);
    }
    client
        .project_readiness()
        .await
        .map(Some)
        .map_err(|_| "invalid_or_failed_probe")
}

pub(super) fn unavailable(report: &mut Report) {
    for name in [
        "writer",
        "identity_match",
        "serving",
        "serving_enrichment",
        "input_version",
        "vectors",
    ] {
        report.add(
            name,
            "service",
            Status::Unknown,
            "probe",
            "no_verified_sample",
            json!({}),
            VERIFY,
        );
    }
}

pub(super) fn inspect(
    report: &mut Report,
    cfg: &EffectiveConfig,
    ns: Option<&Namespace>,
    expected: Option<(&str, usize)>,
) {
    let socket_ok = private_socket(&cfg.socket_path);
    let before = database(&cfg.db_path);
    for (name,valid,hint) in [("socket",socket_ok,"Check for an existing owner-only socket (0600) in a private directory (0700)."),("database",before.is_some(),"Check that the selected database is an existing regular file owned by this account (0600).")]{
        report.add(name,"client",if valid{Status::Ok}else{Status::Fail},"filesystem",if valid{"private"}else{"missing_or_unsafe"},json!({}),hint);
    }
    let (Some(ns), Some(before), true) = (ns, before, socket_ok) else {
        report.add(
            "protocol",
            "service",
            Status::Unknown,
            "preflight",
            "not_probed",
            json!({}),
            VERIFY,
        );
        unavailable(report);
        return;
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| "runtime_unavailable")
        .and_then(|rt| {
            rt.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    request(report, &cfg.socket_path, ns),
                )
                .await
                .map_err(|_| "timeout")?
            })
        });
    let sample = match result {
        Ok(Some(r)) => r,
        Ok(None) => {
            unavailable(report);
            return;
        }
        Err(reason) => {
            let name = if report.checks.iter().any(|c| c.name == "protocol") {
                "probe"
            } else {
                "protocol"
            };
            report.add(
                name,
                "service",
                Status::Fail,
                "uds",
                reason,
                json!({}),
                RESTART,
            );
            unavailable(report);
            return;
        }
    };
    report.add(
        "writer",
        "service",
        if sample.writer_alive {
            Status::Ok
        } else {
            Status::Fail
        },
        "probe",
        if sample.writer_alive { "alive" } else { "dead" },
        json!({}),
        RESTART,
    );
    let stable = database(&cfg.db_path).as_ref() == Some(&before);
    let file_match = sample.db_file_identity.map(|id| id == before.identity);
    let path_match =
        (!sample.db_path.is_empty()).then(|| Path::new(&sample.db_path) == before.path);
    let namespace_match = sample.namespace == ns.as_db_string();
    let checks = [
        file_match,
        path_match,
        sample.site_matches,
        Some(stable),
        Some(namespace_match),
    ];
    let (status, reason) = if checks.contains(&Some(false)) {
        (Status::Fail, "mismatch")
    } else if checks.contains(&None) {
        (Status::Unknown, "unverified")
    } else {
        (Status::Ok, "consistent")
    };
    report.add("identity_match","service",status,"probe",reason,json!({"namespace":namespace_match,"path":path_match,"admitted_file":file_match,"unchanged":stable,"site":sample.site_matches}),VERIFY);
    if status != Status::Ok {
        for name in ["serving", "serving_enrichment", "input_version", "vectors"] {
            report.add(
                name,
                "service",
                Status::Unknown,
                "probe",
                "unverified_identity",
                json!({}),
                VERIFY,
            );
        }
        return;
    }
    compare(report, &sample, expected);
}

fn compare(report: &mut Report, r: &ProjectReadiness, expected: Option<(&str, usize)>) {
    let configured = expected.map(|(model, dim)| model == r.model && dim == r.dimension);
    let stored = r.db_model.as_ref().map(|model| *model == r.model);
    let dimension = r.db_dimension.map(|dim| dim == r.dimension);
    let comparisons = [configured, stored, dimension];
    let deterministic = r.model == rb_embed::DeterministicProvider::MODEL_ID;
    let remote = r.model == rb_embed::VOYAGE_DEFAULT_MODEL;
    let (status, reason) = if comparisons.contains(&Some(false)) {
        (Status::Fail, "embedding_mismatch")
    } else if comparisons.contains(&None) {
        (Status::Unknown, "incomplete_stamps")
    } else if deterministic {
        (Status::Warn, "deterministic")
    } else if remote {
        (Status::Warn, "voyage")
    } else {
        (Status::Ok, "matches")
    };
    report.add("serving","service",status,"probe",reason,json!({"matches_configuration":configured,"stored_model_matches":stored,"stored_dimension_matches":dimension,"dimension":r.dimension,"deterministic":deterministic,"voyage":remote}),"Matching dimensions alone do not establish a compatible model. Check for remote disclosure before use.");
    report.add(
        "serving_enrichment",
        "service",
        if r.enrichment_active {
            Status::Warn
        } else {
            Status::Ok
        },
        "probe",
        if r.enrichment_active {
            "remote_active"
        } else {
            "inactive"
        },
        json!({}),
        "Verify permission before sending content to an external enricher.",
    );
    let current = r.input_version == rb_daemon::EMBEDDING_INPUT_VERSION;
    report.add(
        "input_version",
        "service",
        if current { Status::Ok } else { Status::Warn },
        "probe",
        if current { "matches" } else { "different" },
        json!({}),
        RESTART,
    );
    let (status, reason) = match &r.coverage {
        None => (Status::Unknown, "unavailable"),
        Some(c) if c.live == 0 => (Status::Warn, "empty"),
        Some(c) if c.pending != 0 => (Status::Warn, "pending"),
        Some(_) if !current || status != Status::Ok => (Status::Warn, "stamps_only"),
        Some(_) => (Status::Ok, "current_stamps"),
    };
    report.add("vectors","project",status,"snapshot",reason,json!(r.coverage),"Project counts are relative to this daemon. They do not certify vector quality or whole-store completion.");
}
