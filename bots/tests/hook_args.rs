use std::process::{Command, Stdio};

use serde_json::Value;

#[test]
fn a_hook_started_wrongly_refuses_the_call() {
    let output = Command::new(env!("CARGO_BIN_EXE_codescope-bots"))
        .args(["hook", "pre-tool-use", "--sockt", "/wake/host.sock"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let answer = &printed["hookSpecificOutput"];
    assert_eq!(answer["permissionDecision"], "deny");
    assert!(
        answer["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("set up wrongly")
    );
}
