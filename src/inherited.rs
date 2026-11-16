//! Transfer open-file descriptions, not reopened paths, into a systemd service.
//! The service cannot execute user code before receiving the descriptors.
use anyhow::{bail, Context, Result};
use nix::fcntl::{fcntl, FcntlArg};
use nix::sys::socket::{recvmsg, sendmsg, ControlMessage, ControlMessageOwned, MsgFlags};
use nix::unistd::execvp;
use std::ffi::CString;
use std::io::{IoSlice, IoSliceMut};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const LIMIT: usize = 64;

pub struct Transfer {
    directory: TempDir,
    socket: PathBuf,
    listener: UnixListener,
    descriptors: Vec<i32>,
}

impl Transfer {
    pub fn new(descriptors: &[i32]) -> Result<Self> {
        if descriptors.len() > LIMIT {
            bail!("at most {LIMIT} descriptors can be inherited");
        }
        for &fd in descriptors {
            if fd < 3 {
                bail!("--inherit-fd requires a descriptor above stderr");
            }
            fcntl(fd, FcntlArg::F_GETFD).context("validate inherited descriptor")?;
        }
        let directory = tempfile::Builder::new()
            .prefix("playpen-fds-")
            .tempdir()
            .context("create private descriptor-transfer directory")?;
        let socket = directory.path().join("socket");
        let listener = UnixListener::bind(&socket).context("bind descriptor-transfer socket")?;
        listener
            .set_nonblocking(true)
            .context("configure descriptor-transfer socket")?;
        Ok(Self {
            directory,
            socket,
            listener,
            descriptors: descriptors.to_vec(),
        })
    }

    pub fn directory(&self) -> &Path {
        self.directory.path()
    }
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn run(self, parts: &[String], unit: &str) -> Result<ExitStatus> {
        let mut child = Command::new(&parts[0])
            .args(&parts[1..])
            .spawn()
            .context("launch systemd service")?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let result = (|| -> Result<()> {
            loop {
                match self.listener.accept() {
                    Ok((stream, _)) => {
                        let payload = [self.descriptors.len() as u8];
                        let data = [IoSlice::new(&payload)];
                        let rights = [ControlMessage::ScmRights(&self.descriptors)];
                        sendmsg::<()>(
                            stream.as_raw_fd(),
                            &data,
                            &rights,
                            MsgFlags::MSG_NOSIGNAL,
                            None,
                        )
                        .context("send inherited descriptors to service")?;
                        return Ok(());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error).context("accept descriptor receiver"),
                }
                if let Some(status) = child.try_wait().context("poll systemd launcher")? {
                    bail!("service exited before receiving descriptors: {status}");
                }
                if Instant::now() >= deadline {
                    bail!("service did not receive descriptors within 30 seconds");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        if result.is_err() {
            // No untracked service should remain after a failed handshake.
            let _ = Command::new("systemctl")
                .args(["--user", "stop", unit])
                .status();
            let _ = child.kill();
            let _ = child.wait();
            result?;
        }
        child.wait().context("wait for systemd service")
    }
}

pub fn receive(socket: &Path, args: &[String]) -> Result<()> {
    if args.is_empty() {
        bail!("descriptor receiver requires a command");
    }
    let stream = UnixStream::connect(socket).context("connect descriptor-transfer socket")?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .context("set descriptor-transfer timeout")?;
    let mut payload = [0u8];
    let mut buffers = [IoSliceMut::new(&mut payload)];
    let mut ancillary = nix::cmsg_space!([i32; LIMIT]);
    // Keep descriptors close-on-exec until the complete message is validated.
    let message = recvmsg::<()>(
        stream.as_raw_fd(),
        &mut buffers,
        Some(&mut ancillary),
        MsgFlags::MSG_CMSG_CLOEXEC,
    )
    .context("receive inherited descriptors")?;
    let mut descriptors = Vec::new();
    for control in message.cmsgs().context("decode inherited descriptors")? {
        if let ControlMessageOwned::ScmRights(fds) = control {
            for fd in fds {
                // SCM_RIGHTS transfers ownership of fresh descriptors.
                descriptors.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
        }
    }
    let invalid = message.bytes != 1
        || message
            .flags
            .intersects(MsgFlags::MSG_CTRUNC | MsgFlags::MSG_TRUNC);
    if invalid || descriptors.is_empty() || descriptors.len() != usize::from(payload[0]) {
        bail!("incomplete inherited-descriptor message");
    }
    for fd in &descriptors {
        fcntl(
            fd.as_raw_fd(),
            FcntlArg::F_SETFD(nix::fcntl::FdFlag::empty()),
        )
        .context("enable descriptor inheritance in service")?;
    }
    let command = args
        .iter()
        .map(|arg| CString::new(arg.as_str()))
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("encode service command")?;
    // Keep all owners alive until exec; a failed exec closes them normally.
    execvp(&command[0], &command)
        .map(|never| match never {})
        .context("execute descriptor-owning service command")
}
