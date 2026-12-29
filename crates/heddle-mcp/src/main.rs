//! The `heddle-mcp` binary: an NDJSON stdio MCP server.

use std::io::{self, BufReader, BufWriter};

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = BufWriter::new(stdout.lock());
    let code = match heddle_mcp::serve(reader, writer) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("heddle-mcp: {error}");
            1
        }
    };
    std::process::exit(code);
}
