#![allow(clippy::panic)]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use rb_embed::{DeterministicProvider, EmbedKind, EmbeddingProvider};
use rb_store::{SqliteStore, Store};
use rb_types::{MemoryNote, MemoryType, Namespace};

const QUERY: &str = "quartz";
const PROJECT: &str = "gate-fixture";
const DIM: usize = 512;

// The real offline query, plus a unit vector orthogonal to it. The document
// has cosine 0.20 without any keyword overlap, above the floor but below 0.22.
async fn seed(db: &Path) -> rb_types::MemoryId {
    let provider = DeterministicProvider::new(DIM);
    let query = provider
        .embed(&[QUERY.into()], EmbedKind::Query)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let axis = query.iter().position(|x| x.abs() < 0.5).unwrap();
    let mut doc: Vec<_> = query.iter().map(|x| -query[axis] * x).collect();
    doc[axis] += 1.0;
    let norm = doc.iter().map(|x| x * x).sum::<f32>().sqrt();
    for (u, q) in doc.iter_mut().zip(query) {
        *u = 0.2 * q + 0.96_f32.sqrt() * *u / norm;
    }
    let store = SqliteStore::open_with_model(db, DIM, provider.model_id()).unwrap();
    let mut note = MemoryNote::new(
        Namespace::Project(PROJECT.into()),
        "A cobalt lantern".into(),
        MemoryType::Insight,
        5,
    );
    note.confidence = 1.0;
    note.embedding_model = provider.model_id().into();
    note.embedding_input_version = "v2-composite".into();
    store.insert_memory(&note, Some(&doc)).unwrap();
    note.id
}

fn bounded_output(cmd: &mut Command) -> Output {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("startup deadline exceeded: {cmd:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

// The two launchers own their different cleanup guards through the assertion.
pub async fn run_cases<G>(launch: impl Fn(&mut Command, &Path) -> G, foreground: bool) {
    let mut failures = Vec::new();
    for (config, serve) in [
        (None, Some(false)),
        (Some(""), Some(false)),
        (Some("[search]\nfusion = 'linear'"), Some(false)),
        (Some("[search]\nabstain_threshold = 0.0"), Some(true)),
        (Some("[search]\nabstain_threshold = 0.18"), Some(true)),
        (Some("[search]\nabstain_threshold = 0.22"), Some(false)),
        (Some("[search]\nabstain_threshold = 1.0"), Some(false)),
        (Some("[search]\nabstain_threshold = 1.00000001"), None),
        (Some("[search]\nabstain_threshold = -0.1"), None),
        (Some("[search]\nabstain_threshold = '0'"), None),
        (Some("[search]\nabstain_threshold = ["), None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let socket = root.join("runtime/rb.sock");
        let db = root.join("rb.db");
        let xdg = root.join("xdg");
        if let Some(text) = config {
            std::fs::create_dir_all(xdg.join("rusty-brain")).unwrap();
            std::fs::write(xdg.join("rusty-brain/config.toml"), text).unwrap();
        }
        let command = || {
            let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("rusty-brain"));
            cmd.env_clear()
                .current_dir(root)
                .env("HOME", root)
                .env("XDG_CONFIG_HOME", &xdg)
                .env("XDG_CACHE_HOME", root.join("cache"))
                .env("RUSTY_BRAIN_NAMESPACE", PROJECT)
                .env("RUSTY_BRAIN_SOCKET", &socket)
                .env("RUSTY_BRAIN_DB", &db)
                .stdin(Stdio::null());
            cmd
        };
        let mut recall = command();
        recall.args(["--json", "recall", QUERY]);
        if let Some(serve) = serve {
            let id = seed(&db).await;
            let _guard = launch(command().arg("serve"), &socket);
            let out = bounded_output(&mut recall);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(socket.exists() && db.exists());
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            eprintln!(
                "{config:?}: {} id={} reason={}",
                out.status, json[0]["memory"]["id"], json["abstained"]
            );
            if serve {
                assert_eq!(json.as_array().unwrap().len(), 1);
                assert_eq!(json[0]["memory"]["id"], id.to_string());
                assert_eq!(json[0]["channels"]["vector"], true);
            } else if json != serde_json::json!({"abstained":"below_threshold", "results":[]}) {
                failures.push(format!("{config:?} unexpectedly served {json}"));
            }
        } else {
            let _guard = (!foreground).then(|| launch(command().arg("serve"), &socket));
            let mut cmd = command();
            let output = if foreground {
                bounded_output(cmd.arg("serve"))
            } else {
                bounded_output(&mut recall)
            };
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprintln!("{config:?}: {} {stderr}", output.status);
            assert!(
                !output.status.success() && stderr.contains("config.toml"),
                "{stderr}"
            );
            assert!(!socket.parent().unwrap().exists() && !db.exists());
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
