#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use rb_types::{
    AnchorFilter, AnchorKind, AnchorObservation, AnchorStatus, GraphBatch, GraphRequest, LinkType,
    MemoryAnchor, MemoryState, ObservedRepoState, TrustClass,
};
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::sync::{Arc, Mutex};

fn id(n: u32) -> MemoryId {
    uuid::Uuid::from_u128(n.into()).to_string().parse().unwrap()
}

fn note(n: u32) -> MemoryNote {
    let mut m = MemoryNote::new(
        Namespace::Global,
        format!("node {n}"),
        MemoryType::Insight,
        7,
    );
    m.id = id(n);
    m
}

fn edge(a: u32, b: u32, link_type: LinkType) -> MemoryLink {
    MemoryLink {
        source_id: id(a),
        target_id: id(b),
        link_type,
        strength: 1.0,
        reason: "incident evidence".into(),
        created_at: chrono::Utc::now(),
    }
}

fn link(s: &SqliteStore, a: u32, b: u32) {
    s.add_link(&edge(a, b, LinkType::References)).unwrap();
}

fn nodes(s: &SqliteStore, ids: impl IntoIterator<Item = u32>) {
    for n in ids {
        s.insert_memory(&note(n), None).unwrap();
    }
}

fn request(s: &SqliteStore) -> GraphRequest {
    GraphRequest {
        namespace: Namespace::Global,
        generation: s.recall_revision().unwrap(),
        seed: id(1),
        bridges: vec![id(2)],
        seen: vec![id(1), id(2)],
        filter: RecallFilter::default(),
    }
}

fn paths(batch: &GraphBatch) -> Vec<(u32, u32)> {
    batch
        .targets
        .iter()
        .flat_map(|t| {
            let target = t.note.id.as_uuid().as_u128() as u32;
            t.bridges
                .iter()
                .map(move |b| (b.as_uuid().as_u128() as u32, target))
        })
        .collect()
}

#[test]
fn both_edges_need_a_current_explicit_reference() {
    for (a, b, other) in [(1, 2, (2, 3)), (2, 3, (1, 2))] {
        let s = SqliteStore::open_in_memory(4).unwrap();
        nodes(&s, 1..=4);
        link(&s, other.0, other.1);
        let absent = || {
            let batch = s.graph_paths(&request(&s)).unwrap();
            assert!(batch.targets.is_empty());
            assert_eq!(batch.examined, 0, "invalid edge {a}->{b} charged");
        };
        absent();
        link(&s, b, a);
        for kind in [
            LinkType::DerivedFrom,
            LinkType::Supersedes,
            LinkType::Extends,
            LinkType::Implements,
            LinkType::Contradicts,
        ] {
            s.add_link(&edge(a, b, kind)).unwrap();
        }
        absent();
        let mut reference = edge(a, b, LinkType::References);
        reference.reason = "similar".into();
        s.add_generated_link(&reference).unwrap();
        absent();
        s.delete_link(&id(a), &id(b), LinkType::References).unwrap();
        for reason in [
            "similar",
            "\tSimILar  ",
            "",
            " \n\t",
            "unknown",
            "\u{a0}similar\u{a0}",
            "\u{3000}UNKNOWN",
            "\u{2002}",
        ] {
            reference.reason = reason.into();
            s.add_link(&reference).unwrap();
            absent();
            s.delete_link(&id(a), &id(b), LinkType::References).unwrap();
        }
        link(&s, a, b);
        // An imported event can use different whitespace and field order.
        s.conn
            .execute(
                "UPDATE memory_oplog SET details=?1 WHERE seq=(SELECT max(seq) FROM memory_oplog)",
                [format!(
                    r#"{{ "type": "references", "target": "{}" }}"#,
                    id(b)
                )],
            )
            .unwrap();
        assert_eq!(paths(&s.graph_paths(&request(&s)).unwrap()), [(2, 3)]);
        // A stale link before an unlink, an event for a different target,
        // and events of the wrong type cannot prove this edge's origin.
        s.conn
            .execute(
                "DELETE FROM memory_oplog WHERE seq=(SELECT max(seq) FROM memory_oplog)",
                [],
            )
            .unwrap();
        link(&s, a, 4);
        s.archive_memory(&id(4)).unwrap();
        assert!(s.graph_paths(&request(&s)).unwrap().targets.is_empty());
        s.conn
            .execute(
                "DELETE FROM memory_oplog WHERE memory_id=?1 AND op IN ('link','unlink')",
                [id(a).to_string()],
            )
            .unwrap();
        absent();
    }
}

#[test]
fn every_node_must_pass_all_eligibility_and_request_filters() {
    let mut filter = RecallFilter {
        min_importance: Some(7),
        min_confidence: Some(0.5),
        trust_classes: vec![TrustClass::AgentAttested],
        sources: vec!["cli".into()],
        tags: vec!["incident".into()],
        types: vec![MemoryType::Insight],
        anchors: vec![AnchorFilter {
            kind: AnchorKind::File,
            value: "db.rs".into(),
        }],
        contested: Some(false),
        ..Default::default()
    };
    let fixture = |exclude: u32, mutate: fn(&mut MemoryNote)| {
        let s = SqliteStore::open_in_memory(4).unwrap();
        for n in [4, 1, 2, 3] {
            let mut m = note(n);
            m.tags.push("incident".into());
            m.origin_source = Some("cli".into());
            m.anchors
                .push(MemoryAnchor::parse_file_spec("db.rs").unwrap());
            if n == exclude {
                mutate(&mut m);
            }
            s.insert_memory(&m, None).unwrap();
        }
        link(&s, 1, 2);
        link(&s, 2, 3);
        s
    };
    let check = |s: &SqliteStore, f: &RecallFilter| {
        s.graph_paths(&GraphRequest {
            filter: f.clone(),
            ..request(s)
        })
    };
    let s = fixture(0, |_| {});
    let run = |f: &RecallFilter| check(&s, f);
    assert_eq!(paths(&run(&filter).unwrap()), [(2, 3)]);
    type Mutation = (&'static str, fn(&mut MemoryNote));
    let cases: &[Mutation] = &[
        ("namespace", |m| {
            m.namespace = Namespace::Project("foreign".into())
        }),
        ("archived", |m| m.archived_at = Some(m.created_at)),
        ("superseded", |m| m.superseded_by = Some(id(4))),
        ("legacy", |m| m.legacy_unknown = true),
        ("http", |m| {
            m.origin_channel = Some(rb_types::WriteChannel::Http)
        }),
        ("exhausted", |m| m.confidence = 0.01),
        ("min confidence", |m| m.confidence = 0.4),
        ("trust", |m| m.trust_class = TrustClass::InferredActivity),
        ("importance", |m| m.importance = 6),
        ("tags", |m| m.tags.clear()),
        ("type", |m| m.memory_type = MemoryType::Entity),
        ("source", |m| m.origin_source = Some("mcp".into())),
        ("anchor", |m| m.anchors.clear()),
    ];
    for n in 1..=3 {
        for &(case, mutate) in cases {
            let mut f = filter.clone();
            if case == "exhausted" {
                f.min_confidence = None;
            }
            let batch = check(&fixture(n, mutate), &f).unwrap();
            assert!(batch.targets.is_empty(), "node {n}: {case}");
            assert_eq!(batch.examined, usize::from(n == 3), "node {n}: {case}");
        }
        s.add_link(&edge(4, n, LinkType::Contradicts)).unwrap();
        assert!(run(&filter).unwrap().targets.is_empty());
        s.delete_link(&id(4), &id(n), LinkType::Contradicts)
            .unwrap();
    }
    filter.contested = Some(true);
    for n in 1..=3 {
        assert!(run(&filter).unwrap().targets.is_empty());
        s.add_link(&edge(4, n, LinkType::Contradicts)).unwrap();
    }
    assert_eq!(paths(&run(&filter).unwrap()), [(2, 3)]);
    filter.state = MemoryState::Archived;
    assert!(run(&filter).unwrap().targets.is_empty());
    filter.max_importance = Some(3);
    assert!(run(&filter).is_err());
}

#[test]
fn target_includes_warnings_and_anchors_but_no_outgoing_links_or_access_credit() {
    let s = SqliteStore::open_in_memory(4).unwrap();
    nodes(&s, [1, 2, 4, 5]);
    let mut m = note(3);
    let mut anchor = MemoryAnchor::parse_file_spec("src/db.rs").unwrap();
    anchor.file_hash = Some("a".repeat(64));
    m.anchors.push(anchor.clone());
    m.links.push(edge(3, 4, LinkType::DerivedFrom));
    s.insert_memory(&m, None).unwrap();
    s.archive_memory(&id(4)).unwrap();
    s.add_link(&edge(3, 5, LinkType::Contradicts)).unwrap();
    let observation = AnchorObservation::of(id(3), &anchor, AnchorStatus::Missing, None, None);
    let state = ObservedRepoState {
        head_commit: Some("head".into()),
        worktree_clean: true,
    };
    s.record_anchor_observations(
        &Namespace::Global,
        std::slice::from_ref(&observation),
        &state,
        123,
    )
    .unwrap();
    link(&s, 1, 2);
    link(&s, 2, 3);
    let req = request(&s);
    let batch = s.graph_paths(&req).unwrap();
    assert_eq!(paths(&batch), [(2, 3)]);
    let target = &batch.targets[0];
    assert!(target.dependency_review && target.note.contested);
    assert!(target.note.links.is_empty());
    assert_eq!(target.note.anchors, m.anchors);
    assert_eq!(target.observations[0].observation, observation);
    assert_eq!(target.observations[0].state, state);
    for n in 1..=3 {
        assert_eq!(s.get_memory(&id(n)).unwrap().unwrap().access_count, 0);
    }
    assert_eq!(
        s.recall_snapshot(&req.namespace).unwrap().generation,
        req.generation
    );
    s.conn
        .execute_batch("DROP TABLE anchor_observations")
        .unwrap();
    assert!(s.graph_paths(&request(&s)).is_err());
}

#[test]
fn wal_commit_between_edges_does_not_mix_paths_or_annotations() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("paths.db");
    let mut s = SqliteStore::open(&db, 4).unwrap();
    let writer = SqliteStore::open(&db, 4).unwrap();
    nodes(&s, 1..=5);
    link(&s, 1, 2);
    link(&s, 2, 3);
    let req = request(&s);
    let mut writer = Some(writer);
    s.conn
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |event: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, super::graph_paths::WINDOW) = event {
                    if let Some(w) = writer.take() {
                        w.delete_link(&id(1), &id(2), LinkType::References).unwrap();
                        w.delete_link(&id(2), &id(3), LinkType::References).unwrap();
                        link(&w, 2, 4);
                        w.add_link(&edge(3, 5, LinkType::Contradicts)).unwrap();
                        w.conn
                            .execute(
                                "UPDATE memories SET content='changed' WHERE memory_id=?1",
                                [id(3).to_string()],
                            )
                            .unwrap();
                    }
                }
            }),
        )
        .unwrap();
    let old = s.graph_paths(&req).unwrap();
    assert_eq!(paths(&old), [(2, 3)]);
    assert!(!old.targets[0].note.contested);
    assert_eq!(old.targets[0].note.content, "node 3");
    assert_eq!(s.get_memory(&id(3)).unwrap().unwrap().content, "changed");
    assert!(s
        .active_contradicts(&req.namespace, &[id(3)])
        .unwrap()
        .contains(&id(3)));
    assert!(s.recall_snapshot(&req.namespace).unwrap().generation > req.generation);
    assert!(s.graph_paths(&req).is_err());
    assert!(s.graph_paths(&request(&s)).unwrap().targets.is_empty());
    link(&s, 1, 2);
    assert_eq!(paths(&s.graph_paths(&request(&s)).unwrap()), [(2, 4)]);
}

#[test]
fn unproven_references_and_hints_do_not_hide_a_later_authored_target() {
    let s = SqliteStore::open_in_memory(4).unwrap();
    nodes(&s, 1..=11);
    let mut bridge = note(12);
    bridge.links.push(edge(12, 11, LinkType::References));
    s.insert_memory(&bridge, None).unwrap();
    link(&s, 1, 12);
    for t in 2..=10 {
        let reference = edge(12, t, LinkType::References);
        match t % 3 {
            0 => s
                .add_link(&MemoryLink {
                    reason: "similar".into(),
                    ..reference
                })
                .unwrap(),
            1 => s
                .add_generated_link(&MemoryLink {
                    reason: "similar".into(),
                    ..reference
                })
                .unwrap(),
            _ => {
                s.add_link(&reference).unwrap();
                s.conn
                    .execute(
                        "DELETE FROM memory_oplog WHERE seq=(SELECT max(seq) FROM memory_oplog)",
                        [],
                    )
                    .unwrap();
            }
        }
    }
    let mut req = request(&s);
    req.bridges = vec![id(12)];
    req.seen = vec![id(1), id(12)];
    let batch = s.graph_paths(&req).unwrap();
    assert_eq!(paths(&batch), [(12, 11)]);
    assert_eq!((batch.examined, batch.truncated), (1, false));
}

#[test]
fn windows_charge_rejected_nodes_not_provenance_and_ignore_insertion_order() {
    let s = SqliteStore::open_in_memory(4).unwrap();
    nodes(&s, 1..=6);
    nodes(&s, 10..=59);
    for bridge in 2..=6 {
        link(&s, 1, bridge);
    }
    let mut req = request(&s);
    req.bridges = [3, 2, 5, 4].map(id).into();
    for bridge in 2..=6 {
        for target in (10 * (bridge - 1)..10 * (bridge - 1) + 7).rev() {
            link(&s, bridge, target);
        }
    }
    let run = |r: &GraphRequest| {
        s.graph_paths(&GraphRequest {
            generation: s.recall_revision().unwrap(),
            ..r.clone()
        })
        .unwrap()
    };
    let sparse = run(&req);
    assert_eq!((sparse.examined, sparse.truncated), (28, false));
    req.bridges.push(id(6));
    let capped = run(&req);
    assert_eq!((capped.examined, capped.truncated), (28, true));
    assert_eq!(paths(&capped), paths(&sparse));
    req.bridges.pop();
    for bridge in 2..=5 {
        link(&s, bridge, 10 * (bridge - 1) + 7);
    }
    s.archive_memory(&id(13)).unwrap();
    let full = run(&req);
    assert_eq!((full.examined, full.truncated), (32, true));
    let want = [3, 2, 5, 4]
        .into_iter()
        .flat_map(|b| (0..8).map(move |i| (b, (b - 1) * 10 + i)))
        .filter(|&(_, t)| t != 13)
        .collect::<Vec<_>>();
    assert_eq!(paths(&full), want);
    for bridge in 2..=5 {
        link(&s, bridge, 10 * (bridge - 1) + 8);
        for t in [1, 11, 24, 38, 59] {
            s.add_link(&edge(bridge, t, LinkType::DerivedFrom)).unwrap();
        }
        s.add_generated_link(&MemoryLink {
            reason: "similar".into(),
            ..edge(bridge, 6, LinkType::References)
        })
        .unwrap();
    }
    let over = run(&req);
    assert_eq!((over.examined, over.truncated), (32, true));
    assert_eq!(paths(&over), want);
    for bridge in 2..=5 {
        for t in 10 * (bridge - 1)..10 * (bridge - 1) + 9 {
            s.delete_link(&id(bridge), &id(t), LinkType::References)
                .unwrap();
            link(&s, bridge, t);
        }
    }
    assert_eq!(paths(&run(&req)), want);
}

#[test]
fn diamonds_cycles_and_shorter_paths_are_resolved_before_hydration() {
    let s = SqliteStore::open_in_memory(4).unwrap();
    nodes(&s, 1..=8);
    for (a, b) in [
        (1, 2),
        (1, 3),
        (2, 1),
        (2, 2),
        (2, 3),
        (2, 4),
        (2, 5),
        (2, 6),
        (3, 6),
        (3, 7),
        (6, 8),
    ] {
        link(&s, a, b);
    }
    s.add_link(&edge(1, 4, LinkType::Implements)).unwrap();
    // 4 is a shorter graph path, 5 is a refused direct candidate. A late
    // de-duplication after decoding would fail this entire batch.
    s.conn
        .execute(
            "UPDATE memories SET keywords='malformed' WHERE memory_id IN (?1,?2)",
            [id(4).to_string(), id(5).to_string()],
        )
        .unwrap();
    let mut req = request(&s);
    req.bridges = vec![id(3), id(2)];
    req.seen.push(id(5));
    let batch = s.graph_paths(&req).unwrap();
    assert_eq!(batch.targets.len(), 2);
    assert_eq!(paths(&batch), [(3, 6), (2, 6), (3, 7)]);
    assert_eq!((batch.examined, batch.truncated), (8, false));
}

#[test]
fn provenance_fanout_measures_one_hop_and_added_work_separately() {
    use rusqlite::StatementStatus::VmStep;
    let mut s = SqliteStore::open_in_memory(4).unwrap();
    nodes(&s, 1..=515);
    link(&s, 1, 2);
    link(&s, 2, 515);
    for sql in [super::graph_paths::PREFIX, super::graph_paths::WINDOW] {
        let mut plan = s
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let details = plan
            .raw_query()
            .mapped(|r| r.get::<_, String>(3))
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        eprintln!("{details:?}");
        assert!(details
            .iter()
            .any(|d| d.contains("SEARCH l USING") && d.contains("source_id=?")));
        assert!(!details.iter().any(|d| d.contains("TEMP B-TREE")));
    }
    let counters = Arc::new(Mutex::new((0, 0)));
    let totals = counters.clone();
    let one_hop_sql = Arc::new(Mutex::new(String::new()));
    let captured = one_hop_sql.clone();
    let mut start = 0;
    s.conn
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(move |event: TraceEvent<'_>| match event {
                TraceEvent::Stmt(stmt, sql) => {
                    start = stmt.get_status(VmStep);
                    if sql.starts_with("WITH RECURSIVE walk") {
                        *captured.lock().unwrap() = stmt.expanded_sql().unwrap();
                    }
                }
                TraceEvent::Profile(stmt, _) => {
                    let mut totals = totals.lock().unwrap();
                    totals.0 += 1;
                    totals.1 += stmt.get_status(VmStep) - start;
                }
                _ => {}
            }),
        )
        .unwrap();
    let mut prior = 0;
    for fanout in [0, 32, 512] {
        for t in prior + 3..fanout + 3 {
            for source in [1, 2] {
                s.add_link(&edge(source, t, LinkType::DerivedFrom)).unwrap();
            }
        }
        prior = fanout;
        // Both scans exhaust the entire source prefix (one matching edge,
        // no full window). Count keys in those ranges, not returned rows.
        let range = |n| {
            s.conn
                .query_row(
                    "SELECT count(*) FROM memory_links WHERE source_id=?1",
                    [id(n).to_string()],
                    |r| r.get::<_, u32>(0),
                )
                .unwrap()
        };
        let rows = (range(1), range(2));
        assert_eq!(rows, (fanout + 1, fanout + 1));
        let req = request(&s);
        let sample = || std::mem::take(&mut *counters.lock().unwrap());
        sample();
        assert_eq!(s.graph_neighbors(&req.seed, 1).unwrap(), [(id(2), 1)]);
        let one = sample();
        let batch = s.graph_paths(&req).unwrap();
        let added = sample();
        assert_eq!(paths(&batch), [(2, 515)]);
        assert_eq!((batch.examined, batch.truncated), (1, false));
        assert!(batch.vm_steps > 0 && batch.vm_steps <= added.1 as usize);
        assert_eq!(s.graph_paths(&req).unwrap().vm_steps, batch.vm_steps);
        eprintln!("fanout/source={fanout} PK rows (one-hop, window)={rows:?} one-hop (statements,vm)={one:?} graph_paths={added:?} window vm={}", batch.vm_steps);
    }
    let sql = one_hop_sql.lock().unwrap().clone();
    let details = s
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .raw_query()
        .mapped(|r| r.get::<_, String>(3))
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    eprintln!("one hop {details:?}");
    assert!(details
        .iter()
        .any(|d| d.contains("SEARCH memory_links USING") && d.contains("source_id=?")));
}
