//! Drives the real `heddle-lsp` binary over stdio pipes.

use std::io::BufReader;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use heddle_lsp::{FrameReader, write_message};
use serde_json::{Value, json};

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: FrameReader<BufReader<ChildStdout>>,
}

impl Server {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_heddle-lsp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn heddle-lsp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = FrameReader::new(BufReader::new(child.stdout.take().expect("stdout")));
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, message: &Value) {
        write_message(&mut self.stdin, message).expect("write message");
    }

    fn receive(&mut self) -> Value {
        let body = self
            .stdout
            .read_message()
            .expect("read message")
            .expect("a message before EOF");
        serde_json::from_str(&body).expect("json")
    }

    fn wait(mut self) -> std::process::ExitStatus {
        self.child.wait().expect("wait for server")
    }
}

fn test_uri(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("heddle-lsp-{}", std::process::id()));
    format!(
        "file:///{}/{}",
        dir.to_string_lossy().replace('\\', "/"),
        name
    )
}

#[test]
fn server_publishes_diagnostics_and_exits_cleanly() {
    let uri = test_uri("broken.hd");
    let mut server = Server::start();

    server.send(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"capabilities": {}}
    }));
    let response = server.receive();
    assert_eq!(response["id"], 1);
    assert_eq!(response["result"]["capabilities"]["textDocumentSync"], 1);

    server.send(&json!({"jsonrpc": "2.0", "method": "initialized"}));

    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {
            "textDocument": {
                "uri": uri,
                "languageId": "heddle",
                "version": 1,
                "text": "module demo\nfn f() {\n  let = 1\n}\n"
            }
        }
    }));
    let published = server.receive();
    assert_eq!(published["method"], "textDocument/publishDiagnostics");
    assert_eq!(published["params"]["uri"], uri);
    let diagnostics = published["params"]["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["severity"], 1);
    assert_eq!(diagnostics[0]["source"], "heddle");
    assert_eq!(diagnostics[0]["range"]["start"]["line"], 2);

    server.send(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {"uri": uri, "version": 2},
            "contentChanges": [{"text": "module demo\nfn f() -> f64 { 1 }\n"}]
        }
    }));
    let cleared = server.receive();
    assert_eq!(cleared["method"], "textDocument/publishDiagnostics");
    assert!(
        cleared["params"]["diagnostics"]
            .as_array()
            .expect("array")
            .is_empty()
    );

    server.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}));
    let shutdown = server.receive();
    assert_eq!(shutdown["id"], 2);
    assert!(shutdown["result"].is_null());

    server.send(&json!({"jsonrpc": "2.0", "method": "exit"}));
    let status = server.wait();
    assert!(status.success(), "exit status was {status}");
}

#[test]
fn exit_without_shutdown_fails() {
    let mut server = Server::start();
    server.send(&json!({"jsonrpc": "2.0", "method": "exit"}));
    let status = server.wait();
    assert_eq!(status.code(), Some(1));
}
