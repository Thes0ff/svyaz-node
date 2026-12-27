use messeger_server::{db::Db, security};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn setup_stdin_rotates_without_printing_a_secret() {
    let dir = tempfile::tempdir().unwrap();
    let secret = security::sha256_hex(&security::random_token(32));
    let mut child = Command::new(env!("CARGO_BIN_EXE_svyaz-server"))
        .args(["--print-setup", "--setup-stdin", "--data-dir"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{secret}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    for data in [output.stdout, output.stderr] {
        let text = String::from_utf8_lossy(&data);
        assert!(!text.contains(&secret) && !text.contains("token="));
    }
    let db = Db::open(dir.path().join("server.db")).unwrap();
    let hash = security::sha256_hex(&secret);
    let now = messeger_shared::now_ms();
    assert_eq!(db.setup_token_problem(&hash, now).unwrap(), None);
    assert_eq!(
        db.setup_token_problem(&hash, now + 3_600_000).unwrap(),
        Some("setup_token_expired")
    );
}

#[test]
fn local_diagnostics_never_claim_external_reachability() {
    let output = Command::new(env!("CARGO_BIN_EXE_svyaz-server"))
        .arg("diagnose-ports")
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let ports = result["ports"].as_array().unwrap();
    assert_eq!(ports.len(), 4);
    for (entry, port) in ports.iter().zip([80, 443, 3578, 3579]) {
        assert_eq!(entry["port"], port);
        assert_eq!(entry["external"], "unknown");
    }
}
