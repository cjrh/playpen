mod common;
use assert_cmd::prelude::*;
use predicates::prelude::*;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn playpen() -> Command {
    Command::new(common::get_playpen_path())
}

#[test]
fn broker_is_opt_in_and_dry_run_needs_no_socket() {
    playpen()
        .args(["--dry-run", "--", "true"])
        .assert()
        .success()
        .stdout(predicate::str::contains("PLAYPEN_SOCKET=").not());
    playpen()
        .args([
            "--dry-run",
            "--sockallow",
            "gh,ls",
            "--sockallow",
            "curl",
            "--sockdeny",
            "gh auth *",
            "--sockdeny",
            "ls -lah",
            "--",
            "true",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "PLAYPEN_SOCKET=/tmp/playpen-remote-XXXXXX/socket",
        ))
        .stdout(predicate::str::contains("gh auth").not());
    playpen()
        .env_remove("PLAYPEN_SOCKET")
        .args(["remote", "true"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--sockallow"));
}

#[test]
fn invalid_policy_is_rejected_before_launch() {
    for flags in [
        vec!["--sockdeny", "gh"],
        vec!["--sockallow", "gh,,ls"],
        vec!["--sockallow", "/usr/bin/ls"],
        vec!["--sockallow", "gh", "--sockdeny", "gh * list"],
        vec!["--sockallow", "gh", "--sockdeny", "gh 'unterminated"],
        vec!["--sockallow", "gh", "--sockdeny", ""],
        vec![
            "--sockallow",
            "gh",
            "--inherit-fd",
            "5",
            "--unit",
            "test.service",
        ],
    ] {
        playpen()
            .args(flags)
            .args(["--dry-run", "--", "true"])
            .assert()
            .failure();
    }
}

// Exercise the real broker and client without requiring systemd in CI.
fn script(dir: &std::path::Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn mock_service() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    script(
        temp.path(),
        "systemd-run",
        r#"
while [ "${1#-}" != "$1" ]; do shift; done
exec "$@""#,
    );
    temp
}

#[test]
fn service_exit_cancels_running_host_command() {
    let temp = mock_service();
    script(
        temp.path(),
        "slow-probe",
        r#"echo $$ > pid
exec sleep 10"#,
    );
    playpen()
        .current_dir(temp.path())
        .env("PATH", format!("{}:/usr/bin:/bin", temp.path().display()))
        .args([
            "--sockallow",
            "slow-probe",
            "--",
            "/bin/sh",
            "-ec",
            r#"
playpen remote slow-probe >/dev/null 2>&1 &
for i in $(seq 100); do
    if test -s pid; then exit 0; fi
    sleep 0.02
done
exit 1"#,
        ])
        .assert()
        .success();
    let pid = std::fs::read_to_string(temp.path().join("pid")).unwrap();
    assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
}

#[test]
fn remote_matches_argv_and_preserves_output_status_and_lifetime() {
    let temp = mock_service();
    script(
        temp.path(),
        "probe",
        r#"
printf '<%s>\n' "$@"
printf 'diagnostic\n' >&2
exit 43"#,
    );
    let output = playpen()
        .env("PATH", format!("{}:/usr/bin:/bin", temp.path().display()))
        .args([
            "--sockallow",
            "probe,printf",
            "--sockallow",
            "missing-tool",
            "--sockallow",
            "false",
            "--sockdeny",
            "probe auth *",
            "--sockdeny",
            "probe 'one word'",
            "--sockdeny",
            "false",
            "--",
            "/bin/sh",
            "-ec",
            r#"
echo "$PLAYPEN_SOCKET"
test -S "$PLAYPEN_SOCKET"
denied() {
    code=0
    playpen remote "$@" || code=$?
    test "$code" = 126
}
denied probe auth
denied probe auth status
denied probe 'one word'
denied /usr/bin/printf ok
denied true
denied false ignored
code=0
playpen remote missing-tool || code=$?
test "$code" = 127
playpen remote printf 'ok\n'
playpen remote probe 'one word' --help '' '$(echo literal)' '--' 'auth status'
"#,
        ])
        .output()
        .unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(43), "{err}");
    assert_eq!(err.matches("command denied").count(), 6);
    assert!(err.ends_with("diagnostic\n"));
    let out = String::from_utf8(output.stdout).unwrap();
    let (socket, data) = out.split_once('\n').unwrap();
    assert_eq!(
        data,
        "ok\n<one word>\n<--help>\n<>\n<$(echo literal)>\n<-->\n<auth status>\n"
    );
    assert!(!std::path::Path::new(socket).parent().unwrap().exists());
}

#[test]
#[ignore = "requires systemd user services and mount namespaces"]
fn remote_inside_coding_agent() {
    playpen()
        .args([
            "--quiet",
            "--profile",
            "coding-agent",
            "--sockallow",
            "printf",
            "--",
            "playpen",
            "remote",
            "printf",
            "%s",
            "hello world",
        ])
        .assert()
        .success()
        .stdout("hello world");
}
