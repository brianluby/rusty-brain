#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rb_proto::{
    error_to_response, read_frame, response_error_to_error, write_frame, Client, ClientIdentity,
    Handshake, HandshakeAck, Request, Response, CONTRACT_VERSION,
};
use rb_types::{Error, MemoryId, MemoryType, Namespace};

#[test]
fn public_surface_is_reachable_and_stable() {
    // v3 replaces the context tuple with stable project navigation.
    assert_eq!(CONTRACT_VERSION, 4);
    // W0.5 additions are public surface: the handshake identity struct and the
    // Remember confidence field are constructed literally to lock their shape.
    let identity = ClientIdentity {
        user: Some("u".into()),
        host: Some("h".into()),
        agent: Some("claude-code".into()),
        session_id: Some("s-1".into()),
        source: Some("cli".into()),
        cwd: None,
    };
    let _hs = Handshake {
        contract_version: CONTRACT_VERSION,
        namespace: Namespace::Global,
        identity: Some(identity),
    };
    let _ack = HandshakeAck {
        contract_version: CONTRACT_VERSION,
        ok: true,
        message: None,
        capabilities: vec![],
    };
    let _req = Request::Remember {
        choice_key: None,
        request_id: None,
        legacy_unknown: None,
        content: "c".into(),
        context: None,
        memory_type: MemoryType::Insight,
        importance: 5,
        keywords: vec![],
        tags: vec![],
        related_files: vec![],
        confidence: Some(0.7),
        supersedes: Some(MemoryId::new()),
        anchors: vec![],
        evidence: None,
        human_curated: None,
        allow_curated_supersede: None,
    };

    // Error mapping helpers, round-tripping through the wire form.
    let resp = error_to_response(&Error::NotFound(MemoryId::new()));
    match resp {
        Response::Error { kind, message } => {
            assert_eq!(kind, "not_found");
            let back = response_error_to_error(&kind, &message);
            assert!(matches!(back, Error::Storage(_)));
        }
        other => panic!("expected Response::Error, got {other:?}"),
    }
}

// Compile-only references proving the framing and Client symbols are public.
// (Never called: these are type-level guards on the public surface.)
#[allow(dead_code)]
fn _framing_symbols_exist() {
    // Reference each public symbol so an accidental removal breaks compilation.
    let _ = write_frame::<tokio::net::UnixStream, Request>;
    let _ = read_frame::<tokio::net::UnixStream, Response>;
    let _ = Client::connect;
}
