//! Heddle language server.
//!
//! Minimal M8 stdio server: `Content-Length` framed JSON-RPC over stdio with the
//! LSP lifecycle (`initialize`, `initialized`, `shutdown`, `exit`),
//! `textDocument/publishDiagnostics` on `didOpen`/`didChange`,
//! `textDocument/documentSymbol`, `workspace/symbol`, `textDocument/hover` and
//! `textDocument/completion`, backed by `heddle-driver` analysis.

pub mod server;
pub mod transport;

pub use server::serve;
pub use transport::{FrameReader, write_message};
