//! Heddle Model Context Protocol (MCP) server.
//!
//! A minimal stdio server speaking newline-delimited JSON (one JSON-RPC
//! message per line) rather than the LSP's `Content-Length` framing. Slice 1 is
//! read-only: it answers `initialize`, `ping`, `tools/list` and `tools/call`
//! with two tools, `heddle_check` and `heddle_format`, backed by
//! `heddle-driver` analysis and formatting — the same driver path the CLI and
//! language server use, not a reimplementation of either. Building or running
//! projects over MCP is deferred.

pub mod server;

pub use server::serve;
