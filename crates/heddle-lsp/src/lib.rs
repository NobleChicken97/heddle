//! Heddle language server.
//!
//! Minimal M8 stdio server: `Content-Length` framed JSON-RPC over stdio with the
//! LSP lifecycle (`initialize`, `initialized`, `shutdown`, `exit`),
//! `textDocument/publishDiagnostics` on `didOpen`/`didChange`,
//! `textDocument/documentSymbol` and `workspace/symbol`, backed by
//! `heddle-driver` analysis. No completions or hover yet.

pub mod server;
pub mod transport;

pub use server::serve;
pub use transport::{FrameReader, write_message};
