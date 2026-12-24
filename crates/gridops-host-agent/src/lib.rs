//! `gridops-host-agent`: the portable agent that joins a machine to a `GridOps`
//! fleet.
//!
//! The agent connects outbound to the API, keeps a session with handshakes,
//! inventory and heartbeats ([`supervisor`]), journals every command before
//! acting on it ([`journal`]), and passes typed, ownership-checked operations
//! to a privileged runtime helper ([`dispatch`], [`helper`]). It never accepts
//! arbitrary commands, and accepts no inbound connection but one opt-in
//! exception: the Git cache ([`git_cache`]), which listens only on
//! `GRIDOPS_AGENT_GIT_CACHE_LISTEN`, for this machine's runner containers.

mod activity;
pub mod client;
pub mod container_job;
pub mod dispatch;
pub mod docker;
pub mod git_cache;
pub mod helper;
pub mod journal;
#[cfg(test)]
mod logged;
pub mod logs;
pub mod native;
mod output;
pub mod package_cache;
pub mod playwright_cache;
pub mod probe;
pub mod runner_cache;
pub mod runtime;
pub mod supervisor;
mod tree;
mod verified_tree;
