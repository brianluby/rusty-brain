//! Offline BEAM context exporter. Live answer/judge execution is a separate step.
use anyhow::{ensure, Context, Result};
use clap::{Parser, ValueEnum};
use rb_embed::DeterministicProvider;
use rb_eval::external::beam::{self, Manifest};
use serde::Serialize;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Embedding {
    Local,
    Deterministic,
}

#[derive(Parser)]
#[command(about = "Export four paired BEAM contexts without calling an answer model or judge")]
struct Cli {
    #[arg(long)]
    data: PathBuf,
    #[arg(long)]
    manifest: PathBuf,
    /// New directory only. Existing results are never overwritten.
    #[arg(long)]
    out: PathBuf,
    #[arg(long, value_enum, default_value = "local")]
    embedding: Embedding,
    #[arg(long, default_value_t = 50)]
    top_k: usize,
    /// o200k_base proxy budget for native and BM25 contexts, including framing.
    #[arg(long, default_value_t = 8000)]
    context_budget: usize,
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    Ok(())
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().into())
}

async fn export<P: rb_embed::EmbeddingProvider>(
    cli: &Cli,
    manifest: &Manifest,
    manifest_sha256: &str,
    provider: P,
    embedding: serde_json::Value,
) -> Result<()> {
    ensure!(
        cli.top_k > 0 && cli.context_budget > 0,
        "positive top-k and budget required"
    );
    let prompt = std::fs::read(cli.data.join("judge_prompt.txt"))?;
    ensure!(
        beam::sha256(&prompt) == manifest.judge_prompt_sha256,
        "judge prompt hash mismatch"
    );
    // Validate every input before loading any conversation into memory storage.
    let inputs = manifest
        .conversations
        .iter()
        .map(|pin| beam::load_conversation(&cli.data, pin))
        .collect::<Result<Vec<_>>>()?;
    std::fs::create_dir(&cli.out)
        .context("output must be a new directory with an existing parent")?;
    std::fs::write(cli.out.join("judge_prompt.txt"), &prompt)?;
    let provider = Arc::new(provider);
    let mut contexts = std::io::BufWriter::new(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(cli.out.join("contexts.jsonl"))?,
    );
    let mut grading = Vec::new();
    let mut reports = Vec::new();
    let started = std::time::Instant::now();
    let mut case_count = 0;
    for (pin, conversation) in manifest.conversations.iter().zip(inputs) {
        let docs = conversation.documents;
        let probes = conversation.probes;
        for ability in beam::ABILITIES {
            for (index, q) in probes[ability].iter().enumerate() {
                grading.push(json!({"question_id":format!("{}/{ability}/{index}",pin.id),"conversation_id":pin.id,"ability":ability,"question_index":index,"question":q.question,"rubric":q.rubric}));
            }
        }
        let mut report = beam::run_conversation(
            provider.clone(),
            &pin.id,
            docs,
            &probes,
            cli.top_k,
            cli.context_budget,
        )
        .await?;
        for case in std::mem::take(&mut report.cases) {
            serde_json::to_writer(&mut contexts, &case)?;
            contexts.write_all(b"\n")?;
            case_count += 1;
        }
        eprintln!(
            "BEAM {}: {} documents, ingestion {} ms, unchanged seed",
            pin.id,
            report.documents.len(),
            report.ingest_ms
        );
        reports.push(report);
    }
    contexts.flush()?;
    write_json(&cli.out.join("grading.json"), &grading)?;
    write_json(&cli.out.join("conversations.json"), &reports)?;
    let files = [
        "contexts.jsonl",
        "grading.json",
        "conversations.json",
        "judge_prompt.txt",
    ]
    .into_iter()
    .map(|name| Ok((name, beam::sha256(&std::fs::read(cli.out.join(name))?))))
    .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
    let w = rb_search::Weights::default();
    let meta = json!({
        "schema_version":1,"complete":true,"artifact_role":"context_export_not_answer_quality",
        "semantic_embeddings":matches!(cli.embedding, Embedding::Local),
        "captured_at":chrono::Utc::now().to_rfc3339(),
        "dataset":manifest,"embedding":embedding,"cases":case_count,"questions":grading.len(),
        "arms":beam::ARMS,"top_k":cli.top_k,"context_budget_proxy_tokens":cli.context_budget,
        "token_counter":"rb-tokens o200k_base proxy; not reader-provider billed tokens",
        "granularity":"one original message per document; both roles; explicit carried-forward time anchors",
        "native_profile":"engine-direct CLI provenance, heuristic enrichment, default Linear; bypasses daemon/hook capture, redaction and daemon dedup",
        "clock":"2026-01-01T00:00:00Z neutral indexing time; transcript dates stay in content",
        "bm25":{"k1":1.5,"b":0.75,"idf":"ln(1+(N-df+0.5)/(df+0.5))","tokenization":"Unicode alphanumeric/lowercase; unique query terms; no stopwords","ties":"transcript order","packing":"greedy whole documents, skip oversized"},
        "fusion_weights":{"vector":w.vector,"keyword":w.keyword,"graph":w.graph,"importance":w.importance,"recency":w.recency},
        "score_floor":rb_search::SCORE_FLOOR,"confidence_floor":rb_search::CONFIDENCE_FLOOR,
        "git_commit":git(&["rev-parse","HEAD"]),"git_dirty":git(&["status","--porcelain"]).map(|s| !s.is_empty()),
        "binary_sha256":beam::sha256(&std::fs::read(std::env::current_exe()?)?),
        "manifest_sha256":manifest_sha256,
        "files":files,"wall_s":started.elapsed().as_secs_f64(),"external_api_calls":0,"external_api_cost_usd":0,
    });
    // Written last: incomplete exports have no admissible run.json.
    write_json(&cli.out.join("run.json"), &meta)?;
    println!(
        "Exported {case_count} contexts for {} questions; no answers scored.",
        grading.len()
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // Hash the exact bytes that are parsed, so a manifest replaced mid-run
    // cannot be recorded as the input of this export.
    let manifest_bytes = std::fs::read(&cli.manifest)?;
    let manifest = beam::parse_manifest(&manifest_bytes)?;
    let manifest_sha256 = beam::sha256(&manifest_bytes);
    match cli.embedding {
        Embedding::Deterministic => export(&cli, &manifest, &manifest_sha256, DeterministicProvider::new(32), json!({"model":"deterministic SHA-256, non-semantic","dim":32,"purpose":"plumbing only; cannot produce a semantic quality headline"})).await,
        Embedding::Local => {
            #[cfg(feature = "record-local")]
            {
                let provider = rb_embed::LocalProvider::load("all-MiniLM-L6-v2")?;
                let p = provider.pin().context("local provider pin")?;
                let meta = json!({"model":"all-MiniLM-L6-v2","revision":p.revision,"dim":provider.dim(),"effective_max_tokens":provider.max_tokens(),"file_sha256":{p.onnx.name:p.onnx.sha256,p.tokenizer.name:p.tokenizer.sha256,p.config.name:p.config.sha256,p.special_tokens_map.name:p.special_tokens_map.sha256,p.tokenizer_config.name:p.tokenizer_config.sha256}});
                export(&cli, &manifest, &manifest_sha256, provider, meta).await
            }
            #[cfg(not(feature = "record-local"))]
            anyhow::bail!("local embeddings require --features record-local; use --embedding deterministic only for offline plumbing tests")
        }
    }
}

#[cfg(feature = "record-local")]
use rb_embed::EmbeddingProvider;
