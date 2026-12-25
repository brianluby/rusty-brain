//! Active-only portable interchange. Recovery snapshots are a separate format.
use crate::import::ImportItem;
use anyhow::{ensure, Context as _};
use rb_types::{LinkType, MemoryId, MemoryNote, MemoryType, Namespace, TrustClass};
use serde::Deserialize;
use std::io::{self, BufWriter, Read, Seek, Write};

const MAX_PORTABLE_BYTES: u64 = 256 * 1024 * 1024;
const CSV_HEADER: &str = "id,type,importance,confidence,tags,summary,context,created,updated,contested,legacy_unknown,choice_key\n";

/// Export format selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Json,
    Csv,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Markdown => "md",
            ExportFormat::Json => "json",
            ExportFormat::Csv => "csv",
        }
    }
}

/// Filters applied to the exported set (all optional).
#[derive(Debug, Clone, Default)]
pub struct ExportFilters {
    pub memory_type: Option<MemoryType>,
    pub tags: Vec<String>,
    pub min_importance: Option<u8>,
}

/// Emit the count last so the filtered set needs just one pass. Spool only
/// pending IDs, not the notes, for the optional v1 review coverage field.
pub fn write_portable(
    reader: &rb_store::SnapshotReader,
    ns: &Namespace,
    filters: &ExportFilters,
    format: ExportFormat,
    out: &mut (impl Write + Seek),
) -> anyhow::Result<usize> {
    let mut out = BufWriter::new(out);
    match format {
        ExportFormat::Json => {
            write!(out, "{{\"version\":1,\"exported_at\":")?;
            serde_json::to_writer(&mut out, &chrono::Utc::now())?;
            write!(out, ",\"namespace\":")?;
            serde_json::to_writer(&mut out, &ns.as_db_string())?;
            writeln!(out, ",\"memories\":[")?;
        }
        ExportFormat::Markdown => writeln!(out, "# Memory Export\n")?,
        ExportFormat::Csv => out.write_all(CSV_HEADER.as_bytes())?,
    }
    let mut pending: Option<BufWriter<std::fs::File>> = None;
    let mut count = 0;
    reader.visit_active(ns, |m, review| {
        if filters.min_importance.is_some_and(|min| m.importance < min)
            || filters.memory_type.is_some_and(|ty| ty != m.memory_type)
            || !filters.tags.iter().all(|tag| m.tags.contains(tag))
        {
            return Ok(());
        }
        let mut write_row = || -> io::Result<()> {
            match format {
                ExportFormat::Csv => write_csv(&mut out, &m),
                ExportFormat::Markdown => write_markdown(&mut out, &m),
                ExportFormat::Json => {
                    if count != 0 {
                        writeln!(out, ",")?;
                    }
                    serde_json::to_writer_pretty(&mut out, &m)?;
                    if review {
                        let ids = match &mut pending {
                            Some(ids) => {
                                write!(ids, ",")?;
                                ids
                            }
                            None => pending.insert(BufWriter::new(tempfile::tempfile()?)),
                        };
                        serde_json::to_writer(ids, &m.id)?;
                    }
                    Ok(())
                }
            }
        };
        write_row().map_err(|e| rb_types::Error::Io(e.to_string()))?;
        count += 1;
        Ok(())
    })?;
    if format == ExportFormat::Json {
        write!(out, "\n],\"count\":{count},\"pending_review_ids\":[")?;
        if let Some(mut ids) = pending {
            ids.rewind()?;
            io::copy(ids.get_mut(), &mut out)?;
        }
        writeln!(out, "]}}")?;
    }
    out.flush()?;
    Ok(count)
}

fn write_markdown(out: &mut impl Write, m: &MemoryNote) -> io::Result<()> {
    writeln!(out, "## {} {}\n", m.id, m.summary)?;
    writeln!(out, "- **Type:** {}", m.memory_type.as_str())?;
    writeln!(out, "- **Importance:** {}", m.importance)?;
    writeln!(out, "- **Confidence:** {:.2}", m.confidence)?;
    if let Some(key) = &m.choice_key {
        writeln!(out, "- **Choice key:** {key}")?;
    }
    if !m.tags.is_empty() {
        writeln!(out, "- **Tags:** {}", m.tags.join(", "))?;
    }
    if m.contested {
        writeln!(out, "- **Contested:** yes")?;
    }
    writeln!(out, "- **Legacy unknown origin:** {}", m.legacy_unknown)?;
    if !m.anchors.is_empty() {
        write!(out, "- **Anchors:** ")?;
        for (i, a) in m.anchors.iter().enumerate() {
            if i != 0 {
                write!(out, ", ")?;
            }
            write!(out, "{a}")?;
        }
        writeln!(out)?;
    }
    if !m.context.is_empty() {
        writeln!(out, "- **Context:** {}", m.context)?;
    }
    writeln!(out, "- **Created:** {}", m.created_at)?;
    writeln!(out, "- **Updated:** {}", m.updated_at)?;
    if let Some(agent) = &m.origin_agent {
        writeln!(out, "- **Origin:** {agent}")?;
    }
    writeln!(out, "\n\n{}\n\n---\n", m.content)
}

fn write_csv(out: &mut impl Write, m: &MemoryNote) -> io::Result<()> {
    writeln!(
        out,
        "{},{},{},{:.2},{},{},{},{},{},{},{},{}",
        m.id,
        m.memory_type.as_str(),
        m.importance,
        m.confidence,
        csv_escape(&m.tags.join(";")),
        csv_escape(&m.summary),
        csv_escape(&m.context),
        m.created_at,
        m.updated_at,
        m.contested,
        m.legacy_unknown,
        csv_escape(m.choice_key.as_deref().unwrap_or_default())
    )
}

fn csv_escape(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportEnvelope {
    version: u32,
    #[serde(rename = "exported_at")]
    _exported_at: chrono::DateTime<chrono::Utc>,
    namespace: String,
    count: usize,
    memories: Vec<PortableNote>,
    #[serde(default, deserialize_with = "present")]
    pending_review_ids: Option<Vec<MemoryId>>,
}

// Distinguish missing legacy metadata from explicit false. Reject explicit null.
#[derive(Deserialize)]
struct PortableNote {
    #[serde(default, deserialize_with = "present")]
    legacy_unknown: Option<bool>,
    #[serde(flatten)]
    note: MemoryNote,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub fn read_portable(path: &str) -> anyhow::Result<Vec<ImportItem>> {
    if path == "-" {
        read_bounded(io::stdin().lock(), MAX_PORTABLE_BYTES)
    } else {
        let file = std::fs::File::open(path).context("opening portable export")?;
        ensure!(
            file.metadata()?.len() <= MAX_PORTABLE_BYTES,
            "portable export exceeds 256 MiB"
        );
        read_bounded(file, MAX_PORTABLE_BYTES)
    }
}

fn read_bounded(input: impl Read, limit: u64) -> anyhow::Result<Vec<ImportItem>> {
    let mut text = String::new();
    input
        .take(limit + 1)
        .read_to_string(&mut text)
        .context("reading UTF-8 portable export")?;
    ensure!(
        text.len() as u64 <= limit,
        "portable export exceeds {limit} bytes"
    );
    parse_restore(&text)
}

fn parse_restore(text: &str) -> anyhow::Result<Vec<ImportItem>> {
    let envelope: ExportEnvelope = serde_json::from_str(text).context(
        "expected portable JSON v1; for trusted recovery snapshots use restore --recovery FILE",
    )?;
    ensure!(
        envelope.version == 1,
        "unsupported export version {}; use restore --recovery FILE for trusted recovery snapshots",
        envelope.version
    );
    ensure!(
        envelope.count == envelope.memories.len(),
        "portable export count mismatch"
    );
    let ns = Namespace::parse_db_string(&envelope.namespace)?;
    let unknown = envelope.pending_review_ids.is_none();
    if unknown {
        eprintln!("warning: legacy portable export has unknown review coverage");
    }
    let mut pending = std::collections::HashSet::new();
    for id in envelope.pending_review_ids.unwrap_or_default() {
        ensure!(pending.insert(id), "duplicate pending review ID");
    }
    let mut items = Vec::with_capacity(envelope.count);
    for PortableNote {
        legacy_unknown,
        note: mut m,
    } in envelope.memories
    {
        ensure!(
            m.namespace == ns,
            "portable export source namespace mismatch"
        );
        ensure!(
            !pending.contains(&m.id),
            "memory {} has pending review",
            m.id
        );
        if m.archived_at.is_some() || m.superseded_by.is_some() {
            continue;
        }
        m.legacy_unknown =
            legacy_unknown.unwrap_or(m.origin_channel.is_none() && m.origin_source.is_none());
        ensure!(
            m.legacy_unknown || !m.is_quarantined(),
            "memory {} cannot retain HTTP quarantine",
            m.id
        );
        ensure!(
            m.confidence == 1.0,
            "memory {} cannot retain confidence",
            m.id
        );
        ensure!(
            m.trust_class >= TrustClass::AgentAttested,
            "memory {} cannot retain lower trust",
            m.id
        );
        ensure!(
            !m.contested && !m.links.iter().any(|l| l.link_type == LinkType::Contradicts),
            "memory {} has dispute evidence",
            m.id
        );
        ensure!(
            !unknown
                || !(m.links.iter().any(|l| l.link_type.is_dependency())
                    || m.anchors
                        .iter()
                        .any(|a| a.is_hashed() || a.range_hash.is_some())),
            "memory {} has evidence without review coverage",
            m.id
        );
        items.push(ImportItem {
            choice_key: m.choice_key,
            legacy_unknown: m.legacy_unknown,
            summary: m.summary,
            content: m.content,
            memory_type: m.memory_type,
            importance: m.importance,
            source: format!("restore:{}", m.id),
            tags: m.tags,
            // Anchors survive export/restore (ANC-4): carried verbatim into
            // the re-remember.
            anchors: m.anchors,
            human_curated: m.human_curated,
        });
    }
    ensure!(
        pending.is_empty(),
        "pending review ID outside portable export"
    );
    if items.len() != envelope.count {
        eprintln!(
            "portable restore: skipped {} archived or superseded memories",
            envelope.count - items.len()
        );
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::{MemoryId, MemoryType, Namespace};

    fn format_json(notes: &[MemoryNote], ns: &str) -> anyhow::Result<String> {
        Ok(
            serde_json::json!({"version":1,"namespace":ns,"exported_at":chrono::Utc::now(),
            "count":notes.len(),"memories":notes})
            .to_string(),
        )
    }

    fn format_markdown(notes: &[MemoryNote]) -> String {
        let mut out = Vec::new();
        for note in notes {
            write_markdown(&mut out, note).unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    fn format_csv(notes: &[MemoryNote]) -> String {
        let mut out = CSV_HEADER.as_bytes().to_vec();
        for note in notes {
            write_csv(&mut out, note).unwrap();
        }
        String::from_utf8(out).unwrap().trim_end().to_owned()
    }

    #[test]
    fn review_coverage_and_restrictions_fail_closed() {
        let mut note = sample_note("sample", "body", MemoryType::Insight, 5);
        note.origin_channel = Some(rb_types::WriteChannel::Http);
        let parse = |n: &MemoryNote| {
            parse_restore(&format_json(std::slice::from_ref(n), "project:test").unwrap())
        };
        assert!(parse(&note).is_err());
        note.origin_channel = None;
        note.links.push(rb_types::MemoryLink {
            source_id: note.id.clone(),
            target_id: MemoryId::new(),
            link_type: LinkType::DerivedFrom,
            strength: 1.0,
            reason: String::new(),
            created_at: note.created_at,
        });
        assert!(parse(&note).is_err());
        note.links.clear();
        let mut anchor = rb_types::MemoryAnchor::parse_file_spec("src/lib.rs").unwrap();
        anchor.file_hash = Some("a".repeat(64));
        note.anchors.push(anchor);
        assert!(parse(&note).is_err());
        let mut envelope: serde_json::Value = serde_json::from_str(
            &format_json(std::slice::from_ref(&note), "project:test").unwrap(),
        )
        .unwrap();
        envelope["pending_review_ids"] = serde_json::json!([]);
        assert!(parse_restore(&envelope.to_string()).is_ok());
        for ids in [
            serde_json::json!([note.id]),
            serde_json::json!([MemoryId::new()]),
            serde_json::Value::Null,
        ] {
            envelope["pending_review_ids"] = ids;
            assert!(parse_restore(&envelope.to_string()).is_err());
        }
    }

    #[test]
    fn limit_rejects_even_whitespace_after_a_complete_document() {
        let mut text = format_json(&[], "global").unwrap();
        let limit = text.len() as u64;
        assert!(read_bounded(text.as_bytes(), limit).is_ok());
        text.push(' ');
        assert!(read_bounded(text.as_bytes(), limit).is_err());
    }

    fn sample_note(summary: &str, content: &str, mt: MemoryType, imp: u8) -> MemoryNote {
        MemoryNote {
            choice_key: None,
            legacy_unknown: false,
            id: MemoryId::new(),
            namespace: Namespace::Project("test".into()),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            content: content.to_string(),
            summary: summary.to_string(),
            keywords: Vec::new(),
            tags: vec!["storage".to_string()],
            context: "docs/adr.md".to_string(),
            memory_type: mt,
            importance: imp,
            confidence: 1.0,
            related_files: Vec::new(),
            access_count: 3,
            last_accessed_at: None,
            archived_at: None,
            superseded_by: None,
            embedding_model: "test-model".to_string(),
            embedding_input_version: "v1".to_string(),
            links: Vec::new(),
            contested: false,
            origin_user: Some("test".to_string()),
            origin_host: Some("localhost".to_string()),
            origin_agent: Some("cli".to_string()),
            origin_source: Some("cli".to_string()),
            session_id: None,
            origin_channel: None,
            trust_class: rb_types::TrustClass::AgentAttested,
            anchors: Vec::new(),
            human_curated: false,
        }
    }

    #[test]
    fn markdown_export_includes_summary_content_and_metadata() {
        let notes = vec![sample_note(
            "Use SQLite",
            "We chose sqlite-wal",
            MemoryType::ArchitectureDecision,
            8,
        )];
        let md = format_markdown(&notes);
        assert!(md.contains("Use SQLite"), "{md}");
        assert!(md.contains("We chose sqlite-wal"), "{md}");
        assert!(md.contains("architecture_decision"), "{md}");
        assert!(md.contains("storage"), "{md}");
    }

    #[test]
    fn json_export_round_trips_through_parse_restore() {
        let mut notes = vec![
            sample_note("Decision A", "Content A", MemoryType::Insight, 5),
            sample_note(
                "Decision B",
                "Content B",
                MemoryType::ArchitectureDecision,
                9,
            ),
        ];
        notes[1].human_curated = true;
        notes[1].choice_key = Some("db.engine".into());
        let json = format_json(&notes, "project:test").unwrap();
        let items = parse_restore(&json).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].summary, "Decision A");
        assert_eq!(items[1].memory_type, MemoryType::ArchitectureDecision);
        assert!(!items[0].human_curated);
        assert!(items[1].human_curated);
        assert_eq!(items[1].choice_key.as_deref(), Some("db.engine"));
        assert!(format_markdown(&notes).contains("**Choice key:** db.engine"));
        assert!(format_csv(&notes).ends_with(",db.engine"));

        let mut legacy: serde_json::Value = serde_json::from_str(&json).unwrap();
        legacy["memories"][1]
            .as_object_mut()
            .unwrap()
            .remove("human_curated");
        let restored = parse_restore(&serde_json::to_string(&legacy).unwrap()).unwrap();
        assert!(!restored[1].human_curated);
    }

    #[test]
    fn restore_preserves_explicit_classification_and_conservatively_reads_old_exports() {
        let mut fresh = sample_note("fresh", "fresh unverified write", MemoryType::Insight, 5);
        fresh.origin_source = None;
        fresh.origin_channel = None;
        let mut historical = fresh.clone();
        historical.legacy_unknown = true;
        historical.human_curated = true;
        let mut job = fresh.clone();
        job.origin_source = Some("job".into());
        let json = format_json(&[fresh, historical, job], "project:test").unwrap();
        let restored = parse_restore(&json).unwrap();
        assert!(!restored[0].legacy_unknown);
        assert!(restored[1].legacy_unknown && restored[1].human_curated);
        assert!(!restored[2].legacy_unknown);
        let mut old: serde_json::Value = serde_json::from_str(&json).unwrap();
        for memory in old["memories"].as_array_mut().unwrap() {
            memory.as_object_mut().unwrap().remove("legacy_unknown");
        }
        let restored = parse_restore(&serde_json::to_string(&old).unwrap()).unwrap();
        assert!(restored[0].legacy_unknown && restored[1].legacy_unknown);
        assert!(
            !restored[2].legacy_unknown,
            "legacy internal jobs are exempt"
        );
    }

    #[test]
    fn anchors_survive_json_export_and_parse_restore() {
        // ANC-4: anchors are included in export and round-trip through
        // restore (carried onto the ImportItem the re-remember consumes).
        let mut anchored = sample_note("Anchored", "Body", MemoryType::Insight, 6);
        anchored.anchors = vec![
            rb_types::MemoryAnchor::parse_file_spec("src/server.rs:12-40").unwrap(),
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::Commit, "abc123").unwrap(),
        ];
        let json = format_json(&[anchored.clone()], "project:test").unwrap();
        assert!(json.contains("src/server.rs"), "{json}");

        let items = parse_restore(&json).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].anchors, anchored.anchors);

        // Markdown lists them for the human reader.
        let md = format_markdown(&[anchored]);
        assert!(md.contains("**Anchors:**"), "{md}");
        assert!(md.contains("file:src/server.rs:12-40"), "{md}");
        assert!(md.contains("commit:abc123"), "{md}");
    }

    #[test]
    fn csv_export_has_header_and_rows() {
        let notes = vec![
            sample_note("First", "Content one", MemoryType::Insight, 3),
            sample_note("Second", "Content two", MemoryType::Constraint, 7),
        ];
        let csv = format_csv(&notes);
        assert!(csv.starts_with("id,type,importance"));
        assert!(csv.contains("insight"));
        assert!(csv.contains("constraint"));
    }

    #[test]
    fn csv_escapes_commas_in_summary() {
        let mut note = sample_note("has, comma", "body", MemoryType::Insight, 1);
        note.summary = "one, two, three".to_string();
        let csv = format_csv(&[note]);
        assert!(csv.contains("\"one, two, three\""), "{csv}");
    }

    #[test]
    fn csv_escapes_formula_like_summary() {
        let mut note = sample_note("formula", "body", MemoryType::Insight, 1);
        note.summary = "=cmd|' /C calc'!A0".to_string();
        let csv = format_csv(&[note]);
        assert!(csv.contains("'=cmd|' /C calc'!A0"), "{csv}");
    }

    #[test]
    fn parse_restore_skips_archived_and_superseded() {
        let mut archived = sample_note("Old", "Old content", MemoryType::Insight, 3);
        archived.archived_at = Some(chrono::Utc::now());
        let mut superseded = sample_note("Replaced", "Old version", MemoryType::Insight, 3);
        superseded.superseded_by = Some(MemoryId::new());
        let active = sample_note("Active", "Live content", MemoryType::Insight, 5);
        let notes = vec![archived, superseded, active];
        let json = format_json(&notes, "project:test").unwrap();
        let items = parse_restore(&json).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].summary, "Active");
    }

    #[test]
    fn export_format_extension() {
        assert_eq!(ExportFormat::Markdown.extension(), "md");
        assert_eq!(ExportFormat::Json.extension(), "json");
        assert_eq!(ExportFormat::Csv.extension(), "csv");
    }
}
