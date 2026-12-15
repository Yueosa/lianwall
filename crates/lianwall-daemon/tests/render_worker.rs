//! Tests the real renderer subprocess protocol without accessing a compositor.
#![cfg(feature = "native-image")]

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn start(output: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lianwalld"))
            .args(["--internal-render-worker", output])
            .env_remove("WAYLAND_SOCKET")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("XDG_RUNTIME_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    fn request(&mut self, request: Value) -> Value {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn losing_and_replacing_one_renderer_leaves_the_other_responsive() {
    let mut primary = Worker::start("DP-test");
    let mut secondary = Worker::start("HDMI-test");
    let status = serde_json::json!("Status");
    assert!(primary.request(status.clone()).get("Ok").is_some());
    assert!(secondary.request(status.clone()).get("Ok").is_some());

    secondary.child.kill().unwrap();
    assert!(!secondary.child.wait().unwrap().success());
    assert!(primary.request(status.clone()).get("Ok").is_some());

    let mut replacement = Worker::start("HDMI-test");
    let failed = replacement.request(serde_json::json!({"Show": "/missing-file.png"}));
    assert!(failed["Err"].as_str().is_some(), "{failed}");
    assert!(replacement.request(status.clone()).get("Ok").is_some());
    assert!(primary.request(status).get("Ok").is_some());
}
