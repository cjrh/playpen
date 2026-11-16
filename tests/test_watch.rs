mod common;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn help_and_missing_command() {
    let output = Command::new(common::get_playpen_path())
        .args(["watch", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--report"));
    assert!(help.contains("--path-depth"));
    assert!(help.contains("DNS correlations"));
    let output = Command::new(common::get_playpen_path())
        .arg("watch")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a command"));
}

#[test]
fn invalid_path_depth_is_rejected() {
    for depth in ["-1", "abc"] {
        let output = Command::new(common::get_playpen_path())
            .arg("watch")
            .arg(format!("--path-depth={depth}"))
            .args(["--", "true"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("--path-depth"));
    }
}

#[test]
fn refuses_existing_report_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.json");
    std::fs::write(&report, "keep me").unwrap();
    let output = Command::new(common::get_playpen_path())
        .args(["watch", "--report"])
        .arg(&report)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(report).unwrap(), "keep me");
}

#[test]
#[ignore = "requires strace, Python, and a systemd user manager with mount namespaces"]
fn synthetic_filesystem_and_resources() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.json");
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/watch_probe.py");
    let output = Command::new(common::get_playpen_path())
        .args(["watch", "--report"])
        .arg(&report)
        .args(["--", "python3", fixture])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("PROBE_DONE"));
    for path in stdout.lines().filter_map(|l| l.strip_prefix("PROBE_PATH=")) {
        let modes = data["filesystem"][path].as_array().unwrap();
        assert!(modes.iter().any(|m| m == "open-write"));
        assert!(modes.iter().any(|m| m == "open-read"));
        assert!(modes.iter().any(|m| m == "mutate"));
    }
    assert!(data["filesystem"]
        .as_object()
        .unwrap()
        .iter()
        .any(|(p, m)| p.ends_with("/child.txt")
            && m.as_array().unwrap().iter().any(|m| m == "open-write")));
    assert!(data["filesystem"]
        .as_object()
        .unwrap()
        .iter()
        .any(|(p, m)| p.ends_with("/missing.txt")
            && m.as_array().unwrap().iter().any(|m| m == "missing")));
    assert!(!data["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().contains("child-process events")));
    assert!(data["peak_memory_bytes"].as_u64().unwrap() > 32 * 1024 * 1024);
    assert!(data["cpu_time_seconds"].as_f64().unwrap() > 1.0);
    assert!(data["peak_cpu_percent"].as_f64().unwrap() > 1.0);
    assert!(data["network"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e.as_str().unwrap().contains("127.0.0.1:9 [sendto sent]")));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&report).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
#[ignore = "requires strace, Python, and a systemd user manager with mount namespaces"]
fn restricted_access_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("blocked");
    let report = dir.path().join("report.json");
    std::fs::write(&blocked, "secret").unwrap();
    let script = "import sys\ntry:\n open(sys.argv[1]).read()\nexcept PermissionError:\n pass\nelse:\n raise RuntimeError('file was not hidden')";
    let output = Command::new(common::get_playpen_path())
        .args(["watch", "--report"])
        .arg(&report)
        .arg("--inaccessible")
        .arg(&blocked)
        .args(["--", "python3", "-c", script])
        .arg(&blocked)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert!(data["filesystem"][blocked.to_str().unwrap()]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "denied"));
}

#[test]
#[ignore = "requires strace and a systemd user manager"]
fn exit_status_and_interrupt_report() {
    let output = Command::new(common::get_playpen_path())
        .args(["watch", "--", "sh", "-c", "exit 7"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Playpen watch report (exit 7)"));
    interrupt_report(false);
    interrupt_report(true);
}

fn interrupt_report(process_group: bool) {
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("interrupted.json");
    let mut child = Command::new(common::get_playpen_path())
        .args(["watch", "--report"])
        .arg(&report)
        .args(["--", "sleep", "60"])
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    unsafe {
        let pid = child.id() as i32;
        nix::libc::kill(if process_group { -pid } else { pid }, nix::libc::SIGINT);
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("watch did not finish after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(data["exit_code"].as_i64().unwrap(), 130);
    assert!(data["cpu_time_seconds"].as_f64().is_some());
}
