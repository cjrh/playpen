![playpen](playpen_transparent2.png)

# playpen

[![Coverage Status](https://coveralls.io/repos/github/cjrh/playpen/badge.svg?branch=main)](https://coveralls.io/github/cjrh/playpen?branch=main)

Program launcher with memory, cpu, disk I/O, and path limits

## Overview

I wanted a way to run a program with memory and CPU limits. It turns out
that `systemd-run` does exactly this, _and it doesn't require root_, but
the necessary parameters are many and confusing. So playpen wraps all that
up in a simple CLI which is set up for the typical use cases I have.

## Installation

`playpen` runs on Linux with `systemd` (it shells out to `systemd-run`).

### Prebuilt binary

Each [release](https://github.com/cjrh/playpen/releases) ships archives for
`x86_64` and `aarch64`, in both glibc and static `musl` builds. Install with
[`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall):

```bash
cargo binstall --git https://github.com/cjrh/playpen playpen
```

Or download the archive for your target from the releases page and put the
`playpen` binary on your `PATH`.

### From source

```bash
cargo install --git https://github.com/cjrh/playpen
```

## CLI Docs

```
$ playpen -h
Program launcher with memory, CPU, disk I/O, and path limits, built on systemd-run

Usage: playpen [OPTIONS] [COMMAND_AND_ARGS]...

Arguments:
  [COMMAND_AND_ARGS]...

Options:
  -m, --memory-limit <MEMORY_LIMIT>

  -c, --cpu-limit <CPU_LIMIT>

  -d, --disk-limit <VALUE>
          Limit disk I/O bandwidth, read and write, for the working directory's device (e.g. 50M, 500K)
      --disk-read <VALUE>
          Limit disk read bandwidth only; overrides --disk-limit for reads
      --disk-write <VALUE>
          Limit disk write bandwidth only; overrides --disk-limit for writes
  -q, --quiet

      --unit <NAME>
          Caller-selected transient service identity, for cancellation and recovery
      --inherit-fd <FD>
          Pass an open descriptor into the service, preserving its open-file description
      --sockallow <NAME>
          Allow host commands by name (repeatable, comma-separated). Enables playpen remote
      --sockdeny <RULE>
          Deny a command or exact arguments, with optional trailing * (repeatable)
      --pass-env <NAME>
          Forward a selected environment variable by name, without its value in argv
      --runtime-max <DURATION>
          Maximum service runtime, using systemd duration syntax
      --capture-env <CAPTURE_ENV>
          [default: false] [possible values: true, false]
      --capture-path <CAPTURE_PATH>
          [default: true] [possible values: true, false]
      --profile <NAME>
          Use a predefined resource and filesystem profile. Valid profiles: cargo, npm, pytest, python, uv, go, make, coding-agent, shell
      --memory-swap-max <VALUE>
          Set MemorySwapMax limit (e.g., 0, 1G)
      --dry-run
          Print the resolved systemd-run command without executing
      --rw <RW_PATHS>
          Add read-write path access (can be repeated)
      --ro <RO_PATHS>
          Add read-only path access (can be repeated)
      --inaccessible <INACCESSIBLE>
          Make path completely inaccessible (can be repeated)
      --private-tmp <PRIVATE_TMP>
          Use private /tmp (default: true) [possible values: true, false]
      --private-devices <PRIVATE_DEVICES>
          Use private /dev (default: true) [possible values: true, false]
      --protect-kernel-tunables <PROTECT_KERNEL_TUNABLES>
          Protect kernel tunables (default: true) [possible values: true, false]
      --protect-control-groups <PROTECT_CONTROL_GROUPS>
          Protect control groups (default: true) [possible values: true, false]
      --protect-home <PROTECT_HOME>
          Protect home directories: none/yes/read-only/tmpfs
      --protect-system <PROTECT_SYSTEM>
          Protect system directories: none/yes/full/strict
      --private-network <PRIVATE_NETWORK>
          Use a private network namespace, no external network (default: off) [possible values: true, false]
      --ip-allow <IP_ALLOW>
          Allow IP/CIDR for network traffic (can be repeated)
      --ip-deny <IP_DENY>
          Deny IP/CIDR for network traffic (can be repeated)
      --socket-bind-allow <SOCKET_BIND_ALLOW>
          Allow bind() rule for listening sockets (can be repeated)
      --socket-bind-deny <SOCKET_BIND_DENY>
          Deny bind() rule for listening sockets (can be repeated)
      --current-dir-only
          Restrictive preset: only current directory accessible
  -h, --help
          Print help
  -V, --version
          Print version

Observe access and resources: playpen watch [OPTIONS] -- COMMAND [ARGS...]
Use playpen watch --help for details.
Run a permitted host command: playpen remote COMMAND [ARGS...]
```

## Observing application access

Use `watch` to collect evidence for a sandbox profile:

```bash
playpen watch claude
playpen watch --report claude-watch.json -- claude
playpen watch --profile coding-agent -- claude
```

Requires `strace`, cgroup v2, and a systemd user manager. The command keeps its
normal terminal input/output. On exit or Ctrl-C, Playpen prints a report to
stderr and returns the command's exit status (128 + signal for termination).
Without a profile or `--current-dir-only`, the four namespace protections default
off so observation does not hide host paths; explicit restriction flags still
apply. Other environment defaults remain unchanged: use `--capture-env true` if
the command needs your shell environment, and treat that as a separate security
choice. With a profile, access denials are included in the report.

For a shorter terminal filesystem report, use `--path-depth N`:

```bash
playpen watch --path-depth 3 --report cargo-watch.json -- cargo build
```

Depth counts path components from `/`: at depth 3,
`/home/caleb/project/src/main.rs` becomes `/home/caleb/project`. Shorter paths
stay unchanged; depth 0 groups everything under `/`. Grouped paths are
deduplicated and their access labels merged: `read` for read opens, `write`
for writable opens or filesystem mutations, or both. Metadata, execution, and
failed/missing/denied attempts remain separate labels. These are observations,
not recursive permission requirements. Without the flag, terminal output stays
exact. JSON reports always retain exact paths and the original access labels.

The report includes:

- Exact filesystem paths: read/write opens, metadata checks, execution, mutations,
  missing files, and denied attempts. Writable opens indicate requested access,
  not proof that bytes were written. Relative paths are resolved from observed
  working directories and directory descriptors; symlink aliases and shared
  working-directory changes between threads can make attribution incomplete.
- Outgoing connection and datagram endpoints, including Unix sockets and failed
  attempts. DNS replies and systemd-resolved replies provide best-effort hostname
  correlations. Cached/encrypted DNS, other resolver protocols, and truncated
  responses may leave IP-only endpoints. No URLs or payloads appear in the report.
- Peak cgroup memory, total CPU time, and peak CPU utilization over approximately
  one-second intervals. Short runs may have no CPU utilization sample. **Resource
  figures include strace and the small final-accounting helper.**

`--report PATH` additionally saves JSON with exact paths, endpoints, DNS
correlations, resource measurements, and warnings. The file is created with mode
0600 and existing files are never overwritten. Raw traces are stored in a private
temporary directory and deleted afterward. They can contain sensitive command
arguments and socket data; a forced kill or crash may leave temporary files.
Playpen cannot print a report if Playpen itself receives SIGKILL.

Watch follows descendants, adds tracing overhead, and is not a security boundary.
It does not observe work delegated to existing external processes, and does not
track every content read, write, or memory-mapped access. Exercise several real
workflows before drafting a profile; a single run is not a complete permission
specification. Watch currently rejects `--unit`, descriptor transfer, and
`--dry-run`. It does not automatically generate or apply profiles.

Try the synthetic workload (temporary files under `/tmp` and `~/.cache`, a child
process, a missing-file probe, memory allocation, and CPU work):

```bash
cargo run -- watch --report probe.json -- python3 tests/fixtures/watch_probe.py
# Also make a public HTTPS request:
cargo run -- watch --report probe-network.json -- python3 tests/fixtures/watch_probe.py --network
# Run the local systemd integration tests:
cargo test --test test_watch -- --include-ignored
```

## Running host commands with `playpen remote`

Inside a Playpen sandbox, **`gh status` runs in the sandbox**.
**`playpen remote gh status` runs on the host**, where `gh` can use your
existing login. The client streams stdout and stderr back to the sandbox
and returns the command's exit status.

Adding `--sockallow` keeps Playpen running for the life of the service.
It creates a private Unix socket, makes `playpen` available on the sandbox's
PATH and sets `PLAYPEN_SOCKET`. Playpen checks each request against your rules
without prompting and removes the socket when the service ends. Without
`--sockallow`, no broker starts.

### Example with GitHub CLI

Here the `coding-agent` profile keeps the host's GitHub CLI configuration
and tokens out of Bash. The host is already signed in.

```shell
$ playpen \
    --profile coding-agent \
    --sockallow gh,ls,curl \
    --sockdeny 'gh auth *' \
    --sockdeny 'ls -lah' \
    -- bash

Running as unit: playpen-remote-916677.service
Press ^] three times within 1s to disconnect TTY.

bash-5.3$ gh status
To get started with GitHub CLI, please run:  gh auth login
Alternatively, populate the GH_TOKEN environment variable with a GitHub API authentication token.

bash-5.3$ playpen remote gh status
Assigned Issues                                                      │ Assigned Pull Requests
....                                                                 │ .....

bash-5.3$ playpen remote gh auth status
playpen remote: command denied

bash-5.3$ exit
exit
          Finished with result: exit-code
Main processes terminated with: code=exited, status=126/n/a
               Service runtime: 2min 1.064s
             CPU time consumed: 116ms
                   Memory peak: 14.8M (swap: 0B)
$
```

The last request matched `gh auth *`, so Playpen returned **126** without
running `gh`. Bash's `exit` with no argument reused that status, which is why
systemd reported 126 for the whole session.

### Permission rules and limits

- `--sockallow` accepts comma-separated names and can be repeated. Names match
  exactly. Playpen rejects paths and unlisted commands.
- `--sockdeny` can be repeated and always wins. A name alone denies all uses.
  `ls -lah` matches exactly those arguments. A final separate `*` matches zero
  or more arguments, so `gh auth *` also denies bare `gh auth`.
- Host commands inherit Playpen's launch directory, PATH and environment.
  A sandbox `cd` has no effect on the host directory. Playpen passes UTF-8
  arguments directly without shell evaluation.
- Commands have no stdin or TTY. Playpen allows eight concurrent requests,
  128 KiB of JSON per request and 30 seconds per command. Missing programs
  return 127 and timeouts return 124. Use separately from `watch` and `--inherit-fd`.

**Only allow tools you trust with host access.** Anyone with socket access
can pass any arguments your rules permit. Host commands run outside the
sandbox's filesystem and resource limits. Blocking `gh auth *` alone cannot
prevent other operations from exposing sensitive data or changing your account.

## Supervisor integration

Callers such as Vampire can select a unique transient service name with
`--unit NAME.service`. Named units use `--collect` and a five-second stop
timeout. Use `systemctl --user stop NAME.service` to stop the entire service,
not just its `systemd-run` launcher. Names must be simple ASCII service names;
do not reuse a name while an earlier run may still exist. `--runtime-max 30s`
adds an independent systemd runtime limit.

`--inherit-fd FD` (repeatable, at most 64 descriptors above stderr) requires
`--unit`. It transfers the **same open-file descriptions** into the service
using SCM_RIGHTS; reopening a lock-file path would not preserve flock locks.
The caller must make each selected descriptor inheritable when spawning
Playpen. Descriptor **numbers may change** inside the service: this is useful
for inherited lock ownership, not an arbitrary numbered-descriptor protocol.
The service and its descendants retain the descriptors across exec; user code
cannot start before the transfer succeeds. Closing or killing the launcher
does not release descriptors already held by the service.

Transfer uses a private temporary socket directory and an internal Playpen
receiver. The executable and socket directory are explicitly mounted into the
service, including with PrivateTmp/ProtectHome enabled. A failed or timed-out
transfer fails closed and requests service cleanup. The temporary directory
is cleaned on normal exit; SIGKILL may leave a `playpen-fds-*` directory in the
host temporary directory. This is a same-user coordination protocol, not a
security boundary against other hostile processes running as that user.

With `--profile coding-agent`, `--pass-env NAME` forwards a selected, already-set
variable by name through systemd and into the sanitized child environment.
Its value does not appear in Playpen's command arguments or dry-run output,
even with `--capture-env true`. The child's environment still contains the
value, so this is not protection from the child itself. Host session-bus and
SSH-agent variables cannot be forwarded this way.

Example (descriptor 9 must already be open and inheritable):

```bash
playpen --profile coding-agent --unit vampire-example.service \\
  --inherit-fd 9 --pass-env VAMPIRE_RUN_ID --runtime-max 30s -- pi
```

These integration options are new development features, not part of the
previously installed 0.3.5 binary. No installed executable is updated by
changing this checkout.

## Demo

This interactive python session is killed by the OOM killer because
it exceeds the 50 MB memory limit given:

```
$ playpen -m 50M python3
Running as unit: run-u544.service; invocation ID: 0bf06fd9a32b4e619993845b58066edd
Press ^] three times within 1s to disconnect TTY.

Python 3.12.3 (main, Nov  6 2024, 18:32:19) [GCC 13.2.0] on linux
Type "help", "copyright", "credits" or "license" for more information.
>>> x = [0] * 2**30

Finished with result: oom-kill
Main processes terminated with: code=killed/status=KILL
Service runtime: 11.423s
CPU time consumed: 103ms
Memory peak: 50.0M
Memory swap peak: 0B
```

This event will also show up in the system logs:

```journalctl
$ sudo journalctl --since "1 minute ago"
Dec 14 17:13:12 kernel: python3 invoked oom-killer: gfp_mask=0xcc0(GFP_KERNEL), order=0, oom_score_adj=200
Dec 14 17:13:12 kernel: CPU: 12 PID: 483880 Comm: python3 Tainted: P           O       6.8.0-50-generic #51-Ubuntu
Dec 14 17:13:12 kernel: Hardware name: XXXXXXXXXXXXXXXXXXXXXXXXXXXX, XXXXXXXXXXXXXXXXXXXX XXXXXXXXXX
...
Dec 14 17:13:12 kernel: memory: usage 51200kB, limit 51200kB, failcnt 37
Dec 14 17:13:12 kernel: swap: usage 0kB, limit 0kB, failcnt 0
Dec 14 17:13:12 kernel: Memory cgroup stats for /user.slice/user-1000.slice/user@1000.service/app.slice/run-u...
...
Dec 14 17:13:12 kernel: Tasks state (memory values in pages):
Dec 14 17:13:12 kernel: [  pid  ]   uid  tgid total_vm      rss rss_anon rss_file rss_shmem pgtables_bytes sw...
Dec 14 17:13:12 kernel: [ 483880]  1000 483880    73357    14530    12706     1824         0   180224        ...
Dec 14 17:13:12 kernel: oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=user.slice,mems_allowed=0...
Dec 14 17:13:12 kernel: Memory cgroup out of memory: Killed process 483880 (python3) total-vm:293428kB, anon-...
Dec 14 17:13:12 systemd[2765]: run-u820.service: A process of this unit has been killed by the OOM killer.
Dec 14 17:13:12 systemd[2765]: run-u820.service: Main process exited, code=killed, status=9/KILL
Dec 14 17:13:12 systemd[2765]: run-u820.service: Failed with result 'oom-kill'.
Dec 14 17:13:12 systemd[2765]: Failed to reset TTY ownership/access mode of /dev/pts/2 to 0:5, ignoring: Oper...
Dec 14 17:13:12 systemd[1]: user@1000.service: A process of this unit has been killed by the OOM killer.

```

In data science workloads, it is common to run out of memory and have
the system start swapping, which can make the system unresponsive. With
playpen, you can set a memory limit to bound a process, which will be
OOM-killed if it exceeds the limit. So you don't have to restart the
machine!

A CPU limit can also be set:

```
$ playpen -m 50M -c 100% python3
```

For CPU, "100%" means 1 core, "200%" means 2 cores, and so on. This can
be used to force a process to run on fewer than all available cores
on a machine if the process does not have a simple, built-in way to limit 
itself.

A disk I/O bandwidth limit can also be set:

```
$ playpen -d 50M -- cargo build
```

`-d` caps both read and write throughput for the block device backing the
working directory — the disk where a sandboxed build does its real work.
This keeps an I/O-heavy task (a big build, a bulk copy) from saturating the
disk and making the rest of the machine sluggish. Values are byte-per-second
rates using the same `K`/`M`/`G`/`T` suffixes as the memory limit, so `50M`
means 50 MB/s.

To cap reads and writes separately, use `--disk-read` and `--disk-write`.
Each overrides `-d` for its own direction:

```
# Reads limited to 10 MB/s, writes to 50 MB/s.
$ playpen -d 50M --disk-read 10M -- cargo build
```

The limit applies to the device behind the current directory; I/O to other
devices (and to `/tmp`, which playpen makes a private tmpfs) is unaffected.

## Capturing `$PATH` and the environment

By default, `playpen` captures the `$PATH`, sending this through to
the underlying `systemd-run` command. However, the environment is not
captured by default, for safety reasons. This can result in errors if
your task invocation relies on environment variables in your calling
environment. Note that `capture-env` supercedes `capture-path` if enabled,
so if `capture-env` is on, `capture-path` is ignored.

This also applies to env vars supplied on the path:

```bash
$ ABC=123 playpen --capture-env=on -- bash -c 'env'
<snip>
ABC=123
<snip>
```

But if the option is off, the `ABC` variable is not passed through.
My suggestion is that you should rather use a `.env` file and have
your application read that instead of relying on the live environment.
This is much safer because you won't get inadvertent leakage of
information unintended for the child process.

There are some interactive use-cases where passing the entire environment
is very convenient, and where playpen is really just used as a proxy
for an interactive command. Shells like python are an example of this,
but also build tools like `npm run dev`, where a dev server runs to 
serve a web application in a development environment. An invocation for
this looks like this:

```bash
$ playpen -m 4G --capture-env=on -- npm run dev
```

Occasionally this dev servers get memory leaks, making playpen more
useful ;).

## Profiles

`playpen` includes predefined profiles that bundle resource limits and filesystem access for common tools. Profiles set sensible defaults for memory, CPU, and filesystem access so you don't have to figure out what paths each tool needs.

### Available Profiles

| Profile | Purpose | Memory | CPU | Swap |
|---------|---------|--------|-----|------|
| `cargo` | Rust/Cargo builds and tests | 2G | 300% | disabled |
| `npm` | Node.js npm/yarn/pnpm build and test | 1G | 200% | disabled |
| `pytest` | Python pytest | 512M | 200% | disabled |
| `python` | General Python scripts | 512M | 100% | disabled |
| `uv` | Python uv dependency management | 256M | 200% | disabled |
| `go` | Go builds and tests | 512M | 300% | **enabled** |
| `make` | C/C++ make/cmake builds | 2G | 300% | disabled |
| `coding-agent` | AI coding agents (agy, claude, codex, gemini, pi) | 4G | 200% | disabled |
| `shell` | Interactive shell/terminal session | 4G | unlimited | disabled |

### Basic Usage

Use `--profile <name>` to activate a profile:

```bash
# Build a Rust project
$ playpen --profile cargo -- cargo build

# Run npm install
$ playpen --profile npm -- npm install

# Run Python tests
$ playpen --profile pytest -- pytest

# Start an interactive shell session
$ playpen --profile shell -- bash
```

### Overriding Profile Settings

A profile only supplies a baseline. Any explicit flag you pass overrides the matching profile setting, **regardless of command-line order**. Path flags (`--rw`/`--ro`/`--inaccessible`) accumulate on top of the profile's paths rather than replacing them:

```bash
# Override the memory limit
$ playpen --profile cargo -m 4G -- cargo build

# Override swap behavior
$ playpen --profile cargo --memory-swap-max 1G -- cargo build

# Add extra read-write path
$ playpen --profile cargo --rw $HOME/.ccache -- cargo build
```

### AI Coding Agent Profile

The `coding-agent` profile combines **4 GiB memory, 200% CPU, no swap**, a
writable project, hidden home (`ProtectHome=tmpfs`), and a read-only system
(`ProtectSystem=strict`). The usual private temporary storage/devices and
kernel/control-group protections remain enabled. It requires **systemd 254+**
(to disable command-line environment expansion).

Run it from a project directory, not home or a configuration directory:

```bash
playpen --profile coding-agent -- pi
playpen --profile coding-agent -- codex --no-daemon
playpen --profile coding-agent -- gemini
playpen --profile coding-agent -- agy
```

Install and sign in to your agents on the host first. Existing paths are
detected; missing paths are skipped, not created:

| Access | Automatically exposed paths |
|--------|-----------------------------|
| Read-write | `~/.claude`, `~/.codex`, `~/.gemini` |
| Read-write | `~/.pi/agent`, `~/.pi/context-mode`, `~/.pi/web-search-cache`, `~/.pi/web-search.json` |
| Read-write | `~/.cargo/registry`, `~/.cargo/git` (not Cargo credentials/config) |
| Read-only | **All of `~/.agents/`**, `~/.cargo/bin`, `~/.rustup`, `~/.local/share/claude` |
| Read-only | Detected `agy`, `claude`, `codex`, `gemini`, `pi`, `node`, `uv`, `rtk`, and `gh` executables from PATH; standard npm installation `bin` and `node_modules` directories |
| Read-write | `~/.config/antigravity` and `~/.local/state/claude/locks` |

Antigravity CLI stores its state under `~/.gemini`. When the first `pi` on PATH
links to `~/.pi/agent/bin/pi`, Playpen puts that managed bin directory before
the link in the service PATH so Pi can locate its installation relative to
the launcher.

These are **shared host directories for every detected agent**, not just the
agent being launched. Their credentials, history, settings, plugins, and
extensions are available to the sandbox; writable changes persist on the host.
This profile is not a credential boundary between agents. Installations are
read-only: update agents/toolchains outside playpen.

Neither SSH keys nor AWS/Kubernetes credentials, `~/.gitconfig`,
whole-home, or whole-user-runtime mounts are supplied. Read-only keys would
still be readable, so they are not safe defaults. Rootful Docker's socket and
`/run/podman` are masked; `ProtectHome` hides rootless sockets under `/run/user`.
Git identity can be supplied per command, or deliberately exposed with
`--ro "$HOME/.gitconfig"` after reviewing it for tokens/credential helpers.

The child starts with `env -i`, clearing the systemd user manager's environment
as well as avoiding shell-secret capture. Only home/user identity, terminal and
locale variables, a canonicalized PATH, `/bin/sh`, private `/tmp` caches,
and the Claude configuration directory
are supplied. This resolves version-manager
PATH aliases without mounting `/run/user`. `--capture-path false` uses a system
PATH. **`--capture-env true` deliberately opts back into shell environment
capture**, including credentials; never share its dry-run output. For narrow
opt-ins, put assignments after the command separator, e.g.
`-- env MY_SETTING=value pi`. Custom state locations need explicit `--rw` mounts
and the corresponding environment assignment.

#### GitHub CLI access

Playpen discovers the `gh` executable on PATH. The coding-agent profile
doesn't mount the host's GitHub CLI configuration or forward `GH_CONFIG_DIR`,
`GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN` or `GITHUB_ENTERPRISE_TOKEN`,
even with `--capture-env true`. Explicit `--pass-env` and filesystem mounts
still apply. Keep credentials outside the workspace and shared directories.

To use the host's authenticated GitHub CLI from the sandbox, see
[Running host commands with `playpen remote`](#running-host-commands-with-playpen-remote).

#### Codex and nested sandboxes

Use `--no-daemon` to run Codex inside Playpen. Playpen's private `/tmp` can
hide the shared Codex daemon's socket and cause startup to hang.

Codex also sandboxes the commands it runs. Its network restrictions can block
`playpen remote` with `Operation not permitted` even when the socket is visible.
If you encounter this conflict, you can let Playpen handle sandboxing for
this session:

```bash
playpen --profile coding-agent \
  --sockallow gh --sockdeny 'gh auth *' \
  -- codex --no-daemon --sandbox danger-full-access
```

The [Codex sandbox flag](https://developers.openai.com/codex/cli/reference)
leaves the approval policy unchanged. Commands now have all the access Playpen
grants, including network access and write access to shared agent state.
Omit `--sandbox danger-full-access` when you don't need that access.

#### Claude Code: one-time setup

Claude's legacy `~/.claude.json` needs sibling lock files and atomic replacement.
Binding that one file cannot support those operations, and making home writable
would defeat the boundary. The profile therefore sets
`CLAUDE_CONFIG_DIR="$HOME/.claude"` and does **not** mount or copy the legacy file.
Complete the welcome prompts once inside the profile, even if the existing
Claude login is already recognized. Create missing directories on the host first.

```bash
mkdir -p ~/.claude ~/.local/state/claude/locks
playpen --profile coding-agent -- claude
playpen --profile coding-agent -- claude auth status
```

The relocated `.claude.json` lives inside the mounted `.claude` directory.
Legacy preferences may need reconfiguration; playpen never migrates credentials.
For a separate configuration, initialize it on the host and use
`--rw /absolute/config-dir -- env CLAUDE_CONFIG_DIR=/absolute/config-dir claude`.
Individual file mounts such as Pi's optional `web-search.json` likewise cannot
be atomically replaced; edit such global settings outside the sandbox.

#### Antigravity CLI: one-time setup

The desktop keyring stays private. Agy uses file-based storage under
`~/.gemini/antigravity-cli` and can update its scope in `~/.config/antigravity`.
Sign in once inside Playpen, following the browser instructions in your terminal.

```bash
mkdir -p -m 700 ~/.gemini ~/.config/antigravity
playpen --profile coding-agent -- agy login --no-browser
playpen --profile coding-agent -- agy login --status
```

All processes using this profile can read and modify these shared agent
directories, including saved logins and plugin settings.

#### Boundary and overrides

- Network stays enabled for models, package downloads, and MCP. TCP host
  services, other host sockets, and services reachable through shared agent
  state can perform actions outside this filesystem boundary. This is **not a
  hostile-code VM or network sandbox**.
- Project files, including `.env`, repository credentials, and project-local
  agent configuration, are available. Do not run from an overly broad directory.
  Home/ancestors and common configuration/credential working directories are
  rejected. Automatic state/toolchain directory symlinks require explicit mount
  review rather than silently exposing their targets.
- Extra tools, nonstandard installations, symlink targets, and custom state
  locations may need narrow `--ro`/`--rw` mounts. Avoid exposing all of home,
  `/run/user`, or Docker to work around a missing dependency.
- Explicit resource/protection flags still override the profile regardless of
  order; path flags accumulate. Broad mounts or weaker flags deliberately weaken
  the boundary. No disk-I/O cap is imposed by default; add `-d 50M` if wanted.

Inspect the actual mounts with `playpen --profile coding-agent --dry-run -- pi`.

### Shell Profile

The `shell` profile is designed for interactive terminal sessions. It makes the entire home directory **read-only** (so all your shell config is visible) but grants write access to commonly-used subdirectories:

- `~/.local/share` — app data, shell history
- `~/.cache` — build caches, download caches
- `~/.local/bin` — user-installed tools
- Current working directory — whatever you're working on

No CPU limit is set because a terminal session may run arbitrary workloads.

```bash
$ playpen --profile shell -- bash
```

### Debugging with `--dry-run`

Use `--dry-run` to see the resolved `systemd-run` command without executing it. This is useful for verifying what limits and paths a profile produces:

```bash
$ playpen --profile cargo --dry-run -- cargo build
```

### Symlinked Dotfiles

With `ProtectHome=tmpfs`, home directories are hidden. Symlinked dotfiles and
their targets may need explicit mounts, depending on where the link is used.
Review and expose only the necessary target, rather than the whole dotfiles tree.
For example, for `~/.gitconfig -> stowfiles/.gitconfig`:

```bash
$ playpen --current-dir-only --ro ~/.gitconfig --ro ~/stowfiles/.gitconfig -- git status
```

## Path Restrictions

Playpen provides (via `systemd-run`) powerful path access controls to limit what 
directories and files a process can access, helping to isolate and sandbox programs.
This is particularly useful when running untrusted code or preventing programs from
accessing sensitive system files.

### Quick Protection with `--current-dir-only`

The easiest way to enable path restrictions is with the `--current-dir-only` flag,
which applies a restrictive preset that makes only the current working directory
accessible to the program with write access.:

```bash
$ playpen --current-dir-only -m 100M -- npm install
```

This completely blocks access to home directories by mounting them as tmpfs (empty temporary
filesystems) while leaving system directories readable. The program can only access the
current working directory (with read-write access) plus standard system resources needed
for basic operation.

In practice, many tools will require additional access to function properly. For example,
`npm install` typically needs access to the global npm cache in your home directory,
as well as its own executable files. You can grant the necessary access with 
the `--ro` ("read only") and `--rw` ("read write") options, which will override the
tmpfs protection for those paths.

```bash
$ playpen \
    --current-dir-only \
    --rw $(npm config get cache) \
    --ro $(npm config get prefix) \
    -m 2G -- npm install
```

Further additional paths can be added as needed using more `--ro` and `--rw` options.

I'm using the fnm node version manager. It does a few things differently with
paths, so I have to add an additional read-only path for where fnm keeps
the binaries:

```bash
$ playpen \
    --current-dir-only \
    --ro (npm config get prefix) \
    --rw (npm config get cache) \
    --ro /run/user \
    -- npm ci
```

### Fine-Grained Path Control

You can override the default restrictions or create custom access patterns using:

- `--ro <path>`: Grant read-only access to a specific path
- `--rw <path>`: Grant read-write access to a specific path
- `--inaccessible <path>`: Make a path completely inaccessible

These options can be repeated multiple times to configure exactly the access you need:

```bash
# Allow read-only access to /usr/lib and read-write to /tmp
$ playpen --current-dir-only --ro /usr/lib --rw /tmp -m 100M -- my-program

# Make the .env file inaccessible even within current directory
$ playpen --current-dir-only --inaccessible ./.env -- npm test
```

### System Protection Options

Additional system-level protections are available:

- `--private-tmp`: Use a private /tmp directory
- `--private-devices`: Use a private /dev directory
- `--protect-home <mode>`: Protect home directories (none/yes/read-only/tmpfs)
- `--protect-system <mode>`: Protect system directories (none/yes/full/strict)
- `--protect-kernel-tunables`: Protect kernel tunables
- `--protect-control-groups`: Protect control groups

### Example: Securing npm Commands

When running npm commands, you often want to protect your home directory and
system files while allowing access to node_modules and the project directory:

```bash
# Basic protection for npm install
$ playpen --current-dir-only -m 2G -- npm install

# Allow npm to access its global cache
$ playpen --current-dir-only --rw ~/.npm -m 2G -- npm install

# Run tests with extra protection
$ playpen --current-dir-only --private-tmp -m 1G -- npm test
```

## Network Control

Playpen can restrict a sandboxed process's network access. Network control is
**opt-in**: by default a process has full network access, and no profile
changes that. Three independent controls are available.

### `--private-network` — full network isolation

`--private-network true` puts the process in a private network namespace with
only a loopback device. This kills **all** external network access — DNS, HTTP,
SSH, everything — leaving only `127.0.0.1`.

```bash
# No external network at all
$ playpen --private-network true -- ./run-offline-tests

# Loopback still works
$ playpen --private-network true -- ping 127.0.0.1
```

This is the strongest control: namespace isolation rather than packet
filtering. It follows the standard precedence — an explicit `--private-network`
beats the profile regardless of command-line order.

### `--ip-allow` / `--ip-deny` — IP-level filtering

These map to systemd's `IPAddressAllow=`/`IPAddressDeny=` BPF filters and keep
the network otherwise available. They accept **IP addresses, CIDR ranges, and
systemd symbolic names only** (`any`, `localhost`, `link-local`, `multicast`) —
**not** hostnames. Both flags can be repeated.

Per-packet evaluation: a match in the allow-list wins; otherwise a match in the
deny-list denies; otherwise the packet is allowed. To build an allow-list
firewall, deny everything and then add exceptions:

```bash
# Allow only localhost traffic
$ playpen --ip-deny any --ip-allow localhost -- ./my-test

# Allow only a specific host
$ playpen --ip-deny any --ip-allow 192.168.1.100 -- ./my-client

# Deny just one range, leave the rest open
$ playpen --ip-deny 10.0.0.0/8 -- ./my-app
```

> Hostname/domain filtering is intentionally not supported: systemd filters by
> IP, and a launch-time DNS snapshot would be stale and misleading (one CDN IP
> fronts many domains). Use a filtering proxy if you need domain-level egress
> control.

### `--socket-bind-allow` / `--socket-bind-deny` — listen restrictions

These control which addresses/ports a process may `bind()` — i.e. **listen**
on. They do not affect outbound connections. Syntax is
`[address-family:][transport-protocol:][ip-ports]` or `any`. Both flags can be
repeated, and evaluation follows the same allow-wins-then-deny order.

```bash
# Process cannot start any server
$ playpen --socket-bind-deny any -- ./my-test

# Allow listening only on port 8080
$ playpen --socket-bind-allow 8080 --socket-bind-deny any -- ./my-server

# Allow only TCP on port 8080
$ playpen --socket-bind-allow ipv4:tcp:8080 --socket-bind-deny any -- ./my-server
```

### Choosing between them

`PrivateNetwork=yes` (namespace isolation) is stronger than IP filtering (a BPF
filter). With `--private-network true` there are no external interfaces, so IP
filters have nothing external to act on — combining the two is redundant. Use
`--private-network` for full isolation and IP filtering for selective access.
The values you pass to the list flags are forwarded to `systemd-run` verbatim;
an invalid value surfaces as a `systemd-run` error.

## Examples

### Simple example

Wrapping a simple command, like `date`:

```
$ playpen -q date
Sat Dec 14 05:24:10 PM CET 2024
```

Works just like the `date` command. The `-q` means "quiet" and we'll get
to that later.

In the next example, we apply a 1K memory limit to the `date` command:

```
$ playpen -q -m 1K date
```

In this case, there is no output because the process was OOM-killed. It
turns out that `date` needs more than 1K of memory to run:

```
$ playpen -q -m 300K date
Sat Dec 14 05:26:40 PM CET 2024
```

Works with 300K of memory. The `date` command is not very memory-hungry.

### Quiet mode

Removing the `-q` flag, we can see the systemd-run output:

```
$ playpen -q date
Running as unit: run-u821.service; invocation ID: 5577f88c2d304ae3aee5607965cd0eed
Press ^] three times within 1s to disconnect TTY.
Sat Dec 14 05:22:31 PM CET 2024
Finished with result: success
Main processes terminated with: code=exited/status=0
Service runtime: 5ms
CPU time consumed: 1ms
Memory peak: 256.0K
Memory swap peak: 0B
```

Internally, `playpen` uses `systemd-run` to launch the process. The
`--quiet` flag suppresses the systemd-run output. If `playpen` detects
that the output is a tty, it will include the `--pty` parameter to
`systemd-run`.

### Using `--` to separate `playpen` options from the command to run

You have to separate the `playpen` options from the command to run with
`--`:

```
$ playpen -q -m 300K -- date --rfc-3339 s
2024-12-14 17:29:40+01:00
```

### More complex example: calling Python

As shown earlier, you can start an interactive Python interpreter:

```
$ playpen -m 50M -q -- python3
Python 3.12.3 (main, Nov  6 2024, 18:32:19) [GCC 13.2.0] on linux
Type "help", "copyright", "credits" or "license" for more information.
>>> print(123)
123
>>> 
```

Simple example of running a python script with a 50 MB memory limit:

```
$ playpen -m 50M -q -- python3 -c "print(123)"
123
```

The `--quiet` flag suppresses the systemd-run wrapper output. This is what
you see if you omit the `--quiet` flag:

```
$ playpen -m 50M -- python3 -c "print(123)"
Running as unit: run-u814.service; invocation ID: d0523f2f13df45968dd05a48000dbb67
Press ^] three times within 1s to disconnect TTY.
123
Finished with result: success
Main processes terminated with: code=exited/status=0
Service runtime: 31ms
CPU time consumed: 26ms
Memory peak: 256.0K
Memory swap peak: 0B
```

The output above is nearly all stderr, which means that the actual
program output, in this case `123`, is on stdout and can therefore
be piped to another program. In the example below, we have our
Python layer emit `123 123`, and then we use `tr` to replace the
space with a `+`:

```
$ playpen -m 50M -- python3 -c "print('123 123')" | tr ' ' '+'
Running as unit: run-u816.service; invocation ID: 36a565c23f024a3e9b26b79d9695f6be
123+123
Finished with result: success
Main processes terminated with: code=exited/status=0
Service runtime: 14ms
CPU time consumed: 14ms
Memory peak: 512.0K
Memory swap peak: 0B
```

Note that the `tr` operated only on the stdout.

The above example has an important difference from the first example: the
message about `Press ^] three times within 1s to disconnect TTY` is not
printed. This is because the `playpen` command is no longer attached to a tty
on its stdout.

### Pipelines

You can use `playpen` in a pipeline.

```python
# add_days.py
import sys
from datetime import datetime as dt
from datetime import timedelta

for line in sys.stdin:
    value = dt.fromisoformat(line.strip())
    output = value + timedelta(days=int(sys.argv[1]))
    print(output.isoformat())
```

Now we can use it in a pipeline:

```
$ echo $(date --rfc-3339 s) \
      | playpen -m 50M -q --  python3 add_days.py 10 \
      | tr '[0-9]' 'X'
XXXX-XX-XXTXX:XX:XX+XX:XX
```

Of course, our script is never going to hit the memory limit, but it's
a good example of how to use `playpen` in a pipeline.


## Dependencies

Playpen requires Linux, systemd, and a running systemd user manager.
`systemd-run` must be on PATH. The broker, `watch` and descriptor transfer
also use `systemctl`.

Additional requirements depend on the feature:

| Feature | System requirements |
|---------|---------------------|
| `playpen watch` | `strace` on PATH and the unified cgroup v2 hierarchy mounted at `/sys/fs/cgroup`. The host must permit tracing child processes with `ptrace`; restrictive containers or security policies may block it. |
| `--profile coding-agent` | systemd **254+** (for `--expand-environment=no`) and GNU coreutils `env` with `-S` support (for `--pass-env`). |
| `--inherit-fd` | Linux Unix-domain sockets with `SCM_RIGHTS` descriptor passing; no additional external tool beyond systemd. |

Install `strace` before using watch mode, for example:

```bash
sudo apt install strace     # Debian / Ubuntu
sudo dnf install strace     # Fedora
```

Python 3 is needed only for the watch probe and live integration tests, not
for watch itself.

## Recipes

### cargo build

Use the `cargo` profile inside a Rust project. This sets 2G memory, 300% CPU, and grants access to `~/.cargo` (for caching and a shared build directory) and `~/.rustup` (for access to the rust toolchain), while the rest of the home directory is hidden by `ProtectHome=tmpfs`.

```
playpen --profile cargo -- cargo build
```

Override the memory limit for a large project:

```
playpen --profile cargo -m 32G -- cargo build
```

### npm install

Use the `npm` profile for Node.js projects. It sets 1G memory, 200% CPU, and grants access to npm/yarn/pnpm caches.

```
playpen --profile npm -- npm install
```

### pytest

Use the `pytest` profile for Python testing. It sets 512M memory, 200% CPU, and grants read-only access to user-installed Python packages.

```
playpen --profile pytest -- pytest
```

### Running an AI coding agent

Use the `coding-agent` profile from your project. It detects common installed
agents and shares their existing state, but does not expose SSH keys or unrelated
home configuration. See [AI Coding Agent Profile](#ai-coding-agent-profile) for
the access boundary and Claude's one-time configuration setup.

```bash
playpen --profile coding-agent -- pi
playpen --profile coding-agent -- codex --no-daemon
playpen --profile coding-agent -- gemini
playpen --profile coding-agent -- agy
# After the documented host setup:
playpen --profile coding-agent -- claude
```

### Interactive shell session

Use the `shell` profile for an interactive terminal session. Home is read-only (all config visible), with write access granted to `~/.local/share`, `~/.cache`, and `~/.local/bin`.

```
playpen --profile shell -- bash
```

## Code Coverage

This project uses [`cargo-llvm-cov`](https://github.com/taiki-e/cargo-llvm-cov) for LLVM source-based code coverage. It measures coverage from both unit tests and integration tests in a single combined report.

### Prerequisites

```bash
cargo install cargo-llvm-cov
```

### Quick commands

Two convenience aliases are defined in `.cargo/config.toml`:

```bash
# Generate lcov.info and print a terminal summary
# (runs all tests under instrumentation, merges results)
cargo coverage

# Generate an HTML report and open it in your browser
# (line-by-line highlighting in target/llvm-cov/html)
cargo coverage-html
```

Both aliases instrument the entire workspace (`--all-features --workspace`), so all unit and integration test coverage is aggregated automatically.

### CI

A GitHub Actions workflow (`.github/workflows/coverage.yml`) generates `lcov.info` on every push/PR to `main` and uploads it as a build artifact.
