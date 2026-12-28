//! `rb_proto`: daemon wire protocol for rusty-brain.
//!
//! Length-delimited JSON frames over a Unix domain socket, a versioned
//! handshake, the `Request`/`Response` enums, and an async `Client`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod client;
pub mod codec;
mod error;
mod frame;
mod messages;

pub use client::{Client, SubscribeItem};
pub use codec::{bounded_codec, bounded_framed, MAX_FRAME_BYTES};
pub use error::{error_to_response, response_error_to_error};
pub use frame::{read_frame, write_frame};
pub use messages::{
    request_uses_anchors, request_uses_as_of, ClientIdentity, Handshake, HandshakeAck,
    RecallChannelTotals, Request, Response, ScrubResult, CAP_AGENT_DECISIONS, CAP_ANCHORS,
    CAP_AS_OF, CAP_FOLD_RECEIPT, CAP_HUMAN_CURATION, CAP_LEGACY_QUARANTINE, CAP_PROJECT_READINESS,
    CONTRACT_VERSION,
};
