//! BEAM transcript adapter and paired context export. No answer model or judge
//! is called here. Token counts use o200k_base as an explicitly labelled proxy.

use crate::backend::SqliteBackend;
use crate::external::core::Shared;
use anyhow::{bail, ensure, Context, Result};
use rb_embed::EmbeddingProvider;
use rb_engine::{MemoryEngine, Provenance, RememberInput};
use rb_types::{MemoryId, MemoryType, Namespace, RecallFilter};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

pub const ABILITIES: [&str; 10] = [
    "abstention",
    "contradiction_resolution",
    "event_ordering",
    "information_extraction",
    "instruction_following",
    "knowledge_update",
    "multi_session_reasoning",
    "preference_following",
    "summarization",
    "temporal_reasoning",
];
pub const ARMS: [&str; 4] = ["rusty_brain", "bm25", "full_context", "no_memory"];

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub repository: String,
    pub revision: String,
    pub split: String,
    pub license: String,
    pub judge_prompt_sha256: String,
    pub conversations: Vec<ConversationPin>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationPin {
    pub id: String,
    pub chat_sha256: String,
    pub questions_sha256: String,
}

#[derive(Debug, Deserialize)]
pub struct Batch {
    pub batch_number: u64,
    pub turns: Vec<Vec<Message>>,
    pub time_anchor: Option<String>,
}

/// The allowlist intentionally ignores generation labels and other metadata.
#[derive(Debug, Deserialize)]
pub struct Message {
    pub role: String,
    pub id: serde_json::Value,
    pub content: String,
    pub time_anchor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Probe {
    pub question: String,
    pub rubric: Vec<String>,
}

pub struct Conversation {
    pub documents: Vec<Document>,
    pub probes: BTreeMap<String, Vec<Probe>>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SourceSpan {
    pub batch_number: u64,
    pub turn_index: usize,
    pub message_index: usize,
    pub message_id: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Document {
    pub id: String,
    pub source: SourceSpan,
    pub content: String,
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn load_manifest(path: &Path) -> Result<Manifest> {
    parse_manifest(&std::fs::read(path)?)
}

/// Parse and validate manifest bytes. Callers that record a manifest digest
/// hash these same bytes, so the digest always identifies the parsed input.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest> {
    let m: Manifest = serde_json::from_slice(bytes)?;
    ensure!(
        m.schema_version == 1 && m.split == "100K",
        "unsupported BEAM manifest"
    );
    ensure!(
        m.revision.len() == 40 && m.revision.bytes().all(|c| c.is_ascii_hexdigit()),
        "revision must be an immutable Git SHA"
    );
    ensure!(!m.conversations.is_empty(), "empty conversation selection");
    let mut seen = HashSet::new();
    for c in &m.conversations {
        ensure!(
            !c.id.is_empty() && c.id.bytes().all(|b| b.is_ascii_digit()),
            "unsafe conversation id"
        );
        ensure!(seen.insert(&c.id), "duplicate conversation id");
        for h in [&c.chat_sha256, &c.questions_sha256] {
            ensure!(
                h.len() == 64 && h.bytes().all(|c| c.is_ascii_hexdigit()),
                "invalid input digest"
            );
        }
    }
    Ok(m)
}

pub fn load_conversation(root: &Path, pin: &ConversationPin) -> Result<Conversation> {
    // Validate path components even for callers that construct a pin directly.
    ensure!(
        !pin.id.is_empty() && pin.id.bytes().all(|b| b.is_ascii_digit()),
        "unsafe conversation id"
    );
    let read = |name: &str, expected: &str| -> Result<Vec<u8>> {
        let bytes = std::fs::read(root.join(&pin.id).join(name))?;
        ensure!(
            sha256(&bytes) == expected,
            "BEAM {} {name}: hash mismatch",
            pin.id
        );
        Ok(bytes)
    };
    let chat: Vec<Batch> = serde_json::from_slice(&read("chat.json", &pin.chat_sha256)?)?;
    let probes: BTreeMap<String, Vec<Probe>> = serde_json::from_slice(&read(
        "probing_questions/probing_questions.json",
        &pin.questions_sha256,
    )?)?;
    ensure!(probes.len() == ABILITIES.len(), "unexpected ability roster");
    for ability in ABILITIES {
        let qs = probes.get(ability).context("missing BEAM ability")?;
        ensure!(qs.len() == 2, "expected two questions per ability");
        for q in qs {
            ensure!(
                !q.question.trim().is_empty()
                    && !q.rubric.is_empty()
                    && q.rubric.iter().all(|s| !s.trim().is_empty()),
                "empty question or rubric"
            );
        }
    }
    Ok(Conversation {
        documents: documents(&chat)?,
        probes,
    })
}

/// One document per message, in original order. Inherited dates are explicitly
/// labelled; no synthetic calendar time or gold metadata enters the content.
pub fn documents(chat: &[Batch]) -> Result<Vec<Document>> {
    let mut out = Vec::new();
    let mut previous_batch = 0;
    let mut anchor: Option<String> = None;
    for b in chat {
        ensure!(
            b.batch_number > previous_batch && !b.turns.is_empty(),
            "invalid batch order or empty batch"
        );
        previous_batch = b.batch_number;
        if let Some(time) = &b.time_anchor {
            anchor = Some(time.clone());
        }
        for (ti, turn) in b.turns.iter().enumerate() {
            ensure!(!turn.is_empty(), "empty turn");
            for (mi, m) in turn.iter().enumerate() {
                ensure!(
                    matches!(m.role.as_str(), "user" | "assistant"),
                    "unsupported conversation role"
                );
                ensure!(m.id.is_string() || m.id.is_number(), "invalid message id");
                ensure!(!m.content.trim().is_empty(), "empty message");
                if let Some(time) = &m.time_anchor {
                    anchor = Some(time.clone());
                }
                let time = match (&m.time_anchor, &anchor) {
                    (Some(t), _) => format!("; transcript time anchor: {t}"),
                    (None, Some(t)) => format!("; preceding transcript time anchor: {t}"),
                    _ => String::new(),
                };
                out.push(Document {
                    id: format!("b{}/t{ti}/m{mi}", b.batch_number),
                    source: SourceSpan {
                        batch_number: b.batch_number,
                        turn_index: ti,
                        message_index: mi,
                        message_id: m.id.clone(),
                    },
                    content: format!("[{}{time}]\n{}", m.role, m.content),
                });
            }
        }
    }
    ensure!(!out.is_empty(), "empty transcript");
    Ok(out)
}

fn terms(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// BM25 Okapi, k1=1.5, b=0.75, positive Robertson IDF, no stopword removal.
/// Ties retain transcript order; documents with zero lexical score are omitted.
pub fn bm25(documents: &[Document], query: &str) -> Vec<(usize, f64)> {
    Bm25Index::new(documents).rank(query)
}

struct Bm25Index {
    frequencies: Vec<HashMap<String, usize>>,
    lengths: Vec<usize>,
    document_frequency: HashMap<String, usize>,
    average_length: f64,
}

impl Bm25Index {
    fn new(documents: &[Document]) -> Self {
        let mut frequencies = Vec::new();
        let mut lengths = Vec::new();
        let mut document_frequency = HashMap::new();
        for doc in documents {
            let mut counts = HashMap::new();
            let tokens = terms(&doc.content);
            lengths.push(tokens.len());
            for t in tokens {
                *counts.entry(t).or_insert(0) += 1;
            }
            for t in counts.keys() {
                *document_frequency.entry(t.clone()).or_insert(0) += 1;
            }
            frequencies.push(counts);
        }
        let average_length = if lengths.is_empty() {
            0.0
        } else {
            lengths.iter().sum::<usize>() as f64 / lengths.len() as f64
        };
        Self {
            frequencies,
            lengths,
            document_frequency,
            average_length,
        }
    }

    fn rank(&self, query: &str) -> Vec<(usize, f64)> {
        if self.average_length == 0.0 {
            return Vec::new();
        }
        let n = self.lengths.len() as f64;
        let mut scores = vec![0.0; self.lengths.len()];
        for term in terms(query).into_iter().collect::<BTreeSet<_>>() {
            let df = *self.document_frequency.get(&term).unwrap_or(&0) as f64;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for (i, frequencies) in self.frequencies.iter().enumerate() {
                let tf = *frequencies.get(&term).unwrap_or(&0) as f64;
                scores[i] += idf * tf * 2.5
                    / (tf + 1.5 * (0.25 + 0.75 * self.lengths[i] as f64 / self.average_length));
            }
        }
        let mut ranked: Vec<_> = scores
            .into_iter()
            .enumerate()
            .filter(|(_, s)| *s > 0.0)
            .collect();
        ranked.sort_by(|(ai, a), (bi, b)| b.total_cmp(a).then(ai.cmp(bi)));
        ranked
    }
}

#[derive(Debug, Serialize)]
pub struct Evidence {
    pub memory_id: Option<MemoryId>,
    pub source_ids: Vec<String>,
    pub content: String,
    pub score: f64,
    pub selected: bool,
}

/// Greedy whole-document packing including provenance framing. Oversized items
/// are recorded as unselected, never prefix-truncated into misleading evidence.
pub fn pack(evidence: &mut [Evidence], budget: usize) -> String {
    let mut context = String::new();
    for e in evidence {
        let block = format!("[sources: {}]\n{}", e.source_ids.join(", "), e.content);
        let candidate = if context.is_empty() {
            block
        } else {
            format!("{context}\n\n{block}")
        };
        e.selected = rb_tokens::count_tokens(&candidate) <= budget;
        if e.selected {
            context = candidate;
        }
    }
    context
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub source_id: String,
    pub memory_id: Option<MemoryId>,
    pub rejection: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Case {
    pub case_id: String,
    pub conversation_id: String,
    pub ability: String,
    pub question_index: usize,
    pub question: String,
    pub arm: String,
    pub context: String,
    pub context_sha256: String,
    pub context_proxy_tokens: usize,
    pub evidence: Vec<Evidence>,
    pub abstained: Option<String>,
    pub query_us: u128,
    pub render_us: u128,
    pub reset_us: u128,
}

#[derive(Debug, Serialize)]
pub struct ConversationReport {
    pub conversation_id: String,
    pub documents: Vec<Document>,
    pub receipts: Vec<Receipt>,
    pub ingest_ms: u128,
    pub bm25_index_us: u128,
    pub logical_db_bytes: u64,
    pub seed_sha256: String,
    pub seed_unchanged: bool,
    pub cases: Vec<Case>,
}

fn now() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .expect("fixed eval clock")
        .to_utc()
}

fn namespace() -> Namespace {
    Namespace::Project("beam-eval".into())
}

fn make_case(
    cid: &str,
    ability: &str,
    qi: usize,
    q: &Probe,
    arm: &str,
    context: String,
    evidence: Vec<Evidence>,
) -> Case {
    Case {
        case_id: format!("{cid}/{ability}/{qi}/{arm}"),
        conversation_id: cid.into(),
        ability: ability.into(),
        question_index: qi,
        question: q.question.clone(),
        arm: arm.into(),
        context_sha256: sha256(context.as_bytes()),
        context_proxy_tokens: rb_tokens::count_tokens(&context),
        context,
        evidence,
        abstained: None,
        query_us: 0,
        render_us: 0,
        reset_us: 0,
    }
}

/// Seed once, checkpoint/close, then copy into a new disposable directory for
/// every probe. Embeddings and UUIDs in the seed stay identical across probes.
pub async fn run_conversation<P: EmbeddingProvider>(
    provider: Arc<P>,
    cid: &str,
    docs: Vec<Document>,
    probes: &BTreeMap<String, Vec<Probe>>,
    top_k: usize,
    budget: usize,
) -> Result<ConversationReport> {
    ensure!(
        top_k > 0 && budget > 0,
        "top-k and context budget must be positive"
    );
    let temporary = tempfile::tempdir()?;
    let seed = temporary.path().join("seed.db");
    let engine = MemoryEngine::new(
        SqliteBackend::on_disk(&seed, provider.dim(), provider.model_id())?,
        Shared(provider.clone()),
        namespace(),
    )
    .with_fixed_now(now());
    let start = Instant::now();
    let mut sources: HashMap<MemoryId, Vec<String>> = HashMap::new();
    let mut receipts = Vec::new();
    for d in &docs {
        let result = engine
            .remember(RememberInput {
                content: d.content.clone(),
                context: None,
                memory_type: MemoryType::Insight,
                importance: 5,
                keywords: Vec::new(),
                tags: Vec::new(),
                related_files: Vec::new(),
                human_curated: false,
                confidence: None,
                legacy_unknown: false,
                provenance: Provenance {
                    origin_source: Some("cli".into()),
                    channel: Some(rb_types::WriteChannel::Cli),
                    session_id: Some(cid.into()),
                    ..Provenance::default()
                },
                anchors: Vec::new(),
                trust_class: None,
                choice_key: None,
            })
            .await;
        match result {
            Ok(id) => {
                sources.entry(id.clone()).or_default().push(d.id.clone());
                receipts.push(Receipt {
                    source_id: d.id.clone(),
                    memory_id: Some(id),
                    rejection: None,
                });
            }
            Err(rb_types::Error::InvalidArgument(e)) => receipts.push(Receipt {
                source_id: d.id.clone(),
                memory_id: None,
                rejection: Some(e),
            }),
            Err(e) => return Err(e).context("BEAM ingestion failed; no admissible export"),
        }
    }
    let ingest_ms = start.elapsed().as_millis();
    let logical_db_bytes = engine.backend().logical_size_bytes()?;
    engine.backend().checkpoint_for_eval()?;
    drop(engine);
    for suffix in ["-wal", "-journal"] {
        let sidecar = std::path::PathBuf::from(format!("{}{suffix}", seed.display()));
        ensure!(
            !sidecar.exists() || sidecar.metadata()?.len() == 0,
            "seed has uncheckpointed sidecar data"
        );
    }
    let seed_sha256 = sha256(&std::fs::read(&seed)?);
    let index_start = Instant::now();
    let lexical_index = Bm25Index::new(&docs);
    let bm25_index_us = index_start.elapsed().as_micros();
    let full = docs
        .iter()
        .map(|d| d.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut cases = Vec::new();
    for ability in ABILITIES {
        for (qi, q) in probes
            .get(ability)
            .context("missing probe category")?
            .iter()
            .enumerate()
        {
            let reset_start = Instant::now();
            let probe_dir = tempfile::tempdir_in(temporary.path())?;
            let probe_db = probe_dir.path().join("probe.db");
            std::fs::copy(&seed, &probe_db)?;
            ensure!(
                sha256(&std::fs::read(&probe_db)?) == seed_sha256,
                "seed copy mismatch"
            );
            let engine = MemoryEngine::new(
                SqliteBackend::on_disk(&probe_db, provider.dim(), provider.model_id())?,
                Shared(provider.clone()),
                namespace(),
            )
            .with_fixed_now(now());
            let reset_us = reset_start.elapsed().as_micros();
            let query_start = Instant::now();
            let outcome = engine
                .recall_with_status(&q.question, top_k, &RecallFilter::default())
                .await?;
            ensure!(
                !outcome.degraded,
                "degraded recall: no admissible BEAM export"
            );
            let query_us = query_start.elapsed().as_micros();
            let mut evidence = Vec::new();
            for r in outcome.results {
                evidence.push(Evidence {
                    source_ids: sources
                        .get(&r.memory.id)
                        .context("unmapped native memory")?
                        .clone(),
                    memory_id: Some(r.memory.id),
                    content: r.memory.content,
                    score: f64::from(r.score),
                    selected: false,
                });
            }
            let render_start = Instant::now();
            let context = pack(&mut evidence, budget);
            let render_us = render_start.elapsed().as_micros();
            let mut native = make_case(cid, ability, qi, q, "rusty_brain", context, evidence);
            native.query_us = query_us;
            native.render_us = render_us;
            native.reset_us = reset_us;
            native.abstained = outcome.abstained.map(|a| format!("{a:?}"));
            cases.push(native);
            drop(engine);
            let bm_start = Instant::now();
            let mut lexical: Vec<_> = lexical_index
                .rank(&q.question)
                .into_iter()
                .map(|(i, score)| Evidence {
                    memory_id: None,
                    source_ids: vec![docs[i].id.clone()],
                    content: docs[i].content.clone(),
                    score,
                    selected: false,
                })
                .collect();
            let bm_query_us = bm_start.elapsed().as_micros();
            let render_start = Instant::now();
            let context = pack(&mut lexical, budget);
            let render_us = render_start.elapsed().as_micros();
            let mut bm = make_case(cid, ability, qi, q, "bm25", context, lexical);
            bm.query_us = bm_query_us;
            bm.render_us = render_us;
            cases.push(bm);
            cases.push(make_case(
                cid,
                ability,
                qi,
                q,
                "full_context",
                full.clone(),
                Vec::new(),
            ));
            cases.push(make_case(
                cid,
                ability,
                qi,
                q,
                "no_memory",
                String::new(),
                Vec::new(),
            ));
        }
    }
    let seed_unchanged = sha256(&std::fs::read(&seed)?) == seed_sha256;
    if !seed_unchanged {
        bail!("BEAM seed changed during probing");
    }
    Ok(ConversationReport {
        conversation_id: cid.into(),
        documents: docs,
        receipts,
        ingest_ms,
        bm25_index_us,
        logical_db_bytes,
        seed_sha256,
        seed_unchanged,
        cases,
    })
}
