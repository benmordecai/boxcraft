//! Bounded, one-request protocol behind OS-owned SSH authentication.
use boxcraft_engine::{Control, Host, Machine, MachineId, Manager, Passthrough, Status};
pub use boxcraft_remote::{
    BackendStatus, Capabilities, HostReport, MAX_REPLY, MAX_REQUEST, MachineStatus, Operation, PROTOCOL_VERSION, Power,
    RemoteControl, Reply, Request, ServerHost,
};
use craft_jsonrpc::{LineError, read_line};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    str::FromStr,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub mod pve;

pub fn power_control(power: Power, confirm: bool) -> Result<Control, &'static str> {
    power.validate(confirm)?;
    Ok(match power {
        Power::Pause => Control::Pause,
        Power::Resume => Control::Resume,
        Power::Shutdown => Control::Shutdown,
        Power::Off => Control::PowerOff,
        Power::Reset => Control::Reset,
    })
}

const VERSION: u16 = PROTOCOL_VERSION;
const SUBSYSTEM: &str = "boxcraft-provider";
const TIMEOUT: Duration = Duration::from_secs(45);
type Error = Box<dyn std::error::Error>;

#[derive(Clone)]
pub struct Destination(String);

impl Destination {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Destination {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        // A host name/IP or trusted local SSH alias, never an option or a URI.
        let (user, host) = value.rsplit_once('@').map_or((None, value), |(u, h)| (Some(u), h));
        let valid_user = |s: &str| {
            !s.is_empty() && !s.starts_with('-') && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        };
        let valid_host = !host.is_empty()
            && !host.starts_with('-')
            && host.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.:-[]".contains(&c));
        if value.len() <= 255 && user.is_none_or(valid_user) && valid_host {
            Ok(Self(value.to_owned()))
        } else {
            Err("Supply an SSH hostname, IP, or config alias, optionally preceded by user@.")
        }
    }
}

fn frame(input: &mut impl BufRead, max: usize) -> Result<Vec<u8>, Error> {
    match read_line(input, max) {
        Ok(Some(line)) => Ok(line),
        Ok(None) => Err("The connection closed without a provider answer".into()),
        Err(LineError::TooLong) => Err("Provider protocol message exceeds the size limit".into()),
        Err(LineError::Io(err)) => Err(err.into()),
    }
}

fn write_frame(output: &mut impl Write, value: &impl Serialize, max: usize) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(value)?;
    if bytes.len() >= max {
        return Err("Provider protocol message exceeds the size limit".into());
    }
    bytes.push(b'\n');
    output.write_all(&bytes)?;
    output.flush()?;
    Ok(())
}

pub fn request(destination: &Destination, ssh_config: Option<&Path>, operation: Operation) -> Result<Value, Error> {
    if let Operation::Power { action, confirm, .. } = &operation {
        power_control(*action, *confirm)?;
    }
    let mut command = Command::new("ssh");
    if let Some(config) = ssh_config {
        command.arg("-F").arg(config);
    }
    command.args([
        "-T",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oClearAllForwardings=yes",
        "-oForwardAgent=no",
        "-oForwardX11=no",
        "-oControlMaster=no",
        "-oControlPath=none",
        "-oPermitLocalCommand=no",
        "-oRemoteCommand=none",
        "-oConnectTimeout=10",
        "-oServerAliveInterval=10",
        "-oServerAliveCountMax=2",
        "-s",
        "--",
        &destination.0,
        SUBSYSTEM,
    ]);
    transact_client(&mut command, destination.as_str(), operation, TIMEOUT)
}

/// Why a remote request failed, as far as SSH's exit status and its own messages tell. Nothing is
/// probed to find out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// SSH did not reach the host or was not let in. Nothing ran there.
    Connect(Connect),
    /// SSH connected, but the host refused the BoxCraft provider subsystem.
    NoSubsystem,
    /// SSH connected, but the host's shell has no such command (its exit status 127).
    NoCommand,
    /// SSH connected, and the host has neither the provider nor `pvesh`.
    NoProvider,
    /// The far side answered or ran, and failed.
    Other,
}

/// The SSH client's own reason for not connecting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connect {
    UnknownHost,
    Refused,
    HostKey,
    PermissionDenied,
    TimedOut,
    Unknown,
}

/// OpenSSH exits with 255 for its own errors, and the far shell with 127 for a missing command.
/// Within a 255, the client's own wording tells a refused subsystem from a failed connection.
pub fn classify(code: Option<i32>, stderr: &str) -> Failure {
    let says = |text: &str| stderr.contains(text);
    match code {
        Some(127) => Failure::NoCommand,
        Some(255) if says("subsystem request failed") => Failure::NoSubsystem,
        Some(255) => Failure::Connect(if says("Could not resolve hostname") {
            Connect::UnknownHost
        } else if says("Connection refused") {
            Connect::Refused
        } else if says("Host key verification failed") || says("HOST IDENTIFICATION HAS CHANGED") {
            Connect::HostKey
        } else if says("Permission denied") {
            Connect::PermissionDenied
        } else if says("timed out") {
            Connect::TimedOut
        } else {
            Connect::Unknown
        }),
        _ => Failure::Other,
    }
}

/// A failed remote request: one plain message, and what SSH and the far shell wrote to stderr
/// kept apart for diagnostics.
#[derive(Debug)]
pub struct RemoteError {
    pub failure: Failure,
    message: String,
    diagnostics: String,
}

impl RemoteError {
    pub(crate) fn new(failure: Failure, destination: &str, fallback: String, diagnostics: String) -> Self {
        let message = match failure {
            Failure::Connect(reason) => match reason {
                Connect::UnknownHost => {
                    format!("SSH could not find a host named {destination}. Check the name or SSH alias.")
                }
                Connect::Refused => format!(
                    "{destination} refused the SSH connection. Check that its SSH server runs and the port is right."
                ),
                Connect::HostKey => format!(
                    "SSH could not verify the host key of {destination}. Check its fingerprint through a trusted channel and add it to your known hosts."
                ),
                Connect::PermissionDenied => format!(
                    "{destination} did not accept the SSH login (permission denied). Check the account and key in your SSH configuration."
                ),
                Connect::TimedOut => format!("The SSH connection to {destination} timed out."),
                Connect::Unknown => format!("SSH could not connect to {destination}."),
            },
            Failure::NoProvider => format!(
                "{destination} has no BoxCraft provider. Register the boxcraft-provider subsystem on it: see Set up the host in docs/REMOTE.md."
            ),
            Failure::NoSubsystem | Failure::NoCommand | Failure::Other => fallback,
        };
        Self { failure, message, diagnostics }
    }

    /// What SSH and the far shell wrote to stderr, for a diagnostics view. May be empty.
    pub fn diagnostics(&self) -> &str {
        &self.diagnostics
    }
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RemoteError {}

/// The failure kind of an error from this crate, if SSH or the far side gave one.
pub fn failure(error: &(dyn std::error::Error + 'static)) -> Option<Failure> {
    error.downcast_ref::<RemoteError>().map(|error| error.failure)
}

/// What SSH and the far shell wrote to stderr for this error, if anything.
pub fn diagnostics<'a>(error: &'a (dyn std::error::Error + 'static)) -> &'a str {
    error.downcast_ref::<RemoteError>().map_or("", RemoteError::diagnostics)
}

const MAX_STDERR: u64 = 16 * 1024;

/// Read a child's stderr to its end on a thread of its own, keeping the first part.
pub(crate) fn capture_stderr(stderr: Option<std::process::ChildStderr>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::sync_channel(1);
    if let Some(mut stderr) = stderr {
        let _ = thread::Builder::new().spawn(move || {
            let mut kept = Vec::new();
            let _ = io::Read::read_to_end(&mut io::Read::take(&mut stderr, MAX_STDERR), &mut kept);
            // Keep draining, so a talkative far side never blocks on a full pipe.
            let _ = io::copy(&mut stderr, &mut io::sink());
            let _ = sender.send(String::from_utf8_lossy(&kept).trim().to_owned());
        });
    }
    receiver
}

/// The captured stderr once the child has exited. A process the child left behind may hold the
/// pipe open, so this waits only briefly.
pub(crate) fn collected(stderr: &mpsc::Receiver<String>) -> String {
    stderr.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
}

/// Ask for BoxCraft's provider first. Only when SSH connected and that did not answer, ask whether
/// the host is a `pvesh` node. A host SSH cannot reach is not asked twice.
pub fn provider_or_node<T>(
    destination: &Destination,
    ssh_config: Option<&Path>,
    provider: impl FnOnce() -> Result<T, Error>,
    node: impl FnOnce(pve::Node) -> Result<T, Error>,
) -> Result<T, Error> {
    let first = match provider() {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if matches!(failure(&*first), Some(Failure::Connect(_))) {
        return Err(first);
    }
    let second = match pve::Node::probe(destination, ssh_config).and_then(node) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    Err(neither(destination.as_str(), first, second))
}

fn neither(destination: &str, first: Error, second: Error) -> Error {
    let diagnostics = [diagnostics(&*first), diagnostics(&*second)]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let kind = match (failure(&*first), failure(&*second)) {
        // The connection failed between the two requests.
        (_, Some(Failure::Connect(_))) => return second,
        (Some(Failure::NoSubsystem), Some(Failure::NoCommand)) => Failure::NoProvider,
        _ => Failure::Other,
    };
    let fallback = if failure(&*first) == Some(Failure::NoSubsystem) {
        format!("{destination} has no BoxCraft provider, and it did not answer as a pvesh node: {second}")
    } else {
        format!(
            "The BoxCraft provider on {destination} did not answer ({first}), and the host did not answer as a pvesh node ({second})."
        )
    };
    Box::new(RemoteError::new(kind, destination, fallback, diagnostics))
}

/// What a host turned out to be when asked. Never inferred from its name.
pub enum Remote {
    /// BoxCraft's own provider answered.
    Provider(HostReport, Vec<Machine>),
    /// No BoxCraft provider, but the host answered `pvesh get /version`.
    Node(pve::Node, Vec<pve::NodeMachine>),
}

/// Ask for BoxCraft's provider first, as before. Only when that is refused, ask whether the host is
/// a `pvesh` node. Both probes are read-only.
pub fn detect(destination: &Destination, ssh_config: Option<&Path>) -> Result<Remote, Error> {
    let provider = || -> Result<Remote, Error> {
        let host = serde_json::from_value(request(destination, ssh_config, Operation::Host {})?)?;
        let machines = serde_json::from_value(request(destination, ssh_config, Operation::List {})?)?;
        Ok(Remote::Provider(host, machines))
    };
    provider_or_node(destination, ssh_config, provider, |node| {
        let machines = node.list()?;
        Ok(Remote::Node(node, machines))
    })
}

pub fn machine_status(destination: &Destination, id: MachineId) -> Result<MachineStatus, Error> {
    let reply: MachineStatus = serde_json::from_value(request(destination, None, Operation::Status { id })?)?;
    if reply.id != id {
        return Err("Provider returned state for another machine".into());
    }
    Ok(reply)
}

/// Make exactly one control request over SSH. A lost reply does not imply that the command failed.
pub fn send_control(control: RemoteControl, destination: &Destination, id: MachineId) -> Result<(), Error> {
    let reply = request(destination, None, control.operation(id))?;
    if reply.get("id") != Some(&json!(id)) {
        return Err("Provider acknowledged a different machine".into());
    }
    Ok(())
}

/// Wait for the child to exit until `until`, then stop it. `None` when it had to be stopped.
pub(crate) fn exited(child: &mut std::process::Child, until: Instant) -> io::Result<Option<std::process::ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        thread::sleep(left.min(Duration::from_millis(10)));
    }
}

fn transact_client(
    command: &mut Command,
    destination: &str,
    operation: Operation,
    timeout: Duration,
) -> Result<Value, Error> {
    let deadline = Instant::now() + timeout;
    let mut ssh = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stderr = capture_stderr(ssh.stderr.take());
    let mut input = ssh.stdin.take().expect("piped SSH input");
    let stdout = ssh.stdout.take().expect("piped SSH output");
    let (sender, receiver) = mpsc::sync_channel(1);
    let timeout_message = "SSH provider request timed out. Check guest status before retrying a control.";
    let worker = thread::Builder::new().spawn(move || {
        let result = (|| -> Result<Reply, Error> {
            write_frame(&mut input, &Request { version: VERSION, command: operation }, MAX_REQUEST)?;
            drop(input);
            let mut output = BufReader::new(stdout);
            let reply = serde_json::from_slice(&frame(&mut output, MAX_REPLY)?)?;
            if !output.fill_buf()?.is_empty() {
                return Err("Unexpected extra output from the provider".into());
            }
            Ok(reply)
        })();
        let _ = sender.send(result.map_err(|error| error.to_string()));
    });
    let read = match worker {
        Ok(_) => {
            receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => timeout_message.to_owned(),
                mpsc::RecvTimeoutError::Disconnected => "SSH provider response reader failed".to_owned(),
            })
        }
        Err(error) => Err(error.to_string()),
    };
    let reply = match read {
        Ok(reply) => reply,
        Err(error) => {
            // Do not retry. Closing this SSH connection cannot undo a remote mutation.
            let _ = ssh.kill();
            let _ = ssh.wait();
            return Err(error.into());
        }
    };
    // EOF alone does not guarantee that the SSH child exited. A connection that ended without an
    // answer is SSH exiting, and its exit status tells why: give it a moment, not the whole deadline.
    let until = if reply.is_ok() { deadline } else { deadline.min(Instant::now() + Duration::from_secs(2)) };
    let Some(status) = exited(&mut ssh, until)? else {
        return Err(reply.err().unwrap_or_else(|| timeout_message.to_owned()).into());
    };
    if !status.success() {
        let stderr = collected(&stderr);
        let failure = classify(status.code(), &stderr);
        let fallback = match reply {
            Err(error) => error,
            Ok(_) => format!("The BoxCraft provider on {destination} ended with an error."),
        };
        let failure =
            if matches!(failure, Failure::Connect(_) | Failure::NoSubsystem) { failure } else { Failure::Other };
        return Err(RemoteError::new(failure, destination, fallback, stderr).into());
    }
    let reply = reply?;
    if reply.version != VERSION {
        return Err("Unsupported provider protocol version".into());
    }
    reply.result.map_err(Into::into)
}

pub fn serve(library: Option<PathBuf>, allow_power: bool) -> Result<(), Error> {
    exchange(library, allow_power, &mut io::stdin().lock(), &mut io::stdout().lock())
}

fn exchange(
    library: Option<PathBuf>,
    allow_power: bool,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<(), Error> {
    let result = (|| -> Result<Value, Error> {
        let req: Request = serde_json::from_slice(&frame(input, MAX_REQUEST)?)?;
        if req.version != VERSION {
            return Err("Unsupported provider protocol version".into());
        }
        execute(req.command, library, allow_power)
    })();
    let mut reply = Reply { version: VERSION, result: result.map_err(|err| err.to_string()) };
    if serde_json::to_vec(&reply)?.len() >= MAX_REPLY {
        reply.result = Err("Provider reply is too large; use a smaller server inventory.".into());
    }
    write_frame(output, &reply, MAX_REPLY)
}

pub fn execute(operation: Operation, library: Option<PathBuf>, allow_power: bool) -> Result<Value, Error> {
    let headless_power = cfg!(all(target_os = "linux", target_arch = "x86_64"));
    let managed_state = headless_power || cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let power_enabled = headless_power && allow_power;
    match operation {
        Operation::Host {} => {
            let host = Host::probe();
            let start_from_disk = power_enabled && matches!(host.status, Status::Available { .. });
            Ok(json!({
                "host": host,
                "operations": {
                    "list": true, "status": true, "managed_state": managed_state,
                    "start_from_disk": start_from_disk, "power": power_enabled, "interactive_console": false
                },
            }))
        }
        Operation::List {} => Ok(json!(Manager::open(library)?.machines())),
        Operation::Status { id } => {
            let manager = Manager::open(library)?;
            let machine = manager.get(id)?;
            let state = if managed_state { Some(manager.machine_state(id)?) } else { None };
            Ok(json!({"id": id, "state": state, "install": manager.install_state(id), "disk": machine.disk }))
        }
        Operation::Start { .. } | Operation::Power { .. } if !power_enabled => {
            Err("Remote power is not enabled on this server or supported by its host backend.".into())
        }
        Operation::Start { id } => {
            let manager = Manager::open(library)?;
            let _session = manager.start(id, None, &Passthrough::default())?;
            Ok(json!({"id": id, "state": manager.machine_state(id)?}))
        }
        Operation::Power { id, action, confirm } => {
            let control = power_control(action, confirm)?;
            Manager::open(library)?.control(id, control.clone())?;
            Ok(json!({"id": id, "requested": format!("{control:?}")}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transact(library: Option<PathBuf>, allow_power: bool, bytes: &[u8]) -> Reply {
        let mut input = bytes;
        let mut output = Vec::new();
        exchange(library, allow_power, &mut input, &mut output).unwrap();
        serde_json::from_slice(&output).unwrap()
    }

    fn operation(library: Option<PathBuf>, allow_power: bool, operation: Operation) -> Result<Value, String> {
        let bytes = serde_json::to_vec(&Request { version: VERSION, command: operation }).unwrap();
        let reply = transact(library, allow_power, &bytes);
        assert_eq!(reply.version, VERSION);
        reply.result
    }

    #[test]
    fn ssh_destinations_cannot_be_options_or_shell_arguments() {
        for name in ["boxcraft-lab", "builder@192.0.2.4", "builder@[2001:db8::4]"] {
            assert!(name.parse::<Destination>().is_ok(), "{name}");
        }
        for name in ["-oProxyCommand=x", "user@-p22", "a b", "a;ls", "a@b@c", "ssh://host", "a%h", "user\n@host"] {
            assert!(name.parse::<Destination>().is_err(), "{name}");
        }
    }

    #[test]
    fn server_reports_its_platform_and_reads_only_its_selected_inventory() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("library.json");
        let mut manager = Manager::open(Some(path.clone())).unwrap();
        let id =
            manager.create(boxcraft_engine::Definition { name: "Test guest".into(), ..Default::default() }).unwrap();
        let use_library = || Some(path.clone());
        let host = operation(use_library(), false, Operation::Host {}).unwrap();
        assert_eq!(host["host"]["os"], std::env::consts::OS);
        assert_eq!(host["operations"]["power"], false);
        assert_eq!(host["operations"]["interactive_console"], false);
        let list = operation(use_library(), false, Operation::List {}).unwrap();
        assert_eq!(list[0]["id"], json!(id));
        let status = operation(use_library(), false, Operation::Status { id }).unwrap();
        assert_eq!(status["id"], json!(id));
        assert_eq!(status["disk"], Value::Null);
        if host["operations"]["managed_state"] == true {
            assert_eq!(status["state"], "off");
        } else {
            assert_eq!(status["state"], Value::Null);
        }
        if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            let host = operation(use_library(), true, Operation::Host {}).unwrap();
            assert_eq!(host["operations"]["start_from_disk"], false);
        }
        assert!(operation(use_library(), false, Operation::Status { id: MachineId::new_v4() }).is_err());
        assert!(operation(use_library(), false, Operation::Start { id }).unwrap_err().contains("not enabled"));
        assert!(
            operation(use_library(), false, Operation::Power { id, action: Power::Off, confirm: true })
                .unwrap_err()
                .contains("not enabled")
        );
    }

    #[cfg(unix)]
    #[test]
    fn stalls_before_eof_or_process_exit_are_bounded() {
        for script in [
            "cat >/dev/null; exec sleep 10",
            "cat >/dev/null; printf '{\"version\":1,\"result\":{\"Ok\":null}}\n'; exec sleep 10",
            "cat >/dev/null; printf '{\"version\":1,\"result\":{\"Ok\":null}}\n'; exec 1>&-; exec sleep 10",
        ] {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let start = Instant::now();
            let error =
                transact_client(&mut command, "lab", Operation::Host {}, Duration::from_millis(100)).unwrap_err();
            assert!(error.to_string().contains("timed out"), "{error}");
            assert!(start.elapsed() < Duration::from_secs(2));
        }
    }

    #[test]
    fn ssh_reasons_are_told_apart_and_a_refused_subsystem_is_not_a_failed_connection() {
        let kinds = [
            "ssh: Could not resolve hostname nonexistent.invalid: nodename nor servname provided, or not known",
            "ssh: connect to host lab port 22: Connection refused",
            "No ED25519 host key is known for lab and you have requested strict checking.\nHost key verification failed.",
            "builder@lab: Permission denied (publickey,password).",
            "ssh: connect to host lab port 22: Operation timed out",
            "kex_exchange_identification: Connection closed by remote host",
        ]
        .map(|stderr| classify(Some(255), stderr));
        assert!(kinds.iter().all(|kind| matches!(kind, Failure::Connect(_))), "{kinds:?}");
        for (i, kind) in kinds.iter().enumerate() {
            assert!(!kinds[i + 1..].contains(kind), "{kind:?} stands for two reasons");
        }
        assert_eq!(classify(Some(255), "subsystem request failed on channel 0"), Failure::NoSubsystem);
        assert_eq!(classify(Some(127), "zsh:1: command not found: pvesh"), Failure::NoCommand);
        assert_eq!(classify(Some(1), "Permission denied"), Failure::Other, "the far command's own failure");
        assert_eq!(classify(None, ""), Failure::Other);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_stderr_is_kept_for_diagnostics_out_of_the_message() {
        let fake = |stderr: &str, code: u8| {
            let mut command = Command::new("sh");
            command.args(["-c", &format!("cat >/dev/null; printf '%s\\n' '{stderr}' >&2; exit {code}")]);
            let error = transact_client(&mut command, "lab", Operation::Host {}, Duration::from_secs(10)).unwrap_err();
            (failure(&*error), error.to_string(), diagnostics(&*error).to_owned())
        };
        let raw = "ssh: Could not resolve hostname lab: nodename nor servname provided, or not known";
        let (kind, message, kept) = fake(raw, 255);
        assert_eq!(kind, Some(Failure::Connect(Connect::UnknownHost)));
        assert!(message.contains("lab") && !message.contains("nodename") && !message.contains("255"), "{message}");
        assert!(kept.contains(raw), "{kept}");
        let (kind, message, kept) = fake("subsystem request failed on channel 0", 255);
        assert_eq!(kind, Some(Failure::NoSubsystem));
        assert!(!message.contains("channel") && kept.contains("channel"), "{message}");
    }

    #[test]
    fn a_host_without_provider_or_pvesh_is_named_once_with_both_diagnostics() {
        let refused = || -> Error {
            Box::new(RemoteError::new(Failure::NoSubsystem, "lab", "refused".into(), "subsystem request failed".into()))
        };
        let missing: Error =
            Box::new(RemoteError::new(Failure::NoCommand, "lab", "no pvesh".into(), "command not found: pvesh".into()));
        let error = neither("lab", refused(), missing);
        assert_eq!(failure(&*error), Some(Failure::NoProvider));
        let message = error.to_string();
        assert!(message.contains("lab") && message.contains("REMOTE.md"), "{message}");
        assert!(!message.contains("not found") && !message.contains("subsystem request"), "{message}");
        assert!(diagnostics(&*error).contains("subsystem request") && diagnostics(&*error).contains("pvesh"));
        // A node that has pvesh but answers badly is not called a host without provider.
        let error = neither("lab", refused(), "The node's answer is not valid JSON.".into());
        assert_ne!(failure(&*error), Some(Failure::NoProvider));
        assert!(error.to_string().contains("not valid JSON"));
    }

    #[test]
    fn a_host_ssh_cannot_reach_is_not_asked_for_pvesh() {
        let destination: Destination = "lab".parse().unwrap();
        // Were pvesh asked, this configuration file would make SSH fail with another reason.
        let config = Path::new("/nonexistent/boxcraft-ssh-config");
        let unreachable = || -> Result<(), Error> {
            Err(Box::new(RemoteError::new(
                Failure::Connect(Connect::UnknownHost),
                "lab",
                String::new(),
                "Could not resolve hostname".into(),
            )))
        };
        let error = provider_or_node(&destination, Some(config), unreachable, |_| Ok(())).unwrap_err();
        assert_eq!(failure(&*error), Some(Failure::Connect(Connect::UnknownHost)));
    }

    #[test]
    fn desktop_control_maps_only_typed_safe_operations_to_the_same_id() {
        let id = MachineId::new_v4();
        for (control, action) in
            [(RemoteControl::Pause, "pause"), (RemoteControl::Resume, "resume"), (RemoteControl::Shutdown, "shutdown")]
        {
            assert_eq!(
                serde_json::to_value(control.operation(id)).unwrap(),
                json!({
                    "operation": "power", "id": id, "action": action, "confirm": false,
                })
            );
        }
        assert_eq!(
            serde_json::to_value(RemoteControl::Start.operation(id)).unwrap(),
            json!({"operation":"start", "id":id})
        );
    }

    #[test]
    fn rejects_wrong_version_extra_fields_unknown_actions_and_oversize_requests() {
        let input = [
            br#"{"version":2,"command":{"operation":"host"}}"#.as_slice(),
            br#"{"version":1,"command":{"operation":"list","path":"foreign.json"}}"#.as_slice(),
            br#"{"version":1,"command":{"operation":"console"}}"#.as_slice(),
            &vec![b'x'; MAX_REQUEST + 1],
        ];
        for request in input {
            assert!(transact(None, false, request).result.is_err());
        }
        assert!(power_control(Power::Off, false).is_err());
        assert!(power_control(Power::Reset, false).is_err());
        assert!(matches!(power_control(Power::Pause, false), Ok(Control::Pause)));
        assert!(matches!(power_control(Power::Resume, false), Ok(Control::Resume)));
        assert!(matches!(power_control(Power::Shutdown, false), Ok(Control::Shutdown)));
        assert!(matches!(power_control(Power::Off, true), Ok(Control::PowerOff)));
        assert!(matches!(power_control(Power::Reset, true), Ok(Control::Reset)));
    }
}
