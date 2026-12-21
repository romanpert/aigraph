//! aigraph: a code graph for agents. See docs/CONTRACT.md.
pub mod cli;
mod configs;
pub mod error;
pub mod extract;
pub mod fresh;
pub mod git;
pub mod guard;
pub mod index;
pub mod mcp;
pub mod model;
pub mod mounts;
pub mod old_index;
pub mod paths;
pub mod query;
pub mod quick_stat;
pub mod resolve;
pub mod safe_fs;
pub mod store;
