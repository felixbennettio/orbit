//! Process lifecycle + JSONL transport for the pi CLI RPC protocol.
//!
//! One `PiClient` owns one `pi --mode rpc` child process:
//! - a **writer thread** drains queued commands onto stdin (JSON lines)
//! - a **reader thread** parses stdout lines into [`Event`]s, forwarding them
//!   to the shared event stream and routing `response` events by `id` to the
//!   `Receiver` each `send_command` returns
//! - a **stderr drain thread** keeps a capped ring of recent stderr lines so a
//!   chatty child can never block on a full pipe
//!
//! The protocol mandates strict LF framing; we use `read_until(b'\n')` on the
//! byte level so U+2028/U+2029 inside JSON strings are never treated as line
//! breaks (`std::io::BufRead::lines` is safe too, but byte-exact is explicit).

use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, Context as _, Result};

use crate::types::{CommandBody, Event};

/// Environment override for the pi binary (default: `pi` on PATH).
pub const PI_BIN_ENV: &str = "PI_BIN";
/// Environment override for the pi *package root* — the directory holding
/// pi's `package.json`. The RPC patcher sets it so its bundled `apply.mjs`
/// scripts skip their own layout-dependent search.
pub const PI_PACKAGE_ROOT_ENV: &str = "PI_PACKAGE_ROOT";
/// The npm package name that identifies a pi install, and the directory it
/// occupies under `node_modules`.
const PI_PACKAGE_NAME: &str = "@earendil-works/pi-coding-agent";
/// Cap on retained stderr lines (dropped oldest first).
const STDERR_RING_CAP: usize = 200;

/// Absolute install locations probed for `pi` when it isn't on `PATH`. `pi` is
/// a Node script installed via Homebrew, so the launcher and `node` both live
/// under these `bin` dirs. A bundled `.app` is launched with a minimal PATH
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), so we probe these to keep packaged
/// builds working without the user exporting anything.
const PI_SEARCH_DIRS: &[&str] = &[
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/opt/local/bin",
    "/usr/bin",
    "/bin",
];
/// Home-relative install dirs probed for `pi` when it isn't on `PATH` or in
/// [`PI_SEARCH_DIRS`]. `pi` ships via npm/pnpm/bun-style installs that put the
/// shim under the user's home (e.g. `~/.local/bin/pi`), which a bundled `.app`
/// never sees on its minimal PATH. Mirrors the onboarding dependency probe.
const HOME_SEARCH_DIRS: &[&str] = &[
    ".local/bin",
    ".volta/bin",
    ".local/share/mise/shims",
    ".asdf/shims",
    "Library/pnpm/bin",
    ".bun/bin",
    ".npm-global/bin",
    // pi's own shim dir; a launcher installed there is on the shell PATH but
    // not a bundled app's.
    ".pi/agent/bin",
    ".yarn/bin",
];
/// Dirs prepended to the child's PATH so `node` (and `pi`) resolve from a
/// bundled app launch.
const PATH_EXTRA_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"];

/// The pi launcher names to probe, most specific first.
///
/// Windows npm installs expose `pi` as a `.cmd`/`.ps1` shim, never a real
/// `pi.exe`, so probing only `pi.exe` can never find a standard npm install.
/// Rust's `Command` runs `.cmd`/`.bat` through the command interpreter itself,
/// so the shim is spawned directly.
#[cfg(windows)]
const PI_BIN_NAMES: &[&str] = &["pi.exe", "pi.cmd", "pi.bat", "pi.ps1"];
#[cfg(not(windows))]
const PI_BIN_NAMES: &[&str] = &["pi"];

pub struct PiClient {
    child: Child,
    managed: bool,
    subagent_status_token: String,
    commands_tx: Sender<Outgoing>,
    events_rx: Receiver<Event>,
    pending: Arc<Mutex<HashMap<String, Sender<Event>>>>,
    stderr_ring: Arc<Mutex<VecDeque<String>>>,
    next_id: std::sync::atomic::AtomicU64,
    /// False once the writer thread has given up on stdin. The child can still
    /// be running, so `try_wait` alone reads as alive forever: commands queue
    /// onto a stdin nobody will ever drain, and the app looks live but deaf
    /// (issue #76).
    writer_alive: Arc<AtomicBool>,
    state_heartbeat: crate::state_heartbeat::StateHeartbeat,
}

struct Outgoing {
    wire: String,
}

impl PiClient {
    /// Spawn `pi --mode rpc` rooted at `workspace_dir`.
    ///
    /// `session_dir: None` uses pi's default storage (`~/.pi/agent/sessions/`)
    /// so sessions created here are the same ones the CLI sees. Pass an
    /// explicit dir to isolate (tests, throwaway demos).
    pub fn spawn(workspace_dir: &Path, session_dir: Option<&Path>) -> Result<Self> {
        Self::spawn_with_bin(&resolve_pi_bin(), workspace_dir, session_dir)
    }

    /// Spawn with extra extension files loaded via pi's `--extension` flag.
    ///
    /// Orbit uses this to load its bundled quota bridge without installing a
    /// package or writing settings: pi discovers the file at startup and the
    /// path travels with the app, so an update can never leave a stale entry
    /// behind in `~/.pi/agent/settings.json`.
    pub fn spawn_with_extensions(
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
    ) -> Result<Self> {
        Self::spawn_with_bin_and_extensions(
            &resolve_pi_bin(),
            workspace_dir,
            session_dir,
            extensions,
        )
    }

    /// Spawn with extra startup flags appended to the fail-closed `--mode rpc
    /// --no-approve` argv. Orbit uses this for the default session model
    /// (`--provider` / `--model`).
    pub fn spawn_with_args(
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        args: &[String],
    ) -> Result<Self> {
        Self::spawn_with_bin_and_args(&resolve_pi_bin(), workspace_dir, session_dir, args)
    }

    /// [`spawn_with_extensions`](Self::spawn_with_extensions) plus extra
    /// startup flags (see [`spawn_with_args`](Self::spawn_with_args)).
    pub fn spawn_with_extensions_and_args(
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
        args: &[String],
    ) -> Result<Self> {
        Self::spawn_inner(
            &resolve_pi_bin(),
            workspace_dir,
            session_dir,
            extensions,
            &[],
            args,
            false,
        )
    }

    /// Spawn with extra extension files **and** process-scoped environment
    /// variables. The variables apply to this child only; they never touch
    /// persisted state or the active session.
    pub fn spawn_with_extensions_and_env(
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
        env: &[(&str, &str)],
    ) -> Result<Self> {
        Self::spawn_inner(
            &resolve_pi_bin(),
            workspace_dir,
            session_dir,
            extensions,
            env,
            &[],
            false,
        )
    }

    /// [`spawn_with_extensions_and_env`](Self::spawn_with_extensions_and_env)
    /// plus extra startup flags — the seam Orbit uses to inject MCP secret
    /// values (`${NAME}` references in `mcp.json`) together with the default
    /// session model. `approve_project` is the caller's explicit project-trust
    /// decision; every convenience wrapper without it fails closed.
    pub fn spawn_with_extensions_and_env_and_args(
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
        env: &[(&str, &str)],
        args: &[String],
        approve_project: bool,
    ) -> Result<Self> {
        Self::spawn_inner(
            &resolve_pi_bin(),
            workspace_dir,
            session_dir,
            extensions,
            env,
            args,
            approve_project,
        )
    }

    /// [`spawn_with_extensions`](Self::spawn_with_extensions) against a
    /// specific executable — the seam the transport tests drive.
    pub fn spawn_with_bin_and_extensions(
        bin: &str,
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
    ) -> Result<Self> {
        Self::spawn_with_bin_and_extensions_and_args(
            bin,
            workspace_dir,
            session_dir,
            extensions,
            &[],
        )
    }

    /// [`spawn_with_bin_and_extensions`](Self::spawn_with_bin_and_extensions)
    /// plus extra startup flags. Test seam for the default session model.
    pub fn spawn_with_bin_and_extensions_and_args(
        bin: &str,
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
        args: &[String],
    ) -> Result<Self> {
        Self::spawn_inner(
            bin,
            workspace_dir,
            session_dir,
            extensions,
            &[],
            args,
            false,
        )
    }

    /// Spawn a specific executable as the RPC server. [`spawn`](Self::spawn)
    /// resolves the real `pi`; this seam lets tests drive the transport with a
    /// scripted server and lets callers target an alternate pi build.
    pub fn spawn_with_bin(
        bin: &str,
        workspace_dir: &Path,
        session_dir: Option<&Path>,
    ) -> Result<Self> {
        Self::spawn_with_bin_and_args(bin, workspace_dir, session_dir, &[])
    }

    /// [`spawn_with_bin`](Self::spawn_with_bin) plus extra startup flags.
    pub fn spawn_with_bin_and_args(
        bin: &str,
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        args: &[String],
    ) -> Result<Self> {
        Self::spawn_inner(bin, workspace_dir, session_dir, &[], &[], args, false)
    }

    fn spawn_inner(
        bin: &str,
        workspace_dir: &Path,
        session_dir: Option<&Path>,
        extensions: &[PathBuf],
        env: &[(&str, &str)],
        extra_args: &[String],
        approve_project: bool,
    ) -> Result<Self> {
        static NEXT_STATUS_TOKEN: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let token = format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            NEXT_STATUS_TOKEN.fetch_add(1, Ordering::Relaxed)
        );
        let mut command = managed_pi_command(bin)?;
        // `--approve` grants *project trust* (load project-local settings,
        // extensions, and skills) — it is not tool-call approval. Only the
        // explicit trust-aware spawn entry point may grant it; every other
        // caller arrives here with `approve_project == false`. The access
        // guard separately confirms tool calls per the active mode.
        let project_trust = if approve_project {
            "--approve"
        } else {
            "--no-approve"
        };
        command
            .args(["--mode", "rpc", project_trust])
            // The default session model lands here (`--provider` / `--model`).
            // Empty for every existing caller, so argv is unchanged unless a
            // default is configured.
            .args(extra_args)
            .env("PI_SKIP_VERSION_CHECK", "1")
            // Augment PATH with Homebrew-style dirs so `node` (required by
            // pi's `#!/usr/bin/env node` shebang) resolves when launched from
            // a bundled `.app`. The resolved pi's own dir is included too, so
            // nvm/volta/mise installs find the `node` sitting beside it.
            .env("PATH", augmented_path(Path::new(bin).parent()))
            .current_dir(workspace_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_console(&mut command);
        if let Some(dir) = session_dir {
            command.arg("--session-dir").arg(dir);
        }
        for extension in extensions {
            command.arg("--extension").arg(extension);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        command.env("ORBIT_SUBAGENT_STATUS_TOKEN", &token);
        Self::start(command, token, bin)
    }

    /// Spawn a remote pi over SSH (see [`crate::remote`]). `ssh_bin` is the ssh
    /// executable; `target` and `launch` are checked and rendered into the
    /// launch script, which installs the guard (and any other extensions)
    /// before it execs pi. With a
    /// `password`, ssh may answer one password prompt through the askpass
    /// helper; without one it never asks (keys and the agent only).
    pub fn spawn_remote_with_bin(
        ssh_bin: &str,
        target: &crate::remote::RemoteTarget,
        launch: &crate::remote::RemoteLaunch<'_>,
        password: Option<crate::remote::SshPassword<'_>>,
    ) -> Result<Self> {
        let script = crate::remote::launch_script(target, launch)?;
        let args = crate::remote::ssh_args(target, &script, password.is_some());
        let mut command = managed_pi_command(ssh_bin)?;
        command
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(password) = password {
            crate::remote::apply_password(&mut command, password);
        }
        hide_console(&mut command);
        Self::start(command, String::new(), ssh_bin)
    }

    /// Spawn `command` and wire its stdio into the writer, reader and stderr
    /// threads. `label` names the executable in spawn errors.
    fn start(mut command: std::process::Command, token: String, label: &str) -> Result<Self> {
        let managed = std::env::var_os("ORBIT_REMOTE_CONTROL_BIN")
            .is_some_and(|path| !path.is_empty() && command.get_program() == path.as_os_str());
        let mut child = command
            .spawn()
            .with_context(|| format!("failed to spawn `{label} --mode rpc`"))?;

        let stdin = child.stdin.take().context("pi stdin unavailable")?;
        let stdout = child.stdout.take().context("pi stdout unavailable")?;
        let stderr = child.stderr.take().context("pi stderr unavailable")?;

        let (commands_tx, commands_rx) = mpsc::channel::<Outgoing>();
        let (events_tx, events_rx) = mpsc::channel::<Event>();
        let pending = Arc::new(Mutex::new(HashMap::<String, Sender<Event>>::new()));
        let stderr_ring: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let writer_alive = Arc::new(AtomicBool::new(true));

        Self::spawn_writer(stdin, commands_rx, &writer_alive, &events_tx);
        Self::spawn_reader(stdout, &events_tx, &pending);
        Self::spawn_stderr_drain(stderr, &stderr_ring);

        Ok(Self {
            child,
            managed,
            subagent_status_token: token,
            commands_tx,
            events_rx,
            pending,
            stderr_ring,
            next_id: std::sync::atomic::AtomicU64::new(1),
            writer_alive,
            state_heartbeat: Default::default(),
        })
    }

    /// Send a command and get the id pi will answer it under, plus the
    /// receiver for that matched `response` event. Callers that must match a
    /// reply to the exact command they sent keep the id.
    pub fn send(&self, body: CommandBody) -> Result<(String, Receiver<Event>)> {
        self.send_with_prefix(body, "")
    }

    pub(crate) fn send_state_heartbeat(&self) -> Result<String> {
        self.send_with_prefix(CommandBody::GetState, crate::state_heartbeat::ID_PREFIX)
            .map(|(id, _)| id)
    }

    fn send_with_prefix(&self, body: CommandBody, prefix: &str) -> Result<(String, Receiver<Event>)> {
        if !self.writer_alive.load(Ordering::Relaxed) {
            return Err(anyhow!("pi is not reading its stdin"));
        }
        let id = format!("{prefix}{}", self.next_id_fetch());
        let command = crate::types::Command::new(id.clone(), body);
        let wire = command.to_wire()?;
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.clone(), tx);
        if let Err(err) = self.commands_tx.send(Outgoing { wire }) {
            // The writer thread is gone; a waiter nobody will ever resolve is a
            // leak, and the child may still look alive for the rest of the run.
            self.forget_pending(&id);
            self.writer_alive.store(false, Ordering::Relaxed);
            return Err(anyhow!("pi process is not running: {err}"));
        }
        Ok((id, rx))
    }

    /// Drop a command's response waiter, e.g. after its write never landed.
    pub(crate) fn forget_pending(&self, id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
    }

    /// Convenience for commands whose response we inspect immediately.
    pub fn send_blocking(&self, body: CommandBody, timeout: std::time::Duration) -> Result<Event> {
        let (_, rx) = self.send(body)?;
        rx.recv_timeout(timeout)
            .map_err(|e| anyhow!("no response within {timeout:?}: {e}"))
    }

    /// The shared stream of all events (responses included).
    pub fn events(&self) -> &Receiver<Event> {
        &self.events_rx
    }

    /// Drain all events currently buffered on the shared stream.
    pub fn drain_events(&self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(event) = self.events_rx.try_recv() {
            out.push(event);
        }
        out
    }

    /// Drain the app-facing event stream and drive the tracked `get_state`
    /// heartbeat. Call on every app tick, including while this client is parked.
    pub fn drain_with_state_heartbeat(&mut self) -> (Vec<Event>, crate::StatePulse) {
        let mut events = self.drain_events();
        let mut heartbeat = std::mem::take(&mut self.state_heartbeat);
        let pulse = heartbeat.tick(self, &mut events, std::time::Instant::now(), std::time::SystemTime::now());
        self.state_heartbeat = heartbeat;
        (events, pulse)
    }

    /// Drain recent stderr lines written by pi.
    pub fn drain_stderr(&self) -> Vec<String> {
        let mut ring = self
            .stderr_ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ring.drain(..).collect()
    }

    /// The most recent stderr lines (newest last), without draining them.
    pub fn recent_stderr(&self, limit: usize) -> Vec<String> {
        let ring = self
            .stderr_ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ring.iter().rev().take(limit).rev().cloned().collect()
    }

    pub fn subagent_status_token(&self) -> &str {
        &self.subagent_status_token
    }

    pub fn child_pid(&self) -> u32 {
        self.child.id()
    }

    /// Explicit stop must terminate the daemon-owned Pi. Ordinary Drop only
    /// disconnects the desktop transport. Call this off the UI thread.
    pub fn stop_process(mut self) {
        if self.managed
            && self.commands_tx.send(Outgoing {
                wire: r#"{"type":"orbit_remote_terminate"}"#.to_owned(),
            }).is_ok()
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }

    /// True while commands sent here can still reach pi: the process is running
    /// **and** the writer thread has not given up on its stdin. Checking only
    /// `try_wait` kept a broken-pipe child reporting alive, so every later
    /// command was written into a stdin nobody read (issue #76).
    pub fn is_alive(&mut self) -> bool {
        self.writer_alive.load(Ordering::Relaxed)
            && self.child.try_wait().map(|s| s.is_none()).unwrap_or(false)
    }

    /// Whether the writer thread can still put bytes on stdin, without
    /// reaping the child. Inspection hook for the dead-stdin tests — it says
    /// nothing about the child itself, so it is not a liveness check; use
    /// [`Self::is_alive`] for that.
    #[doc(hidden)]
    pub fn writer_alive(&self) -> bool {
        self.writer_alive.load(Ordering::Relaxed)
    }

    /// How many sent commands are still waiting for their `response`. A write
    /// that never landed must not leave a waiter behind, so the dead-stdin
    /// test checks this to catch that leak.
    #[doc(hidden)]
    pub fn pending_responses(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn next_id_fetch(&self) -> String {
        let n = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        format!("orbit-{n}-{nanos:x}")
    }

    fn spawn_writer(
        mut stdin: ChildStdin,
        commands_rx: Receiver<Outgoing>,
        writer_alive: &Arc<AtomicBool>,
        events_tx: &Sender<Event>,
    ) {
        let writer_alive = Arc::clone(writer_alive);
        // A stdin nobody will drain again means the session is unreachable even
        // while the child keeps running. Report it as an exit: the reader is
        // blocked in `read_until` on a live process and would never notice, so
        // without this the app holds a zombie it cannot command and offers no
        // way back (issue #76).
        let exit_tx = events_tx.clone();
        thread::Builder::new()
            .name("orbit-pi-writer".into())
            .spawn(move || {
                while let Ok(outgoing) = commands_rx.recv() {
                    if let Err(_err) = write_json_line(&mut stdin, &outgoing.wire) {
                        // Terminal: stdin cannot be written again. Publish that
                        // before exiting, so the app stops offering commands to
                        // a process it can no longer reach.
                        writer_alive.store(false, Ordering::Relaxed);
                        let _ = exit_tx.send(Event::ProcessExited);
                        break;
                    }
                }
            })
            .expect("spawn pi writer thread");
    }

    fn spawn_reader(
        stdout: ChildStdout,
        events_tx: &Sender<Event>,
        pending: &Arc<Mutex<HashMap<String, Sender<Event>>>>,
    ) {
        let events_tx = events_tx.clone();
        // The pending map survives in the client; the reader needs its own Arc.
        let pending = Arc::clone(pending);
        let routed_tx = events_tx.clone();
        thread::Builder::new()
            .name("orbit-pi-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match reader.read_until(b'\n', &mut line) {
                        Ok(0) => break, // EOF — pi exited
                        Ok(_) => {
                            // Strip a single trailing \r per spec (accept \r\n),
                            // then any dangling \n.
                            let mut line = line.as_slice();
                            while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                                line = &line[..line.len() - 1];
                            }
                            if line.is_empty() {
                                continue;
                            }
                            let line = String::from_utf8_lossy(line);
                            let event = Event::parse_line(&line);
                            if let Event::Response { id, .. } = &event {
                                if let Some(tx) = pending
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .remove(id)
                                {
                                    let _ = tx.send(event.clone());
                                }
                            }
                            if let Event::Response { .. } = &event {
                                let _ = routed_tx.send(event);
                            } else {
                                let _ = events_tx.send(event);
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = events_tx.send(Event::ProcessExited);
            })
            .expect("spawn pi reader thread");
    }

    fn spawn_stderr_drain(stderr: ChildStderr, ring: &Arc<Mutex<VecDeque<String>>>) {
        let ring = Arc::clone(ring);
        thread::Builder::new()
            .name("orbit-pi-stderr".into())
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let mut ring = ring.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if ring.len() >= STDERR_RING_CAP {
                        ring.pop_front();
                    }
                    ring.push_back(line);
                }
            })
            .expect("spawn pi stderr thread");
    }

    /// Cancel an `extension_ui_request` the host cannot answer, such as a
    /// custom terminal surface opened by a background session.
    /// pi resolves the extension's pending promise on the *top-level*
    /// `cancelled` flag; nesting it under `value` (as this helper used to)
    /// left the extension waiting and the parked run stuck busy forever.
    pub fn cancel_dialog(&self, id: &str) -> Result<()> {
        let wire =
            serde_json::json!({ "type": "extension_ui_response", "id": id, "cancelled": true });
        self.commands_tx
            .send(Outgoing {
                wire: serde_json::to_string(&wire)?,
            })
            .map_err(|_| anyhow!("pi process is not running"))
    }
}

fn write_json_line(stdin: &mut ChildStdin, line: &str) -> std::io::Result<()> {
    stdin.write_all(line.as_bytes())?;
    stdin.write_all(b"\n")?;
    stdin.flush()
}

impl Drop for PiClient {
    fn drop(&mut self) {
        terminate(&mut self.child);
        // Break the writer thread out of its channel recv; the write to the
        // dead child's stdin errors and the thread exits.
        let _ = self.commands_tx.send(Outgoing {
            wire: String::new(),
        });
    }
}

/// Terminate pi **and what it spawned**.
///
/// `Child::kill` reaches the direct child only, and pi's tool children do not
/// die with it: a pi that stopped answering is usually stuck *because* a tool
/// child (bash, `rg`) owns the work, and that child outlives its parent. Killing
/// the tree is what makes dropping the client a real cancel — without it, taking
/// a stuck pi down would leave the stuck command running behind the fresh
/// process that replaces it.
///
/// Unix keeps the plain kill: pi starts its tool children detached there, so
/// only pi's own shutdown path can reach them.
fn terminate(child: &mut Child) {
    // A child that already exited may have had its pid handed to someone else:
    // the tree walk must never start from a stranger's pid.
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    #[cfg(windows)]
    terminate_tree(child.id());
    #[cfg(not(windows))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Kill pi's whole process tree (Windows).
///
/// The direct child is `cmd.exe` (npm's `pi.cmd` shim), not node, so killing it
/// alone leaves the node under it — the process that is actually stuck, still
/// burning memory and still writing — alive. `taskkill /T` walks down from the
/// pid, and it has to run *while* the tree is there: killing the direct child
/// first would orphan exactly the descendants this exists for.
///
/// The whole call runs on its own thread. `Drop` happens on the UI thread, and
/// neither the tree walk nor the wait for it belongs in a frame. Windows has no
/// zombie to reap either: closing pi's handle is the only cleanup a dropped
/// `Child` owes, so nothing here needs the caller to wait.
#[cfg(windows)]
fn terminate_tree(pid: u32) {
    thread::spawn(move || {
        let mut taskkill = std::process::Command::new("taskkill");
        taskkill
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console(&mut taskkill);
        let _ = taskkill.status();
    });
}

/// Suppress the console window Windows attaches to a console child process
/// started by a GUI-subsystem parent.
///
/// Orbit's release build has no console of its own (`windows_subsystem`), so
/// without `CREATE_NO_WINDOW` every `pi.cmd`, `git`, or `node` it spawns pops
/// its own console window. `.cmd` shims (`pi.cmd`) are run through `cmd.exe`
/// by `std`, which is why the flashing window shows a command prompt. Call
/// this on a [`std::process::Command`] before spawning; it is a no-op on
/// non-Windows targets.
/// Opt in at desktop launch. Preserve the Pi/SSH argv, cwd, and stdio
/// contract so the same RPC reader and Orbit permissions remain in use.
fn managed_pi_command(program: &str) -> Result<std::process::Command> {
    match std::env::var_os("ORBIT_REMOTE_CONTROL_BIN") {
        Some(path) if !path.is_empty() => {
            let path = PathBuf::from(path);
            anyhow::ensure!(path.is_absolute(), "ORBIT_REMOTE_CONTROL_BIN must be an absolute path");
            let mut command = std::process::Command::new(path);
            command.args(["bridge", "--", program]);
            Ok(command)
        }
        _ => Ok(std::process::Command::new(program)),
    }
}

pub fn hide_console(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // `CREATE_NO_WINDOW`: run the child without a visible console.
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// The resolved `pi` executable path, for one-shot subprocesses (e.g. the
/// commit-message generator) that do not go through [`PiClient`].
pub fn pi_binary() -> String {
    resolve_pi_bin()
}

/// Resolve the `pi` executable to spawn.
///
/// `PI_BIN` (if set) wins. Otherwise we look for `pi` on `PATH`, then in the
/// common Homebrew/install dirs, then in the user's home install dirs (npm,
/// pnpm, bun, volta, mise, …), and finally fall back to the bare name so any
/// spawn error still names something meaningful.
fn resolve_pi_bin() -> String {
    pi_bin_candidates()
        .into_iter()
        .next()
        .map(|bin| bin.to_string_lossy().into_owned())
        .unwrap_or_else(|| PI_BIN_NAMES[0].to_string())
}

/// Every plausible `pi` launcher, most-preferred first: `PI_BIN`, then each
/// `PATH` dir, then the platform search dirs. Public so a caller that needs to
/// *inspect* the install (the RPC patcher) can, not just spawn it.
pub fn pi_bin_candidates() -> Vec<PathBuf> {
    let mut bins: Vec<PathBuf> = Vec::new();
    if let Ok(bin) = std::env::var(PI_BIN_ENV) {
        if !bin.is_empty() {
            push_unique(&mut bins, PathBuf::from(bin));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in PI_BIN_NAMES {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    push_unique(&mut bins, candidate);
                }
            }
        }
    }
    for dir in search_dirs() {
        for name in PI_BIN_NAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                push_unique(&mut bins, candidate);
            }
        }
    }
    bins
}

fn push_unique(bins: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !bins.contains(&candidate) {
        bins.push(candidate);
    }
}

/// Resolve the installed pi **package root** — the directory whose
/// `package.json` is named [`PI_PACKAGE_NAME`].
///
/// Both install layouts Orbit sees are handled, on every platform:
///
/// - **npm/pnpm/bun globals** — walk up from the launcher's real path to the
///   enclosing `node_modules/@earendil-works/pi-coding-agent`.
/// - **pi's managed installer** — the launcher is a script at `<agent>/bin/pi`,
///   so the package sits under
///   `<agent>/install/releases/<version>/node_modules/@earendil-works/pi-coding-agent`.
///   `PI_MANAGED_INSTALL_ROOT` and `install/current-version` are honoured.
///
/// `PI_PACKAGE_ROOT` wins when set. Otherwise every candidate launcher is tried
/// (`PI_BIN`, `PATH`, then the platform search dirs), then the managed install
/// roots directly. Callers persist a success so later launches skip the search.
pub fn pi_package_root() -> Result<PathBuf, String> {
    if let Some(root) = env_package_root()? {
        return Ok(root);
    }

    let mut launchers = Vec::new();
    for bin in pi_bin_candidates() {
        if let Some(root) = pi_package_root_from(&bin) {
            return Ok(root);
        }
        launchers.push(bin);
    }
    for install in install_root_candidates() {
        if let Some(root) = managed_package_root(&install) {
            return Ok(root);
        }
    }

    Err(if launchers.is_empty() {
        "pi package not found (no pi on PATH or in the usual install dirs)".to_string()
    } else {
        let looked = launchers
            .iter()
            .take(3)
            .map(|bin| bin.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("pi package not found from {looked}")
    })
}

/// The pi package root for a known path: the root itself, or a `pi` launcher
/// anywhere inside it. `None` when the path is not a pi install. Validates a
/// path saved by a previous launch without trusting it blindly.
pub fn pi_package_root_from(path: &Path) -> Option<PathBuf> {
    if is_pi_package(path) {
        return Some(path.to_path_buf());
    }
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(root) = walk_up_to_package_root(&real) {
        return Some(root);
    }
    // pi's managed launcher: `<agent>/bin/pi` → `<agent>/install/releases/<v>/…`.
    let dir = if real.is_dir() {
        real.as_path()
    } else {
        real.parent()?
    };
    dir.ancestors()
        .take(3)
        .find_map(|ancestor| managed_package_root(&ancestor.join("install")))
}

/// A `PI_PACKAGE_ROOT` value, validated. An explicitly set but invalid path is
/// an error rather than a silent fall-through, so a typo is visible.
fn env_package_root() -> Result<Option<PathBuf>, String> {
    let Some(value) = std::env::var_os(PI_PACKAGE_ROOT_ENV).filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    pi_package_root_from(&path)
        .map(Some)
        .ok_or_else(|| format!("{} is not a pi package root", path.display()))
}

/// Walk up from `start` to a directory whose `package.json` names the pi
/// package. Handles the npm/pnpm/bun global layout.
///
/// Windows npm exposes `pi.cmd` as a *sibling* of `node_modules` rather than a
/// symlink into the package, so each ancestor's own `node_modules` is checked
/// as well as the ancestor itself.
fn walk_up_to_package_root(start: &Path) -> Option<PathBuf> {
    // A path that is not on disk is not a pi install. Without this, any
    // nonexistent `<prefix>/pi` would resolve through `<prefix>/node_modules`
    // on the nested check below.
    if !start.exists() {
        return None;
    }
    let start = if start.is_dir() {
        start
    } else {
        start.parent()?
    };
    let mut dir = start.to_path_buf();
    for _ in 0..12 {
        if is_pi_package(&dir) {
            return Some(dir);
        }
        let nested = dir.join("node_modules").join(PI_PACKAGE_NAME);
        if is_pi_package(&nested) {
            return Some(nested);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

fn is_pi_package(dir: &Path) -> bool {
    fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|value| {
            value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .is_some_and(|name| name == PI_PACKAGE_NAME)
}

/// The package root inside a managed install dir (`…/.pi/agent/install`),
/// preferring the recorded `current-version` and falling back to the newest
/// release still carrying the pi package.
fn managed_package_root(install: &Path) -> Option<PathBuf> {
    let package = |version: &str| {
        install
            .join("releases")
            .join(version)
            .join("node_modules")
            .join(PI_PACKAGE_NAME)
    };
    if let Ok(raw) = fs::read_to_string(install.join("current-version")) {
        let version = raw.trim();
        if !version.is_empty() {
            let root = package(version);
            if is_pi_package(&root) {
                return Some(root);
            }
        }
    }
    let mut versions: Vec<String> = fs::read_dir(install.join("releases"))
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    versions.sort_by_key(|version| version_key(version));
    versions.iter().rev().find_map(|version| {
        let root = package(version);
        is_pi_package(&root).then_some(root)
    })
}

/// Managed-install roots to probe when no launcher could be resolved.
fn install_root_candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(env) = std::env::var_os("PI_MANAGED_INSTALL_ROOT").filter(|value| !value.is_empty())
    {
        roots.push(PathBuf::from(env));
    }
    if let Some(home) = home_dir() {
        let root = home.join(".pi").join("agent").join("install");
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// `1.0.10` sorts after `1.0.9`, unlike a plain string compare.
fn version_key(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse().ok())
        .collect()
}

/// Install dirs probed for `pi` when it isn't on `PATH`: the absolute
/// [`PI_SEARCH_DIRS`], the home-relative [`HOME_SEARCH_DIRS`], and the
/// [`fallback_bin_dirs`] (on Windows, the npm/pnpm/bun global dirs and the
/// registry PATH).
fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = PI_SEARCH_DIRS.iter().map(PathBuf::from).collect();
    if let Some(home) = home_dir() {
        dirs.extend(HOME_SEARCH_DIRS.iter().map(|sub| home.join(sub)));
    }
    dirs.extend(fallback_bin_dirs());
    dirs
}

/// Install dirs a GUI launch may not see on its own `PATH`, beyond the
/// Unix-style dirs every caller already probes. On Windows: the package- and
/// version-manager dirs, then the user's *current* PATH read from the
/// registry. A process keeps the PATH it was launched with, so a tool
/// installed (or a PATH entry added) after Orbit started would otherwise stay
/// invisible to the setup page's Refresh (issue #124). Empty elsewhere.
pub fn fallback_bin_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut dirs = windows_search_dirs();
        dirs.extend(registry_path_dirs());
        dirs
    }
    #[cfg(not(windows))]
    Vec::new()
}

#[cfg(windows)]
fn windows_search_dirs() -> Vec<PathBuf> {
    windows_search_dirs_from(|name| std::env::var_os(name))
}

/// npm and friends put their global launchers under `%APPDATA%` or
/// `%LOCALAPPDATA%` on Windows, none of which appear in [`HOME_SEARCH_DIRS`];
/// Node.js itself lands wherever its Windows installer or package manager
/// puts it. Takes the variable lookup so tests can fake a Windows host.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_search_dirs_from(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let var = |name: &str| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let mut dirs = Vec::new();
    if let Some(appdata) = var("APPDATA") {
        dirs.push(appdata.join("npm"));
    }
    if let Some(local) = var("LOCALAPPDATA") {
        dirs.push(local.join("pnpm"));
        dirs.push(local.join("Volta").join("bin"));
        dirs.push(local.join("Yarn").join("bin"));
        dirs.push(local.join("mise").join("shims"));
        dirs.push(local.join("Programs").join("bun").join("bin"));
    }
    if let Some(profile) = var("USERPROFILE") {
        dirs.push(profile.join(".bun").join("bin"));
        dirs.push(profile.join(".volta").join("bin"));
    }
    // Scoop puts `apps\nodejs\current` itself on the user PATH rather than
    // shimming `node.exe`, for both user and global (`-g`) installs.
    let scoop = var("SCOOP").or_else(|| var("USERPROFILE").map(|p| p.join("scoop")));
    let scoop_global = var("SCOOP_GLOBAL").or_else(|| var("ProgramData").map(|p| p.join("scoop")));
    for root in [scoop, scoop_global].into_iter().flatten() {
        dirs.push(root.join("shims"));
        for app in ["nodejs", "nodejs-lts"] {
            dirs.push(root.join("apps").join(app).join("current"));
        }
    }
    // Chocolatey shims every package's executables into one bin dir.
    let choco =
        var("ChocolateyInstall").or_else(|| var("ProgramData").map(|p| p.join("chocolatey")));
    if let Some(choco) = choco {
        dirs.push(choco.join("bin"));
    }
    // nvm-windows links the active version here; it defaults to the same
    // `Program Files\nodejs` the official installer and winget use.
    if let Some(symlink) = var("NVM_SYMLINK") {
        dirs.push(symlink);
    }
    if let Some(program_files) = var("ProgramFiles") {
        dirs.push(program_files.join("nodejs"));
    }
    // fnm on Windows keeps `node.exe` directly in each version's
    // `installation` dir, with no `bin` beneath it.
    let fnm = var("FNM_DIR").or_else(|| var("APPDATA").map(|p| p.join("fnm")));
    if let Some(fnm) = fnm {
        dirs.extend(newest_version_bin(
            &fnm.join("node-versions"),
            Path::new("installation"),
        ));
    }
    dirs
}

/// The machine and user `Path` as the registry holds them *now*, system
/// first as Windows builds a new process's PATH. `%VAR%` references are
/// expanded against the process environment, then against the registry's own
/// variables — one a package manager just added (Scoop's `SCOOP`) is not in
/// a process environment that predates it.
#[cfg(windows)]
fn registry_path_dirs() -> Vec<PathBuf> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    const SYSTEM_ENVIRONMENT: &str =
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    let system = LOCAL_MACHINE.open(SYSTEM_ENVIRONMENT).ok();
    let user = CURRENT_USER.open("Environment").ok();
    let lookup = |name: &str| {
        std::env::var(name)
            .ok()
            .or_else(|| user.as_ref()?.get_string(name).ok())
            .or_else(|| system.as_ref()?.get_string(name).ok())
    };
    [system.as_ref(), user.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|key| key.get_string("Path").ok())
        .flat_map(|raw| std::env::split_paths(&expand_env_refs(&raw, lookup)).collect::<Vec<_>>())
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect()
}

/// Expand `%NAME%` references the way Windows expands a `REG_EXPAND_SZ`
/// value. An unknown name, an empty `%%` or an unpaired `%` is kept as
/// written.
#[cfg_attr(not(windows), allow(dead_code))]
fn expand_env_refs(value: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut expanded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        expanded.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            expanded.push_str(&rest[start..]);
            return expanded;
        };
        let name = &after[..end];
        match (!name.is_empty()).then(|| lookup(name)).flatten() {
            Some(found) => expanded.push_str(&found),
            None => expanded.push_str(&rest[start..start + end + 2]),
        }
        rest = &after[end + 1..];
    }
    expanded.push_str(rest);
    expanded
}

/// The user's home directory (`HOME`, falling back to `USERPROFILE`).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
}

/// The PATH handed to a pi child: the resolved binary's dir plus common
/// install dirs prepended to whatever PATH the parent process has. Public so
/// every direct pi spawn (updater, version probe) resolves `node` from a
/// bundled `.app`, not just the RPC session.
pub fn augmented_path(bin_dir: Option<&Path>) -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = bin_dir {
        if !dir.as_os_str().is_empty() {
            dirs.push(dir.to_path_buf());
        }
    }
    dirs.extend(PATH_EXTRA_DIRS.iter().map(PathBuf::from));
    if let Some(home) = home_dir() {
        dirs.extend(home_bin_dirs(&home));
    }
    #[cfg(windows)]
    dirs.extend(windows_search_dirs());
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    // Last, so the PATH the app was launched with keeps precedence: a `node`
    // added to the user PATH since then (Scoop, issue #124) still resolves.
    #[cfg(windows)]
    dirs.extend(registry_path_dirs());
    std::env::join_paths(dirs).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

/// The home-relative dirs a GUI launch cannot see: the same install dirs
/// [`pi_bin_candidates`] probes, plus the `node` a version manager keeps
/// outside `PATH`. pi's launcher ends in `#!/usr/bin/env node`, so a child
/// PATH without one of these dies with `env: node: No such file or
/// directory` — instantly, and with nothing on stdout (issue #81).
fn home_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = HOME_SEARCH_DIRS.iter().map(|sub| home.join(sub)).collect();
    // pi's managed installer ships its own node. Its launcher prepends that
    // dir itself, but every other pi invocation (update, mcp probe, patches)
    // needs it on PATH too.
    dirs.push(home.join(".local/share/pi-node/current/bin"));
    // nvm and fnm keep node under a version directory, not a stable path.
    // Newest first: an old node cannot run a current pi.
    dirs.extend(newest_version_bin(
        &home.join(".nvm/versions/node"),
        Path::new("bin"),
    ));
    for root in [
        home.join("Library/Application Support/fnm/node-versions"),
        home.join(".local/share/fnm/node-versions"),
    ] {
        dirs.extend(newest_version_bin(&root, Path::new("installation/bin")));
    }
    dirs.retain(|dir| dir.is_dir());
    dirs
}

/// The `bin` dir of the newest version under a version-manager root, when the
/// root exists. Versions are compared numerically: lexically `v9` sorts above
/// `v24`.
fn newest_version_bin(root: &Path, suffix: &Path) -> Option<PathBuf> {
    let mut newest: Option<(Vec<u64>, PathBuf)> = None;
    for entry in fs::read_dir(root).ok()?.flatten() {
        let version = version_key(&entry.file_name().to_string_lossy());
        if version.is_empty() {
            continue;
        }
        let dir = entry.path().join(suffix);
        if !dir.is_dir() {
            continue;
        }
        if newest.as_ref().is_none_or(|(best, _)| version > *best) {
            newest = Some((version, dir));
        }
    }
    newest.map(|(_, dir)| dir)
}

#[cfg(test)]
mod augmented_path_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_home() -> PathBuf {
        let unique = format!(
            "orbit-rpc-home-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let home = std::env::temp_dir().join(unique);
        fs::create_dir_all(&home).unwrap();
        home
    }

    /// A bundled `.app` cannot see nvm/fnm: their node lives under a version
    /// dir no `PATH` entry points at. pi's launcher is `#!/usr/bin/env node`,
    /// so the child PATH has to carry the newest one or pi dies before it can
    /// say why (issue #81).
    #[test]
    fn the_node_a_version_manager_hides_is_on_the_path() {
        let home = scratch_home();
        for version in ["v9.11.2", "v24.1.0"] {
            fs::create_dir_all(home.join(".nvm/versions/node").join(version).join("bin")).unwrap();
        }
        fs::create_dir_all(
            home.join("Library/Application Support/fnm/node-versions/v22.4.1/installation/bin"),
        )
        .unwrap();

        let dirs = home_bin_dirs(&home);
        assert!(
            dirs.contains(&home.join(".nvm/versions/node/v24.1.0/bin")),
            "the newest nvm node is offered: {dirs:?}"
        );
        assert!(
            !dirs.contains(&home.join(".nvm/versions/node/v9.11.2/bin")),
            "v9 sorts above v24 lexically but must not win: {dirs:?}"
        );
        assert!(dirs.contains(
            &home.join("Library/Application Support/fnm/node-versions/v22.4.1/installation/bin")
        ));
        let _ = fs::remove_dir_all(&home);
    }

    /// A Scoop Node.js is never shimmed: Scoop puts `apps\nodejs\current` on
    /// the user PATH instead, which a GUI launch may not have (issue #124).
    /// Chocolatey, the official installer and fnm each have their own dir.
    #[test]
    fn windows_node_installs_are_searched() {
        let home = scratch_home();
        let fnm = home.join("fnm/node-versions");
        for version in ["v20.11.0", "v26.13.1"] {
            fs::create_dir_all(fnm.join(version).join("installation")).unwrap();
        }
        let profile = PathBuf::from(r"C:\Users\me");
        let program_data = PathBuf::from(r"C:\ProgramData");
        let vars = |name: &str| -> Option<OsString> {
            match name {
                "USERPROFILE" => Some(profile.clone().into()),
                "ProgramData" => Some(program_data.clone().into()),
                "ProgramFiles" => Some(r"C:\Program Files".into()),
                "FNM_DIR" => Some(home.join("fnm").into()),
                // Set but empty is the same as unset.
                "SCOOP_GLOBAL" => Some(OsString::new()),
                _ => None,
            }
        };
        let dirs = windows_search_dirs_from(vars);
        for expected in [
            profile
                .join("scoop")
                .join("apps")
                .join("nodejs")
                .join("current"),
            profile
                .join("scoop")
                .join("apps")
                .join("nodejs-lts")
                .join("current"),
            profile.join("scoop").join("shims"),
            program_data
                .join("scoop")
                .join("apps")
                .join("nodejs")
                .join("current"),
            program_data.join("chocolatey").join("bin"),
            PathBuf::from(r"C:\Program Files").join("nodejs"),
            fnm.join("v26.13.1").join("installation"),
        ] {
            assert!(dirs.contains(&expected), "{expected:?} missing: {dirs:?}");
        }
        assert!(!dirs.contains(&fnm.join("v20.11.0").join("installation")));

        // An explicit `SCOOP` root replaces the default under the profile.
        let custom =
            |name: &str| -> Option<OsString> { (name == "SCOOP").then(|| r"D:\scoop".into()) };
        let dirs = windows_search_dirs_from(custom);
        assert!(dirs.contains(
            &PathBuf::from(r"D:\scoop")
                .join("apps")
                .join("nodejs")
                .join("current")
        ));
        assert!(
            !dirs.iter().any(|dir| dir.starts_with(&profile)),
            "{dirs:?}"
        );
        let _ = fs::remove_dir_all(&home);
    }

    /// Registry PATH entries are `REG_EXPAND_SZ`: `%SCOOP%` and friends have
    /// to be expanded before a dir can be probed, and anything unresolvable
    /// is kept verbatim rather than silently mangled.
    #[test]
    fn env_refs_expand_like_windows() {
        let lookup = |name: &str| match name {
            "SCOOP" => Some(r"C:\Users\me\scoop".to_string()),
            "SystemRoot" => Some(r"C:\Windows".to_string()),
            _ => None,
        };
        assert_eq!(
            expand_env_refs(r"%SCOOP%\apps\nodejs\current;%SystemRoot%\system32", lookup),
            r"C:\Users\me\scoop\apps\nodejs\current;C:\Windows\system32"
        );
        assert_eq!(
            expand_env_refs(r"%MISSING%\bin;%SCOOP%\shims", lookup),
            r"%MISSING%\bin;C:\Users\me\scoop\shims"
        );
        assert_eq!(expand_env_refs("100%", lookup), "100%");
        assert_eq!(expand_env_refs("a%%b", lookup), "a%%b");
        assert_eq!(expand_env_refs(r"C:\plain", lookup), r"C:\plain");
    }

    /// Only real dirs go on a child's PATH, and a home with no version
    /// manager is not an error.
    #[test]
    fn absent_install_dirs_are_skipped() {
        let home = scratch_home();
        assert!(home_bin_dirs(&home).is_empty());
        let _ = fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod tmp_resolve_probe {
    use super::*;
    #[test]
    fn tmp_probe_resolve() {
        println!("PI_BIN_NAMES = {PI_BIN_NAMES:?}");
        println!("candidates = {:?}", pi_bin_candidates());
        println!("resolved = {}", resolve_pi_bin());
        println!("package_root = {:?}", pi_package_root());
    }
}

#[cfg(test)]
mod package_root_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_dir() -> PathBuf {
        let unique = format!(
            "orbit-rpc-package-root-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_pi_package(root: &Path) {
        fs::create_dir_all(root.join("dist").join("bundle")).unwrap();
        fs::write(
            root.join("package.json"),
            format!(r#"{{"name":"{PI_PACKAGE_NAME}","version":"0.0.0"}}"#),
        )
        .unwrap();
        fs::write(
            root.join("dist").join("bundle").join("cli.js"),
            "#!/usr/bin/env node",
        )
        .unwrap();
    }

    #[test]
    fn walks_up_to_an_npm_global_package() {
        let dir = scratch_dir();
        let root = dir
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-coding-agent");
        write_pi_package(&root);
        let bin = root.join("dist").join("bundle").join("cli.js");

        assert_eq!(
            pi_package_root_from(&bin),
            Some(fs::canonicalize(&root).unwrap())
        );
        assert_eq!(pi_package_root_from(&dir.join("missing")), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn resolves_a_managed_install_from_its_launcher() {
        // pi's managed layout: the launcher at <agent>/bin/pi is a script, not
        // inside node_modules, so the package is only reachable via
        // <agent>/install/current-version.
        let dir = scratch_dir();
        let agent = dir.join("agent");
        let bin = agent.join("bin").join("pi");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();

        let root = agent
            .join("install")
            .join("releases")
            .join("1.0.4")
            .join("node_modules")
            .join(PI_PACKAGE_NAME);
        write_pi_package(&root);
        fs::write(agent.join("install").join("current-version"), "1.0.4\n").unwrap();

        assert_eq!(
            pi_package_root_from(&bin),
            Some(fs::canonicalize(&root).unwrap())
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn managed_uses_current_version_then_newest_release() {
        let dir = scratch_dir();
        let install = dir.join("install");
        fs::create_dir_all(&install).unwrap();
        let install = fs::canonicalize(&install).unwrap();
        let root = |version: &str| {
            install
                .join("releases")
                .join(version)
                .join("node_modules")
                .join(PI_PACKAGE_NAME)
        };
        write_pi_package(&root("1.0.3"));
        write_pi_package(&root("1.0.10"));

        // No current-version: the newest release wins, compared numerically so
        // `1.0.10` beats `1.0.9` rather than sorting as a string.
        assert_eq!(managed_package_root(&install), Some(root("1.0.10")));

        // current-version wins when present.
        fs::write(install.join("current-version"), "1.0.3").unwrap();
        assert_eq!(managed_package_root(&install), Some(root("1.0.3")));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn version_key_orders_numerically() {
        let mut versions = vec![
            "1.0.9".to_string(),
            "1.0.10".to_string(),
            "1.0.2".to_string(),
        ];
        versions.sort_by_key(|version| version_key(version));
        assert_eq!(versions, vec!["1.0.2", "1.0.9", "1.0.10"]);
    }
}
