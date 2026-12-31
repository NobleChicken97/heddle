//! Drives the real `heddle-mcp` binary over stdio pipes (NDJSON).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_heddle-mcp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn heddle-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin: Some(stdin),
            stdout,
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").expect("write message");
        stdin.flush().expect("flush message");
    }

    fn receive(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).expect("read line");
        assert!(read > 0, "unexpected EOF from heddle-mcp");
        serde_json::from_str(&line).expect("json line")
    }

    fn wait(mut self) -> std::process::ExitStatus {
        // Closing stdin is EOF for the server, which then exits cleanly.
        drop(self.stdin.take());
        self.child.wait().expect("wait for server")
    }
}

#[test]
fn server_answers_initialize_and_tools_list_then_exits_cleanly() {
    let mut server = Server::start();

    server.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-03-26"},
    }));
    let initialize = server.receive();
    assert_eq!(initialize["id"], 1);
    assert_eq!(initialize["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(initialize["result"]["serverInfo"]["name"], "heddle-mcp");

    server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    server.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let listed = server.receive();
    assert_eq!(listed["id"], 2);
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 6);
    assert_eq!(tools[0]["name"], "heddle_check");
    assert_eq!(tools[1]["name"], "heddle_format");
    assert_eq!(tools[2]["name"], "heddle_build");
    assert_eq!(tools[3]["name"], "heddle_run");
    assert_eq!(tools[4]["name"], "heddle_diff");
    assert_eq!(tools[5]["name"], "heddle_bench");

    let status = server.wait();
    assert!(status.success(), "exit status was {status}");
}
