//! Read-only evidence for one invocation. No normal startup or warning output.
mod service;
mod wiring;

use crate::{
    cli::Cli,
    serve::{self, ProviderKind},
};
use clap::Parser;
use rb_config::{
    namespace::{self, Claim, Disk, Head, Index, Pin, ProjectInspection},
    ConfigSources, EffectiveConfig,
};
use rb_types::Namespace;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::Write;

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ok,
    Warn,
    Fail,
    Unknown,
    Skipped,
}

#[derive(Serialize)]
struct Check {
    name: &'static str,
    scope: &'static str,
    status: Status,
    source: &'static str,
    reason: &'static str,
    facts: Value,
    hint: &'static str,
}

#[derive(Default, Serialize)]
struct Report {
    checks: Vec<Check>,
}

impl Report {
    // Keep free-form paths, exception messages and environment values out of
    // both renderers. Facts are exclusively counts, enum labels and comparisons.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        name: &'static str,
        scope: &'static str,
        status: Status,
        source: &'static str,
        reason: &'static str,
        facts: Value,
        hint: &'static str,
    ) {
        self.checks.push(Check {
            name,
            scope,
            status,
            source,
            reason,
            facts,
            hint,
        });
    }

    fn print(&self, json: bool) -> anyhow::Result<()> {
        let count = |s| self.checks.iter().filter(|c| c.status == s).count();
        let failed = count(Status::Fail);
        let totals = json!({"ok":count(Status::Ok),"warn":count(Status::Warn),"fail":failed,"unknown":count(Status::Unknown),"skipped":count(Status::Skipped)});
        let mut out = std::io::stdout().lock();
        if json {
            serde_json::to_writer(&mut out, &json!({"checks":self.checks,"totals":totals}))?;
            writeln!(out)?;
        } else {
            for c in &self.checks {
                writeln!(
                    out,
                    "[{}] {} / {} ({}): {} {} — {}",
                    json!(c.status).as_str().unwrap_or_default(),
                    c.scope,
                    c.name,
                    c.source,
                    c.reason,
                    c.facts,
                    c.hint
                )?;
            }
            writeln!(out, "Totals: {totals}")?;
        }
        out.flush()?;
        anyhow::ensure!(failed == 0, "project inspection found failures");
        Ok(())
    }

    fn identity(&mut self, p: &ProjectInspection) {
        let selected = p.effective.as_ref();
        let scope = selected.map(|s| &s.namespace);
        let projected = p.without_flag.as_ref();
        let differs = |other: Option<&Namespace>| scope.zip(other).map(|(a, b)| a != b);
        let host_differs = differs(projected.map(|s| &s.namespace));
        let detected = p.detected.as_ref().map(|s| &s.namespace);
        let kind = |ns: &Namespace| match ns {
            Namespace::Global => "global",
            Namespace::Project(_) => "project",
            Namespace::Session { .. } => "session",
        };
        let uncertain = matches!(p.head, Head::Invalid | Head::Unknown)
            || matches!(p.disk, Disk::Unknown)
            || matches!(p.index, Index::Unknown)
            || matches!(p.pin, Pin::Unknown | Pin::Invalid | Pin::Stale)
            || matches!(p.claim, Claim::Unknown | Claim::Rejected);
        let divergent = !matches!(p.disk, Disk::Clean | Disk::Absent)
            || !matches!(p.index, Index::Clean | Index::Absent);
        let (status, reason) = if scope.is_none() {
            (Status::Unknown, "unresolved")
        } else if p.probe_namespace().is_none() {
            (Status::Warn, "unverified_fallback")
        } else if uncertain || divergent || p.masked() || host_differs == Some(true) {
            (Status::Warn, "review_selection")
        } else {
            (Status::Ok, "project_selected")
        };
        self.add("identity","project",status,"resolver",reason,json!({
            "scope":scope.map(kind), "detected_scope":detected.map(kind),
            "effective_differs_from_detection":differs(detected),
            "effective_source":selected.map(|s|s.source),"detected_source":p.detected.as_ref().map(|s|s.source),
            "flag_override":p.flag_active,"env_override":p.env_active,"masked":p.masked(),
            "effective_differs_from_head":differs(p.committed.as_ref()),"checkout":p.checkout,"head":p.head,
            "index":p.index,"disk":p.disk,"pin":p.pin,"claim":p.claim,"probe_allowed":p.probe_namespace().is_some()
        }),"Review init --project before sharing a namespace. Namespaces are not access controls.");
        self.add("launch_projection","hosts",if host_differs==Some(true){Status::Warn}else{Status::Unknown},"same_environment",if host_differs==Some(true){"without_flag_differs"}else{"host_context_unverified"},json!({"without_flag_differs":host_differs}),"Check each launch directory and environment. Restart MCP after a change; hooks use event cwd.");
    }

    fn configured(
        &mut self,
        cfg: &EffectiveConfig,
        sources: &ConfigSources,
    ) -> Option<(&'static str, usize)> {
        self.add("configuration","client",if cfg.warnings.is_empty(){Status::Ok}else{Status::Warn},"settings",if cfg.warnings.is_empty(){"resolved"}else{"ignored_settings"},json!({"file_present":sources.file_present,"socket":sources.socket,"database":sources.database,"backend":sources.backend,"local_model":sources.local_model,"enrichment_url":sources.enrichment_url,"enrichment_model":sources.enrichment_model}),"Check environment overrides before comparing to a running daemon.");
        let kind = serve::configured_provider(cfg);
        let expected = kind.expected_space(cfg.local_model.as_deref());
        let (status, reason, hint) = match kind {
            ProviderKind::Deterministic => (
                Status::Warn,
                "deterministic",
                "Non-semantic vectors. Evaluate a semantic provider separately before rollout.",
            ),
            ProviderKind::Voyage => (
                Status::Warn,
                "voyage",
                "Remote embeddings can disclose content. Key validity is not checked.",
            ),
            ProviderKind::Local if !cfg!(feature = "local") => (
                Status::Fail,
                "local_not_compiled",
                "Use a trusted local-feature build. No fallback was selected.",
            ),
            ProviderKind::Local if expected.is_none() => (
                Status::Fail,
                "unsupported_model",
                "Check the configured local model. No fallback was selected.",
            ),
            ProviderKind::Local => (
                Status::Ok,
                "local",
                "Local selection does not prove that inference works.",
            ),
        };
        self.add(
            "provider",
            "client",
            status,
            "settings",
            reason,
            json!({"expected_dimension":expected.map(|s|s.1)}),
            hint,
        );
        #[cfg(feature = "local")]
        if kind == ProviderKind::Local && expected.is_some() {
            use rb_embed::CachedPin;
            let (status, reason) = match rb_embed::cached_pin() {
                CachedPin::Missing => (Status::Warn, "missing"),
                CachedPin::Corrupt => (Status::Fail, "corrupt"),
                CachedPin::Unknown => (Status::Unknown, "inaccessible"),
                CachedPin::Verified => (Status::Ok, "verified_here"),
            };
            self.add("cache","client",status,"local_files",reason,json!({}),"Missing files may download on first use. Verify the daemon cache separately; HF_HOME may differ.");
        }
        if kind != ProviderKind::Local || expected.is_none() {
            self.add(
                "cache",
                "client",
                Status::Skipped,
                "settings",
                "not_applicable",
                json!({}),
                "Only a supported local provider has pinned files to inspect.",
            );
        }
        let remote = cfg.enrich_base_url.is_some();
        self.add(
            "enrichment",
            "client",
            if remote { Status::Warn } else { Status::Ok },
            "settings",
            if remote {
                "endpoint_configured"
            } else {
                "no_endpoint"
            },
            json!({"model_configured":cfg.enrich_model.is_some()}),
            "An external enrichment endpoint can receive content independently of embeddings.",
        );
        expected
    }
}

pub(crate) fn run(cli: &Cli) -> anyhow::Result<()> {
    let mut report = Report::default();
    let decision = Cli::try_parse_from(["rb", "decision", "get", "test"]).is_ok();
    let recovery = Cli::try_parse_from(["rb", "restore", "--recovery", "snapshot"]).is_ok();
    let doctor = Cli::try_parse_from(["rb", "doctor", "--project"]).is_ok();
    let commands = json!({"decision":decision,"recovery":recovery,"project_doctor":doctor,
        "local_compiled":cfg!(feature="local"),"version":env!("CARGO_PKG_VERSION")});
    let all = decision && recovery && doctor;
    report.add("cli","client",if all{Status::Ok}else{Status::Warn},"executing_build",if all{"commands_present"}else{"missing_commands"},commands,"Use a trusted current build by absolute path. A matching package version is not sufficient.");
    let cwd =
        std::env::current_dir().map_err(|_| anyhow::anyhow!("launch directory unavailable"))?;
    let p = namespace::inspect_current(&cwd, cli.namespace.as_deref());
    report.identity(&p);
    let project = p.effective.as_ref().and_then(|s| match &s.namespace {
        Namespace::Project(name) => Some(name.as_str()),
        _ => None,
    });
    wiring::inspect(&mut report, &cwd, p.root.as_deref(), project);
    let accept = serve::accept_model_change_from_env();
    report.add(
        "model_change",
        "client",
        if accept { Status::Warn } else { Status::Ok },
        "environment",
        if accept {
            "acceptance_enabled"
        } else {
            "not_enabled"
        },
        json!({}),
        "Do not change model space without separate approval and verified offline rollback.",
    );
    match EffectiveConfig::inspect() {
        Ok((cfg, sources)) => {
            let expected = report.configured(&cfg, &sources);
            service::inspect(&mut report, &cfg, p.probe_namespace(), expected);
        }
        Err(_) => {
            report.add(
                "configuration",
                "client",
                Status::Fail,
                "settings",
                "invalid_or_unavailable",
                json!({}),
                "Check file type, size, permissions and syntax before retrying.",
            );
            for name in [
                "provider",
                "enrichment",
                "cache",
                "socket",
                "database",
                "protocol",
            ] {
                report.add(
                    name,
                    "client",
                    Status::Unknown,
                    "settings",
                    "invalid_configuration",
                    json!({}),
                    "Resolve configuration before inspection.",
                );
            }
            service::unavailable(&mut report);
        }
    }
    report.add("not_tested","runtime",Status::Unknown,"inspection","not_tested",json!({}),"Not tested: host delivery, capture, inference, usefulness or recovery. Rehearse on an isolated copy first.");
    report.print(cli.json)
}
