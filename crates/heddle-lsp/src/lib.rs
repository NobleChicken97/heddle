//! Heddle language server.
//!
//! Minimal M8 stdio server: `Content-Length` framed JSON-RPC over stdio with the
//! LSP lifecycle (`initialize`, `initialized`, `shutdown`, `exit`) and
//! `textDocument/publishDiagnostics` on `didOpen`/`didChange`, backed by
//! `heddle-driver` analysis. No completions, hover or symbols yet.

pub mod server;
pub mod transport;

pub use server::serve;
pub use transport::{FrameReader, write_message};
