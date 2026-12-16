//! Heddle language server.
//!
//! Minimal M8 stdio server: `Content-Length` framed JSON-RPC over stdio with the
//! LSP lifecycle (`initialize`, `initialized`, `shutdown`, `exit`),
//! `textDocument/publishDiagnostics` on `didOpen`/`didChange`/`didClose` and
//! `workspace/didChangeWatchedFiles`,
//! `textDocument/documentSymbol`, `workspace/symbol`, `textDocument/hover`,
//! `textDocument/completion`, `textDocument/formatting`, `textDocument/definition` and
//! `textDocument/documentLink` for resolved module imports, backed by `heddle-driver`
//! analysis and formatting.

pub mod server;
pub mod transport;

pub use server::serve;
pub use transport::{FrameReader, write_message};
