use std::process::Command;

fn install(scenario: &str) {
    let script = include_str!("../../../install.sh").replace("\r\n", "\n");
    let setup = script.split_once("# BEGIN INSTALL").unwrap().0;
    let steps = script
        .split_once("# --- 2.")
        .unwrap()
        .1
        .split_once('\n')
        .unwrap()
        .1
        .split_once("stage connect '")
        .unwrap()
        .0;
    let dir = tempfile::tempdir().unwrap();
    let bash = if cfg!(windows) {
        r"C:\Program Files\Git\bin\bash.exe"
    } else {
        "bash"
    };
    let sandbox = r#"
OPT_DIR="$PWD/opt" ENV_DIR="$PWD/etc" UNIT_FILE="$PWD/unit"
trap cleanup EXIT
TMP_DIR=$(mktemp -d)
TLS=proxy-only TURN_HOST='' EXTERNAL_TURN='' AUTO_UPDATE=keep
UPDATER_BIN="$PWD/bin/svyaz-update"
BINARY="$OPT_DIR/server" WEB_DIR="$OPT_DIR/web" ENV_FILE="$ENV_DIR/server.env"
DATA_DIR="$PWD/default" TMP_BIN="$PWD/new" TMP_WEB="$PWD/web.tar.gz"
mkdir -p "$WEB_DIR" "$ENV_DIR" "$PWD/custom path" release
echo old > "$BINARY"; echo old > "$WEB_DIR/index.html"; echo old > "$UNIT_FILE"
echo new > "$TMP_BIN"; echo new > release/index.html
tar -czf "$TMP_WEB" -C release index.html
echo "SVYAZ_DATA_DIR=\"$PWD/custom path\"" > "$ENV_FILE"
echo TURN_SECRET=test >> "$ENV_FILE"
cp "$ENV_FILE" original
WEB_DOWNLOADED=1 EXTERNAL_IP_ARG=127.0.0.1
id() { return 0; }
install() { if [[ $1 == -d ]]; then mkdir -p "${@: -1}"; else command install "$@"; fi; }
chown() { :; }
ufw() { return 1; }
firewall() { :; }
ss() { :; }
curl() { return 0; }
systemctl() { echo "$1" >> calls; [[ $1 != restart || $SCENARIO != fail ]]; }
if [[ $SCENARIO == corrupt ]]; then echo broken > "$TMP_WEB"; fi
"#;
    std::fs::write(
        dir.path().join("test.sh"),
        format!("{setup}\n{sandbox}\n{steps}"),
    )
    .unwrap();
    let status = Command::new(bash)
        .current_dir(dir.path())
        .env("SCENARIO", scenario)
        .arg("test.sh")
        .status()
        .unwrap();
    let read = |file: &str| std::fs::read_to_string(dir.path().join(file)).unwrap();
    if scenario == "success" {
        assert!(status.success());
        for file in [
            "bin/svyaz-update",
            "svyaz-update.service",
            "svyaz-update.timer",
        ] {
            assert!(!read(file).is_empty());
        }
        assert!(read("unit").contains("custom path"));
        assert!(read("etc/server.env").contains("custom path"));
        assert!(read("etc/server.env").contains("TURN_SECRET=test"));
        assert_eq!(read("opt/web/index.html").trim(), "new");
    } else {
        assert!(!status.success());
        assert_eq!(read("opt/server").trim(), "old");
        assert_eq!(read("opt/web/index.html").trim(), "old");
        assert_eq!(read("unit").trim(), "old");
        assert_eq!(read("etc/server.env"), read("original"));
        if scenario == "corrupt" {
            assert!(!dir.path().join("calls").exists());
        } else {
            assert!(read("calls").lines().any(|call| call == "start"));
        }
    }
}

#[test]
fn wave3d_install_keeps_data_dir() {
    install("success");
}

#[test]
fn wave3d_install_rollback() {
    install("corrupt");
    install("fail");
}
