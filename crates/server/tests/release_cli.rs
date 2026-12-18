use std::{fs, process::Command};

#[test]
fn release_cli_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str], public: &str| {
        Command::new(env!("CARGO_BIN_EXE_svyaz-server"))
            .current_dir(dir.path())
            .env("SVYAZ_RELEASE_PUBKEY_B64", public)
            .args(args)
            .output()
            .unwrap()
    };
    let generate = ["release-keygen", "--out", "server-release.key"];
    let result = run(&generate, "");
    assert!(result.status.success());
    assert!(!run(&generate, "").status.success());
    let public = String::from_utf8(result.stdout).unwrap();
    let file = dir.path().join("sums");
    fs::write(&file, "original").unwrap();
    let sign = [
        "release-sign",
        "--key",
        "server-release.key",
        "--file",
        "sums",
        "--out",
        "signature",
    ];
    assert!(run(&sign, "").status.success());
    let verify = ["release-verify", "--file", "sums", "--sig", "signature"];
    assert!(run(&verify, public.trim()).status.success());
    assert!(!run(&verify, "").status.success());
    let mut ci = sign;
    ci[1] = "--key-env";
    ci[2] = "SVYAZ_SERVER_SIGNING_KEY";
    assert!(Command::new(env!("CARGO_BIN_EXE_svyaz-server"))
        .current_dir(dir.path())
        .env(ci[2], fs::read_to_string(dir.path().join(sign[2])).unwrap())
        .args(ci)
        .status()
        .unwrap()
        .success());
    assert!(run(&verify, public.trim()).status.success());
    fs::write(file, "tampered").unwrap();
    assert!(!run(&verify, public.trim()).status.success());
}

#[tokio::test]
async fn active_calls_http() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let config = messeger_server::api::default_test_config(dir.path());
    let (addr, server, state) = messeger_server::spawn_test_server_with_state(config).await?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("http://{addr}/api/node/active-calls");
    let response = client.get(&url).send().await?;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<serde_json::Value>().await?["active_calls"],
        0
    );
    state.federated_calls.register("room", "device", "session");
    let response = client.get(&url).send().await?;
    assert_eq!(
        response.json::<serde_json::Value>().await?["active_calls"],
        1
    );
    let response = client
        .get(&url)
        .header("X-Forwarded-For", "127.0.0.1")
        .send()
        .await?;
    assert_eq!(response.status(), 403);
    server.abort();
    Ok(())
}
