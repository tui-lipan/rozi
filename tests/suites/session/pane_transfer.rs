//! Exercise independent server processes. In particular, killing the original session must
//! close its listener without killing the transferred child, even on a job-bound Windows PTY.
use serde_json::Value;
use std::process::{Command, Output};

struct Lab(tempfile::TempDir);

impl Lab {
    fn run(&self, args: &[&str]) -> Output {
        let home = self.0.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rozi"));
        crate::common::isolate_shell_env(&mut cmd, home);
        cmd.arg("--runtime-dir")
            .arg(home.join("r"))
            .args(args)
            .current_dir(home)
            .env("PANE_TRANSFER_TEST", "1")
            .output()
            .unwrap()
    }

    #[track_caller]
    fn success(&self, args: &[&str]) -> Output {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        output
    }

    fn data(&self, args: &[&str]) -> Value {
        let response = self.success(args);
        let value: Value = serde_json::from_slice(&response.stdout).unwrap();
        value["data"].clone()
    }

    fn wait(&self, name: &str, pane: &str, text: &str) -> String {
        let output = self.success(&[
            "--session",
            name,
            "capture-pane",
            "--target",
            pane,
            "--wait-for",
            text,
            "--timeout",
            "20s",
            "--format",
            "text",
        ]);
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in ["dest", "source"] {
            self.run(&["sessions", "kill", name]);
        }
    }
}

#[test]
fn transfer_child() {
    if std::env::var_os("PANE_TRANSFER_TEST").is_none() {
        return;
    }
    let pid = std::process::id();
    println!("original-{pid}");
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        if line.trim() == "ping" {
            println!("pong-{pid}");
        } else if line.trim() == "where" {
            let capture = Command::new(env!("CARGO_BIN_EXE_rozi"))
                .args(["capture-pane", "--target", "self", "--format", "text"])
                .output()
                .unwrap();
            assert!(capture.status.success(), "{capture:?}");
            assert!(String::from_utf8_lossy(&capture.stdout).contains(&format!("pong-{pid}")));
            let context = Command::new(env!("CARGO_BIN_EXE_rozi"))
                .args(["context", "--format", "json"])
                .output()
                .unwrap();
            let body: Value = serde_json::from_slice(&context.stdout).unwrap();
            println!(
                "owner-{}-{pid}",
                body["data"]["session"]["name"].as_str().unwrap()
            );
        }
    }
}

#[test]
fn live_move_preserves_the_process_its_screen_and_its_caller_context() {
    let lab = Lab(tempfile::Builder::new()
        .prefix("rt")
        .tempdir_in(rozi::test_support::socket_safe_temp_dir())
        .unwrap());
    for name in ["source", "dest"] {
        lab.success(&["sessions", "new", name, "--detach", "--no-resurrect"]);
    }
    // Both sessions start with the same pane number. The destination must allocate another.
    let binary = std::env::current_exe().unwrap();
    let spawn = |name| {
        lab.data(&[
            "--session",
            name,
            "split",
            "--argv",
            binary.to_str().unwrap(),
            "--exact",
            "pane_transfer::transfer_child",
            "--nocapture",
        ])["id"]
            .to_string()
    };
    let id = spawn("source");
    let other = spawn("dest");
    let before = lab.wait("source", &id, "original-");
    let pid = before
        .split_once("original-")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    assert!(pid.parse::<u32>().is_ok());
    let link = lab.data(&["--session", "source", "list-panes"])[0]["link"].clone();
    let mut stale = link.clone();
    stale["launch"] = serde_json::json!(link["launch"].as_u64().unwrap() + 1);
    let refused = lab.run(&[
        "--session",
        "source",
        "pane",
        "move",
        "--ref",
        &stale.to_string(),
        "--to-session",
        "dest",
    ]);
    assert!(!refused.status.success());
    lab.success(&[
        "--session",
        "source",
        "send-keys",
        "--target",
        &id,
        "p",
        "i",
        "n",
        "g",
        "Enter",
    ]);
    lab.wait("source", &id, &format!("pong-{pid}"));
    let moved = lab.data(&[
        "--session",
        "source",
        "pane",
        "move",
        "--ref",
        &link.to_string(),
        "--to-session",
        "dest",
        "--workspace",
        "2",
        "--format",
        "json",
    ]);
    let new_id = moved["pane"]["pane_id"].as_u64().unwrap().to_string();
    assert_ne!(new_id, other);
    assert_eq!(moved["workspace"], 2);
    assert_eq!(
        lab.data(&["--session", "source", "list-panes"]),
        serde_json::json!([])
    );
    lab.success(&["sessions", "kill", "source"]);
    lab.success(&["sessions", "new", "source", "--detach", "--no-resurrect"]);
    lab.success(&[
        "--session",
        "dest",
        "send-keys",
        "--target",
        &new_id,
        "w",
        "h",
        "e",
        "r",
        "e",
        "Enter",
    ]);
    let after = lab.wait("dest", &new_id, &format!("owner-dest-{pid}"));
    assert!(after.contains(&format!("original-{pid}")), "{after}");
}
