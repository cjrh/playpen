//! Observation, not a security boundary. Raw traces are private and temporary.
use anyhow::{bail, Context, Result};
use clap::Parser;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicI32, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "playpen watch",
    trailing_var_arg = true,
    about = "Observe filesystem/network access and cgroup resources; print a report on exit",
    after_help = "Requires strace and a systemd user manager. Without a profile, namespace protections default off.\nObservations are not a complete permission specification. Raw traces may contain sensitive data.\nCPU and memory include the tracer; hostnames are best-effort DNS correlations."
)]
pub(crate) struct Watch {
    /// Save the exact-path report as private JSON (refuses to overwrite).
    #[arg(long, value_name = "PATH")]
    pub report: Option<PathBuf>,
    /// Group terminal filesystem paths by depth from /, merging access labels; JSON stays exact.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(usize))]
    pub path_depth: Option<usize>,
    #[command(flatten)]
    pub run: super::Run,
}

#[derive(Default, Serialize)]
struct Report {
    filesystem: BTreeMap<String, BTreeSet<String>>,
    network: BTreeSet<String>,
    dns: BTreeMap<String, BTreeSet<String>>,
    peak_memory_bytes: Option<u64>,
    cpu_time_seconds: Option<f64>,
    peak_cpu_percent: Option<f64>,
    elapsed_seconds: f64,
    exit_code: i32,
    warnings: Vec<String>,
    #[serde(skip)]
    cwd: BTreeMap<String, PathBuf>,
    #[serde(skip)]
    pending: BTreeMap<String, String>,
    #[serde(skip)]
    root_pid: Option<String>,
    #[serde(skip)]
    deferred: BTreeMap<String, Vec<String>>,
}

fn properties(unit: &str) -> BTreeMap<String, String> {
    Command::new("systemctl")
        .args([
            "--user",
            "show",
            unit,
            "-p",
            "MemoryPeak",
            "-p",
            "CPUUsageNSec",
            "-p",
            "ControlGroup",
            "-p",
            "ExecMainCode",
            "-p",
            "ExecMainStatus",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Runs as ExecStopPost while the service cgroup still exists, even on failure.
pub(crate) fn finalize(destination: &Path) -> Result<()> {
    let membership = fs::read_to_string("/proc/self/cgroup")?;
    let group = membership
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .context("cgroup v2 required")?;
    let path = Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/'));
    let stats = cgroup_stats(&path);
    fs::write(destination, serde_json::to_vec(&stats)?)?;
    Ok(())
}

fn cgroup_stats(path: &Path) -> BTreeMap<String, u64> {
    let mut stats = BTreeMap::new();
    if let Ok(value) = fs::read_to_string(path.join("memory.peak")) {
        if let Ok(n) = value.trim().parse::<u64>() {
            stats.insert("MemoryPeak".into(), n);
        }
    }
    if let Ok(value) = fs::read_to_string(path.join("cpu.stat")) {
        if let Some(n) = value
            .lines()
            .find_map(|l| l.strip_prefix("usage_usec "))
            .and_then(|n| n.parse::<u64>().ok())
        {
            stats.insert("CPUUsageNSec".into(), n.saturating_mul(1000));
        }
    }
    stats
}

fn exec_quote(path: &Path) -> String {
    format!(
        "\"{}\"",
        path.to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

struct UnitGuard(String);
impl Drop for UnitGuard {
    fn drop(&mut self) {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", &self.0])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("systemctl")
            .args(["--user", "reset-failed", &self.0])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub(crate) fn run(
    mut parts: Vec<String>,
    mut command_index: usize,
    output: Option<&Path>,
    path_depth: Option<usize>,
) -> Result<i32> {
    // Reserve the report before starting the workload. Never overwrite credentials or follow symlinks.
    let mut destination = output
        .map(|p| {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(p)
                .with_context(|| format!("create report {}", p.display()))
        })
        .transpose()?;
    let strace = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join("strace"))
        .find(|p| p.is_file())
        .context("watch requires strace on PATH")?;
    let strace = fs::canonicalize(strace)?;
    if !Command::new(&strace)
        .arg("--version")
        .output()?
        .status
        .success()
    {
        bail!("cannot execute strace");
    }
    let temporary = tempfile::Builder::new()
        .prefix("playpen-watch-")
        .tempdir()?;
    let trace = temporary.path().join("trace");
    let unit = format!(
        "playpen-watch-{}-{}.service",
        std::process::id(),
        temporary.path().file_name().unwrap().to_string_lossy()
    );
    // Do not use --collect: retain the unit until final accounting has been read.
    let accounting = temporary.path().join("accounting.json");
    let executable = std::env::current_exe()?;
    let options = vec![
        format!("--unit={unit}"),
        format!(
            "-pExecStopPost=:{} --watch-finalize {}",
            exec_quote(&executable),
            exec_quote(&accounting)
        ),
        format!(
            "-pBindReadOnlyPaths={}",
            super::unit_path(&executable.to_string_lossy())
        ),
        format!(
            "-pBindReadOnlyPaths={}",
            super::unit_path(&strace.to_string_lossy())
        ),
        "-pTimeoutStopSec=5s".into(),
        "--quiet".into(),
        "-pMemoryAccounting=yes".into(),
        format!(
            "-pBindPaths={}",
            super::unit_path(&temporary.path().to_string_lossy())
        ),
    ];
    let n = options.len();
    parts.splice(command_index..command_index, options);
    command_index += n;
    parts.splice(
        command_index..command_index,
        [
            strace.to_string_lossy().into_owned(),
            "-f".into(),
            "-qq".into(),
            "-yy".into(),
            "-s".into(),
            "4096".into(),
            "-e".into(),
            "trace=%file,connect,sendto,sendmsg,sendmmsg,recvfrom,recvmsg,clone,clone3,fork,vfork,fchdir".into(),
            "-o".into(),
            trace.to_string_lossy().into_owned(),
            "--".into(),
        ],
    );
    let signal = Arc::new(AtomicI32::new(0));
    let mut registrations = Vec::new();
    for sig in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        let flag = signal.clone();
        // Only an atomic store in the signal handler.
        registrations.push(unsafe {
            signal_hook::low_level::register(sig, move || {
                flag.store(sig, Ordering::Relaxed);
            })?
        });
    }
    let _guard = UnitGuard(unit.clone());
    let start = Instant::now();
    let mut child = Command::new(&parts[0])
        .args(&parts[1..])
        .spawn()
        .context("start watched service")?;
    let mut report = Report::default();
    let mut last_sample: Option<(Instant, u64)> = None;
    let mut next_sample = Instant::now();
    let mut stopping = None;
    let mut interrupted = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let sig = signal.swap(0, Ordering::Relaxed);
        if sig != 0 {
            interrupted = Some(sig);
            let _ = Command::new("systemctl")
                .args([
                    "--user",
                    "kill",
                    "--kill-whom=all",
                    &format!("--signal={sig}"),
                    &unit,
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            stopping.get_or_insert(Instant::now());
        }
        if stopping.is_some_and(|t: Instant| t.elapsed() > Duration::from_secs(5)) {
            let _ = Command::new("systemctl")
                .args(["--user", "kill", "--kill-whom=all", "--signal=KILL", &unit])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if Instant::now() >= next_sample {
            let mut props = properties(&unit);
            if let Some(group) = props.get("ControlGroup").filter(|s| !s.is_empty()) {
                let stats =
                    cgroup_stats(&Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/')));
                props.extend(stats.into_iter().map(|(k, v)| (k, v.to_string())));
            }
            let now = Instant::now();
            if let Some(cpu) = number(&props, "CPUUsageNSec") {
                if let Some((previous, value)) = last_sample {
                    let percent = cpu.saturating_sub(value) as f64
                        / now.duration_since(previous).as_nanos() as f64
                        * 100.;
                    report.peak_cpu_percent =
                        Some(report.peak_cpu_percent.unwrap_or(0.).max(percent));
                }
                last_sample = Some((now, cpu));
            }
            if let Some(memory) = number(&props, "MemoryPeak") {
                report.peak_memory_bytes = Some(report.peak_memory_bytes.unwrap_or(0).max(memory));
            }
            next_sample = now + Duration::from_secs(1);
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    use std::os::unix::process::ExitStatusExt;
    let pending_signal = signal.swap(0, Ordering::Relaxed);
    if pending_signal != 0 {
        interrupted = Some(pending_signal);
    }
    // A terminal/process-group signal can kill systemd-run before the service.
    // Stop the service and wait for ExecStopPost before reading final counters.
    if status.signal().is_some() || pending_signal != 0 {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", &unit])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    for id in registrations {
        signal_hook::low_level::unregister(id);
    }
    let mut props = properties(&unit);
    if let Ok(data) = fs::read(&accounting) {
        if let Ok(stats) = serde_json::from_slice::<BTreeMap<String, u64>>(&data) {
            props.extend(stats.into_iter().map(|(k, v)| (k, v.to_string())));
        }
    }
    if let Some(memory) = number(&props, "MemoryPeak") {
        report.peak_memory_bytes = Some(report.peak_memory_bytes.unwrap_or(0).max(memory));
    }
    report.cpu_time_seconds = number(&props, "CPUUsageNSec")
        .or(last_sample.map(|(_, n)| n))
        .map(|n| n as f64 / 1e9);
    report.elapsed_seconds = start.elapsed().as_secs_f64();
    report.exit_code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
    // systemd treats several termination signals as a clean service exit.
    if matches!(number(&props, "ExecMainCode"), Some(2 | 3)) {
        if let Some(sig) = number(&props, "ExecMainStatus") {
            report.exit_code = 128 + sig as i32;
        }
    } else if report.exit_code == 0 {
        if let Some(sig) = interrupted {
            report.exit_code = 128 + sig;
        }
    }
    report.warnings.push("Observed activity is not a complete permission specification. Opens indicate requested access, not proof of content reads/writes. Paths are lexical; symlinks may alias them.".into());
    report.warnings.push("Resources include strace. Peak CPU uses ~1-second samples; short runs may have no sample. Tracing changes timing.".into());
    report.warnings.push("Hostnames are best-effort DNS correlations, not verified request destinations. Cached/encrypted DNS may leave IP-only endpoints. Connections may be failed attempts.".into());
    if report.peak_memory_bytes.is_none() || report.cpu_time_seconds.is_none() {
        report
            .warnings
            .push("Some systemd resource accounting was unavailable.".into());
    }
    let initial = std::env::current_dir()?;
    match fs::File::open(&trace) {
        Ok(file) => {
            for line in BufReader::new(file).lines() {
                report.line(&line?, &initial);
            }
        }
        Err(_) => report
            .warnings
            .push("No trace produced; tracing or service startup failed.".into()),
    }
    if report.filesystem.is_empty() {
        report.warn_once(
            "No filesystem events captured; check tracing permissions and service startup errors.",
        );
    }
    if !report.deferred.is_empty() {
        report.warn_once("Some child-process events could not be attributed to an observed parent and were omitted.");
    }
    if !report.pending.is_empty() {
        report
            .warnings
            .push("Trace ended with unfinished syscalls; some activity may be missing.".into());
    }
    report.print(path_depth);
    if let Some(file) = destination.as_mut() {
        serde_json::to_writer_pretty(file, &report)?;
    }
    Ok(report.exit_code)
}

fn number(props: &BTreeMap<String, String>, key: &str) -> Option<u64> {
    props.get(key)?.parse().ok().filter(|n| *n != u64::MAX)
}

// Decode strace's C strings without interpreting filenames as shell syntax.
fn quoted(s: &str) -> Option<(Vec<u8>, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                i += 1;
                match *b.get(i)? {
                    b'0'..=b'7' => {
                        let mut v = 0u16;
                        let mut count = 0;
                        while count < 3 && b.get(i).is_some_and(|c| (b'0'..=b'7').contains(c)) {
                            v = v * 8 + (b[i] - b'0') as u16;
                            i += 1;
                            count += 1;
                        }
                        out.push(v as u8);
                        continue;
                    }
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'v' => out.push(11),
                    b'x' => {
                        out.push(
                            u8::from_str_radix(std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?, 16)
                                .ok()?,
                        );
                        i += 2;
                    }
                    c => out.push(c),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    None
}

fn arguments(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'"' {
            if let Some((_, n)) = quoted(&s[i..]) {
                i += n;
                continue;
            }
        }
        match b[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if i > 0 && b[i - 1] == b'-' => (),
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => (),
        }
        i += 1;
    }
    parts.push(s[start..].trim());
    parts
}

fn socket_endpoint(s: &str) -> Option<String> {
    if s.contains("AF_UNSPEC") {
        return None;
    }
    if s.contains("AF_UNIX") {
        let (_, path) = s.split_once("sun_path=")?;
        let abstract_socket = path.starts_with('@');
        let (bytes, _) = quoted(path.trim_start_matches('@'))?;
        return Some(format!(
            "unix:{}{}",
            if abstract_socket { "@" } else { "" },
            String::from_utf8_lossy(&bytes).escape_debug()
        ));
    }
    let port = s.split_once("port=htons(")?.1.split_once(')')?.0;
    let ip = if s.contains("AF_INET6") {
        s.split_once("inet_pton(AF_INET6, ")?.1
    } else {
        s.split_once("inet_addr(")?.1
    };
    let (bytes, _) = quoted(ip)?;
    let ip = String::from_utf8(bytes).ok()?;
    Some(if s.contains("AF_INET6") {
        format!("[{ip}]:{port}")
    } else {
        format!("{ip}:{port}")
    })
}

fn annotation(s: &str) -> Option<&str> {
    s.split_once('<')?
        .1
        .split_once('>')
        .map(|(p, _)| p)
        .filter(|p| p.starts_with('/'))
}
fn normalize(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => (),
            p => out.push(p.as_os_str()),
        }
    }
    out
}

impl Report {
    fn line(&mut self, line: &str, initial: &Path) {
        let Some((pid, mut body)) = line.trim().split_once(char::is_whitespace) else {
            return;
        };
        if !pid.bytes().all(|c| c.is_ascii_digit()) {
            return;
        }
        body = body.trim_start();
        let root = self.root_pid.get_or_insert_with(|| pid.to_owned());
        if root != pid && !self.cwd.contains_key(pid) {
            self.deferred
                .entry(pid.into())
                .or_default()
                .push(line.into());
            return;
        }
        if let Some(prefix) = body.strip_suffix(" <unfinished ...>") {
            self.pending.insert(pid.into(), prefix.into());
            return;
        }
        let joined;
        if body.starts_with("<... ") {
            let Some(prefix) = self.pending.remove(pid) else {
                return;
            };
            let Some((_, suffix)) = body.split_once("resumed>") else {
                return;
            };
            joined = format!("{prefix}{suffix}");
            body = &joined;
        }
        let Some((call, rest)) = body.split_once('(') else {
            return;
        };
        let Some((args, result)) = rest.rsplit_once(" = ") else {
            return;
        };
        let Some(args) = args.trim_end().strip_suffix(')') else {
            return;
        };
        let args = arguments(args);
        let cwd = self
            .cwd
            .get(pid)
            .cloned()
            .unwrap_or_else(|| initial.to_owned());
        let success = !result.starts_with('-') && !result.starts_with('?');
        if matches!(call, "clone" | "clone3" | "fork" | "vfork") && success {
            if let Some(child) = result.split_whitespace().next() {
                self.cwd.insert(child.into(), cwd.clone());
                if let Some(lines) = self.deferred.remove(child) {
                    for line in lines {
                        self.line(&line, initial);
                    }
                }
            }
        }
        if call.starts_with("clone") && body.contains("CLONE_FS") {
            self.warn_once("Shared working-directory changes between threads may make relative-path attribution incomplete.");
        }
        if call == "connect" {
            if let Some(endpoint) = args.get(1) {
                if let Some(endpoint) = socket_endpoint(endpoint) {
                    self.network.insert(format!(
                        "{} [{}]",
                        endpoint,
                        if success || result.contains("EINPROGRESS") {
                            "connected/pending"
                        } else {
                            "failed"
                        }
                    ));
                }
            }
            return;
        }
        if matches!(call, "sendto" | "sendmsg" | "sendmmsg") {
            let addresses: Vec<&str> = if call == "sendto" {
                args.get(4).copied().into_iter().collect()
            } else {
                body.split("msg_name=").skip(1).collect()
            };
            for address in addresses {
                if let Some(endpoint) = socket_endpoint(address) {
                    self.network.insert(format!(
                        "{endpoint} [{} {}]",
                        call,
                        if success { "sent" } else { "failed" }
                    ));
                }
            }
            return;
        }
        if call == "recvfrom" && success {
            if let Some(data) = args.get(1).and_then(|s| quoted(s)).map(|p| p.0) {
                self.dns_response(&data);
                self.resolved_response(&data);
            }
            return;
        }
        if call == "recvmsg" && success {
            if let Some((_, data)) = body.split_once("iov_base=") {
                if let Some((bytes, _)) = quoted(data) {
                    self.resolved_response(&bytes);
                }
            }
            return;
        }
        if call == "fchdir" && success {
            if let Some(path) = args.first().and_then(|s| annotation(s)) {
                self.cwd.insert(pid.into(), PathBuf::from(path));
                self.filesystem
                    .entry(path.into())
                    .or_default()
                    .insert("metadata".into());
            }
            return;
        }
        let indices: Vec<(usize, Option<usize>)> = match call {
            "openat" | "openat2" | "newfstatat" | "statx" | "faccessat" | "faccessat2"
            | "mkdirat" | "unlinkat" | "readlinkat" | "fchmodat" | "fchownat" | "utimensat"
            | "mknodat" | "execveat" => vec![(1, Some(0))],
            "renameat" | "renameat2" | "linkat" => vec![(1, Some(0)), (3, Some(2))],
            "rename" | "link" => vec![(0, None), (1, None)],
            "symlink" => vec![(1, None)],
            "symlinkat" => vec![(2, Some(1))],
            "open" | "creat" | "execve" | "access" | "stat" | "lstat" | "statfs" | "readlink"
            | "chdir" | "mkdir" | "rmdir" | "unlink" | "chmod" | "chown" | "lchown"
            | "truncate" | "utime" | "utimes" | "mknod" => vec![(0, None)],
            _ => return,
        };
        let mode = if !success {
            if result.contains("ENOENT") {
                "missing"
            } else if result.contains("EACCES") || result.contains("EPERM") {
                "denied"
            } else {
                "failed"
            }
        } else if call.starts_with("execve") {
            "execute"
        } else if matches!(call, "open" | "openat" | "openat2" | "creat") {
            if args.iter().any(|a| a.contains("O_RDWR")) {
                "open-read/write"
            } else if call == "creat" || args.iter().any(|a| a.contains("O_WRONLY")) {
                "open-write"
            } else if args.iter().any(|a| a.contains("O_PATH")) {
                "metadata"
            } else {
                "open-read"
            }
        } else if matches!(
            call,
            "stat"
                | "lstat"
                | "statfs"
                | "statx"
                | "newfstatat"
                | "access"
                | "faccessat"
                | "faccessat2"
                | "readlink"
                | "readlinkat"
                | "chdir"
        ) {
            "metadata"
        } else {
            "mutate"
        };
        for (index, dirfd) in indices {
            let Some(arg) = args.get(index) else {
                continue;
            };
            let Some((bytes, consumed)) = quoted(arg) else {
                continue;
            };
            if arg[consumed..].starts_with("...") {
                self.warn_once("Some paths were truncated by strace.");
                continue;
            }
            use std::os::unix::ffi::OsStringExt;
            let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
            let base = dirfd.and_then(|i| args.get(i)).copied();
            let base_path = base.and_then(annotation).map(PathBuf::from);
            let resolved = if path.is_absolute() {
                path
            } else if let Some(base) = base_path {
                base.join(path)
            } else if base.is_none() || base.is_some_and(|s| s.starts_with("AT_FDCWD")) {
                cwd.join(path)
            } else {
                self.warn_once(
                    "Some relative paths could not be resolved from directory descriptors.",
                );
                continue;
            };
            let mut resolved = normalize(resolved);
            if success && matches!(call, "open" | "openat" | "openat2" | "creat") {
                if let Some(p) = annotation(result) {
                    resolved = PathBuf::from(p);
                }
            }
            if success && call == "chdir" {
                self.cwd.insert(pid.into(), resolved.clone());
            }
            if resolved.to_str().is_none() {
                self.warn_once("Non-UTF-8 paths are displayed with replacement characters.");
            }
            let modes = self
                .filesystem
                .entry(resolved.to_string_lossy().into_owned())
                .or_default();
            modes.insert(mode.into());
            if success
                && matches!(call, "open" | "openat" | "openat2" | "creat")
                && (call == "creat"
                    || args
                        .iter()
                        .any(|a| a.contains("O_CREAT") || a.contains("O_TRUNC")))
            {
                modes.insert("mutate".into());
            }
        }
    }
    fn warn_once(&mut self, s: &str) {
        if !self.warnings.iter().any(|w| w == s) {
            self.warnings.push(s.into());
        }
    }
    fn resolved_response(&mut self, data: &[u8]) {
        let data = data.strip_suffix(&[0]).unwrap_or(data);
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else {
            return;
        };
        let params = &value["parameters"];
        let Some(name) = params["name"].as_str() else {
            return;
        };
        if !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        {
            return;
        }
        let Some(addresses) = params["addresses"].as_array() else {
            return;
        };
        for address in addresses {
            let Some(bytes) = address["address"].as_array().and_then(|a| {
                a.iter()
                    .map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect::<Option<Vec<_>>>()
            }) else {
                continue;
            };
            let ip = match bytes.len() {
                4 => Ipv4Addr::from(<[u8; 4]>::try_from(bytes.as_slice()).unwrap()).to_string(),
                16 => Ipv6Addr::from(<[u8; 16]>::try_from(bytes.as_slice()).unwrap()).to_string(),
                _ => continue,
            };
            self.dns.entry(ip).or_default().insert(name.to_owned());
        }
    }
    fn dns_response(&mut self, data: &[u8]) {
        // Parse only well-formed DNS responses with one question. Never retain payloads.
        if data.len() < 12 || data[2] & 0x80 == 0 || data[4..6] != [0, 1] {
            return;
        }
        let mut offset = 12;
        let Some(name) = dns_name(data, &mut offset) else {
            return;
        };
        offset += 4;
        let answers = u16::from_be_bytes([data[6], data[7]]) as usize;
        for _ in 0..answers.min(256) {
            if dns_name(data, &mut offset).is_none() || offset + 10 > data.len() {
                return;
            }
            let kind = u16::from_be_bytes([data[offset], data[offset + 1]]);
            let len = u16::from_be_bytes([data[offset + 8], data[offset + 9]]) as usize;
            offset += 10;
            let Some(bytes) = data.get(offset..offset + len) else {
                return;
            };
            let ip = match (kind, len) {
                (1, 4) => Some(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string()),
                (28, 16) => Some(Ipv6Addr::from(<[u8; 16]>::try_from(bytes).unwrap()).to_string()),
                _ => None,
            };
            if let Some(ip) = ip {
                self.dns.entry(ip).or_default().insert(name.clone());
            }
            offset += len;
        }
    }
    fn filesystem_summary(&self, depth: usize) -> BTreeMap<String, BTreeSet<String>> {
        let mut summary: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (path, modes) in &self.filesystem {
            // Root is depth zero; count only normal path components.
            let mut grouped = PathBuf::from("/");
            for component in Path::new(path)
                .components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .take(depth)
            {
                grouped.push(component.as_os_str());
            }
            let labels = summary
                .entry(grouped.to_string_lossy().into_owned())
                .or_default();
            for mode in modes {
                match mode.as_str() {
                    "open-read" => {
                        labels.insert("read".into());
                    }
                    "open-write" | "mutate" => {
                        labels.insert("write".into());
                    }
                    "open-read/write" => {
                        labels.insert("read".into());
                        labels.insert("write".into());
                    }
                    _ => {
                        labels.insert(mode.clone());
                    }
                }
            }
        }
        summary
    }

    fn print(&self, path_depth: Option<usize>) {
        eprintln!(
            "\nPlaypen watch report (exit {})\n\nFilesystem",
            self.exit_code
        );
        let summary = path_depth.map(|depth| self.filesystem_summary(depth));
        if let Some(depth) = path_depth {
            eprintln!(
                "  (grouped at depth {depth}; access labels merged, not recursive permissions)"
            );
        }
        for (path, modes) in summary.as_ref().unwrap_or(&self.filesystem) {
            eprintln!(
                "  {:<24} {:?}",
                modes.iter().cloned().collect::<Vec<_>>().join(","),
                path
            );
        }
        eprintln!("\nNetwork (socket addresses; includes attempts)");
        for endpoint in &self.network {
            let hostnames: BTreeSet<_> = self
                .dns
                .iter()
                .filter(|(ip, _)| {
                    endpoint.starts_with(&format!("{ip}:"))
                        || endpoint.starts_with(&format!("[{ip}]:"))
                })
                .flat_map(|(_, names)| names.iter())
                .collect();
            if hostnames.is_empty() {
                eprintln!("  {endpoint}");
            } else {
                eprintln!(
                    "  {endpoint} (DNS-correlated: {})",
                    hostnames
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        for (ip, names) in &self.dns {
            eprintln!(
                "  DNS correlation: {ip} -> {}",
                names.iter().cloned().collect::<Vec<_>>().join(", ")
            );
        }
        eprintln!("\nResources (includes tracer)");
        eprintln!(
            "  Peak memory: {}",
            self.peak_memory_bytes
                .map(|n| format!("{:.1} MiB", n as f64 / 1048576.))
                .unwrap_or_else(|| "unavailable".into())
        );
        eprintln!(
            "  CPU time: {}",
            self.cpu_time_seconds
                .map(|n| format!("{n:.3} s"))
                .unwrap_or_else(|| "unavailable".into())
        );
        eprintln!(
            "  Peak CPU (~1s samples): {}",
            self.peak_cpu_percent
                .map(|n| format!("{n:.1}%"))
                .unwrap_or_else(|| "unavailable (run too short or no accounting)".into())
        );
        eprintln!("  Elapsed: {:.2} s", self.elapsed_seconds);
        for warning in &self.warnings {
            eprintln!("  Note: {warning}");
        }
    }
}

fn dns_name(data: &[u8], offset: &mut usize) -> Option<String> {
    let mut pos = *offset;
    let mut jumped = false;
    let mut labels = Vec::new();
    for _ in 0..128 {
        let len = *data.get(pos)? as usize;
        pos += 1;
        if len & 0xc0 == 0xc0 {
            let next = *data.get(pos)? as usize;
            if !jumped {
                *offset = pos + 1;
                jumped = true;
            }
            pos = ((len & 0x3f) << 8) | next;
            continue;
        }
        if len > 63 {
            return None;
        }
        if len == 0 {
            if !jumped {
                *offset = pos;
            }
            return Some(labels.join("."));
        }
        let label = data.get(pos..pos + len)?;
        if !label
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
        {
            return None;
        }
        labels.push(std::str::from_utf8(label).ok()?.to_owned());
        pos += len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_children_and_failures() {
        let mut r = Report::default();
        let cwd = Path::new("/work");
        for line in [
            "10 openat(AT_FDCWD, \"a\", O_RDWR|O_CREAT, 0600) = 3</work/a>",
            "10 chdir(\"sub\") = 0",
            "10 clone(child_stack=NULL, flags=SIGCHLD) = 11",
            "11 newfstatat(AT_FDCWD, \"missing\", 0, 0) = -1 ENOENT (No such file)",
            "11 openat(4</cache>, \"item\", O_RDONLY) = -1 EACCES (Permission denied)",
            "11 renameat(4</cache>, \"old\", 5</out>, \"new\") = 0",
        ] {
            r.line(line, cwd);
        }
        assert!(r.filesystem["/work/a"].contains("open-read/write"));
        assert!(r.filesystem["/work/sub/missing"].contains("missing"));
        assert!(r.filesystem["/cache/item"].contains("denied"));
        assert!(r.filesystem["/out/new"].contains("mutate"));
    }
    #[test]
    fn path_summary_merges_access_without_changing_exact_report() {
        let mut r = Report::default();
        for (path, modes) in [
            ("/home/caleb/project/src/a.rs", vec!["open-read"]),
            ("/home/caleb/project/target/b", vec!["open-write", "mutate"]),
            ("/home/caleb/project/cache/c", vec!["open-read/write"]),
            (
                "/home/caleb/project/no",
                vec!["denied", "missing", "failed"],
            ),
            ("/home/caleb/project/meta", vec!["metadata", "execute"]),
            ("/etc", vec!["metadata"]),
        ] {
            r.filesystem
                .insert(path.into(), modes.into_iter().map(String::from).collect());
        }
        let exact = serde_json::to_value(&r).unwrap();
        let summary = r.filesystem_summary(3);
        assert_eq!(summary.len(), 2);
        assert_eq!(
            summary["/home/caleb/project"],
            ["read", "write", "denied", "missing", "failed", "metadata", "execute"]
                .into_iter()
                .map(String::from)
                .collect()
        );
        assert_eq!(summary["/etc"], BTreeSet::from(["metadata".into()]));
        assert_eq!(r.filesystem_summary(0).len(), 1);
        assert!(r.filesystem_summary(0).contains_key("/"));
        assert!(r
            .filesystem_summary(100)
            .contains_key("/home/caleb/project/src/a.rs"));
        assert_eq!(serde_json::to_value(&r).unwrap(), exact);
    }

    #[test]
    fn path_summary_does_not_infer_access_from_failure() {
        let mut r = Report::default();
        r.filesystem
            .insert("/private/file".into(), BTreeSet::from(["denied".into()]));
        assert_eq!(
            r.filesystem_summary(1)["/private"],
            BTreeSet::from(["denied".into()])
        );
    }

    #[test]
    fn unfinished_and_escaping() {
        let mut r = Report::default();
        let cwd = Path::new("/");
        r.line(
            "1 openat(AT_FDCWD, \"/tmp/a\\n\\\"b\", O_RDONLY <unfinished ...>",
            cwd,
        );
        r.line("1 <... openat resumed>) = 3</tmp/a>", cwd);
        assert!(r.filesystem.contains_key("/tmp/a"));
        assert!(r.pending.is_empty());
        assert_eq!(quoted("\"\\147oogle\\x2ecom\"").unwrap().0, b"google.com");
    }
    #[test]
    fn child_events_before_clone_return() {
        let mut r = Report::default();
        let cwd = Path::new("/work");
        for line in [
            "10 chdir(\"sub\") = 0",
            "10 clone(child_stack=NULL, flags=SIGCHLD <unfinished ...>",
            "11 openat(AT_FDCWD, \"child\", O_RDONLY) = -1 ENOENT (No such file)",
            "10 <... clone resumed>)           = 11",
        ] {
            r.line(line, cwd);
        }
        assert!(r.filesystem["/work/sub/child"].contains("missing"));
        assert!(r.deferred.is_empty());
    }
    #[test]
    fn socket_endpoints_and_resolved() {
        let mut r = Report::default();
        let cwd = Path::new("/");
        r.line("1 connect(3<UDP:[127.0.0.1:123->127.0.0.1:53]>, {sa_family=AF_INET, sin_port=htons(53), sin_addr=inet_addr(\"127.0.0.1\")}, 16) = 0", cwd);
        assert!(r.network.contains("127.0.0.1:53 [connected/pending]"));
        r.line("1 sendto(3<UDP:[123]>, \"payload\", 7, 0, {sa_family=AF_INET, sin_port=htons(9999), sin_addr=inet_addr(\"127.0.0.1\")}, 16) = 7", cwd);
        assert!(r.network.contains("127.0.0.1:9999 [sendto sent]"));
        r.resolved_response(b"{\"parameters\":{\"name\":\"google.com\",\"addresses\":[{\"family\":2,\"address\":[1,2,3,4]}]}}\0");
        assert!(r.dns["1.2.3.4"].contains("google.com"));
        assert!(socket_endpoint("{sa_family=AF_UNSPEC}").is_none());
    }
    #[test]
    fn dns_compression_and_bad_packets() {
        let mut r = Report::default();
        let mut packet = vec![0, 1, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        packet.extend_from_slice(
            b"\x06google\x03com\0\0\x01\0\x01\xc0\x0c\0\x01\0\x01\0\0\0\x3c\0\x04\x01\x02\x03\x04",
        );
        r.dns_response(&packet);
        assert!(r.dns["1.2.3.4"].contains("google.com"));
        let mut offset = 0;
        assert!(dns_name(&[0xc0, 0], &mut offset).is_none());
    }
}
