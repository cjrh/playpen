//! Per-launch host commands. Only argv crosses the socket from the client.
use anyhow::{bail, ensure, Context, Result};
use nix::fcntl::{fcntl, FcntlArg, OFlag};
use nix::libc;
use nix::sys::socket::{recv, MsgFlags};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

const SOCKET: &str = "PLAYPEN_SOCKET";
const MAX_REQUEST: usize = 128 * 1024;
const MAX_WORKERS: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(30);

struct Policy {
    allow: Vec<String>,
    deny: Vec<Vec<String>>,
}

impl Policy {
    fn new(allow: &[String], deny: &[String]) -> Result<Self> {
        let valid = |name: &str| {
            !name.is_empty()
                && name != "."
                && name != ".."
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        };
        for name in allow {
            ensure!(
                valid(name),
                "--sockallow requires bare command names: {name:?}"
            );
        }
        let mut rules = Vec::new();
        for pattern in deny {
            let rule = shell_words::split(pattern).context("invalid quoting in --sockdeny")?;
            ensure!(
                rule.first().is_some_and(|s| valid(s)),
                "--sockdeny requires a command name"
            );
            for (i, word) in rule.iter().enumerate() {
                ensure!(
                    !word.contains('*') || (word == "*" && i + 1 == rule.len()),
                    "--sockdeny only supports * as a separate final word"
                );
            }
            rules.push(rule);
        }
        Ok(Self {
            allow: allow.to_vec(),
            deny: rules,
        })
    }

    fn permits(&self, argv: &[String]) -> bool {
        argv.first().is_some_and(|name| self.allow.contains(name))
            && !self.deny.iter().any(|rule| {
                if rule.last().unwrap() == "*" {
                    argv.starts_with(&rule[..rule.len() - 1])
                } else if rule.len() == 1 {
                    argv.first() == rule.first()
                } else {
                    argv == rule
                }
            })
    }
}

pub struct Broker {
    directory: tempfile::TempDir,
    listener: UnixListener,
    policy: Arc<Policy>,
}

impl Broker {
    pub fn prepare(
        cli: &super::Run,
        parts: &mut Vec<String>,
        prefix: &mut Vec<String>,
    ) -> Result<Option<Self>> {
        if cli.sockallow.is_empty() {
            return Ok(None);
        }
        ensure!(
            !cli.command_and_args.is_empty(),
            "--sockallow requires a sandbox command"
        );
        let policy = Arc::new(Policy::new(&cli.sockallow, &cli.sockdeny)?);
        let exe = std::env::current_exe()?;
        let broker = if cli.dry_run {
            None
        } else {
            let directory = tempfile::Builder::new()
                .prefix("playpen-remote-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")?;
            std::os::unix::fs::symlink(&exe, directory.path().join("playpen"))?;
            let listener = UnixListener::bind(directory.path().join("socket"))
                .context("bind Playpen command socket")?;
            listener.set_nonblocking(true)?;
            Some(Self {
                directory,
                listener,
                policy,
            })
        };
        let dir = broker.as_ref().map_or("/tmp/playpen-remote-XXXXXX", |b| {
            b.directory.path().to_str().unwrap()
        });
        for path in [dir, exe.to_str().context("Playpen path must be UTF-8")?] {
            parts.push(format!("-pBindReadOnlyPaths={}", super::unit_path(path)));
        }
        // Insert after the coding-agent env reset. For other profiles env also
        // resolves a bare 'playpen' using the augmented PATH inside the unit.
        if prefix.is_empty() {
            prefix.extend(["/usr/bin/env".into(), "--".into()]);
        }
        let path = prefix
            .iter()
            .find_map(|s| s.strip_prefix("PATH="))
            .map(str::to_owned)
            .or_else(|| {
                (cli.capture_path || cli.capture_env)
                    .then(|| std::env::var("PATH").ok())
                    .flatten()
            })
            .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
        prefix.retain(|s| !s.starts_with("PATH=") && !s.starts_with("PLAYPEN_SOCKET="));
        prefix.extend([
            format!("PATH={dir}:{path}"),
            format!("{SOCKET}={dir}/socket"),
        ]);
        Ok(broker)
    }

    pub fn run(self, parts: &[String], unit: &str) -> Result<i32> {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = Arc::new(AtomicUsize::new(0));
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            signal_hook::flag::register_usize(sig, signal.clone(), sig as usize)?;
        }
        let mut child = Command::new(&parts[0])
            .args(&parts[1..])
            .spawn()
            .context("launch systemd-run")?;
        let mut workers = Vec::<(UnixStream, thread::JoinHandle<()>)>::new();
        let result = (|| -> Result<i32> {
            while signal.load(Ordering::Relaxed) == 0 {
                if let Some(status) = child.try_wait()? {
                    if let Some(sig) = status.signal() {
                        signal.store(sig as usize, Ordering::Relaxed);
                        break;
                    }
                    return Ok(status.code().unwrap_or(1));
                }
                workers.retain(|(_, w)| !w.is_finished());
                if workers.len() < MAX_WORKERS {
                    match self.listener.accept() {
                        Ok((socket, _)) => {
                            let policy = self.policy.clone();
                            let stop = stop.clone();
                            let control = socket.try_clone()?;
                            let worker = thread::Builder::new().spawn(move || {
                                let _ = serve(socket, &policy, &stop);
                            })?;
                            workers.push((control, worker));
                            continue;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                        Err(e) => return Err(e.into()),
                    }
                }
                thread::sleep(Duration::from_millis(20));
            }
            Ok(128 + signal.load(Ordering::Relaxed) as i32)
        })();
        stop.store(true, Ordering::Relaxed);
        if signal.load(Ordering::Relaxed) != 0 || result.is_err() {
            let _ = Command::new("systemctl")
                .args(["--user", "stop", unit])
                .status();
            let _ = child.kill();
            let _ = child.wait();
        }
        for (socket, worker) in workers {
            // Wake readers even if the request was only partially sent.
            let _ = socket.shutdown(std::net::Shutdown::Both);
            let _ = worker.join();
        }
        result
    }
}

// Request: big-endian size followed by a JSON string array. Reply: tagged
// binary chunks, preserving non-UTF8 stdout/stderr. Exit carries no payload.
const OUT: u8 = 1;
const ERR: u8 = 2;
const EXIT: u8 = 3;
const CHUNK: usize = 16384;

pub fn client(argv: Vec<String>) -> Result<i32> {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help") {
        println!(
            "Usage: playpen remote COMMAND [ARGS...]\nRun a host command permitted by --sockallow."
        );
        return Ok(if argv.is_empty() { 2 } else { 0 });
    }
    let path =
        std::env::var_os(SOCKET).context("playpen remote requires a launch with --sockallow")?;
    let request = serde_json::to_vec(&argv)?;
    ensure!(request.len() <= MAX_REQUEST, "remote request too large");
    let mut socket = UnixStream::connect(path).context("connect to Playpen broker")?;
    socket.set_read_timeout(Some(TIMEOUT + Duration::from_secs(5)))?;
    socket.write_all(&(request.len() as u32).to_be_bytes())?;
    socket.write_all(&request)?;
    let mut data = [0; CHUNK];
    loop {
        let mut header = [0; 5];
        socket
            .read_exact(&mut header)
            .context("read Playpen reply")?;
        let size = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        if header[0] == EXIT && size <= 255 {
            return Ok(size as i32);
        }
        ensure!(size <= CHUNK, "invalid Playpen reply size");
        socket.read_exact(&mut data[..size])?;
        match header[0] {
            OUT => io::stdout().write_all(&data[..size])?,
            ERR => io::stderr().write_all(&data[..size])?,
            _ => bail!("invalid Playpen reply"),
        }
    }
}

fn send(socket: &mut UnixStream, tag: u8, data: &[u8]) -> io::Result<()> {
    socket.write_all(&[tag])?;
    socket.write_all(&(data.len() as u32).to_be_bytes())?;
    socket.write_all(data)
}

fn serve(mut socket: UnixStream, policy: &Policy, stop: &AtomicBool) -> Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut size = [0; 4];
    socket.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= MAX_REQUEST, "oversize request");
    let mut request = vec![0; size];
    socket.read_exact(&mut request)?;
    let argv: Vec<String> = serde_json::from_slice(&request)?;
    let code = if !policy.permits(&argv) {
        send(&mut socket, ERR, b"playpen remote: command denied\n")?;
        126
    } else if stop.load(Ordering::Relaxed) {
        return Ok(());
    } else {
        match execute(&argv, &mut socket, stop) {
            Ok(code) => code,
            Err(e) => {
                send(
                    &mut socket,
                    ERR,
                    format!("playpen remote: {e}\n").as_bytes(),
                )?;
                if e.kind() == io::ErrorKind::NotFound {
                    127
                } else {
                    126
                }
            }
        }
    };
    socket.write_all(&[EXIT, 0, 0, 0, code as u8])?;
    Ok(())
}

fn execute(argv: &[String], socket: &mut UnixStream, stop: &AtomicBool) -> io::Result<i32> {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut reaped = false;
    let result = (|| {
        for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
            fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        }
        let deadline = Instant::now() + TIMEOUT;
        let mut data = [0; CHUNK];
        loop {
            // The client keeps its write half open while waiting for the reply.
            match recv(
                socket.as_raw_fd(),
                &mut [0],
                MsgFlags::MSG_PEEK | MsgFlags::MSG_DONTWAIT,
            ) {
                Err(nix::errno::Errno::EAGAIN) => (),
                Err(e) => return Err(e.into()),
                Ok(_) => return Ok(125),
            }
            if stop.load(Ordering::Relaxed) || Instant::now() >= deadline {
                send(socket, ERR, b"playpen remote: cancelled or timed out\n")?;
                return Ok(124);
            }
            let mut closed = 0;
            let mut progress = false;
            for (tag, pipe) in [(OUT, &mut stdout as &mut dyn Read), (ERR, &mut stderr)] {
                match pipe.read(&mut data) {
                    Ok(0) => closed += 1,
                    Ok(n) => {
                        send(socket, tag, &data[..n])?;
                        progress = true;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                    Err(e) => return Err(e),
                }
            }
            if closed == 2 {
                if let Some(status) = child.try_wait()? {
                    reaped = true;
                    return Ok(status
                        .code()
                        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
                }
            }
            if !progress {
                thread::sleep(Duration::from_millis(10));
            }
        }
    })();
    if !reaped {
        // The unreaped group leader still owns this process group ID.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        child.wait()?;
    }
    result
}
