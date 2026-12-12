//! The `heddle` command line tool.

use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--version" | "-V") => {
            println!("heddle {VERSION}");
            ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") => {
            println!("heddle {VERSION}");
            println!();
            println!("usage: heddle <command>");
            println!();
            println!("commands:");
            println!("  build       compile the current package to an .sb3");
            println!("  check       type-check without emitting");
            println!("  test        run the test suite against a real Scratch VM");
            println!("  bench       report block count and measured cost");
            println!("  decompile   turn an .sb3 into Heddle source");
            println!("  diff        block-level diff of two projects");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("heddle: unknown command `{other}`");
            eprintln!("run `heddle help` for a list of commands");
            ExitCode::FAILURE
        }
    }
}
