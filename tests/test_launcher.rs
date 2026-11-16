mod common;
use assert_cmd::prelude::*;
use predicates::prelude::*;
use std::process::Command;

#[test]
fn named_service_and_runtime_are_rendered() {
    Command::new(common::get_playpen_path())
        .args([
            "--unit",
            "vampire-test.service",
            "--runtime-max",
            "30s",
            "--dry-run",
            "--",
            "/bin/true",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--unit=vampire-test.service"))
        .stdout(predicate::str::contains("--collect"))
        .stdout(predicate::str::contains("-pRuntimeMaxSec=30s"));
}

#[test]
fn invalid_units_and_unnamed_descriptor_transfer_are_rejected() {
    for unit in [
        "bad",
        "../other.service",
        "-other.service",
        "bad@instance.service",
    ] {
        Command::new(common::get_playpen_path())
            .args(["--unit", unit, "--dry-run", "--", "/bin/true"])
            .assert()
            .failure();
    }
    Command::new(common::get_playpen_path())
        .args(["--inherit-fd", "9", "--dry-run", "--", "/bin/true"])
        .assert()
        .failure();
}

#[test]
fn selected_environment_requires_valid_names_and_an_agent_profile() {
    for name in [
        "MISSING_PLAYPEN_TEST_ENV",
        "BAD=NAME",
        "SSH_AUTH_SOCK",
        "DBUS_SESSION_BUS_ADDRESS",
    ] {
        let mut command = Command::new(common::get_playpen_path());
        command.env_remove("MISSING_PLAYPEN_TEST_ENV");
        command
            .env("SSH_AUTH_SOCK", "/tmp/ssh-agent")
            .env("DBUS_SESSION_BUS_ADDRESS", "test");
        command
            .args(["--pass-env", name, "--dry-run", "--", "/bin/true"])
            .assert()
            .failure();
    }
}

#[test]
fn descriptor_receiver_fails_closed_without_a_sender() {
    Command::new(common::get_playpen_path())
        .args([
            "--receive-fds",
            "/nonexistent-playpen-fd-socket",
            "--",
            "/bin/echo",
            "MUST_NOT_EXECUTE",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty());
}

#[test]
fn descriptors_keep_locks_after_the_launcher_is_killed() {
    use std::fs::{File, OpenOptions};
    use std::io::{BufRead, BufReader};
    use std::os::fd::AsRawFd;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::process::Stdio;
    let temp = tempfile::tempdir().unwrap();
    // A local systemd-run stand-in exercises the actual sender/receiver/exec
    // protocol on CI without requiring a user service manager or namespaces.
    let launcher = temp.path().join("systemd-run");
    std::fs::write(&launcher, "#!/usr/bin/python3\nimport os,sys\nos.closerange(3, 65536)\nargs=sys.argv[1:]\nwhile args and args[0].startswith(\"-\"): args.pop(0)\nos.execv(args[0],args)\n").unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
    let lock_path = temp.path().join("lock");
    let lock = File::create(&lock_path).unwrap();
    lock.try_lock().unwrap();
    let fd = lock.as_raw_fd();
    let mut command = Command::new(common::get_playpen_path());
    command.env("PATH", temp.path()).stdout(Stdio::piped());
    command.args([
        "--unit",
        "playpen-fd-test.service",
        "--inherit-fd",
        &fd.to_string(),
        "--",
        "/bin/sh",
        "-c",
        "echo $$; exec /bin/sleep 2",
    ]);
    // Only the child changes its descriptor flags; other parallel tests cannot
    // accidentally inherit this lock through a process-global flag change.
    unsafe {
        command.pre_exec(move || {
            nix::fcntl::fcntl(
                fd,
                nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::empty()),
            )?;
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(
        line.trim().parse::<u32>().is_ok(),
        "receiver never started its command"
    );
    drop(lock);
    child.kill().unwrap();
    child.wait().unwrap();
    let competitor = OpenOptions::new().write(true).open(&lock_path).unwrap();
    assert!(
        competitor.try_lock().is_err(),
        "service lost the inherited lock when the launcher died"
    );
    std::thread::sleep(std::time::Duration::from_secs(3));
    competitor.try_lock().unwrap();
}
