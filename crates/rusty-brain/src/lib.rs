//! `rusty_brain` binary library: clap CLI, namespace detection, daemon/client glue.
//!
//! Logic lives here (testable directly); `main.rs` is a thin shell that parses
//! args and dispatches through the modules below.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod anchors;
mod backup;
pub mod cli;
pub mod client;
mod decision;
pub mod doctor;
pub mod export;
pub mod import;
pub mod logging;
pub mod mcp;
pub mod namespace_detect;
pub mod output;
pub mod paths;
mod project_init;
pub mod run;
pub mod serve;
