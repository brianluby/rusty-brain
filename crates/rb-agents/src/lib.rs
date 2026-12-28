//! `rb-agents` — CLI-agnostic spine for the agent hook + install surface.
//!
//! Defines the canonical hook event model, the per-CLI `AgentCli` JSON adapter
//! trait + registry, a strictly fail-open `DaemonClient` over `rb_proto`, the
//! hook-side (non-interactive) namespace shim over `rb_config::namespace`, and
//! the install-side `AgentInstaller` contract. NEVER referenced by any core
//! crate: kept out of the default build closure so the `rusty-brain` binary
//! never links it.
#![forbid(unsafe_code)]

mod capability;
mod claude_code;
pub mod cli;
mod codex;
mod daemon;
mod event;
mod gemini;
pub mod install;
mod namespace;
mod omp;
mod opencode;
pub mod proc;
pub mod recall_contract;

pub use capability::{
    agent_capabilities, capability_for_agent, AdapterStatus, AgentCapability, SupportLevel,
};
pub use claude_code::ClaudeCodeCli;
pub use cli::{agent_for, AgentCli, AgentId};
pub use codex::CodexCli;
pub use daemon::{spawn_anchor_verify, AutoStart, DaemonClient, KeyedCapture};
pub use event::{
    memory_read_tool, rusty_brain_operation, valid_lookup_result, HookContext, HookEvent,
    HookResult, InjectionEvent, MemoryReadTool,
};
pub use gemini::GeminiCli;
pub use install::{
    AgentInstaller, HookFragment, InstallScope, ManagedFile, ManagedTextBlock, SENTINEL,
};
pub use namespace::detect_namespace;
pub use omp::OmpCli;
pub use opencode::OpenCodeCli;
pub use proc::run_git_bounded;
pub use proc::run_git_status_bounded;
