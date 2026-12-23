//! Reconnectable Linux guests. QEMU owns the write lock, two private QMP sockets
//! and a display socket. A process ID is never sufficient authority to send control.
use crate::{
    Control, Host, LiveSession, Notice, Passthrough, Status,
    console::qemu,
    live::{Process, add_devices},
};
use boxcraft_model::tools::{self, Tool};
use boxcraft_model::{Architecture, Clipboard, Clock, Definition, DiskController, Forward, MachineId, Network, Share};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::{
    fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    net::UnixStream,
    process::ExitStatusExt,
};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(windows)]
use {std::os::windows::process::ExitStatusExt, uds_windows::UnixStream};

pub struct Setup<'a> {
    /// None boots the installer disc's own loader.
    pub kernel: Option<&'a Path>,
    pub initrd: Option<&'a Path>,
    /// Lets the installer restart the guest. Otherwise the first restart stops it.
    pub restarts: bool,
    pub append: &'a str,
    pub seed: Option<&'a Path>,
    /// A driver disc the installer reads from, attached read-only after the answer disc and never
    /// booted. Only the Arm board takes one, as a USB drive.
    pub drivers: Option<&'a Path>,
    /// The recipe downloads packages. Attach NAT with no port forwards for this install only.
    pub online: bool,
    /// Attach the machine's TPM during setup, for an installer that checks for one.
    pub tpm: bool,
}
pub struct Boot<'a> {
    pub id: MachineId,
    pub config: &'a Definition,
    pub dir: &'a Path,
    pub image: &'a Path,
    /// The passphrase of a LUKS-encrypted system disk. QEMU reads it from its standard input.
    pub key: Option<&'a str>,
    /// Data disks, attached after the system disk in the drive slots it and the optical drives leave free.
    pub data: &'a [PathBuf],
    pub forwards: &'a [Forward],
    pub shares: &'a [Share],
    pub efi: Option<&'a (PathBuf, PathBuf)>,
    pub devices: &'a Passthrough,
    pub optical: Option<&'a Path>,
    /// Boot the disc once before the disk. Otherwise the disc is only inserted.
    pub installer: bool,
    /// The installer disc is one whose UEFI loader waits a few seconds for a key. The start keeps a
    /// serial log so that `Instance::press_key_for_manual_disc` can tell when the firmware starts it.
    pub disc_prompt: bool,
    /// The image in drive A: and whether the guest may write to it. A floppy boots before the disk and the disc.
    pub floppy: Option<(&'a Path, bool)>,
    pub setup: Option<Setup<'a>>,
}

/// The guided install's serial port log, where the guest writes its completion line.
const INSTALL_LOG: &str = "install.log";
/// The VirtIO serial port guided Windows on Arm setup writes its completion line to, and its log.
pub const INSTALL_PORT: &str = "boxcraft.install";
const INSTALL_PORT_LOG: &str = "install-port.log";

/// The guest's OS as its agent names it. Windows 11 keeps "Windows 10" in the registry name the agent
/// reports as `pretty-name`, and gives its own number as `version-id`, so that number wins.
fn os_name(os: &Value, clean: impl Fn(&Value) -> String) -> String {
    let pretty = clean(&os["pretty-name"]);
    if pretty.is_empty() {
        return format!("{} {}", clean(&os["name"]), clean(&os["version"])).trim().to_owned();
    }
    let windows = clean(&os["id"]) == "mswindows";
    match clean(&os["version-id"]) {
        version if windows && version != "10" && pretty.contains("Windows 10") => {
            pretty.replacen("Windows 10", &format!("Windows {version}"), 1)
        }
        _ => pretty,
    }
}

#[derive(Serialize, Deserialize)]
pub struct Instance {
    #[serde(skip)]
    dir: PathBuf,
    token: MachineId,
    id: MachineId,
    pub guided: bool,
    pub optical: bool,
    /// This QEMU process has a floppy drive, so its disk can be changed while it runs.
    #[serde(default)]
    pub floppy: bool,
    #[serde(default)]
    pub network: bool,
    /// The sharing this QEMU process was started with, not the saved setting.
    #[serde(default)]
    pub clipboard: Clipboard,
    /// A disposable ISO session with no disk.
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub emulated: bool,
    /// This QEMU process has a memory balloon device.
    #[serde(default)]
    pub balloon: bool,
}

fn text(err: impl std::fmt::Display) -> String {
    err.to_string()
}
fn regular(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("Expected a regular file"));
    }
    Ok(())
}

// The engine verifies a private, user-owned machine directory. QEMU may
// truncate the pid or serial file and unlink old socket paths on startup.
fn checked_path(dir: &Path, name: &str, socket: bool) -> io::Result<PathBuf> {
    let path = dir.join(name);
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
        Ok(md) => {
            if !expected(&md, socket, dir)? {
                return Err(io::Error::other(format!("Unexpected session entry {name}. Check the machine directory.")));
            }
        }
    }
    Ok(path)
}

#[cfg(unix)]
fn expected(md: &fs::Metadata, socket: bool, dir: &Path) -> io::Result<bool> {
    let kind_ok = if socket { md.file_type().is_socket() } else { md.is_file() };
    Ok(kind_ok && md.uid() == dir.metadata()?.uid() && md.nlink() == 1)
}

// The folder's access list keeps other accounts out. A Windows socket is a reparse point that is not a link.
#[cfg(windows)]
fn expected(md: &fs::Metadata, socket: bool, _: &Path) -> io::Result<bool> {
    let reparse = std::os::windows::fs::MetadataExt::file_attributes(md) & 0x400 != 0;
    Ok(md.is_file() && reparse == socket)
}

fn lock(dir: &Path, name: &str) -> Result<File, String> {
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(checked_path(dir, name, false).map_err(text)?).map_err(text)?;
    // A periodic activity sample should not make a simultaneous power request fail.
    // Only wait for the short command channel, never the interactive console.
    // The desktop asks the guest agent every few seconds, which must not refuse a file copy.
    let attempts = match name {
        "command.lock" => 25,
        "agent.lock" => 150,
        _ => 0,
    };
    for attempt in 0..=attempts {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if attempt < attempts => std::thread::sleep(Duration::from_millis(20)),
            Err(fs::TryLockError::Error(e)) => return Err(text(e)),
            Err(fs::TryLockError::WouldBlock) => break,
        }
    }
    Err("Another client is using this console or control channel".into())
}

// Open relative to a directory fd so long library paths don't exceed sockaddr_un.
#[cfg(target_os = "linux")]
fn connect(dir: &Path, name: &str) -> io::Result<UnixStream> {
    use std::os::fd::AsRawFd;
    let base = File::open(dir)?;
    UnixStream::connect(format!("/proc/self/fd/{}/{name}", base.as_raw_fd()))
}

// macOS has no /proc and its sockaddr_un holds 104 bytes, less than a library under
// ~/Library/Application Support needs. A link in a new private folder in the user's
// temporary directory gives connect a short path to the same socket.
#[cfg(target_os = "macos")]
fn connect(dir: &Path, name: &str) -> io::Result<UnixStream> {
    let path = dir.join(name);
    if path.as_os_str().len() < 104 {
        return UnixStream::connect(path);
    }
    let short = tempfile::Builder::new().prefix("bc").tempdir()?;
    std::os::unix::fs::symlink(&path, short.path().join("s"))?;
    UnixStream::connect(short.path().join("s"))
}

// A Windows socket path holds 108 bytes, enough for a library in the user's profile folder.
#[cfg(windows)]
fn connect(dir: &Path, name: &str) -> io::Result<UnixStream> {
    UnixStream::connect(dir.join(name))
}

pub(crate) fn socket(dir: &Path, name: &str) -> io::Result<UnixStream> {
    checked_path(dir, name, true)?;
    let stream = connect(dir, name)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    Ok(stream)
}

// Closing just the cloned writer leaves the monitor occupied by the blocking reader.
struct Writer(UnixStream);
impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

type Monitor = BufReader<UnixStream>;

const SLOW: &str = "QEMU did not answer in time. The machine may be busy: try again.";

// A socket read that ran out of time is WouldBlock on Unix and TimedOut on Windows.
fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

const REFUSED: &str = "The guest's control channel did not answer: QEMU refused the connection, so nothing was sent. Another BoxCraft window or command may be using the channel, or QEMU is still starting or has stopped. Try again in a moment. If it keeps happening, read the machine's log.";
const NO_CHANNEL: &str = "The guest's control channel did not answer: its socket is missing from the machine's folder, so nothing was sent. QEMU has most likely stopped. Wait for the machine to show as off, then start it again.";
const NO_DISPLAY: &str = "The guest's display did not answer, so no picture was taken. Another BoxCraft window or command may be using it, or QEMU is still starting or has stopped. Try again in a moment.";
const CLOSED: &str = "The guest's control channel closed before QEMU answered, so the request may not have taken effect. QEMU may be shutting down. Check the machine's state, then try again.";

/// What a failed connection or request on QEMU's control channel is called for the user: what happened and
/// what to try, instead of the operating system's words for it ("Connection refused (os error 61)").
/// QEMU's own answer to a command it turned down is passed on as it is.
fn channel(err: io::Error) -> String {
    use io::ErrorKind::*;
    match err.kind() {
        ConnectionRefused => REFUSED.into(),
        NotFound => NO_CHANNEL.into(),
        WouldBlock | TimedOut => SLOW.into(),
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => CLOSED.into(),
        _ => err.to_string(),
    }
}

#[test]
fn a_control_channel_that_does_not_answer_is_described_without_the_bare_os_error() {
    use io::ErrorKind::*;
    let told = |kind: io::ErrorKind| channel(io::Error::from(kind));
    for kind in [ConnectionRefused, NotFound, WouldBlock, TimedOut, ConnectionReset, BrokenPipe, UnexpectedEof] {
        let text = told(kind);
        assert!(!text.contains("os error") && text != io::Error::from(kind).to_string(), "{kind:?}: {text}");
        assert!(text.contains("QEMU"), "{kind:?}: {text}");
    }
    // The kinds read differently.
    assert_ne!(told(ConnectionRefused), told(NotFound));
    assert_ne!(told(ConnectionRefused), told(TimedOut));
    // QEMU's answer to a command is not replaced.
    assert_eq!(channel(io::Error::other("Device 'net0' not found")), "Device 'net0' not found");
}

fn read_message(reader: &mut Monitor) -> io::Result<Value> {
    read_limited(reader, 1024 * 1024)
}
fn read_limited(reader: &mut Monitor, limit: u64) -> io::Result<Value> {
    let mut bytes = Vec::new();
    reader.take(limit).read_until(b'\n', &mut bytes)?;
    if bytes.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if !bytes.ends_with(b"\n") {
        return Err(io::Error::other("Incomplete QMP response"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn request(reader: &mut Monitor, name: &str) -> io::Result<Value> {
    execute(reader, json!({"execute":name}))
}
fn execute(reader: &mut Monitor, body: Value) -> io::Result<Value> {
    execute_limited(reader, body, 1024 * 1024)
}
fn execute_limited(reader: &mut Monitor, body: Value, limit: u64) -> io::Result<Value> {
    writeln!(reader.get_mut(), "{body}")?;
    loop {
        let mut msg = read_limited(reader, limit)?;
        if let Some(err) = msg["error"]["desc"].as_str() {
            return Err(io::Error::other(err.to_owned()));
        }
        if let Some(value) = msg.get_mut("return") {
            return Ok(value.take());
        }
    }
}

// The USB keyboard QEMU gives a guest holds 16 key events and hands the guest one each time it
// polls, every 8 ms, or 10 ms on a full-speed port. An event that finds it full is dropped, and a
// dropped release leaves the key held, so the guest repeats it. One event per 12 ms keeps it from
// filling. QMP's send-key cannot be paced this way: it queues each key behind its hold time in
// QEMU's own key queue, which falls further behind with every key and drops events once it holds
// 1,024, so a long text lost a release about 1,000 characters in.
const KEY_EVENT_GAP: Duration = Duration::from_millis(12);

/// Type `keys` (a QEMU key and whether Shift is held) one character at a time, `gap` apart per key event.
/// Each character's presses and releases go in one command, so a press never reaches QEMU without its
/// release and no pause between them can start the guest's key repeat. A failure part-way is an error
/// that says how many characters were typed.
fn type_keys(stream: &mut Monitor, keys: &[(&str, bool)], gap: Duration) -> Result<usize, String> {
    let key = |code: &str, down: bool| json!({"type":"key","data":{"down":down,"key":{"type":"qcode","data":code}}});
    let mut due = std::time::Instant::now();
    for (typed, (code, shift)) in keys.iter().enumerate() {
        let mut events = Vec::new();
        if *shift {
            events.push(key("shift", true));
        }
        events.extend([key(code, true), key(code, false)]);
        if *shift {
            events.push(key("shift", false));
        }
        std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
        // The gap runs from when each character was due, so a late wake-up is made up on the next one,
        // but from now after a longer stall, so the keyboard never gets more than a few events at once.
        let now = std::time::Instant::now();
        due = if now > due + gap * 4 { now } else { due } + gap * events.len() as u32;
        let sent = execute(stream, json!({"execute":"input-send-event","arguments":{"events":events}}));
        if let Err(e) = sent {
            // An unanswered command may still have pressed the keys. Releasing a key that is up does nothing.
            let up: Vec<_> = events.iter().filter(|e| e["data"]["down"] == false).cloned().collect();
            let _ = execute(stream, json!({"execute":"input-send-event","arguments":{"events":up}}));
            let reason = if is_timeout(&e) { SLOW.to_owned() } else { e.to_string() };
            return Err(format!("Typing stopped after {typed} of {} characters. {reason}", keys.len()));
        }
    }
    // Return once the guest has had time to take the last keys, so the next input does not overtake them.
    std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
    Ok(keys.len())
}

#[test]
fn each_typed_character_is_pressed_and_released_in_one_command_and_a_failure_says_how_far_it_got() {
    let pair = || {
        let (host, guest) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        (BufReader::new(host), BufReader::new(guest))
    };
    // The fake refuses the fourth command it is sent.
    let fake = |mut guest: Monitor| {
        std::thread::spawn(move || {
            let mut calls = Vec::new();
            while let Ok(call) = read_message(&mut guest) {
                let answer = if calls.len() == 3 {
                    json!({"error":{"class":"GenericError","desc":"refused"}})
                } else {
                    json!({"return":{}})
                };
                calls.push(call);
                writeln!(guest.get_mut(), "{answer}").unwrap();
            }
            calls
        })
    };
    let keys = crate::keys::typed_qcodes("aA!").unwrap();
    let (mut host, guest) = pair();
    let seen = fake(guest);
    assert_eq!(type_keys(&mut host, &keys, Duration::ZERO), Ok(keys.len()));
    drop(host);
    let calls = seen.join().unwrap();
    assert_eq!(calls.len(), keys.len());
    for call in &calls {
        assert_eq!(call["execute"], "input-send-event");
        // Every key that goes down in a command comes up in the same command, after it went down.
        let mut held = Vec::new();
        for event in call["arguments"]["events"].as_array().unwrap() {
            let code = event["data"]["key"]["data"].as_str().unwrap();
            if event["data"]["down"] == true {
                held.push(code);
            } else {
                assert!(held.contains(&code));
                held.retain(|c| *c != code);
            }
        }
        assert!(held.is_empty() && !call["arguments"]["events"].as_array().unwrap().is_empty());
    }
    // A refusal part-way is an error naming how many characters were typed, and the keys are released.
    let keys = crate::keys::typed_qcodes("abcde").unwrap();
    let (mut host, guest) = pair();
    let seen = fake(guest);
    let err = type_keys(&mut host, &keys, Duration::ZERO).unwrap_err();
    assert!(err.contains("after 3 of 5") && err.contains("refused"), "{err}");
    drop(host);
    let last = seen.join().unwrap().pop().unwrap();
    assert!(last["arguments"]["events"].as_array().unwrap().iter().all(|e| e["data"]["down"] == false));
}

#[cfg(target_os = "linux")]
fn arguments(pid: u32) -> Option<Vec<Vec<u8>>> {
    let args = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(args.split(|b| *b == 0).map(<[u8]>::to_vec).collect())
}

// The session name has no spaces, so the words ps prints are enough to find it.
#[cfg(target_os = "macos")]
fn arguments(pid: u32) -> Option<Vec<Vec<u8>>> {
    let out = Command::new("/bin/ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()]).output().ok()?;
    out.status.success().then(|| out.stdout.split(u8::is_ascii_whitespace).map(<[u8]>::to_vec).collect())
}

/// Whether the firmware's serial output says it has started an optical or USB installer drive.
/// A start from the disk, the network or the firmware's own shell is not one.
fn starts_disc(log: &[u8]) -> bool {
    log.split(|b| *b == b'\n').any(|line| {
        let line = String::from_utf8_lossy(line);
        // The Arm board's disc for Windows is a USB drive, which the firmware names a USB hard drive.
        line.contains("BdsDxe: starting") && ["DVD", "CD", "USB"].iter().any(|drive| line.contains(drive))
    })
}

/// The serial port of this start. A machine without one gets the capped log for a start that has
/// to see the firmware start the disc. A machine with its own port keeps it.
fn serial_port(plan: &Boot<'_>) -> boxcraft_model::Serial {
    use boxcraft_model::Serial;
    match plan.config.serial {
        Serial::Off if plan.disc_prompt && plan.setup.is_none() && cfg!(unix) => Serial::Log,
        port => port,
    }
}

impl Instance {
    pub fn load(dir: &Path, id: MachineId) -> Result<Self, String> {
        let path = dir.join("runtime.json");
        regular(&path).map_err(|_| "No managed session found")?;
        let mut run: Self = serde_json::from_reader(File::open(path).map_err(text)?.take(4096)).map_err(text)?;
        if run.id != id {
            return Err("The session belongs to a different machine".into());
        }
        run.dir = dir.to_path_buf();
        Ok(run)
    }
    pub fn installed(&self) -> bool {
        // The serial port's log, or for Windows on Arm, which has no driver for the board's serial
        // port, the VirtIO serial port guided setup gives it.
        [INSTALL_LOG, INSTALL_PORT_LOG].iter().any(|name| {
            let marker = self.dir.join(name);
            if regular(&marker).is_err() {
                return false;
            }
            let Ok(log) = File::open(marker) else { return false };
            let mut data = Vec::new();
            log.take(65536).read_to_end(&mut data).is_ok()
                && data.split(|b| *b == b'\n').any(|line| after_escapes(line.trim_ascii()) == b"BOXCRAFT_INSTALLED")
        })
    }
    /// A UEFI Windows disc waits about five seconds for a key and then gives up, and the firmware
    /// goes on to the empty disk. The firmware names each boot attempt on the serial port, so wait
    /// for the disc's and press Enter then. Only the first start gets the key: after Setup's
    /// restarts the prompt must run out so the disk boots.
    pub fn press_key_for_disc(&self) -> Result<(), String> {
        self.press_key_after_firmware("install.log")
    }
    /// The same for a manual installer start, which has the serial log `Boot::disc_prompt` asked for.
    pub fn press_key_for_manual_disc(&self) -> Result<(), String> {
        self.press_key_after_firmware(serial::NAME)
    }
    fn press_key_after_firmware(&self, name: &str) -> Result<(), String> {
        let log = self.dir.join(name);
        let started = std::time::Instant::now();
        loop {
            let mut data = Vec::new();
            if regular(&log).is_ok()
                && File::open(&log).is_ok_and(|file| file.take(65536).read_to_end(&mut data).is_ok())
                && starts_disc(&data)
            {
                break;
            }
            if started.elapsed() > Duration::from_secs(90) || !self.running() {
                return Err("The UEFI firmware did not report starting the installer disc, so its \"Press any key to boot from CD or DVD\" prompt was not answered.".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        // The prompt is up within a second. Later presses reach the Windows loader, which ignores them.
        for _ in 0..3 {
            std::thread::sleep(Duration::from_secs(1));
            self.send_key(&"enter".parse()?)?;
        }
        Ok(())
    }
    fn name(&self) -> String {
        format!("BoxCraft-{}", self.token)
    }
    pub fn running(&self) -> bool {
        let pid = self.dir.join("qemu.pid");
        if regular(&pid).is_err() {
            return false;
        }
        let Some(pid) = fs::read_to_string(pid).ok().and_then(|s| s.trim().parse::<u32>().ok()) else { return false };
        // Windows shows no other process's arguments. QEMU answering on this private folder's display
        // socket shows it runs, and every control request then checks the session name over QMP.
        #[cfg(windows)]
        return pid > 0 && socket(&self.dir, "display").is_ok();
        #[cfg(unix)]
        {
            let name = self.name();
            arguments(pid).is_some_and(|args| args.iter().any(|arg| arg == name.as_bytes()))
        }
    }
    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        if self.running() {
            return Ok(None);
        }
        // QEMU removes the pid file on orderly termination. A stale file
        // (e.g. a killed process) cannot confirm a clean guest shutdown.
        let interrupted = self.dir.join("qemu.pid").try_exists()?;
        #[cfg(unix)]
        let code = i32::from(interrupted) << 8;
        #[cfg(windows)]
        let code = u32::from(interrupted);
        Ok(Some(ExitStatus::from_raw(code)))
    }
    /// The user's words for a control channel that could not be opened. The cause goes to the machine's log.
    fn unanswered(&self, err: io::Error) -> String {
        if err.kind() != io::ErrorKind::Other {
            log::record(&self.dir, &[], &format!("QEMU's control channel could not be opened: {err}."));
        }
        channel(err)
    }
    fn monitor(&self, channel: &str) -> io::Result<Monitor> {
        if !self.running() {
            return Err(io::Error::other("Machine is not running"));
        }
        // A just-closed client may still occupy QEMU's single-client chardev.
        // Retry the greeting only, never an operation that could have taken effect.
        let mut attempts = 0;
        let mut reader = loop {
            let mut reader = BufReader::new(socket(&self.dir, channel)?);
            match read_message(&mut reader) {
                Ok(msg) if msg.get("QMP").is_some() => break reader,
                Err(e)
                    if attempts < 5
                        && matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset) =>
                {
                    std::thread::sleep(Duration::from_millis(40));
                    attempts += 1;
                }
                // Seen once on Windows right after another client left: anything but the greeting is read again.
                Ok(_) if attempts < 5 => {
                    std::thread::sleep(Duration::from_millis(40));
                    attempts += 1;
                }
                // A busy QEMU greets late. Each try already waited two seconds, so one more is the limit.
                Err(e) if attempts < 3 && is_timeout(&e) => attempts += 3,
                Err(e) if is_timeout(&e) => return Err(io::Error::new(io::ErrorKind::TimedOut, SLOW)),
                Err(e) => return Err(e),
                Ok(_) => return Err(io::Error::other("No QMP greeting")),
            }
        };
        request(&mut reader, "qmp_capabilities")?;
        if request(&mut reader, "query-name")?["name"] != self.name() {
            return Err(io::Error::other("QEMU session identity mismatch"));
        }
        Ok(reader)
    }
    pub fn send_key(&self, key: &crate::GuestKey) -> Result<(), String> {
        let _guard = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        if request(&mut stream, "query-status").map_err(channel)?["status"] != "running" {
            return Err("Guest input requires a running VM".into());
        }
        let keys: Vec<_> = key.codes().iter().map(|code| json!({"type":"qcode","data":code})).collect();
        execute(&mut stream, json!({"execute":"send-key","arguments":{"keys":keys,"hold-time":60}}))
            .map_err(channel)?;
        Ok(())
    }
    /// Type `text` on a US keyboard, one key after another. Returns how many characters went out.
    pub fn type_text(&self, typed: &str) -> Result<usize, String> {
        let keys = crate::keys::typed_qcodes(typed)?;
        let _guard = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        if request(&mut stream, "query-status").map_err(channel)?["status"] != "running" {
            return Err("Guest input requires a running VM".into());
        }
        type_keys(&mut stream, &keys, KEY_EVENT_GAP)
    }
    /// Replay a pointer gesture on a display `width` by `height` pixels: a click, a drag or the wheel.
    /// Needs the absolute pointer device every QEMU machine BoxCraft starts with a tablet has.
    pub fn pointer(&self, steps: &[crate::PointerStep], width: usize, height: usize) -> Result<(), String> {
        use crate::{PointerButton, PointerStep};
        crate::pointer::inside(steps, width, height)?;
        let _guard = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        if request(&mut stream, "query-status").map_err(channel)?["status"] != "running" {
            return Err("Guest input requires a running VM".into());
        }
        // QEMU's absolute axes run from 0 to 0x7fff across the display.
        let axis = |value: u16, size: usize| u64::from(value) * 0x7fff / (size.saturating_sub(1).max(1) as u64);
        let button = |name: &str, down: bool| json!({"type":"btn","data":{"down":down,"button":name}});
        // A button that is down when a step fails is let go, so the guest is not left mid-drag.
        let mut held = None;
        let mut replay = || -> Result<(), String> {
            for (index, step) in steps.iter().enumerate() {
                if index > 0 {
                    std::thread::sleep(crate::pointer::STEP_PAUSE);
                }
                let events = match *step {
                    PointerStep::Move(x, y) => json!([
                        {"type":"abs","data":{"axis":"x","value":axis(x, width)}},
                        {"type":"abs","data":{"axis":"y","value":axis(y, height)}}
                    ]),
                    PointerStep::Button(which, down) => {
                        let name = match which {
                            PointerButton::Left => "left",
                            PointerButton::Middle => "middle",
                            PointerButton::Right => "right",
                        };
                        held = down.then_some(name);
                        json!([button(name, down)])
                    }
                    // The wheel is a button to QEMU: a notch is one press.
                    PointerStep::Wheel(down) => {
                        let name = if down { "wheel-down" } else { "wheel-up" };
                        json!([button(name, true), button(name, false)])
                    }
                };
                execute(&mut stream, json!({"execute":"input-send-event","arguments":{"events":events}}))
                    .map_err(channel)?;
            }
            Ok(())
        };
        let done = replay();
        if let (Err(_), Some(name)) = (&done, held) {
            let _ = execute(
                &mut stream,
                json!({"execute":"input-send-event","arguments":{"events":[button(name, false)]}}),
            );
        }
        done
    }
    pub fn control(&self, action: Control) -> Result<(), String> {
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        let value = match action {
            Control::Link(up) if self.network => qemu::link(up),
            Control::Eject if self.optical && !self.guided => qemu::eject(),
            Control::Link(_) | Control::Eject => {
                return Err("This device is not available in the current session".into());
            }
            _ => {
                let name = match action {
                    Control::Pause => "stop",
                    Control::Resume => "cont",
                    Control::Shutdown => "system_powerdown",
                    Control::Reset => "system_reset",
                    Control::PowerOff => "quit",
                    _ => return Err("Use the console to send guest input".into()),
                };
                json!({"execute":name})
            }
        };
        execute(&mut stream, value).map_err(channel)?;
        if matches!(action, Control::Shutdown | Control::Reset | Control::PowerOff) {
            log::record(&self.dir, &[], &format!("{action:?} requested."));
        }
        Ok(())
    }
    /// Replace the packet delay of this session's adapter without a restart. 0 removes it.
    pub fn network_delay(&self, ms: u16) -> Result<(), String> {
        if !self.network || self.guided {
            return Err("This device is not available in the current session".into());
        }
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        // Removing the filter releases what it holds. A session without one is not an error.
        match execute(&mut stream, json!({"execute":"object-del","arguments":{"id":"delay0"}})) {
            Err(e) if !e.to_string().contains("not found") => return Err(text(e)),
            _ => {}
        }
        if ms > 0 {
            execute(&mut stream, json!({"execute":"object-add","arguments":delay(ms)})).map_err(channel)?;
        }
        Ok(())
    }
    /// Change the disk in drive A: of the running guest, or eject it with `None`. The saved setting is left alone.
    pub fn change_floppy(&self, floppy: Option<(&Path, bool)>) -> Result<(), String> {
        if !self.floppy {
            return Err(
                "This session was started without a floppy drive. Save a floppy image, then start the machine again."
                    .into(),
            );
        }
        let value = match floppy {
            Some((path, writable)) => qemu::insert_floppy(&floppy_image(path)?, writable),
            None => qemu::eject_floppy(),
        };
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        execute(&mut stream, value).map_err(channel)?;
        Ok(())
    }
    pub fn activity(&self) -> Result<crate::Activity, String> {
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        let mut query = |name| request(&mut stream, name).map_err(channel);
        let status = query("query-status")?;
        let cpus = query("query-cpus-fast")?;
        let memory = query("query-memory-size-summary")?;
        let blocks = query("query-block")?;
        let counters = query("query-blockstats")?;
        let remote = query("query-vnc-servers").ok().and_then(|servers| remote::listening(&servers));
        let balloon = if self.balloon {
            let stats = json!({"execute":"qom-get","arguments":{"path":BALLOON_PATH,"property":"guest-stats"}});
            Some((query("query-balloon")?, execute(&mut stream, stats).map_err(channel)?))
        } else {
            None
        };
        let mut activity = sample(self.network, &status, &cpus, &memory, &blocks, &counters, balloon.as_ref())?;
        activity.remote_display = remote.map(|address| address.to_string());
        Ok(activity)
    }
    /// Ask the guest's balloon driver to leave the guest `mib` MiB. Returns what the guest holds right
    /// after the request; a guest gives memory back over seconds, and one without the driver never does.
    pub fn set_memory(&self, mib: u32) -> Result<u64, String> {
        if !self.balloon {
            return Err("This session has no memory balloon. Turn on the memory balloon in Settings → System (edit --balloon true), then start the machine from disk again.".into());
        }
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        let size = request(&mut stream, "query-memory-size-summary").map_err(channel)?["base-memory"]
            .as_u64()
            .ok_or("QEMU did not report the guest's memory size")?
            >> 20;
        let floor = boxcraft_model::balloon_floor_mib(u32::try_from(size).unwrap_or(u32::MAX));
        if !(u64::from(floor)..=size).contains(&u64::from(mib)) {
            return Err(format!("Choose a memory target of {floor}–{size} MiB for this guest."));
        }
        execute(&mut stream, json!({"execute":"balloon","arguments":{"value":u64::from(mib) << 20}}))
            .map_err(channel)?;
        let actual = request(&mut stream, "query-balloon").map_err(channel)?["actual"].as_u64();
        Ok(actual.ok_or("QEMU did not report the balloon size")? >> 20)
    }
    /// Snapshots on the running guest's system disk, and whether each also holds memory.
    pub fn snapshots(&self) -> Result<Vec<(String, bool)>, String> {
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        snapshot_list(&request(&mut stream, "query-named-block-nodes").map_err(channel)?)
    }
    /// Run `snapshot-save`, `snapshot-load` or `snapshot-delete` on the system disk and wait for the job.
    /// Save and load include memory and device state. Only the system disk is covered, so the
    /// caller must refuse guests with other writable state such as EFI variables.
    pub fn snapshot_job(&self, command: &str, tag: &str) -> Result<(), String> {
        let _lock = lock(&self.dir, "command.lock")?;
        let mut stream = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        // QEMU answers nothing while it writes memory, which can outlast the usual timeout.
        stream.get_ref().set_read_timeout(None).map_err(text)?;
        // A fresh ID each time: a job left by an interrupted client must not block the next one.
        let job = format!("snapshot-{}", MachineId::new_v4());
        let mut arguments = json!({"job-id":job,"tag":tag,"devices":["system"]});
        if command != "snapshot-delete" {
            arguments["vmstate"] = json!("system");
        }
        execute(&mut stream, json!({"execute":command,"arguments":arguments})).map_err(channel)?;
        loop {
            let jobs = request(&mut stream, "query-jobs").map_err(channel)?;
            let state = jobs
                .as_array()
                .and_then(|jobs| jobs.iter().find(|j| j["id"] == job.as_str()))
                .ok_or("QEMU lost the snapshot job")?;
            if state["status"] == "concluded" {
                let _ = execute(&mut stream, json!({"execute":"job-dismiss","arguments":{"id":job}}));
                return state["error"].as_str().map_or(Ok(()), |error| Err(error.to_owned()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn stopped_state(&self) -> Result<Option<String>, String> {
        Ok(self.try_wait().map_err(text)?.map(|exit| if exit.success() { "off" } else { "interrupted" }.into()))
    }

    pub fn state(&self) -> Result<String, String> {
        if let Some(state) = self.stopped_state()? {
            return Ok(state);
        }
        let result = {
            let _lock = lock(&self.dir, "command.lock")?;
            self.monitor("commands").and_then(|mut stream| request(&mut stream, "query-status"))
        };
        self.status_result(result)
    }

    fn status_result(&self, result: io::Result<Value>) -> Result<String, String> {
        let error = match result {
            Ok(state) => return Ok(state["status"].as_str().unwrap_or("unknown").into()),
            Err(error) => error,
        };
        // QEMU closes QMP before removing its pid file. Recheck process
        // identity without holding the command lease or replaying commands.
        use io::ErrorKind::*;
        if matches!(
            error.kind(),
            ConnectionReset | ConnectionAborted | ConnectionRefused | BrokenPipe | UnexpectedEof | NotFound
        ) {
            for _ in 0..12 {
                if let Some(state) = self.stopped_state()? {
                    return Ok(state);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        self.stopped_state()?.ok_or_else(|| channel(error))
    }
    pub fn quit(&self) -> io::Result<()> {
        self.control(Control::PowerOff).map_err(io::Error::other)
    }
    pub fn capture(&self) -> Result<crate::Frame, String> {
        if !self.running() {
            return Err("Machine is not running".into());
        }
        // The same plain words when the display socket is the one that does not answer.
        let display = socket(&self.dir, "display").map_err(|e| match e.kind() {
            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound => NO_DISPLAY.into(),
            _ => text(e),
        })?;
        qemu::capture(display).map_err(text)
    }
    /// Copies one host file to a new guest path through the QEMU guest agent.
    pub fn send_file(&self, source: &Path, guest: &str) -> Result<u64, String> {
        guest_path(guest)?;
        if !source.metadata().map_err(text)?.is_file() {
            return Err("Choose a regular file to send".into());
        }
        let mut data = Vec::new();
        File::open(source).map_err(text)?.take(SEND_FILE_LIMIT + 1).read_to_end(&mut data).map_err(text)?;
        if data.len() as u64 > SEND_FILE_LIMIT {
            return Err(format!("Files over {} MiB cannot be sent", SEND_FILE_LIMIT >> 20));
        }
        let (_lock, mut stream) = self.agent_channel()?;
        transfer(&mut stream, &data, guest)
    }
    fn agent_channel(&self) -> Result<(File, Monitor), String> {
        let lock = lock(&self.dir, "agent.lock")?;
        if !self.running() {
            return Err("Machine is not running".into());
        }
        let stream = match socket(&self.dir, "agent") {
            Ok(stream) => stream,
            // QEMU takes one agent client at a time. Until something in the guest opens the port it can miss
            // that the last client left, and it then refuses the next: a silent agent, not a missing channel.
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && self.has_agent_port() => {
                return Err(NO_AGENT.into());
            }
            Err(_) => return Err(NO_AGENT_CHANNEL.into()),
        };
        Ok((lock, BufReader::new(stream)))
    }
    /// Whether this QEMU was started with the guest agent's port. A socket left by an earlier start says nothing.
    fn has_agent_port(&self) -> bool {
        let Ok(_guard) = lock(&self.dir, "command.lock") else { return false };
        let Ok(mut stream) = self.monitor("commands") else { return false };
        request(&mut stream, "query-chardev").is_ok_and(|devices| agent_port(&devices))
    }
    /// Asks the guest agent for the guest's OS, hostname and addresses. An answer also proves the agent runs.
    pub fn guest_info(&self) -> Result<crate::GuestInfo, String> {
        let (_lock, mut stream) = self.agent_channel()?;
        info(&mut stream)
    }
    /// Copies one guest file of up to 64 MiB to a new host path through the QEMU guest agent.
    pub fn fetch_file(&self, guest: &str, dest: &Path) -> Result<u64, String> {
        guest_path(guest)?;
        if dest.symlink_metadata().is_ok() {
            return Err("That host path already exists. Choose a new name.".into());
        }
        let data = {
            let (_lock, mut stream) = self.agent_channel()?;
            fetch(&mut stream, guest)?
        };
        let mut file = File::options().write(true).create_new(true).open(dest).map_err(text)?;
        file.write_all(&data).map_err(|e| {
            let _ = fs::remove_file(dest);
            text(e)
        })?;
        Ok(data.len() as u64)
    }
    /// Runs one command as the guest agent's user, usually root, and waits up to a minute for it.
    pub fn guest_exec(&self, command: &[String]) -> Result<crate::GuestExec, String> {
        let (_lock, mut stream) = self.agent_channel()?;
        exec(&mut stream, command, Duration::from_secs(60))
    }
    /// Sets the guest's clock from this computer's through the guest agent. A paused guest's clock stands still,
    /// so call this after a resume. A guest without the agent is left alone and the reason is returned.
    pub fn sync_time(&self) -> Result<(), String> {
        let silent = |error: String| if error == NO_AGENT { TIME_SYNC_NEEDS_AGENT.into() } else { error };
        let (_lock, mut stream) = self.agent_channel().map_err(silent)?;
        set_time(&mut stream)
    }
    pub fn attach(self) -> Result<LiveSession, String> {
        let guard = lock(&self.dir, "console.lock")?;
        let mut stream = self.monitor("monitor").map_err(|e| self.unanswered(e))?;
        let status = request(&mut stream, "query-status").map_err(channel)?;
        let notice = match status["status"].as_str() {
            Some("running") => Notice::Running { at: std::time::Instant::now() },
            Some("paused") => Notice::Paused,
            Some("io-error") => Notice::Error("Guest stopped after an I/O error. Check disk space.".into()),
            _ => Notice::message(format!("Guest state {}", status["status"])),
        };
        stream.get_ref().set_read_timeout(None).map_err(text)?;
        let writer = stream.get_ref().try_clone().map_err(text)?;
        let display = socket(&self.dir, "display").map_err(text)?;
        // Only a guest started with two monitors listens here. A socket left by an earlier start refuses.
        let second = socket(&self.dir, SECOND_DISPLAY).ok();
        let console =
            qemu::attach(Writer(writer), stream, move || Ok(display), second, guard, Some(notice), self.clipboard);
        Ok(LiveSession {
            process: Process::Managed(self),
            console: Some(console),
            disk: None,
            emulated: false,
            hypervisor: false,
            notice: None,
            #[cfg(target_os = "windows")]
            _disk_lock: None,
            #[cfg(target_os = "windows")]
            hyperv_disk: None,
        })
    }
}

/// Largest host file `Instance::send_file` accepts. The whole file is held in memory.
pub const SEND_FILE_LIMIT: u64 = 64 * 1024 * 1024;
const NO_AGENT: &str = crate::NO_GUEST_AGENT;
const NO_AGENT_CHANNEL: &str = "This session has no guest agent channel. Turn on the guest agent channel in Settings → Devices (edit --guest-agent true), then start the machine from disk again.";

/// Whether QEMU's answer to `query-chardev` lists the guest agent's port.
fn agent_port(chardevs: &Value) -> bool {
    chardevs.as_array().is_some_and(|all| all.iter().any(|device| device["label"] == "agent"))
}

#[test]
fn only_a_qemu_started_with_the_agent_port_counts_as_having_the_channel() {
    // What QEMU 11.2 answered for a guest whose agent port refused: the port is there and nothing has opened it.
    let with = json!([
        {"frontend-open":true,"filename":"unix:commands,server=on","label":"compat_monitor1"},
        {"frontend-open":false,"filename":"unix:agent,server=on","label":"agent"}
    ]);
    assert!(agent_port(&with));
    let without = json!([{"frontend-open":true,"filename":"unix:commands,server=on","label":"compat_monitor1"}]);
    assert!(!agent_port(&without) && !agent_port(&json!(null)));
}
const UNREADABLE: &str = "The guest agent sent an unreadable answer";

fn guest_path(guest: &str) -> Result<(), String> {
    if guest.is_empty() || guest.len() > 4096 || guest.chars().any(char::is_control) {
        return Err("Enter the guest path for the file".into());
    }
    Ok(())
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut n, mut bits) = (0u32, 0);
    for b in text.bytes().filter(|b| *b != b'=') {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        n = n << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

fn base64(data: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() { SET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

// The guest writes the answers, so only bounded text from them reaches the user.
fn agent(stream: &mut Monitor, name: &str, arguments: Value) -> Result<Value, String> {
    agent_limited(stream, name, arguments, 1024 * 1024)
}
fn agent_limited(stream: &mut Monitor, name: &str, arguments: Value, limit: u64) -> Result<Value, String> {
    execute_limited(stream, json!({"execute":name,"arguments":arguments}), limit).map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::UnexpectedEof => NO_AGENT.into(),
        _ => format!("Guest agent: {}", e.to_string().chars().take(200).collect::<String>()),
    })
}

/// What a guest without the agent gets in place of a time correction.
pub const TIME_SYNC_NEEDS_AGENT: &str =
    "The guest clock was not set. Time sync needs qemu-guest-agent running in the guest.";

fn set_time(stream: &mut Monitor) -> Result<(), String> {
    sync(stream).map_err(|_| TIME_SYNC_NEEDS_AGENT)?;
    // Read the host clock after the guest answered, so a slow answer does not date the value.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(text)?.as_nanos() as u64;
    match agent(stream, "guest-set-time", json!({"time":now})) {
        Ok(_) => Ok(()),
        Err(error) if error == NO_AGENT => Err(TIME_SYNC_NEEDS_AGENT.into()),
        Err(error) => Err(format!("The guest clock was not set. {error}")),
    }
}

/// An answer to this proves a guest agent is running.
fn sync(stream: &mut Monitor) -> Result<(), String> {
    // Answers to an earlier client's requests may still be queued, so match the id.
    let sync = MachineId::new_v4().as_u128() as u32;
    writeln!(stream.get_mut(), "{}", json!({"execute":"guest-sync","arguments":{"id":sync}})).map_err(|_| NO_AGENT)?;
    let mut answered = false;
    for _ in 0..64 {
        if read_message(stream).map_err(|_| NO_AGENT)?["return"] == sync {
            answered = true;
            break;
        }
    }
    if answered { Ok(()) } else { Err(NO_AGENT.into()) }
}

fn info(stream: &mut Monitor) -> Result<crate::GuestInfo, String> {
    sync(stream)?;
    // An agent may lack or block any one of these, which leaves that field empty.
    let ask = |stream: &mut Monitor, name: &str| match agent(stream, name, json!({})) {
        Err(silent) if silent == NO_AGENT => Err(silent),
        answer => Ok(answer.unwrap_or_default()),
    };
    let clean = |value: &Value| -> String {
        value.as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).take(120).collect()
    };
    let os = os_name(&ask(stream, "guest-get-osinfo")?, clean);
    let hostname = clean(&ask(stream, "guest-get-host-name")?["host-name"]);
    let interfaces = ask(stream, "guest-network-get-interfaces")?;
    let addresses = interfaces
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|interface| interface["ip-addresses"].as_array().into_iter().flatten())
        .filter_map(|address| address["ip-address"].as_str()?.parse::<std::net::IpAddr>().ok())
        .filter(|ip| match ip {
            std::net::IpAddr::V4(ip) => !ip.is_loopback() && !ip.is_link_local(),
            std::net::IpAddr::V6(ip) => !ip.is_loopback() && ip.segments()[0] & 0xffc0 != 0xfe80,
        })
        .take(16)
        .map(|ip| ip.to_string())
        .collect();
    Ok(crate::GuestInfo { os, hostname, addresses })
}

fn fetch(stream: &mut Monitor, guest: &str) -> Result<Vec<u8>, String> {
    sync(stream)?;
    stream.get_ref().set_read_timeout(Some(Duration::from_secs(30))).map_err(text)?;
    let handle = agent(stream, "guest-file-open", json!({"path":guest,"mode":"rb"}))?;
    let mut data = Vec::new();
    let read = loop {
        let part = match agent(stream, "guest-file-read", json!({"handle":handle,"count":48 * 1024})) {
            Ok(part) => part,
            Err(error) => break Err(error),
        };
        let Some(bytes) = part["buf-b64"].as_str().and_then(unbase64) else { break Err(UNREADABLE.to_owned()) };
        data.extend_from_slice(&bytes);
        if data.len() as u64 > SEND_FILE_LIMIT {
            break Err(format!("Files over {} MiB cannot be copied", SEND_FILE_LIMIT >> 20));
        }
        if part["eof"] == true || bytes.is_empty() {
            break Ok(());
        }
    };
    let _ = agent(stream, "guest-file-close", json!({"handle":handle}));
    read.map(|()| data)
}

const EXEC_OUTPUT_LIMIT: usize = 1024 * 1024;

fn exec(stream: &mut Monitor, command: &[String], wait: Duration) -> Result<crate::GuestExec, String> {
    let [path, args @ ..] = command else { return Err("Enter the command to run in the guest".into()) };
    sync(stream)?;
    let started = agent(stream, "guest-exec", json!({"path":path,"arg":args,"capture-output":true}))?;
    let pid = started["pid"].as_i64().ok_or(UNREADABLE)?;
    let start = std::time::Instant::now();
    loop {
        // The agent keeps up to 16 MiB of each stream and answers with both in base64 on one line.
        let status = agent_limited(stream, "guest-exec-status", json!({"pid":pid}), 48 * 1024 * 1024)?;
        if status["exited"] == true {
            let mut truncated = status["out-truncated"] == true || status["err-truncated"] == true;
            let mut output = |key: &str| {
                let mut bytes = status[key].as_str().and_then(unbase64).unwrap_or_default();
                if bytes.len() > EXEC_OUTPUT_LIMIT {
                    bytes.truncate(EXEC_OUTPUT_LIMIT);
                    truncated = true;
                }
                String::from_utf8_lossy(&bytes).into_owned()
            };
            let (stdout, stderr) = (output("out-data"), output("err-data"));
            return Ok(crate::GuestExec {
                exit_code: status["exitcode"].as_i64(),
                signal: status["signal"].as_i64(),
                stdout,
                stderr,
                truncated,
            });
        }
        if start.elapsed() > wait {
            return Err(format!(
                "The command is still running in the guest as process {pid} after {} seconds. BoxCraft does not stop it and cannot return its output.",
                wait.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn transfer(stream: &mut Monitor, data: &[u8], guest: &str) -> Result<u64, String> {
    sync(stream)?;
    // A guest may take a while to flush a chunk to a slow disk.
    stream.get_ref().set_read_timeout(Some(Duration::from_secs(30))).map_err(text)?;
    if let Ok(handle) = agent(stream, "guest-file-open", json!({"path":guest,"mode":"r"})) {
        let _ = agent(stream, "guest-file-close", json!({"handle":handle}));
        return Err("That guest path already exists. Choose a new name.".into());
    }
    let handle = agent(stream, "guest-file-open", json!({"path":guest,"mode":"wb"}))?;
    let written = data.chunks(48 * 1024).try_for_each(|chunk| {
        let done = agent(stream, "guest-file-write", json!({"handle":handle,"buf-b64":base64(chunk)}))?;
        if done["count"].as_u64() != Some(chunk.len() as u64) {
            return Err("The guest stored only part of the file. Check free space in the guest.".to_owned());
        }
        Ok(())
    });
    let closed = agent(stream, "guest-file-close", json!({"handle":handle}));
    written?;
    closed?;
    Ok(data.len() as u64)
}

#[test]
fn a_file_reaches_the_guest_agent_and_a_silent_guest_is_reported() {
    assert_eq!([base64(b""), base64(b"f"), base64(b"fo"), base64(b"foobar")], ["", "Zg==", "Zm8=", "Zm9vYmFy"]);
    let pair = || {
        let (host, guest) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        (BufReader::new(host), BufReader::new(guest))
    };
    let (mut host, mut guest) = pair();
    let fake = std::thread::spawn(move || {
        writeln!(guest.get_mut(), "{}", json!({"return":"left over from an earlier client"})).unwrap();
        let mut seen = Vec::new();
        while let Ok(call) = read_message(&mut guest) {
            let (name, args) = (call["execute"].as_str().unwrap(), &call["arguments"]);
            let answer = match name {
                "guest-sync" => json!({"return":args["id"]}),
                "guest-file-open" if args["mode"] == "r" => json!({"error":{"class":"GenericError","desc":"missing"}}),
                "guest-file-open" => json!({"return":7}),
                "guest-file-write" => json!({"return":{"count":3,"eof":false}}),
                _ => json!({"return":{}}),
            };
            seen.push(format!("{name} {}", args["buf-b64"].as_str().or(args["path"].as_str()).unwrap_or("")));
            writeln!(guest.get_mut(), "{answer}").unwrap();
        }
        seen
    });
    assert_eq!(transfer(&mut host, b"abc", "/tmp/a").unwrap(), 3);
    drop(host);
    assert_eq!(
        fake.join().unwrap(),
        [
            "guest-sync ",
            "guest-file-open /tmp/a",
            "guest-file-open /tmp/a",
            "guest-file-write YWJj",
            "guest-file-close "
        ]
    );
    let (mut host, _guest) = pair();
    assert_eq!(transfer(&mut host, b"abc", "/tmp/a").unwrap_err(), NO_AGENT);
    // Time sync sends the host clock in nanoseconds, and a silent or refusing guest is reported, not retried.
    let (mut host, mut guest) = pair();
    let fake = std::thread::spawn(move || {
        let mut times = Vec::new();
        while let Ok(call) = read_message(&mut guest) {
            let answer = match call["execute"].as_str().unwrap() {
                "guest-sync" => json!({"return":call["arguments"]["id"]}),
                _ if times.is_empty() => json!({"return":{}}),
                _ => json!({"error":{"class":"GenericError","desc":"denied"}}),
            };
            times.extend(call["arguments"]["time"].as_u64());
            writeln!(guest.get_mut(), "{answer}").unwrap();
        }
        times
    });
    let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    assert_eq!(set_time(&mut host), Ok(()));
    assert_eq!(set_time(&mut host).unwrap_err(), "The guest clock was not set. Guest agent: denied");
    drop(host);
    assert!(fake.join().unwrap()[0] >= before);
    let (mut host, _guest) = pair();
    assert_eq!(set_time(&mut host).unwrap_err(), TIME_SYNC_NEEDS_AGENT);
}

#[test]
fn guest_information_a_guest_file_and_a_command_come_back_through_the_agent() {
    for data in [&b""[..], b"f", b"fo", b"foo", b"\0\xff\xfe bytes"] {
        assert_eq!(unbase64(&base64(data)).unwrap(), data);
    }
    assert_eq!(unbase64("not base64!"), None);
    let (host, guest) = UnixStream::pair().unwrap();
    host.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let (mut host, mut guest) = (BufReader::new(host), BufReader::new(guest));
    let big = "x".repeat(EXEC_OUTPUT_LIMIT + 5);
    let fake = std::thread::spawn(move || {
        let (mut reads, mut polls) = (0, 0);
        while let Ok(call) = read_message(&mut guest) {
            let args = &call["arguments"];
            let answer = match call["execute"].as_str().unwrap() {
                "guest-sync" => json!({"return":args["id"]}),
                "guest-get-osinfo" => json!({"return":{"pretty-name":"Test\u{7} Linux 1","name":"ignored"}}),
                "guest-get-host-name" => json!({"error":{"class":"CommandNotFound","desc":"blocked"}}),
                "guest-network-get-interfaces" => json!({"return":[
                    {"name":"lo","ip-addresses":[{"ip-address":"127.0.0.1"},{"ip-address":"::1"}]},
                    {"name":"eth0","ip-addresses":[{"ip-address":"10.0.2.15"},{"ip-address":"fe80::1"},
                        {"ip-address":"fec0::5054:ff:fe12:3456"},{"ip-address":"<b>not an address</b>"}]}]}),
                "guest-file-open" if args["path"] == "/missing" => {
                    json!({"error":{"class":"GenericError","desc":"no such file"}})
                }
                "guest-file-open" => json!({"return":7}),
                "guest-file-read" => {
                    reads += 1;
                    json!({"return":{"count":3,"buf-b64":base64(b"abc"),"eof":reads == 2}})
                }
                "guest-exec" => json!({"return":{"pid":41}}),
                "guest-exec-status" => {
                    polls += 1;
                    if polls == 1 {
                        json!({"return":{"exited":false}})
                    } else {
                        json!({"return":{"exited":true,"exitcode":3,"out-data":base64(big.as_bytes()),"err-data":base64(b"oops")}})
                    }
                }
                _ => json!({"return":{}}),
            };
            writeln!(guest.get_mut(), "{answer}").unwrap();
        }
    });
    let seen = info(&mut host).unwrap();
    assert_eq!((seen.os.as_str(), seen.hostname.as_str()), ("Test Linux 1", ""));
    assert_eq!(seen.addresses, ["10.0.2.15", "fec0::5054:ff:fe12:3456"]);
    assert_eq!(fetch(&mut host, "/etc/hostname").unwrap(), b"abcabc");
    assert_eq!(fetch(&mut host, "/missing").unwrap_err(), "Guest agent: no such file");
    let done = exec(&mut host, &["/bin/false".into(), "x".into()], Duration::from_secs(5)).unwrap();
    assert_eq!((done.exit_code, done.signal, done.stderr.as_str()), (Some(3), None, "oops"));
    assert!(done.truncated && done.stdout.len() == EXEC_OUTPUT_LIMIT);
    assert_eq!(exec(&mut host, &[], Duration::ZERO).unwrap_err(), "Enter the command to run in the guest");
    drop(host);
    fake.join().unwrap();
    let (host, _silent) = UnixStream::pair().unwrap();
    host.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let mut host = BufReader::new(host);
    assert_eq!(info(&mut host).unwrap_err(), NO_AGENT);
    assert_eq!(exec(&mut host, &["/bin/true".into()], Duration::ZERO).unwrap_err(), NO_AGENT);
}

/// The `-netdev` value for a Bridged QEMU disk guest: the saved bridge or tap device, or why it cannot start.
#[cfg(target_os = "linux")]
fn bridged(cfg: &Definition) -> Result<String, String> {
    crate::bridge::linux::start(&cfg.bridge)
}

/// QEMU bridges a disk guest on Linux only. On a Mac the reason is Apple's, see [`crate::bridge::MAC`].
#[cfg(not(target_os = "linux"))]
fn bridged(_: &Definition) -> Result<String, String> {
    Err(if cfg!(target_os = "macos") {
        crate::bridge::MAC
    } else {
        "Bridged networking for a disk QEMU runs is available on Linux only."
    }
    .into())
}

pub fn preflight(cfg: &Definition, guided: bool) -> Result<(), String> {
    if !guided && cfg.network == Network::Bridged {
        bridged(cfg)?;
    }
    cfg.validate().map_err(text)?;
    // Guided setup's answers name the PC's SATA or IDE disk, and Windows Setup has no driver for the others.
    let bus = DiskBus::of(cfg);
    if guided
        && matches!(bus, DiskBus::VirtioBlock | DiskBus::Nvme)
        && cfg.architecture.resolved() != Architecture::Aarch64
    {
        return Err(format!(
            "Guided setup installs onto a SATA disk. Choose SATA under Settings → Storage → Disk controller for the installation, or install manually onto {}.",
            bus.label()
        ));
    }
    crate::cpus_fit(cfg)?;
    crate::memory_exists(cfg)?;
    crate::qemu_disk(cfg)?;
    if cfg.tpm && !guided {
        crate::tpm_for(cfg)?;
    }
    crate::secure_boot_available(cfg.secure_boot, cfg.architecture)?;
    super::live::nested_allowed(cfg)?;
    // Off Linux, `qemu_disk` has checked the accelerator. What the saved settings ask for that this host
    // cannot give is refused here as `create` and `edit` refuse it. A manual installer start is told apart
    // by `unavailable_here`, which has the plan.
    if !cfg!(target_os = "linux") {
        // Windows has no free memory check yet.
        if cfg!(target_os = "macos") {
            crate::memory_free(cfg, crate::memory().available_mib)?;
        }
        if guided {
            return Ok(());
        }
        return match unsupported(cfg).into_iter().find(|(setting, _)| *setting != "monitors") {
            Some((_, why)) => Err(why),
            None => Ok(()),
        };
    }
    match Host::probe().status {
        Status::Available { max_vcpus, .. } if usize::from(cfg.cpus) <= max_vcpus => {}
        Status::Available { max_vcpus, .. } => return Err(format!("KVM allows up to {max_vcpus} virtual CPUs")),
        Status::Unavailable { reason } => return Err(reason),
        _ => return Err("KVM unavailable".into()),
    }
    // A missing QEMU is reported by the launch itself.
    if let (true, false, Ok(out)) =
        (cfg.sound, guided, tools::command(Tool::QemuX86_64).args(["-audiodev", "help"]).output())
    {
        let server = std::env::var_os("PULSE_SERVER").is_some()
            || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| Path::new(&dir).join("pulse/native").exists());
        sound_backend(&String::from_utf8_lossy(&[out.stdout, out.stderr].concat()), server)?;
    }
    crate::memory_free(cfg, crate::memory().available_mib)
}

// The stats need the guest's driver. Polling costs the guest one small virtqueue message every five seconds.
const BALLOON: [&str; 2] = ["-device", "virtio-balloon-pci,id=balloon0,guest-stats-polling-interval=5"];
const BALLOON_PATH: &str = "/machine/peripheral/balloon0";

#[test]
fn a_guest_larger_than_available_host_memory_is_refused_unless_allowed() {
    let meminfo = "MemTotal:       16000000 kB\nMemFree:          100000 kB\nMemAvailable:    4194304 kB\n";
    let memory_fits = |cfg: &Definition, text: Option<&str>| {
        crate::memory_free(cfg, text.and_then(|text| crate::meminfo(text).available_mib))
    };
    let guest = |memory_mib, overcommit| Definition { memory_mib, overcommit, ..Default::default() };
    assert_eq!(memory_fits(&guest(4096, false), Some(meminfo)), Ok(()));
    let refused = memory_fits(&guest(4097, false), Some(meminfo)).unwrap_err();
    assert!(refused.contains("4097 MiB") && refused.contains("4096 MiB available"), "{refused}");
    assert_eq!(memory_fits(&guest(4097, true), Some(meminfo)), Ok(()));
    // Without a readable figure nothing is refused.
    assert_eq!(memory_fits(&guest(4097, false), None), Ok(()));
    assert_eq!(memory_fits(&guest(4097, false), Some("MemAvailable: lots\n")), Ok(()));
    assert_eq!(crate::meminfo(meminfo).total_mib, Some(15625));
}

// Playback only: the codec has no input and `in.voices=0` keeps QEMU from opening a capture stream.
// PipeWire hosts serve the same PulseAudio socket through pipewire-pulse.
const SOUND: [&str; 4] = ["-device", "intel-hda", "-device", "hda-output,audiodev=sound"];

/// QEMU's PulseAudio output. Unless it is told the server, QEMU refuses to start when
/// `$XDG_RUNTIME_DIR/pulse/pid` is missing, as it is in a Flatpak sandbox, so `PULSE_SERVER` is passed on.
fn audiodev(server: Option<&str>) -> String {
    match server.filter(|server| !server.is_empty()) {
        Some(server) => format!("pa,id=sound,in.voices=0,server={}", server.replace(',', ",,")),
        None => "pa,id=sound,in.voices=0".into(),
    }
}

#[test]
fn the_sound_server_of_the_environment_is_named_to_qemu() {
    assert_eq!(audiodev(None), "pa,id=sound,in.voices=0");
    assert_eq!(audiodev(Some("")), "pa,id=sound,in.voices=0");
    assert_eq!(
        audiodev(Some("unix:/run/flatpak/pulse/native")),
        "pa,id=sound,in.voices=0,server=unix:/run/flatpak/pulse/native"
    );
    assert_eq!(audiodev(Some("a,b")), "pa,id=sound,in.voices=0,server=a,,b");
}

/// Why a guest with sound cannot start. `drivers` is the output of `qemu-system-x86_64 -audiodev help`.
fn sound_backend(drivers: &str, server: bool) -> Result<(), String> {
    if !drivers.lines().any(|line| line.trim() == "pa") {
        return Err("Sound is unavailable: this QEMU has no PulseAudio output. Install QEMU's PulseAudio audio module, or turn Sound off in Settings → Sound.".into());
    }
    if !server {
        return Err("Sound is unavailable: no PulseAudio or PipeWire sound server is running for this user. Start pipewire-pulse or PulseAudio, or turn Sound off in Settings → Sound.".into());
    }
    Ok(())
}

#[test]
fn sound_preflight_names_the_missing_backend() {
    let drivers = "Available audio drivers:\nnone\npa\npipewire\n";
    assert_eq!(sound_backend(drivers, true), Ok(()));
    assert!(sound_backend(drivers, false).unwrap_err().contains("sound server"));
    assert!(
        sound_backend("Available audio drivers:\nnone\nspa\nalsa\n", true).unwrap_err().contains("PulseAudio output")
    );
}

/// The resolved path of a floppy image. Only its size is read.
/// The line without the terminal control sequences in front of it. The Arm board's firmware clears
/// the screen on the serial port and ends no line, so a guest's first line there follows those.
fn after_escapes(mut line: &[u8]) -> &[u8] {
    while let Some(rest) = line.strip_prefix(b"\x1b[") {
        match rest.iter().position(|b| (0x40..=0x7e).contains(b)) {
            Some(end) => line = &rest[end + 1..],
            None => return line,
        }
    }
    line
}

fn floppy_image(path: &Path) -> Result<String, String> {
    let file = path.canonicalize().map_err(text)?;
    if !file.metadata().is_ok_and(|meta| meta.is_file() && boxcraft_model::FLOPPY_BYTES.contains(&meta.len())) {
        return Err("Choose a raw floppy image of a standard size, from 160 KB to 2.88 MB".into());
    }
    Ok(file.to_str().ok_or("Use UTF-8 paths")?.to_owned())
}

/// `scsi` is the boot index of a disc on the Arm board, with the device that carries it: a drive on the
/// SCSI controller, or a USB drive for Windows, whose installer has no VirtIO driver. A PC has the disc on IDE.
fn optical(cmd: &mut Command, path: &Path, index: u8, scsi: Option<(u8, bool)>) -> Result<(), String> {
    let file = path.canonicalize().map_err(text)?;
    regular(&file).map_err(text)?;
    if !file.extension().is_some_and(|s| s.eq_ignore_ascii_case("iso")) {
        return Err("Choose an ISO image".into());
    }
    let name = file.to_str().ok_or("Use UTF-8 paths")?.replace(',', ",,");
    // Windows gives the resolved path a prefix QEMU does not take.
    let name = name.strip_prefix(r"\\?\").unwrap_or(&name);
    let lock = crate::portal_lock(name);
    if let Some((boot, usb)) = scsi {
        let device = if usb {
            format!("usb-storage,drive=optical{index},bus=pointer.0,removable=on,bootindex={boot}")
        } else {
            format!("scsi-cd,drive=optical{index},bus=scsi.0,bootindex={boot}")
        };
        cmd.arg("-drive")
            .arg(format!("if=none,id=optical{index},media=cdrom,readonly=on,format=raw,file={name}{lock}"))
            .arg("-device")
            .arg(device);
        return Ok(());
    }
    cmd.arg("-drive")
        .arg(format!("if=ide,index={index},id=optical{index},media=cdrom,readonly=on,format=raw,file={name}{lock}"));
    Ok(())
}

// It copies through a FIFO and a shell helper, which Windows lacks.
#[cfg(unix)]
pub mod capture;
pub mod log;
pub mod remote;
pub mod serial;
pub mod suspend;

pub fn start(plan: Boot<'_>) -> Result<LiveSession, String> {
    begin(plan, None)
}

/// Start a suspended guest from its saved state. It gets the disc it was started with, whatever
/// `plan` names, and is refused when anything else about its hardware or its disk has changed.
/// Until the state is loaded and deleted the guest does not run, so a failure leaves both as they were.
pub fn resume(plan: Boot<'_>) -> Result<LiveSession, String> {
    let saved = suspend::Saved::load(plan.dir)?;
    let plan = Boot {
        optical: saved.launch.optical.as_deref(),
        installer: saved.launch.installer,
        disc_prompt: saved.launch.disc_prompt,
        ..plan
    };
    begin(plan, Some(&saved))
}

fn begin(plan: Boot<'_>, saved: Option<&suspend::Saved>) -> Result<LiveSession, String> {
    let (dir, cfg) = (plan.dir, plan.config);
    let mut known = vec![plan.image];
    known.extend(plan.data.iter().map(PathBuf::as_path));
    known.extend(plan.optical);
    known.extend(plan.shares.iter().map(|share| Path::new(&share.path)));
    known.extend(plan.efi.iter().flat_map(|(code, vars)| [code.as_path(), vars.as_path()]));
    known.extend(plan.setup.iter().flat_map(|s| [s.kernel, s.initrd, s.seed, s.drivers]).flatten());
    if let Ok(run) = Instance::load(dir, plan.id) {
        log::note_stop(dir, &run);
    }
    let summary = format!(
        "Start requested. {} CPUs, {} MiB, {:?} {:?}, {:?} network, {}{}.",
        cfg.cpus,
        cfg.memory_mib,
        cfg.architecture.resolved(),
        cfg.firmware,
        cfg.network,
        match plan.optical {
            Some(_) if plan.installer => "installer ISO attached",
            Some(_) => "saved ISO inserted",
            None => "no ISO",
        },
        match &plan.setup {
            Some(setup) if setup.online => ", guided setup with NAT and no port forwards",
            Some(_) => ", guided setup",
            None => "",
        }
    );
    log::record(dir, &known, &summary);
    if saved.is_some() {
        log::record(dir, &known, "Resuming from the saved state.");
    }
    let result = launch(plan, &known, saved);
    if let Err(error) = &result {
        log::record(dir, &known, &format!("Start failed. {error}"));
    }
    result
}

/// The QEMU that runs this machine on this host, its accelerator and its `-cpu` and `-smp` values:
/// KVM on Linux, the Windows Hypervisor Platform on Windows, and on an Apple silicon Mac Apple's
/// hypervisor for an Arm64 machine and software emulation for an x86 one.
fn accelerated(cfg: &Definition) -> (Command, &'static str, String, String) {
    let (cpu, smp) = super::live::processor_args(cfg, crate::nested_virtualization().ok());
    // A missing QEMU is reported by `preflight`, or by the launch itself.
    #[cfg(target_os = "windows")]
    let engine = {
        let qemu = crate::windows::qemu().map_or_else(|_| Tool::QemuX86_64.name().into(), |found| found.path);
        (Command::new(qemu), "whpx", cpu, smp)
    };
    #[cfg(target_os = "macos")]
    let engine = {
        // The saved CPU model names an x86 host's. An emulated guest gets QEMU's own CPU, as in an emulated live session.
        let _ = cpu;
        match cfg.architecture.resolved() {
            Architecture::Aarch64 => (tools::command(Tool::QemuAarch64), "hvf", "host".into(), cfg.cpus.to_string()),
            Architecture::X86 => (tools::command(Tool::QemuX86_64), "tcg", "qemu32".into(), smp),
            _ => (tools::command(Tool::QemuX86_64), "tcg", "max".into(), smp),
        }
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let engine = (tools::command(Tool::QemuX86_64), "kvm", cpu, smp);
    engine
}

/// The saved settings a start from a QEMU disk refuses on this host, each with the member of the definition
/// it is about and the reason. `create`, `edit` and the raw configuration refuse them with the same reason
/// before they are saved, and every start refuses them again. Empty on Linux x86-64, where QEMU has them
/// all. What a start finds missing on the host, such as swtpm, is not here: installing it fixes the start.
pub fn unsupported(cfg: &Definition) -> Vec<(&'static str, String)> {
    let mut refused = Vec::new();
    if cfg.tpm
        && let Err(why) = crate::tpm_offered(cfg.architecture)
    {
        refused.push(("tpm", why));
    }
    if cfg!(target_os = "linux") {
        return refused;
    }
    // Sound has no checked backend off Linux yet.
    if cfg.sound {
        refused.push((
            "sound",
            "Sound for a QEMU disk guest needs a Linux host so far. Turn Sound off in Settings → Sound.".into(),
        ));
    }
    let linux_only = [
        (cfg.monitors == 2 && super::live::display_device(cfg) == "virtio-vga", "monitors", "A second monitor"),
        // A Mac's QEMU relays it over the display connection as on Linux. QEMU for Windows is untried.
        (!cfg.clipboard.is_off() && !cfg!(target_os = "macos"), "clipboard", "Clipboard sharing"),
        (cfg.balloon, "balloon", "The memory balloon"),
        // QEMU's VNC server listens on a Mac too. QEMU for Windows has not been checked.
        (cfg.remote_display.is_some() && !cfg!(target_os = "macos"), "remote_display", "The remote display"),
        // A Mac has the FIFO and the Unix socket the port writes to. QEMU for Windows has not been checked.
        (cfg.serial != Default::default() && !cfg!(target_os = "macos"), "serial", "A serial port"),
        (cfg.network == Network::Internal, "network", "The Internal network"),
        (cfg.network_delay_ms > 0, "network_delay_ms", "A network delay"),
    ];
    refused.extend(
        linux_only
            .into_iter()
            .filter(|(wanted, ..)| *wanted)
            .map(|(_, setting, what)| (setting, linux_only_here(what))),
    );
    refused
}

fn linux_only_here(what: &str) -> String {
    format!(
        "{what} for a QEMU disk guest {} a Linux x86-64 host so far. Turn it off in this machine's settings to start it here.",
        if what == SHARES { "need" } else { "needs" }
    )
}

/// What a QEMU disk guest has on Linux only so far. Each is refused by name instead of being left out.
/// QEMU for macOS serves 9p folders as it does on Linux. QEMU for Windows has no such backend.
fn unavailable_here(plan: &Boot<'_>, run: &Instance) -> Result<(), String> {
    let cfg = plan.config;
    let guided = plan.setup.is_some();
    let refused = [
        (plan.key.is_some(), "Disk encryption"),
        (!plan.shares.is_empty() && !guided && cfg!(not(target_os = "macos")), SHARES),
        (!plan.devices.is_empty(), "Device passthrough"),
        // A Mac has the PC's floppy controller. QEMU for Windows has not been checked.
        (run.floppy && !cfg!(target_os = "macos"), "A floppy drive"),
        // Guided setup starts without most saved settings. These it keeps.
        (guided && wants_tpm(plan) && crate::tpm_for(cfg).is_err(), "A TPM"),
        (guided && run.network && cfg.network == Network::Internal, "The Internal network"),
        (guided && cfg.network_delay_ms > 0, "A network delay"),
        // Guided setup here is on the Arm board: Windows from its disc, or Linux from the installer's
        // kernel. Windows boots no kernel handed to QEMU.
        (
            plan.setup.as_ref().is_some_and(|setup| {
                cfg.architecture.resolved() != Architecture::Aarch64 || (windows_arm(cfg) && setup.kernel.is_some())
            }),
            "Guided setup",
        ),
    ];
    if let Some((_, what)) = refused.iter().find(|(wanted, _)| *wanted) {
        return Err(linux_only_here(what));
    }
    if guided {
        return Ok(());
    }
    // The saved settings, as `create` and `edit` check them. A manual installer start shows one monitor.
    match unsupported(cfg).into_iter().find(|(setting, _)| *setting != "monitors" || two_monitors(plan)) {
        Some((_, why)) => Err(why),
        None => Ok(()),
    }
}

const SHARES: &str = "Shared folders";

/// Windows on Arm has drivers for NVMe and USB storage and none for VirtIO until the user adds them.
fn windows_arm(cfg: &Definition) -> bool {
    cfg.architecture.resolved() == Architecture::Aarch64 && cfg.guest.starts_with("Windows")
}

/// Where a QEMU disk guest finds its disks. The Arm board has no IDE or SATA ports, so there the board and
/// the guest decide and the saved disk controller is not read. The arguments and the configuration page
/// both ask here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiskBus {
    /// Windows brings an NVMe driver and none for VirtIO, so its Setup would find no disk.
    Nvme,
    VirtioBlock,
    Sata,
    Ide,
}

impl DiskBus {
    pub fn of(cfg: &Definition) -> Self {
        if windows_arm(cfg) {
            Self::Nvme
        } else if cfg.architecture.resolved() == Architecture::Aarch64 {
            Self::VirtioBlock
        } else if cfg.legacy_pc() {
            Self::Ide
        } else {
            match cfg.disk_controller {
                DiskController::Virtio => Self::VirtioBlock,
                DiskController::Nvme => Self::Nvme,
                DiskController::Sata | DiskController::Ide => Self::Sata,
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nvme => "NVMe",
            Self::VirtioBlock => "VirtIO block",
            Self::Sata => "SATA",
            Self::Ide => "IDE",
        }
    }

    /// The device of the system disk. A disc that boots once comes before it on the Arm board. On the PC
    /// a VirtIO or NVMe disk has a fixed PCI slot, and when it is to boot first it is named to the firmware,
    /// so that OVMF tries it before the network once a change of controller has put its entry last. A start
    /// that boots a floppy or an installer first leaves the order to `-boot`, as a SATA disk does.
    fn system(self, pc: bool, first: bool) -> String {
        let index = if first { ",bootindex=1" } else { "" };
        let addr = slot::SYSTEM_DISK;
        match (self, pc) {
            (Self::Nvme, false) => "nvme,drive=system,serial=boxcraft-system,bootindex=1".into(),
            (Self::VirtioBlock, false) => "virtio-blk-pci,drive=system,bootindex=1".into(),
            (Self::Nvme, true) => format!("nvme,drive=system,serial=boxcraft-system,addr={addr:#04x}{index}"),
            (Self::VirtioBlock, true) => format!("{VIRTIO_BLOCK},drive=system,addr={addr:#04x}{index}"),
            (Self::Sata | Self::Ide, _) => "ide-hd,bus=ide.0,unit=0,drive=system".into(),
        }
    }

    /// The device of data disk `index`, on the PC in the drive slot `(bus, unit)`, or for VirtIO and NVMe in
    /// the PCI slot after the system disk's.
    fn data(self, index: usize, (bus, unit): (u8, u8), pc: bool) -> String {
        let (addr, virtio) = match pc {
            true => (format!(",addr={:#04x}", usize::from(slot::SYSTEM_DISK) + 1 + index), VIRTIO_BLOCK),
            false => (String::new(), "virtio-blk-pci"),
        };
        match self {
            Self::Nvme => format!("nvme,drive=data{index},serial=boxcraft-data{index}{addr}"),
            Self::VirtioBlock => format!("{virtio},drive=data{index}{addr}"),
            Self::Sata | Self::Ide => format!("ide-hd,bus=ide.{bus},unit={unit},drive=data{index}"),
        }
    }
}

/// The PCI slots on bus 0 of the devices BoxCraft gives a fixed address, so that turning another device on or
/// off never moves them: some guests find a device by its slot. Every other device takes the lowest free slot
/// in the order of the arguments, as QEMU gives it, which is how machines saved before kept their layout.
/// Nothing that takes a free slot comes before them in the arguments and reaches slot 4: the display and the
/// agent's serial controller take at most slots 1 to 3.
pub mod slot {
    /// The random number generator, ahead of every other device.
    pub const RNG: u8 = 0x04;
    /// A VirtIO or NVMe system disk on the PC. Its data disks follow in the next three slots.
    pub const SYSTEM_DISK: u8 = 0x05;
}

// The VirtIO devices added since the PC got a fixed layout are VirtIO 1.0 only, with the device IDs the
// standard gives them. A guest whose driver knows only those, as small systems' drivers often do, finds them,
// and so do every Linux since 4.0, Windows with its VirtIO drivers and OVMF. A guest that knows
// only the older transitional IDs does not, and keeps SATA. The Arm board's disks are as they always were.
const VIRTIO_BLOCK: &str = "virtio-blk-pci-non-transitional";

/// The random number generator: VirtIO entropy from the host's /dev/urandom, which never blocks. QEMU for
/// Windows has no such file and reads the system's generator instead.
fn rng_args() -> [String; 4] {
    let backend = if cfg!(windows) { "rng-builtin,id=rng0" } else { "rng-random,id=rng0,filename=/dev/urandom" };
    let device = format!("virtio-rng-pci-non-transitional,rng=rng0,addr={:#04x}", slot::RNG);
    ["-object".into(), backend.into(), "-device".into(), device]
}

/// The network card of a QEMU disk guest as (QEMU device, name for people). The Arm board's guests bring a
/// VirtIO network driver, not always one for the PC's e1000, so there the saved network card is not read.
/// Windows on Arm brings neither, nor one for e1000e, igb or the USB adapter, which it takes for a serial
/// port: it has a network only after its VirtIO driver is installed.
pub fn network_card(cfg: &Definition) -> (&'static str, &'static str) {
    if cfg.architecture.resolved() == Architecture::Aarch64 {
        ("virtio-net-pci", "VirtIO")
    } else {
        (cfg.network_card.device(), cfg.network_card.label())
    }
}

/// Whether a QEMU disk guest on this host gets the saved CPU model and nesting, and the saved sockets. A Mac
/// gives an Arm64 guest its own processor in one socket and an x86 guest QEMU's emulated one, see `accelerated`.
pub fn processor_read(cfg: &Definition) -> (bool, bool) {
    let mac = cfg!(target_os = "macos");
    (!mac, !(mac && cfg.architecture.resolved() == Architecture::Aarch64))
}

/// A setting that a QEMU disk guest has on a Linux x86-64 host only so far. Off Linux, a start from disk is
/// refused while the definition asks for one, by `unavailable_here` or by `preflight`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxOnly {
    SecondMonitor,
    Tpm,
    Clipboard,
    Balloon,
    RemoteDisplay,
    Serial,
    InternalNetwork,
    NetworkDelay,
    Sound,
    SecureBoot,
}

impl LinuxOnly {
    pub const ALL: [Self; 10] = [
        Self::SecondMonitor,
        Self::Tpm,
        Self::Clipboard,
        Self::Balloon,
        Self::RemoteDisplay,
        Self::Serial,
        Self::InternalNetwork,
        Self::NetworkDelay,
        Self::Sound,
        Self::SecureBoot,
    ];

    /// Its name at the start of a refusal.
    pub fn name(self) -> &'static str {
        match self {
            Self::SecondMonitor => "A second monitor",
            Self::Tpm => "A TPM",
            Self::Clipboard => "Clipboard sharing",
            Self::Balloon => "The memory balloon",
            Self::RemoteDisplay => "The remote display",
            Self::Serial => "A serial port",
            Self::InternalNetwork => "The Internal network",
            Self::NetworkDelay => "A network delay",
            Self::Sound => "Sound",
            Self::SecureBoot => "Secure Boot",
        }
    }

    /// The member of the machine's JSON definition that asks for it.
    pub fn key(self) -> &'static str {
        match self {
            Self::SecondMonitor => "config.monitors",
            Self::Tpm => "config.tpm",
            Self::Clipboard => "config.clipboard",
            Self::Balloon => "config.balloon",
            Self::RemoteDisplay => "config.remote_display",
            Self::Serial => "config.serial",
            Self::InternalNetwork => "config.network",
            Self::NetworkDelay => "config.network_delay_ms",
            Self::Sound => "config.sound",
            Self::SecureBoot => "config.secure_boot",
        }
    }

    /// Whether this host could give a QEMU disk guest of this definition the feature at all: a start that
    /// asks for it is not refused by `unsupported`, the list `create`, `edit` and `start` share. An Arm64
    /// guest on a Mac gets a TPM from swtpm and Secure Boot from an Arm Secure Boot build when one is
    /// installed, and a Mac's QEMU shares the clipboard as Linux does.
    pub fn offered(self, cfg: &Definition) -> bool {
        match self {
            _ if cfg!(target_os = "linux") => true,
            Self::Tpm => crate::tpm_for(cfg).is_ok(),
            // An Arm64 guest on an Apple silicon Mac, with an Arm Secure Boot build installed.
            Self::SecureBoot => [boxcraft_model::SecureBoot::Capable, boxcraft_model::SecureBoot::Enforcing]
                .into_iter()
                .any(|mode| crate::secure_boot_available(mode, cfg.architecture).is_ok()),
            _ => {
                let member = self.key().trim_start_matches("config.");
                !unsupported(&self.asking(cfg)).iter().any(|(setting, _)| *setting == member)
            }
        }
    }

    /// The definition with this feature asked for, and the rest as saved.
    fn asking(self, cfg: &Definition) -> Definition {
        let mut asking = cfg.clone();
        match self {
            Self::SecondMonitor => {
                asking.monitors = 2;
                asking.display = boxcraft_model::DisplayAdapter::Virtio;
            }
            Self::Tpm => asking.tpm = true,
            Self::Clipboard => asking.clipboard.to_guest = true,
            Self::Balloon => asking.balloon = true,
            Self::RemoteDisplay if asking.remote_display.is_none() => {
                asking.remote_display = Some(boxcraft_model::RemoteDisplay { port: 5901, address: None });
            }
            Self::Serial if asking.serial == Default::default() => asking.serial = boxcraft_model::Serial::Log,
            Self::InternalNetwork => asking.network = Network::Internal,
            Self::NetworkDelay if asking.network_delay_ms == 0 => asking.network_delay_ms = 20,
            Self::Sound => asking.sound = true,
            _ => {}
        }
        asking
    }

    /// Whether the saved definition asks for it.
    pub fn asked(self, cfg: &Definition) -> bool {
        match self {
            Self::SecondMonitor => second_monitor(cfg),
            Self::Tpm => cfg.tpm,
            Self::Clipboard => !cfg.clipboard.is_off(),
            Self::Balloon => cfg.balloon,
            Self::RemoteDisplay => cfg.remote_display.is_some(),
            Self::Serial => cfg.serial != Default::default(),
            Self::InternalNetwork => cfg.network == Network::Internal,
            Self::NetworkDelay => cfg.network_delay_ms > 0,
            Self::Sound => cfg.sound,
            Self::SecureBoot => !cfg.secure_boot.is_off(),
        }
    }
}

/// The QEMU invocation for a plan. Building it starts nothing and writes nothing.
fn command(plan: &Boot<'_>, run: &Instance) -> Result<Command, String> {
    let cfg = plan.config;
    let arm = cfg.architecture.resolved() == Architecture::Aarch64;
    let windows_arm = windows_arm(cfg);
    let (mut cmd, accel, cpu, smp) = accelerated(cfg);
    // A 3D display draws offscreen on a host GPU and still reaches the console over the display socket.
    let gl = crate::gl::launch_args(cfg)?;
    let mut machine = String::from(match (arm, cfg.legacy_pc(), cfg.secure_boot.is_off()) {
        (true, ..) => "virt",
        (false, true, _) => "pc",
        (false, false, true) => "q35",
        // A Secure Boot build keeps its variables behind system management mode.
        (false, false, false) => "q35,smm=on",
    });
    if gl.as_ref().is_some_and(|gl| gl.memory.is_some()) {
        machine.push_str(&format!(",memory-backend={}", crate::gl::MEMORY_ID));
    }
    // A disk boot gets the closed remote display, ahead of BoxCraft's own display: QEMU's
    // display-update acts on the display created first. Guided setup never has one.
    if plan.setup.is_none() {
        cmd.args(remote::ARGS);
    }
    let legacy = cfg.architecture.resolved() == Architecture::X86;
    // The legacy PC has the IDE ports. A 64-bit guest that asks for IDE gets it with its own processor and pointer.
    let ide = cfg.legacy_pc();
    cmd.current_dir(plan.dir).args(["-no-user-config", "-nodefaults"]);
    // Ahead of every device that takes a free slot, so its own slot is never taken.
    if cfg.rng {
        cmd.args(rng_args());
    }
    // A detached QEMU is a forked process that never ran exec. Saving the state of Apple's interrupt
    // controller there first uses a system class, which the Objective-C runtime answers by ending the
    // process unless this is set. Without it a suspend to disk would cut the guest's power.
    #[cfg(target_os = "macos")]
    cmd.env("OBJC_DISABLE_INITIALIZE_FORK_SAFETY", "YES");
    // QEMU for Windows cannot detach. There it stays a child of the client that started it.
    #[cfg(unix)]
    cmd.arg("-daemonize");
    cmd.arg("-pidfile").arg(plan.dir.join("qemu.pid")).args([
        "-name",
        &run.name(),
        "-uuid",
        &plan.id.to_string(),
        "-accel",
        accel,
        "-machine",
        &machine,
        "-cpu",
        &cpu,
        "-smp",
        &smp,
        "-m",
        &format!("{}M", cfg.memory_mib),
        "-display",
        gl.as_ref().map_or("none", |gl| gl.display.as_str()),
        "-device",
        match (arm, two_monitors(plan), &gl) {
            (_, _, Some(gl)) => gl.device.as_str(),
            // Windows Setup brings no VirtIO graphics driver. Guided setup adds it for the starts from disk.
            (true, ..) if plan.setup.is_some() && cfg.guest.starts_with("Windows") => "ramfb",
            (true, ..) => super::emulation::arm_display(cfg),
            (false, true, _) => TWO_HEADS,
            (false, false, _) => super::live::display_device(cfg),
        },
        "-qmp",
        "unix:monitor,server=on,wait=off",
        "-qmp",
        "unix:commands,server=on,wait=off",
        "-vnc",
        "unix:display",
    ]);
    if let Some(memory) = gl.as_ref().and_then(|gl| gl.memory.as_deref()) {
        cmd.args(["-object", memory]);
    }
    // The clipboard port sits on the agent's controller, so a guest that shares the clipboard keeps the channel.
    if cfg.agent_channel() || !run.clipboard.is_off() {
        cmd.args(AGENT);
    }
    // The Arm board has no boot order: its firmware follows each drive's boot index instead.
    if !arm {
        cmd.args([
            "-boot",
            match (run.floppy, plan.optical.is_some() && plan.installer) {
                // As on a real PC, a floppy in the drive boots first. The guest falls through to the disk when it is ejected.
                (true, _) => "order=ac,menu=on",
                (false, true) => "order=c,once=d,menu=on",
                (false, false) => "order=c,menu=on",
            },
        ]);
    }
    // QEMU locks the image against a second writer, except on Windows, where it cannot: there the
    // client that started the guest keeps the disk's lease for as long as QEMU runs.
    let file = |image: &Path| -> Result<Value, String> {
        let mut file = json!({"driver":"file","filename":image.to_str().ok_or("Use UTF-8 disk paths")?});
        if cfg!(unix) {
            file["locking"] = json!("on");
        }
        Ok(file)
    };
    let mut system = json!({"driver":"qcow2","node-name":"system","backing":null,"file":file(plan.image)?});
    if plan.key.is_some() {
        // The arguments only name the secret. `launch` writes the passphrase to standard input.
        cmd.args(["-object", "secret,id=disk-key,file=/dev/stdin"]);
        system["encrypt"] = json!({"format":"luks","key-secret":"disk-key"});
    }
    let bus = DiskBus::of(cfg);
    let (pc, first) = (!arm, !run.floppy && !(plan.optical.is_some() && plan.installer));
    cmd.arg("-blockdev").arg(system.to_string()).arg("-device").arg(bus.system(pc, first));
    // Q35 has six one-drive ports and the optical drives use ports 2 and 3. A legacy PC has two
    // two-drive channels, and the optical drives fill the second.
    let slots: &[(u8, u8)] = if ide { &[(0, 1)] } else { &[(1, 0), (4, 0), (5, 0)] };
    if plan.data.len() > slots.len() {
        return Err("This machine has more data disks than free drive slots".into());
    }
    for (index, (image, &slot)) in plan.data.iter().zip(slots).enumerate() {
        cmd.arg("-blockdev")
            .arg(
                json!({"driver":"qcow2","node-name":format!("data{index}"),"backing":null,"file":file(image)?})
                    .to_string(),
            )
            .arg("-device")
            .arg(bus.data(index, slot, pc));
    }
    if arm {
        cmd.args(["-device", "qemu-xhci,id=pointer", "-device", "usb-kbd,bus=pointer.0"]);
        cmd.args(["-device", "usb-tablet,bus=pointer.0", "-device", "virtio-scsi-pci,id=scsi"]);
    } else {
        cmd.args(crate::tablet(legacy));
    }
    if let Some((code, vars)) = plan.efi {
        if !arm && !cfg.secure_boot.is_off() {
            // With this the guest can write the variables flash only from system management mode,
            // which is the firmware. QEMU's firmware descriptor format asks for it with requires-smm.
            // Arm has no such mode: its Secure Boot builds keep the variables in ordinary flash.
            cmd.args(["-global", "driver=cfi.pflash01,property=secure,value=on"]);
        }
        cmd.arg("-drive").arg(crate::pflash(0, code, "readonly=on")?);
        // The private variables file is always raw. A guest can write it, so its format is never probed.
        cmd.arg("-drive").arg(format!(
            "if=pflash,unit=1,format=raw,readonly=off,file={}",
            vars.to_str().ok_or("Use UTF-8 paths")?.replace(',', ",,")
        ));
    }
    if let Some(path) = plan.optical {
        optical(&mut cmd, path, 2, arm.then_some((if plan.installer { 0 } else { 2 }, windows_arm)))?;
    }
    // QEMU's own default is base=utc, so an untouched machine keeps the arguments it always had.
    if cfg.clock == Clock::Local {
        cmd.args(["-rtc", "base=localtime"]);
    }
    if let Some((path, writable)) = plan.floppy.filter(|_| run.floppy) {
        let image = floppy_image(path)?;
        cmd.arg("-drive").arg(format!(
            "if=floppy,index=0,id=floppy0,format=raw,readonly={},file={}{}",
            if writable { "off" } else { "on" },
            image.replace(',', ",,"),
            crate::portal_lock(&image)
        ));
    }
    if two_monitors(plan) {
        cmd.args(["-vnc", "unix:display2,display=video0,head=1"]);
    }
    if !run.clipboard.is_off() {
        cmd.args(VDAGENT);
    }
    if wants_tpm(plan) {
        cmd.args(tpm_args(arm));
    }
    if cfg.sound && plan.setup.is_none() {
        cmd.arg("-audiodev").arg(audiodev(std::env::var("PULSE_SERVER").ok().as_deref())).args(SOUND);
    }
    if run.balloon {
        cmd.args(BALLOON);
    }
    if run.network {
        let netdev = match (plan.setup.is_some(), cfg.network) {
            (true, _) => nat(&[], false)?,
            (false, Network::Internal) => internal(plan.dir.parent().unwrap_or(plan.dir)),
            (false, Network::Nat) => nat(plan.forwards, false)?,
            (false, Network::HostOnly) => nat(plan.forwards, true)?,
            (false, Network::Bridged) => bridged(cfg)?,
            (false, Network::Disconnected) => return Err("A disconnected guest has no network adapter".into()),
        };
        let (model, _) = network_card(cfg);
        cmd.args(["-netdev", &netdev, "-device"])
            .arg(format!("{model},id=nic0,netdev=nat0,mac={}", super::live::mac(run.id)));
        if plan.setup.is_none() && cfg.network_delay_ms > 0 {
            cmd.arg("-object").arg(delay(cfg.network_delay_ms).to_string());
        }
    } else {
        cmd.args(["-nic", "none"]);
    }
    if plan.setup.is_none() {
        cmd.args(serial::args(serial_port(plan)));
        for (index, share) in plan.shares.iter().enumerate() {
            cmd.arg("-virtfs").arg(virtfs(share, index)?);
        }
    }
    // Guided setup decides for itself whether an installer needs to reboot.
    if !plan.setup.as_ref().map_or_else(
        || plan.installer || cfg.guest_reset == boxcraft_model::GuestReset::Restart,
        |setup| setup.restarts,
    ) {
        cmd.arg("-no-reboot");
    }
    if let Some(setup) = &plan.setup {
        if let Some(seed) = setup.seed {
            // The answer disc is never booted. On the Arm board it comes after the installer and the disk.
            optical(&mut cmd, seed, 3, arm.then_some((3, windows_arm)))?;
        }
        if let Some(drivers) = setup.drivers {
            if !windows_arm {
                return Err("A driver disc is attached only for Windows on an Arm64 machine.".into());
            }
            optical(&mut cmd, drivers, 4, Some((4, true)))?;
            // Windows reports the end of setup here once the disc's VirtIO serial driver is in it.
            if !cmd.get_args().any(|arg| arg == "virtio-serial-pci") {
                cmd.args(["-device", "virtio-serial-pci"]);
            }
            cmd.args(["-chardev", &format!("file,id=installport,path={INSTALL_PORT_LOG}")]);
            cmd.args(["-device", &format!("virtserialport,chardev=installport,name={INSTALL_PORT}")]);
        }
        cmd.args(["-serial", "file:install.log"]);
        if let (Some(kernel), Some(initrd)) = (setup.kernel, setup.initrd) {
            cmd.arg("-kernel").arg(kernel).arg("-initrd").arg(initrd).args(["-append", setup.append]);
        }
    } else if !plan.devices.is_empty() {
        plan.devices.validate(&crate::devices())?;
        if plan.devices.gpu.is_some() {
            crate::devices::locked_memory_fits(Path::new("/"), cfg.memory_mib)?;
        }
        add_devices(&mut cmd, plan.devices)?;
    }
    Ok(cmd)
}

/// The arguments `start` would pass for the saved definition, without installer media or
/// passthrough devices. The session token in `-name` is new on every start, so it is a placeholder.
pub fn preview(plan: &Boot<'_>) -> Result<Vec<String>, String> {
    let run = Instance {
        dir: plan.dir.into(),
        token: MachineId::nil(),
        id: plan.id,
        guided: false,
        optical: false,
        floppy: plan.floppy.is_some(),
        network: wants_network(plan.config, None),
        clipboard: plan.config.clipboard,
        live: false,
        emulated: false,
        balloon: plan.config.balloon,
    };
    let cmd = command(plan, &run)?;
    let token = run.name();
    Ok(std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|arg| arg.to_string_lossy().replace(&token, "BoxCraft-SESSION"))
        .collect())
}

fn launch(plan: Boot<'_>, known: &[&Path], saved: Option<&suspend::Saved>) -> Result<LiveSession, String> {
    let cfg = plan.config;
    preflight(cfg, plan.setup.is_some())?;
    if Instance::load(plan.dir, plan.id).is_ok_and(|run| run.running()) {
        return Err("This machine is already running. Reconnect to its console.".into());
    }
    let run = Instance {
        dir: plan.dir.into(),
        token: MachineId::new_v4(),
        id: plan.id,
        guided: plan.setup.is_some(),
        optical: plan.optical.is_some(),
        floppy: plan.floppy.is_some() && plan.setup.is_none(),
        network: wants_network(cfg, plan.setup.as_ref()),
        clipboard: if plan.setup.is_some() { Clipboard::default() } else { cfg.clipboard },
        live: false,
        // An x86 disk guest on an Apple silicon Mac. Saved with the session, so a client that reconnects says so too.
        emulated: crate::emulates(cfg),
        balloon: cfg.balloon && plan.setup.is_none(),
    };
    if !cfg!(target_os = "linux") {
        unavailable_here(&plan, &run)?;
    }
    let mut cmd = command(&plan, &run)?;
    let record = suspend::Launch::new(&plan, &run, &cmd);
    if let Some(saved) = saved {
        saved.fits(&record, &suspend::written(plan.image, plan.data, plan.efi))?;
        cmd.args(suspend::INCOMING);
    }
    if run.guided {
        checked_path(plan.dir, INSTALL_LOG, false).map_err(text)?;
        checked_path(plan.dir, INSTALL_PORT_LOG, false).map_err(text)?;
    }
    let _guard = register(&run)?;
    let serial_pipe = if run.guided { None } else { serial::prepare(plan.dir, serial_port(&plan))? };
    if wants_tpm(&plan) {
        start_tpm(plan.dir)?;
    }
    #[cfg(windows)]
    let output = owned(&mut cmd, &run);
    #[cfg(unix)]
    let output = match plan.key {
        None => cmd.stdin(Stdio::null()).output(),
        Some(key) => {
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().and_then(|mut child| {
                if let Some(mut pipe) = child.stdin.take() {
                    // A QEMU that failed early has closed the pipe. Its exit status reports that.
                    let _ = pipe.write_all(key.as_bytes());
                }
                child.wait_with_output()
            })
        }
    }
    .map_err(|e| format!("Cannot start QEMU ({e})"));
    #[cfg(windows)]
    let _ = plan.key;
    if !output.as_ref().is_ok_and(|output| output.status.success()) {
        // swtpm leaves when its only client does. Without QEMU, be that client.
        drop(socket(plan.dir, TPM_SOCKET));
    }
    let output = output?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if error.contains("Invalid password") {
            return Err("Wrong passphrase. The machine was not started.".into());
        }
        if let Some(taken) = taken_port(&error, plan.forwards) {
            return Err(taken);
        }
        return Err(format!("QEMU startup failed. {}", error.trim().chars().take(550).collect::<String>()));
    }
    // Once detached, QEMU closes stderr, so only its startup messages can be kept.
    let warnings = String::from_utf8_lossy(&output.stderr);
    log::record(plan.dir, known, &format!("QEMU started. {}", warnings.trim()));
    record.record(plan.dir);
    if let Some(saved) = saved
        && let Err(error) = saved.restore(&run)
    {
        // This QEMU holds the guest stopped. Never leave it behind to be taken for a running guest.
        let _ = run.quit();
        for _ in 0..200 {
            if !run.running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Err(error);
    }
    if let Some(pipe) = serial_pipe
        && let Err(error) = serial::drain(plan.dir, pipe)
    {
        log::record(plan.dir, known, &format!("The serial log is not being written. {error}"));
    }
    run.attach().map_err(|err| format!("Guest launched. Reconnect to the console. {err}"))
}

/// Start QEMU as a child that ends with this process, however this process ends, and wait until it
/// answers on its sockets. QEMU for Windows cannot detach, so the result stands in for the detached
/// start's: QEMU's messages so far, and failure when it stopped first.
#[cfg(windows)]
fn owned(cmd: &mut Command, run: &Instance) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;
    // A pipe nobody reads would stop QEMU once it fills, so its messages go to a file.
    let messages = checked_path(&run.dir, "qemu.err", false).map_err(text)?;
    let log = File::create(&messages).map_err(text)?;
    let mut child = cmd
        .creation_flags(crate::windows::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .map_err(|e| format!("Cannot start QEMU ({e})"))?;
    if let Err(e) = crate::windows::job(&child).map(std::mem::forget) {
        let _ = child.kill();
        return Err(format!("Cannot tie QEMU to this process ({e})"));
    }
    let mut status = None;
    for _ in 0..1500 {
        status = child.try_wait().map_err(text)?;
        if status.is_some() || run.running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let stderr = fs::read(&messages).unwrap_or_default();
    match status {
        // `running` answered, so QEMU has its sockets. An exit code of 0 marks the start as good.
        None if run.running() => {
            Ok(std::process::Output { status: ExitStatus::from_raw(0), stdout: Vec::new(), stderr })
        }
        None => {
            let _ = child.kill();
            Err("QEMU did not open its control sockets within 30 seconds".into())
        }
        Some(status) => Ok(std::process::Output { status, stdout: Vec::new(), stderr }),
    }
}

/// The private socket of the second monitor, beside `display` in the machine folder.
const SECOND_DISPLAY: &str = "display2";
const TWO_HEADS: &str = "virtio-vga,id=video0,max_outputs=2";

/// A second monitor is for a disk boot on the VirtIO adapter. Guided setup and a start from the installer
/// disc keep one: an installer mirrors its picture, and the pointer mapping assumes an extended desktop.
#[test]
fn every_linux_only_setting_the_definition_asks_for_is_refused_off_linux_under_its_name() {
    use boxcraft_model::{Clipboard, RemoteDisplay, Serial};
    let (dir, devices) = (Path::new("/nonexistent"), Passthrough::default());
    let x86 = || Definition { architecture: Architecture::X86_64, ..Default::default() };
    let asking = [
        (
            LinuxOnly::SecondMonitor,
            Definition { monitors: 2, display: boxcraft_model::DisplayAdapter::Virtio, ..x86() },
        ),
        (
            LinuxOnly::Clipboard,
            Definition { clipboard: Clipboard { to_guest: true, to_host: false, automatic: false }, ..x86() },
        ),
        (LinuxOnly::Balloon, Definition { balloon: true, ..x86() }),
        (
            LinuxOnly::RemoteDisplay,
            Definition { remote_display: Some(RemoteDisplay { port: 5901, address: None }), ..x86() },
        ),
        (LinuxOnly::Serial, Definition { serial: Serial::Log, ..x86() }),
        (LinuxOnly::InternalNetwork, Definition { network: Network::Internal, ..x86() }),
        (LinuxOnly::NetworkDelay, Definition { network_delay_ms: 20, ..x86() }),
    ];
    for (feature, config) in &asking {
        let plan = Boot {
            id: MachineId::nil(),
            config,
            dir,
            image: dir,
            data: &[],
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &devices,
            optical: None,
            installer: false,
            setup: None,
            key: None,
            floppy: None,
            disc_prompt: false,
        };
        let run = Instance {
            dir: dir.into(),
            token: MachineId::nil(),
            id: MachineId::nil(),
            guided: false,
            optical: false,
            floppy: false,
            network: wants_network(config, None),
            clipboard: config.clipboard,
            live: false,
            emulated: false,
            balloon: config.balloon,
        };
        assert!(feature.asked(config) && !feature.asked(&x86()), "{feature:?}");
        // What this host offers, such as the clipboard on a Mac, starts. The rest is refused by name.
        if feature.offered(config) {
            assert_eq!(unavailable_here(&plan, &run), Ok(()), "{feature:?}");
            continue;
        }
        let refusal = unavailable_here(&plan, &run).unwrap_err();
        assert!(refusal.starts_with(feature.name()), "{feature:?}: {refusal}");
    }
    // The untouched machine asks for nothing and starts.
    assert!(LinuxOnly::ALL.iter().all(|feature| !feature.asked(&x86())));
    // The Arm board gives its guests VirtIO or NVMe whatever the PC's settings say.
    let arm =
        |guest: &str| Definition { architecture: Architecture::Aarch64, guest: guest.into(), ..Default::default() };
    assert_eq!((DiskBus::of(&arm("Alpine")), DiskBus::of(&arm("Windows 11"))), (DiskBus::VirtioBlock, DiskBus::Nvme));
    assert_eq!(DiskBus::of(&x86()).label(), x86().disk_controller.label());
    assert_ne!(network_card(&arm("Alpine")).1, arm("Alpine").network_card.label());
    assert_eq!(network_card(&x86()), (x86().network_card.device(), x86().network_card.label()));
}

/// Whether the definition asks for a second screen: two monitors on the VirtIO adapter, which has the heads.
fn second_monitor(cfg: &Definition) -> bool {
    cfg.monitors == 2 && super::live::display_device(cfg) == "virtio-vga"
}

fn two_monitors(plan: &Boot<'_>) -> bool {
    second_monitor(plan.config) && plan.setup.is_none() && !(plan.installer && plan.optical.is_some())
}

// The definitions here take this computer's architecture and check the PC's devices.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_second_monitor_gets_its_own_private_socket_on_a_disk_boot_only() {
    let (dir, devices) = (Path::new("/nonexistent"), Passthrough::default());
    let two = Definition { monitors: 2, ..Default::default() };
    let boot = |config, setup| Boot {
        id: MachineId::nil(),
        config,
        dir,
        image: dir,
        data: &[],
        forwards: &[],
        shares: &[],
        efi: None,
        devices: &devices,
        optical: None,
        installer: false,
        disc_prompt: false,
        setup,
        key: None,
        floppy: None,
    };
    let args = preview(&boot(&two, None)).unwrap();
    let has = |a: &str, b: &str| args.windows(2).any(|pair| pair[0] == a && pair[1] == b);
    assert!(has("-device", TWO_HEADS) && has("-vnc", "unix:display"), "{args:?}");
    assert!(has("-vnc", "unix:display2,display=video0,head=1") && !args.iter().any(|arg| arg.contains("tcp")));
    // An untouched machine starts with the arguments it always had.
    let plain = Definition::default();
    let one = preview(&boot(&plain, None)).unwrap();
    assert!(!one.iter().any(|arg| arg.contains("display2") || arg.contains("max_outputs")), "{one:?}");
    let disc = Some(Path::new("/nonexistent.iso"));
    assert!(two_monitors(&Boot { optical: disc, ..boot(&two, None) }));
    assert!(!two_monitors(&Boot { optical: disc, installer: true, ..boot(&two, None) }));
    let setup = Setup {
        kernel: None,
        initrd: None,
        restarts: true,
        append: "",
        seed: None,
        drivers: None,
        online: false,
        tpm: false,
    };
    assert!(!two_monitors(&boot(&two, Some(setup))));
    let vga = Definition { display: boxcraft_model::DisplayAdapter::Vga, ..two.clone() };
    assert!(!two_monitors(&boot(&vga, None)));
    assert!(checked_path(dir, SECOND_DISPLAY, true).is_ok());
}

/// Off Linux a 3D display is refused before QEMU is built, with the reason, never started as 2D.
#[cfg(not(target_os = "linux"))]
#[test]
fn a_3d_display_is_refused_off_linux_instead_of_starting_without_it() {
    for display in [boxcraft_model::DisplayAdapter::Virgl, boxcraft_model::DisplayAdapter::Venus] {
        let config = Definition { name: "GL".into(), display, ..Default::default() };
        let (dir, devices) = (Path::new("/nonexistent"), Passthrough::default());
        let plan = Boot {
            id: MachineId::nil(),
            config: &config,
            dir,
            image: dir,
            data: &[],
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &devices,
            optical: None,
            installer: false,
            setup: None,
            key: None,
            floppy: None,
            disc_prompt: false,
        };
        let refused = preview(&plan).unwrap_err();
        assert!(refused.contains("Linux host") && refused.contains("Choose VirtIO"), "{refused}");
    }
}

// QEMU relays clipboard text between its display server and a spice-vdagent in the guest over
// one more port on the guest agent's controller. Without that agent the port stays closed.
// The guest agent answers only when the guest runs qemu-guest-agent. A system with no driver for the
// controller asks for one, so a machine can leave the channel out.
const AGENT: [&str; 6] = [
    "-device",
    "virtio-serial-pci",
    "-chardev",
    "socket,id=agent,path=agent,server=on,wait=off",
    "-device",
    "virtserialport,chardev=agent,name=org.qemu.guest_agent.0",
];

const VDAGENT: [&str; 4] = [
    "-chardev",
    "qemu-vdagent,id=vdagent,name=vdagent,clipboard=on,mouse=off",
    "-device",
    "virtserialport,chardev=vdagent,name=com.redhat.spice.0",
];

/// The folder in a machine directory where swtpm keeps the TPM's keys and counters.
pub const TPM_STATE: &str = "tpm";
const TPM_SOCKET: &str = "tpm.sock";
// QEMU hands swtpm the data channel over this control socket, so nothing else listens.
/// The PC has the TPM on its ISA bus. The Arm board has none, so its TPM is a platform device. That
/// one goes without the physical presence interface, a 1 KiB memory window the firmware would use
/// for a request to clear the TPM: Apple's hypervisor maps whole 16 KiB pages only, and QEMU 11.2
/// stops at start with it.
fn tpm_args(arm: bool) -> [&'static str; 6] {
    let device = if arm { "tpm-tis-device,tpmdev=tpm0,ppi=off" } else { "tpm-tis,tpmdev=tpm0" };
    ["-chardev", "socket,id=tpm,path=tpm.sock", "-tpmdev", "emulator,id=tpm0,chardev=tpm", "-device", device]
}

/// Guided setup runs without the TPM, like shares and the clipboard, unless its installer checks for
/// one. The first disk boot adds it.
fn wants_tpm(plan: &Boot<'_>) -> bool {
    plan.config.tpm && plan.setup.as_ref().is_none_or(|setup| setup.tpm)
}

#[cfg(windows)]
fn start_tpm(_: &Path) -> Result<(), String> {
    crate::tpm_available()
}

/// Run swtpm in the machine folder on a private control socket. It creates its state on first
/// use, locks it, and exits when QEMU closes the socket. The caller holds the startup lease.
#[cfg(unix)]
fn start_tpm(dir: &Path) -> Result<(), String> {
    let state = dir.join(TPM_STATE);
    match fs::DirBuilder::new().mode(0o700).create(&state) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(text(e)),
        _ => {}
    }
    let md = state.symlink_metadata().map_err(text)?;
    if !md.is_dir() || md.uid() != dir.metadata().map_err(text)?.uid() || md.mode() & 0o077 != 0 {
        return Err("Unexpected TPM state entry. Check the machine directory.".into());
    }
    // Relative paths: swtpm keeps this working directory, and its options split on commas.
    let output = tools::command(Tool::Swtpm)
        .current_dir(dir)
        .args(["socket", "--tpm2", "--daemon", "--tpmstate"])
        .arg(format!("dir={TPM_STATE},mode=0600"))
        .arg("--ctrl")
        .arg(format!("type=unixio,path={TPM_SOCKET},mode=0600,terminate"))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => crate::no_swtpm(),
            _ => format!("Cannot start swtpm ({e})"),
        })?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("swtpm startup failed. {}", error.trim().chars().take(400).collect::<String>()));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_tpm_is_attached_to_disk_boots_only_and_its_state_folder_must_be_private() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let (cfg, plain, devices) =
        (Definition { tpm: true, ..Default::default() }, Definition::default(), Passthrough::default());
    let boot = |config, setup| Boot {
        id: MachineId::nil(),
        config,
        dir,
        image: dir,
        key: None,
        data: &[],
        forwards: &[],
        shares: &[],
        efi: None,
        devices: &devices,
        optical: None,
        installer: false,
        disc_prompt: false,
        floppy: None,
        setup,
    };
    let setup = Setup {
        kernel: None,
        initrd: None,
        restarts: true,
        append: "",
        seed: None,
        drivers: None,
        online: false,
        tpm: false,
    };
    let args = |plan: &Boot<'_>| preview(plan).unwrap().join(" ");
    let with = args(&boot(&cfg, None));
    // The machine has this computer's architecture, which on a Mac is Arm64 with its own TPM device.
    let arm = cfg.architecture.resolved() == Architecture::Aarch64;
    assert!(with.contains(&tpm_args(arm).join(" ")), "{with}");
    assert!(!with.contains("tcp"), "{with}");
    assert!(!args(&boot(&plain, None)).contains("tpm"));
    assert!(wants_tpm(&boot(&cfg, None)) && !wants_tpm(&boot(&cfg, Some(setup))));
    // An installer that checks for a TPM gets the machine's during setup.
    let checks = Setup {
        kernel: None,
        initrd: None,
        restarts: true,
        append: "",
        seed: None,
        drivers: None,
        online: false,
        tpm: true,
    };
    assert!(wants_tpm(&boot(&cfg, Some(checks))));
    // Secure Boot turns on SMM and write protection of the variables flash, and only when asked for.
    fs::write(dir.join("code.fd"), [0; 64]).unwrap();
    let efi = (dir.join("code.fd"), dir.join("vars.fd"));
    // Named, because the native architecture of a Mac is Arm64, which has no Q35.
    let uefi = Definition {
        architecture: Architecture::X86_64,
        firmware: boxcraft_model::Firmware::Uefi,
        ..Default::default()
    };
    let secure = Definition { secure_boot: boxcraft_model::SecureBoot::Capable, ..uefi.clone() };
    let on = args(&Boot { efi: Some(&efi), ..boot(&secure, None) });
    assert!(on.contains("-machine q35,smm=on "), "{on}");
    assert!(on.contains("-global driver=cfi.pflash01,property=secure,value=on -drive if=pflash,unit=0"), "{on}");
    let off = args(&Boot { efi: Some(&efi), ..boot(&uefi, None) });
    assert!(off.contains("-machine q35 ") && !off.contains("smm") && !off.contains("secure"), "{off}");
    // Arm has no SMM: a protected flash there would be one its firmware could never write.
    let arm = Definition { architecture: Architecture::Aarch64, ..secure.clone() };
    let arm = args(&Boot { efi: Some(&efi), ..boot(&arm, None) });
    assert!(arm.contains("-machine virt") && !arm.contains("smm") && !arm.contains("property=secure"), "{arm}");
    // An encrypted disk names a secret read from standard input. The passphrase is never an argument.
    let keyed = args(&Boot { key: Some("synthetic-passphrase"), ..boot(&plain, None) });
    assert!(keyed.contains("-object secret,id=disk-key,file=/dev/stdin"), "{keyed}");
    assert!(keyed.contains(r#""encrypt":{"format":"luks","key-secret":"disk-key"}"#), "{keyed}");
    assert!(!keyed.contains("synthetic") && !args(&boot(&plain, None)).contains("secret"));
    // A link in place of the state folder is refused before swtpm could follow it.
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), dir.join(TPM_STATE)).unwrap();
    assert!(start_tpm(dir).unwrap_err().starts_with("Unexpected TPM state entry"));
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    fs::write(dir.join(TPM_SOCKET), "not a socket").unwrap();
    assert!(checked_path(dir, TPM_SOCKET, true).is_err());
}

/// Take the startup lease, check the session entries QEMU will replace and record the new identity.
fn register(run: &Instance) -> Result<File, String> {
    let guard = lock(&run.dir, "startup.lock")?;
    for name in ["display", SECOND_DISPLAY, "commands", "monitor", "agent", TPM_SOCKET, serial::SOCKET] {
        checked_path(&run.dir, name, true).map_err(text)?;
    }
    checked_path(&run.dir, "qemu.pid", false).map_err(text)?;
    checked_path(&run.dir, "runtime.json", false).map_err(text)?;
    let mut file = tempfile::NamedTempFile::new_in(&run.dir).map_err(text)?;
    serde_json::to_writer(file.as_file_mut(), run).map_err(text)?;
    file.as_file().sync_all().map_err(text)?;
    file.persist(run.dir.join("runtime.json")).map_err(text)?;
    Ok(guard)
}

/// The identity, private sockets and pid file that let other BoxCraft clients find this QEMU.
fn session_args(cmd: &mut Command, run: &Instance) {
    cmd.current_dir(&run.dir).arg("-pidfile").arg(run.dir.join("qemu.pid")).args([
        "-name",
        &run.name(),
        "-qmp",
        "unix:monitor,server=on,wait=off",
        "-qmp",
        "unix:commands,server=on,wait=off",
        "-vnc",
        "unix:display",
    ]);
}

/// Run a disposable guest as a child of this process, with no window and no console attached here.
/// It ends with the caller's terminal session, unlike a detached disk guest. `cmd` holds the
/// machine and media; `dir` is a private folder for this machine's live session.
pub(crate) fn headless(mut cmd: Command, dir: &Path, id: MachineId, emulated: bool) -> Result<LiveSession, String> {
    if Instance::load(dir, id).is_ok_and(|run| run.running()) {
        return Err("This machine already has a live session. Reconnect to its console or power it off.".into());
    }
    let run = Instance {
        dir: dir.into(),
        token: MachineId::new_v4(),
        id,
        guided: false,
        optical: false,
        floppy: false,
        network: false,
        clipboard: Default::default(),
        live: true,
        emulated,
        balloon: false,
    };
    session_args(&mut cmd, &run);
    let _guard = register(&run)?;
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, crate::windows::CREATE_NO_WINDOW);
    let mut child = cmd.spawn().map_err(|e| format!("Cannot start QEMU. Install qemu-system-x86_64 ({e})"))?;
    // Like a Linux child, QEMU ends with this process, however this process ends.
    #[cfg(windows)]
    if let Err(e) = crate::windows::job(&child).map(std::mem::forget) {
        let _ = child.kill();
        return Err(format!("Cannot tie QEMU to this process ({e})"));
    }
    // Hold the startup lease until the pid file names this QEMU, so a second start cannot replace its sockets.
    for _ in 0..500 {
        if run.running() {
            break;
        }
        if let Some(status) = child.try_wait().map_err(text)? {
            return Err(format!("QEMU stopped during startup ({status})"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut session = LiveSession::local(child, None);
    session.emulated = emulated;
    Ok(session)
}

#[test]
fn a_headless_session_is_named_and_reachable_only_through_private_sockets() {
    let id = MachineId::new_v4();
    let run: Instance = serde_json::from_value(json!({"id":id,"token":id,"guided":false,"optical":false})).unwrap();
    assert!(!run.live && !run.emulated);
    let run = Instance { dir: "/x".into(), ..run };
    let mut cmd = Command::new("qemu");
    session_args(&mut cmd, &run);
    let args: Vec<_> = cmd.get_args().map(|arg| arg.to_str().unwrap()).collect();
    let name = format!("BoxCraft-{id}");
    let pid = Path::new("/x").join("qemu.pid");
    assert_eq!(
        args,
        [
            "-pidfile",
            pid.to_str().unwrap(),
            "-name",
            name.as_str(),
            "-qmp",
            "unix:monitor,server=on,wait=off",
            "-qmp",
            "unix:commands,server=on,wait=off",
            "-vnc",
            "unix:display"
        ]
    );
    assert_eq!(cmd.get_current_dir(), Some(Path::new("/x")));
}

/// QEMU's filter-buffer holds every packet of the adapter, in both directions, and releases them together
/// each interval. It is not a fixed latency and has no rate or loss setting. `position=head` keeps it on the
/// outer side of any filter added without a position, so a capture there sees packets when the guest does.
fn delay(ms: u16) -> Value {
    json!({"qom-type":"filter-buffer","id":"delay0","netdev":"nat0","queue":"all","position":"head","interval":u32::from(ms) * 1000})
}

/// Guided setup ignores the saved network: offline unless its recipe downloads packages.
fn wants_network(cfg: &Definition, setup: Option<&Setup<'_>>) -> bool {
    setup.map_or(cfg.network != Network::Disconnected, |setup| setup.online)
}

/// Host-only is the same user-mode stack with `restrict=on`: QEMU drops everything the guest sends
/// beyond the virtual subnet, so only DHCP and the loopback port forwards below still work.
fn nat(forwards: &[Forward], host_only: bool) -> Result<String, String> {
    let mut options = String::from(if host_only { "user,id=nat0,restrict=on" } else { "user,id=nat0" });
    for rule in forwards {
        rule.validate().map_err(text)?;
        options.push_str(&format!(",hostfwd={}:127.0.0.1:{}-:{}", rule.protocol, rule.host_port, rule.guest_port));
    }
    Ok(options)
}

/// QEMU cannot listen on a forwarded host port that another program, or another guest, already has.
fn taken_port(error: &str, forwards: &[Forward]) -> Option<String> {
    let rule = forwards.iter().find(|rule| {
        let hostfwd = format!("{}:127.0.0.1:{}-:{}", rule.protocol, rule.host_port, rule.guest_port);
        error.contains(&format!("Could not set up host forwarding rule '{hostfwd}'"))
    })?;
    let protocol = rule.protocol.to_string().to_uppercase();
    Some(format!(
        "{protocol} port {} on this computer is already in use, by another program or another guest, so the machine was not started. Stop what uses it, or choose another host port for the rule to guest port {} in Port forwarding.",
        rule.host_port, rule.guest_port
    ))
}

/// Internal guests of one library exchange Ethernet frames over a multicast group joined on the
/// loopback interface only, so nothing leaves this computer and no host interface gets an address.
/// The group and port come from the library's machine folder, so separate libraries do not meet.
// shortcut: other local programs can join the group, move to a private Unix socket switch if that matters.
fn internal(library: &Path) -> String {
    let hash = library
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193));
    format!(
        "socket,id=nat0,mcast=239.255.{}.{}:{},localaddr=127.0.0.1",
        hash >> 8 & 255,
        hash & 255,
        49152 + (hash >> 16) % 16384
    )
}

// QEMU serves 9p requests inside the exported folder. The guest decides whether to mount it.
// Without a privileged helper, security_model=none is the only one that keeps host files
// readable as ordinary files, so a writable share lets the guest act there as the host user.
fn virtfs(share: &Share, index: usize) -> Result<String, String> {
    share.validate().map_err(text)?;
    let path = Path::new(&share.path);
    // The engine saved a resolved path. A link or missing folder means it changed since review.
    if !path.is_dir() || path.canonicalize().ok().as_deref() != Some(path) {
        return Err(format!("Shared folder {} is missing or has moved. Review the shared folders.", share.tag));
    }
    Ok(format!(
        "local,id=share{index},mount_tag={},security_model=none,readonly={},path={}",
        share.tag,
        if share.read_only { "on" } else { "off" },
        share.path.replace(',', ",,")
    ))
}

#[cfg(unix)]
#[test]
fn shared_folders_are_read_only_unless_asked_and_must_still_be_the_saved_folder() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap().join("a,readonly=off");
    fs::create_dir(&dir).unwrap();
    let mut share = Share { tag: "docs".into(), path: dir.to_str().unwrap().into(), read_only: true };
    let escaped = share.path.replace(',', ",,");
    assert_eq!(
        virtfs(&share, 0).unwrap(),
        format!("local,id=share0,mount_tag=docs,security_model=none,readonly=on,path={escaped}")
    );
    share.read_only = false;
    assert!(virtfs(&share, 1).unwrap().starts_with("local,id=share1,mount_tag=docs,security_model=none,readonly=off,"));
    let link = dir.with_file_name("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    for (tag, path) in [("docs", link.as_path()), ("docs", &dir.join("missing")), ("docs,x=y", &dir)] {
        let bad = Share { tag: tag.into(), path: path.to_str().unwrap().into(), read_only: true };
        assert!(virtfs(&bad, 0).is_err());
    }
}

#[test]
fn forwarding_only_listens_on_loopback() {
    assert_eq!(nat(&[], false).unwrap(), "user,id=nat0");
    let rules = ["tcp:2222:22".parse().unwrap(), "udp:4000:9000".parse().unwrap()];
    assert_eq!(
        nat(&rules, false).unwrap(),
        "user,id=nat0,hostfwd=tcp:127.0.0.1:2222-:22,hostfwd=udp:127.0.0.1:4000-:9000"
    );
    assert_eq!(nat(&rules[..1], true).unwrap(), "user,id=nat0,restrict=on,hostfwd=tcp:127.0.0.1:2222-:22");
    // A host port QEMU could not listen on is named, with the rule it belongs to.
    for (rule, other) in [(rules[0], rules[1]), (rules[1], rules[0])] {
        let error = format!(
            "qemu-system-aarch64: -netdev {}: Could not set up host forwarding rule '{}:127.0.0.1:{}-:{}'",
            nat(&rules, false).unwrap(),
            rule.protocol,
            rule.host_port,
            rule.guest_port
        );
        let taken = taken_port(&error, &rules).unwrap();
        assert!(taken.contains(&rule.host_port.to_string()) && !taken.contains(&other.host_port.to_string()));
    }
    assert!(taken_port("Could not open 'disk.qcow2'", &rules).is_none());
    // An internal segment stays on loopback, is stable for a library and differs between libraries.
    let segment = internal(Path::new("/a/lab.json.machines"));
    assert!(segment.starts_with("socket,id=nat0,mcast=239.255.") && segment.ends_with(",localaddr=127.0.0.1"));
    assert_eq!(segment, internal(Path::new("/a/lab.json.machines")));
    assert_ne!(segment, internal(Path::new("/b/lab.json.machines")));
    let port: u32 = segment.split([':', ',']).nth(3).unwrap().parse().unwrap();
    assert!((49152..65536).contains(&port));
    // Bridged without a usable bridge is refused before QEMU starts, with the reason.
    let bridged = Definition { network: Network::Bridged, ..Default::default() };
    assert!(preflight(&bridged, false).unwrap_err().contains("Bridged"));
    // A definition saved on a computer with more CPUs is refused before anything is looked up or started.
    if let Some(host) = crate::cpu_count().and_then(|n| u16::try_from(n).ok()).filter(|&n| n < 1024) {
        let big = Definition { name: "Lab".into(), cpus: host + 1, ..Default::default() };
        assert!(preflight(&big, false).unwrap_err().contains(&format!("has {host} CPU")));
    }
    // A definition saved on a computer with more memory is refused before anything is looked up or started.
    let total = crate::memory().total_mib.and_then(|mib| u32::try_from(mib).ok()).filter(|&mib| mib < 16_777_216);
    if let Some(total) = total {
        let big = Definition { name: "Lab".into(), memory_mib: total + 1, overcommit: true, ..Default::default() };
        assert!(preflight(&big, false).unwrap_err().contains(&format!("has {total} MiB")));
    }
}

#[cfg(unix)]
#[test]
fn session_files_reject_links_and_unexpected_socket_targets() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let original = dir.join("original");
    fs::write(&original, "preserve me").unwrap();
    std::os::unix::fs::symlink(&original, dir.join("startup.lock")).unwrap();
    fs::hard_link(&original, dir.join("qemu.pid")).unwrap();
    assert!(lock(dir, "startup.lock").is_err());
    assert!(checked_path(dir, "qemu.pid", false).is_err());
    fs::write(dir.join("display"), "unrelated file").unwrap();
    assert!(checked_path(dir, "display", true).is_err());
    assert_eq!(fs::read_to_string(original).unwrap(), "preserve me");
}

#[cfg(unix)]
#[test]
fn a_socket_path_longer_than_sockaddr_un_allows_is_still_reached() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("a".repeat(60)).join("b".repeat(60));
    fs::create_dir_all(&dir).unwrap();
    // Bind at a short path, then move the socket where no client could name it directly.
    let listener = std::os::unix::net::UnixListener::bind(root.path().join("s")).unwrap();
    fs::rename(root.path().join("s"), dir.join("display")).unwrap();
    let _client = socket(&dir, "display").unwrap();
    listener.accept().unwrap();
}

#[cfg(unix)]
#[test]
#[ignore = "started by a_running_process_is_found_by_its_session_name"]
fn a_process_that_waits() {
    std::thread::sleep(Duration::from_secs(30));
}

#[cfg(windows)]
#[test]
fn a_session_runs_while_its_display_socket_answers() {
    let root = tempfile::tempdir().unwrap();
    let id = MachineId::new_v4();
    let run = Instance {
        dir: root.path().into(),
        ..serde_json::from_value(json!({"id":id,"token":id,"guided":false,"optical":false})).unwrap()
    };
    fs::write(root.path().join("qemu.pid"), "4242").unwrap();
    assert!(!run.running());
    let listener = uds_windows::UnixListener::bind(root.path().join("display")).unwrap();
    assert!(run.running());
    // A crashed QEMU leaves its socket file behind, and nothing answers there.
    drop(listener);
    assert!(!run.running());
}

// Windows shows no process's arguments, so `running` asks the display socket instead.
#[cfg(unix)]
#[test]
fn a_running_process_is_found_by_its_session_name() {
    let root = tempfile::tempdir().unwrap();
    let id = MachineId::new_v4();
    let run = Instance {
        dir: root.path().into(),
        ..serde_json::from_value(json!({"id":id,"token":id,"guided":false,"optical":false})).unwrap()
    };
    // This test binary, waiting in the test below, with the session name as one more argument.
    // A shell or a multicall sleep could drop or reject it.
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "managed::a_process_that_waits", &run.name()])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    fs::write(root.path().join("qemu.pid"), child.id().to_string()).unwrap();
    // The kernel lets a spawner go before the new program's arguments are readable, as `headless` allows for.
    let seen = (0..100).any(|_| {
        let up = run.running();
        if !up {
            std::thread::sleep(Duration::from_millis(20));
        }
        up
    });
    assert!(seen);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!run.running());
}

#[test]
fn stale_pid_is_not_an_orderly_exit_or_permission_to_control() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let id = MachineId::new_v4();
    fs::write(
        dir.join("runtime.json"),
        json!({"id":id,"token":MachineId::new_v4(),"guided":false,"optical":false}).to_string(),
    )
    .unwrap();
    let session = Instance::load(dir, id).unwrap();
    assert_eq!(session.state().unwrap(), "off");
    assert_eq!(session.status_result(Err(io::ErrorKind::ConnectionReset.into())).unwrap(), "off");
    fs::write(dir.join("qemu.pid"), std::process::id().to_string()).unwrap();
    assert_eq!(session.state().unwrap(), "interrupted");
    assert_eq!(session.status_result(Err(io::ErrorKind::UnexpectedEof.into())).unwrap(), "interrupted");
    assert!(session.quit().is_err());
}

fn snapshot_list(nodes: &Value) -> Result<Vec<(String, bool)>, String> {
    let invalid = "QEMU returned an incomplete snapshot list";
    let disk = nodes
        .as_array()
        .and_then(|nodes| nodes.iter().find(|n| n["node-name"] == "system"))
        .ok_or("The system disk is not attached to this session")?;
    let mut list = Vec::new();
    for row in disk["image"]["snapshots"].as_array().into_iter().flatten() {
        let name = row["name"].as_str().ok_or(invalid)?;
        list.push((name.to_owned(), row["vm-state-size"].as_u64().ok_or(invalid)? > 0));
    }
    Ok(list)
}

#[test]
fn live_snapshot_list_reads_only_the_system_disk_and_marks_saved_memory() {
    let nodes = json!([
        {"node-name":"cdrom","image":{"snapshots":[{"name":"Other","vm-state-size":1}]}},
        {"node-name":"system","image":{"snapshots":[
            {"name":"Offline","vm-state-size":0},{"name":"Live","vm-state-size":4096}]}}
    ]);
    assert_eq!(snapshot_list(&nodes).unwrap(), [("Offline".to_owned(), false), ("Live".to_owned(), true)]);
    assert!(snapshot_list(&json!([{"node-name":"system","image":{}}])).unwrap().is_empty());
    assert!(snapshot_list(&json!([{"node-name":"cdrom"}])).is_err());
    assert!(snapshot_list(&json!([{"node-name":"system","image":{"snapshots":[{"name":"Odd"}]}}])).is_err());
}

fn sample(
    nat: bool,
    status: &Value,
    cpus: &Value,
    memory: &Value,
    blocks: &Value,
    counters: &Value,
    balloon: Option<&(Value, Value)>,
) -> Result<crate::Activity, String> {
    let invalid = "QEMU returned an incomplete activity sample";
    // A live ISO session has no system disk and reports no disk traffic.
    let disk = counters.as_array().and_then(|devices| devices.iter().find(|d| d["node-name"] == "system"));
    let bytes = |name: &str| disk.map_or(Some(0), |d| d["stats"][name].as_u64()).ok_or(invalid);
    let optical_media =
        blocks.as_array().ok_or(invalid)?.iter().any(|d| d["removable"] == true && d["inserted"].is_object());
    Ok(crate::Activity {
        state: status["status"].as_str().ok_or(invalid)?.to_owned(),
        cpus: cpus.as_array().ok_or(invalid)?.len(),
        memory_bytes: memory["base-memory"].as_u64().ok_or(invalid)?,
        balloon_bytes: balloon.map(|(size, _)| size["actual"].as_u64().ok_or(invalid)).transpose()?,
        // QEMU reports all ones until the guest's driver sends its first statistics.
        guest_available_bytes: balloon
            .and_then(|(_, stats)| stats["stats"]["stat-available-memory"].as_u64())
            .filter(|bytes| *bytes != u64::MAX),
        nat,
        optical_media,
        read_bytes: bytes("rd_bytes")?,
        written_bytes: bytes("wr_bytes")?,
        remote_display: None,
    })
}

#[test]
fn activity_uses_only_the_system_disk_and_excludes_private_paths() {
    let probe = |counters: &Value| {
        sample(
            true,
            &json!({"status":"paused"}),
            &json!([{}, {}]),
            &json!({"base-memory": 536870912}),
            &json!([{"removable":true,"inserted":{"file":"/private/path.iso"}}]),
            counters,
            None,
        )
    };
    let data = probe(&json!([
        {"node-name":"cdrom","stats":{"rd_bytes":99,"wr_bytes":99}},
        {"node-name":"system","stats":{"rd_bytes":5,"wr_bytes":17}}
    ]))
    .unwrap();
    assert!(data.optical_media && data.nat);
    assert_eq!((data.cpus, data.read_bytes, data.written_bytes), (2, 5, 17));
    assert!(!serde_json::to_string(&data).unwrap().contains("private"));
    let live = probe(&json!([{"node-name":"cdrom","stats":{"rd_bytes":99,"wr_bytes":99}}])).unwrap();
    assert_eq!((live.read_bytes, live.written_bytes), (0, 0));
    assert!(probe(&json!([{"node-name":"system","stats":{"rd_bytes":1}}])).is_err());
    // No balloon, no balloon fields: the sample of an untouched guest is unchanged.
    assert!(!serde_json::to_string(&data).unwrap().contains("balloon"));
}

#[test]
fn activity_reports_the_balloon_and_guest_memory_only_once_the_driver_answers() {
    let probe = |balloon: &(Value, Value)| {
        sample(
            false,
            &json!({"status":"running"}),
            &json!([{}]),
            &json!({"base-memory": 2u64 << 30}),
            &json!([]),
            &json!([]),
            Some(balloon),
        )
    };
    let silent =
        probe(&(json!({"actual": 2u64 << 30}), json!({"stats":{"stat-available-memory":u64::MAX},"last-update":0})));
    let silent = silent.unwrap();
    assert_eq!((silent.balloon_bytes, silent.guest_available_bytes), (Some(2 << 30), None));
    let shrunk =
        probe(&(json!({"actual": 1u64 << 30}), json!({"stats":{"stat-available-memory":700u64 << 20}}))).unwrap();
    assert_eq!(
        (shrunk.memory_bytes, shrunk.balloon_bytes, shrunk.guest_available_bytes),
        (2 << 30, Some(1 << 30), Some(700 << 20))
    );
    assert!(probe(&(json!({}), json!({}))).is_err());
}

// The definitions here take this computer's architecture and check the PC's devices.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_disc_installer_boots_its_own_loader_and_may_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| {
        let path = dir.path().join(name);
        fs::write(&path, b"").unwrap();
        path
    };
    let (image, iso, seed, kernel) = (file("disk.qcow2"), file("setup.iso"), file("seed.iso"), file("vmlinuz"));
    let config = Definition { serial: boxcraft_model::Serial::Socket, ..Default::default() };
    // Parsed like a saved session, so fields added later keep their defaults.
    let run: Instance =
        serde_json::from_value(json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":true,"optical":true}))
            .unwrap();
    let args = |kernel: Option<&Path>, restarts: bool| {
        let setup = Setup {
            kernel,
            initrd: kernel,
            restarts,
            append: "quiet ---",
            seed: Some(&seed),
            drivers: None,
            online: false,
            tpm: false,
        };
        let plan = Boot {
            id: run.id,
            config: &config,
            dir: dir.path(),
            image: &image,
            key: None,
            data: &[],
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &Passthrough::default(),
            optical: Some(&iso),
            installer: true,
            disc_prompt: false,
            floppy: None,
            setup: Some(setup),
        };
        let cmd = command(&plan, &run).unwrap();
        cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    let has = |args: &[String], part: &str| args.iter().any(|arg| arg.contains(part));
    let disc = args(None, true);
    assert!(!has(&disc, "-kernel") && !has(&disc, "-initrd") && !has(&disc, "-no-reboot") && !has(&disc, "quiet"));
    // The installer is tried once, then every restart boots the new disk. Nothing else is attached.
    for part in ["order=c,once=d", "index=2,id=optical2", "index=3,id=optical3", "file:install.log", "none"] {
        assert!(has(&disc, part), "{part}");
    }
    // An installer that only restarts when it is done, like bsdinstall, stops there instead.
    let once = args(None, false);
    assert!(!has(&once, "-kernel") && has(&once, "-no-reboot") && has(&once, "order=c,once=d"));
    let direct = args(Some(&kernel), false);
    assert!(has(&direct, "-kernel") && has(&direct, "-no-reboot") && has(&direct, "file:install.log"));
    // The marker file is the only serial port of an install, whatever the machine's own setting.
    assert!(!has(&disc, "serial0") && !has(&direct, "serial0"));
}

#[test]
fn ordinary_qemu_disk_boot_can_power_off_on_guest_reset() {
    use boxcraft_model::GuestReset;
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("disk.qcow2");
    std::fs::write(&image, "").unwrap();
    let configuration = Definition { architecture: Architecture::X86_64, ..Default::default() };
    let disk_boot = |guest_reset, installer, setup| {
        let config = Definition { guest_reset, ..configuration.clone() };
        preview(&Boot {
            id: MachineId::nil(),
            config: &config,
            dir: dir.path(),
            image: &image,
            key: None,
            data: &[],
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &Passthrough::default(),
            optical: None,
            installer,
            disc_prompt: false,
            floppy: None,
            setup,
        })
        .unwrap()
        .iter()
        .any(|arg| arg == "-no-reboot")
    };
    let setup = |restarts| Setup {
        kernel: None,
        initrd: None,
        restarts,
        append: "",
        seed: None,
        drivers: None,
        online: false,
        tpm: false,
    };
    assert!(!disk_boot(GuestReset::Restart, false, None));
    assert!(disk_boot(GuestReset::Shutdown, false, None));
    assert!(!disk_boot(GuestReset::Shutdown, true, None));
    assert!(!disk_boot(GuestReset::Shutdown, true, Some(setup(true))));
    assert!(disk_boot(GuestReset::Restart, true, Some(setup(false))));
}

#[test]
fn data_disks_fill_the_free_drive_slots_and_a_saved_disc_is_inserted_without_booting_first() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| {
        let path = dir.path().join(name);
        fs::write(&path, b"").unwrap();
        path
    };
    let (image, iso) = (file("disk.qcow2"), file("saved.iso"));
    let data = [file("data-a.qcow2"), file("data-b.qcow2"), file("data-c.qcow2")];
    let run: Instance =
        serde_json::from_value(json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":false,"optical":true}))
            .unwrap();
    let with = |config: Definition, data: &[PathBuf], installer| {
        let plan = Boot {
            id: run.id,
            config: &config,
            dir: dir.path(),
            image: &image,
            key: None,
            data,
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &Passthrough::default(),
            optical: Some(&iso),
            installer,
            disc_prompt: false,
            floppy: None,
            setup: None,
        };
        command(&plan, &run).map(|cmd| cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>())
    };
    let args = |architecture, data: &[PathBuf], installer| {
        with(Definition { architecture, ..Default::default() }, data, installer)
    };
    let has = |args: &[String], part: &str| args.iter().any(|arg| arg.contains(part));
    let modern = args(Architecture::X86_64, &data, false).unwrap();
    for part in [
        "ide-hd,bus=ide.0,unit=0,drive=system",
        "ide-hd,bus=ide.1,unit=0,drive=data0",
        "ide-hd,bus=ide.4,unit=0,drive=data1",
        "ide-hd,bus=ide.5,unit=0,drive=data2",
        "data-c.qcow2",
        "index=2,id=optical2",
    ] {
        assert!(has(&modern, part), "{part}");
    }
    // A saved disc is inserted but the disk boots. Only an installer start boots the disc once.
    assert!(has(&modern, "order=c,menu=on") && !has(&modern, "once=d"));
    // An untouched clock adds nothing, which leaves QEMU's UTC base.
    assert!(!has(&modern, "-rtc"));
    assert!(has(&args(Architecture::X86_64, &data, true).unwrap(), "order=c,once=d"));
    let legacy = args(Architecture::X86, &data[..1], false).unwrap();
    assert!(has(&legacy, "ide-hd,bus=ide.0,unit=1,drive=data0"));
    // Both profiles get a tablet the console can place: on UHCI for a legacy PC, on xHCI otherwise.
    assert!(has(&legacy, "piix3-usb-uhci,id=pointer") && has(&legacy, "usb-tablet,bus=pointer.0"));
    assert!(has(&modern, "qemu-xhci,id=pointer") && has(&modern, "usb-tablet,bus=pointer.0"));
    assert!(args(Architecture::X86, &data[..2], false).unwrap_err().contains("free drive slots"));
    // A 64-bit guest set to IDE is on the legacy PC with its one free slot, and keeps its pointer.
    let machine = |args: &[String], name: &str| args.windows(2).any(|pair| pair[0] == "-machine" && pair[1] == name);
    let ide = Definition {
        architecture: Architecture::X86_64,
        disk_controller: boxcraft_model::DiskController::Ide,
        ..Default::default()
    };
    let old = with(ide.clone(), &data[..1], false).unwrap();
    assert!(machine(&old, "pc") && machine(&modern, "q35") && machine(&legacy, "pc"));
    assert!(has(&old, "ide-hd,bus=ide.0,unit=1,drive=data0") && has(&old, "qemu-xhci,id=pointer"));
    assert!(with(ide, &data[..2], false).unwrap_err().contains("free drive slots"));
    // The guest agent channel follows the guest label unless the machine says otherwise.
    let labelled = |guest: &str, guest_agent| {
        let config =
            Definition { guest: guest.into(), guest_agent, architecture: Architecture::X86_64, ..Default::default() };
        has(&with(config, &[], false).unwrap(), "org.qemu.guest_agent.0")
    };
    assert!(has(&modern, "virtio-serial-pci") && labelled("Debian", None) && !labelled("Debian", Some(false)));
    assert!(!labelled("ReactOS", None) && labelled("ReactOS", Some(true)));
    let dos = Definition { guest: "FreeDOS".into(), architecture: Architecture::X86_64, ..Default::default() };
    assert!(!has(&with(dos, &[], false).unwrap(), "virtio-serial"));
}

#[test]
fn virtio_and_nvme_disks_and_the_random_number_generator_keep_their_pci_slots() {
    use boxcraft_model::DiskController;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| {
        let path = dir.path().join(name);
        fs::write(&path, b"").unwrap();
        path
    };
    let (image, iso) = (file("disk.qcow2"), file("saved.iso"));
    let data = [file("data-a.qcow2"), file("data-b.qcow2")];
    let run: Instance =
        serde_json::from_value(json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":false,"optical":true}))
            .unwrap();
    let busy_run: Instance = serde_json::from_value(
        json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":false,"optical":true,"network":true,"balloon":true}),
    )
    .unwrap();
    let start_with = |config: Definition, installer, run: &Instance| {
        let plan = Boot {
            id: run.id,
            config: &config,
            dir: dir.path(),
            image: &image,
            key: None,
            data: &data,
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &Passthrough::default(),
            optical: Some(&iso),
            installer,
            disc_prompt: false,
            floppy: None,
            setup: None,
        };
        let cmd = command(&plan, run).unwrap();
        cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    let start = |config, installer| start_with(config, installer, &run);
    let args = |config| start(config, false);
    let devices = |args: &[String]| -> Vec<String> {
        args.windows(2).filter(|pair| pair[0] == "-device").map(|pair| pair[1].clone()).collect()
    };
    let pinned = |args: &[String]| -> Vec<String> {
        devices(args).into_iter().filter(|device| device.contains(",addr=")).collect()
    };
    let x86 = |disk_controller| Definition {
        architecture: Architecture::X86_64,
        disk_controller,
        network: Network::Disconnected,
        ..Default::default()
    };
    for (controller, model) in [(DiskController::Virtio, VIRTIO_BLOCK), (DiskController::Nvme, "nvme")] {
        let plain = args(x86(controller));
        let listed = devices(&plain);
        assert!(listed.iter().any(|d| d.starts_with(&format!("{model},drive=system")) && d.contains(",addr=0x05")));
        assert!(listed.iter().any(|d| d.starts_with(&format!("{model},drive=data1")) && d.ends_with("addr=0x07")));
        assert!(!listed.iter().any(|d| d.starts_with("ide-hd")), "{listed:?}");
        // The CD stays on the board's SATA ports. The disk is named to the firmware only when it boots first, and
        // an installer start leaves the order to -boot, as a SATA disk does.
        assert!(plain.iter().any(|arg| arg.contains("if=ide,index=2,id=optical2")) && plain.contains(&"-boot".into()));
        let first =
            |args: &[String]| devices(args).iter().any(|d| d.contains("drive=system") && d.contains("bootindex"));
        assert!(first(&plain) && !first(&start(x86(controller), true)));
        // Turning other devices on or off moves none of the devices with a fixed slot.
        let busier = Definition {
            network: Network::Nat,
            guest_agent: Some(true),
            sound: true,
            balloon: true,
            ..x86(controller)
        };
        let busy = start_with(busier, false, &busy_run);
        assert!(devices(&busy).iter().any(|d| d.starts_with("e1000")), "{busy:?}");
        assert!(devices(&busy).iter().any(|d| d.contains("balloon")), "{busy:?}");
        assert_eq!(pinned(&busy), pinned(&plain));
        // Guided setup's answers name a SATA disk, so it is refused before anything is made.
        assert!(preflight(&Definition { name: "Lab".into(), ..x86(controller) }, true).unwrap_err().contains("SATA"));
        let quieter = Definition { guest_agent: Some(false), rng: false, ..x86(controller) };
        assert_eq!(pinned(&args(quieter)), pinned(&plain)[1..]);
    }
    // A new machine has the generator, ahead of every device that takes a free slot.
    let sata = args(x86(DiskController::Sata));
    assert_eq!(devices(&sata)[0], "virtio-rng-pci-non-transitional,rng=rng0,addr=0x04");
    // A machine saved before the setting has none, so its arguments stay as they were. Turning it on only adds it.
    let saved: Definition = serde_json::from_value(json!({
        "name":"Old", "guest":"Linux", "cpus":1, "memory_mib":512, "disk_gib":1, "network":"disconnected",
        "architecture":"x86_64"
    }))
    .unwrap();
    let old = args(saved.clone());
    assert!(!old.iter().any(|arg| arg.contains("rng")) && pinned(&old).is_empty(), "{old:?}");
    let with_rng = args(Definition { rng: true, ..saved });
    let at = with_rng.iter().position(|arg| arg == "-object").unwrap();
    assert_eq!([&with_rng[..at], &with_rng[at + 4..]].concat(), old);
    // A 32-bit machine is always on IDE, whatever is saved.
    assert_eq!(
        DiskBus::of(&Definition { architecture: Architecture::X86, ..x86(DiskController::Virtio) }),
        DiskBus::Ide
    );
}

// The definitions here take this computer's architecture and check the PC's devices.
#[cfg(target_arch = "x86_64")]
#[test]
fn guided_setup_reaches_the_network_only_for_an_online_recipe_and_never_forwards_ports() {
    let devices = Passthrough::default();
    let forwards = [Forward { protocol: boxcraft_model::Transport::Tcp, host_port: 2222, guest_port: 22 }];
    let card = std::cell::Cell::new(boxcraft_model::NetworkCard::E1000);
    let argv = |network: Network, setup: Option<bool>| {
        let cfg = Definition {
            network,
            network_card: card.get(),
            serial: boxcraft_model::Serial::Log,
            sound: true,
            network_delay_ms: 50,
            clock: Clock::Local,
            ..Default::default()
        };
        let path = Path::new("/nonexistent");
        let setup = setup.map(|online| Setup {
            kernel: Some(path),
            initrd: Some(path),
            restarts: false,
            append: "---",
            seed: None,
            drivers: None,
            online,
            tpm: false,
        });
        let network = wants_network(&cfg, setup.as_ref());
        let run = Instance {
            dir: path.into(),
            token: MachineId::nil(),
            id: MachineId::nil(),
            guided: true,
            optical: false,
            floppy: false,
            network,
            clipboard: Default::default(),
            live: false,
            emulated: false,
            balloon: setup.is_none(),
        };
        let plan = Boot {
            id: run.id,
            config: &cfg,
            dir: path,
            image: path,
            key: None,
            data: &[],
            forwards: &forwards,
            shares: &[],
            efi: None,
            devices: &devices,
            optical: None,
            installer: false,
            disc_prompt: false,
            floppy: None,
            setup,
        };
        let cmd = command(&plan, &run).unwrap();
        cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    let has = |args: &[String], a: &str, b: &str| args.windows(2).any(|pair| pair[0] == a && pair[1] == b);
    // The saved NAT setting and its forwards apply to a disk boot only.
    assert!(has(&argv(Network::Nat, None), "-netdev", "user,id=nat0,hostfwd=tcp:127.0.0.1:2222-:22"));
    // The card is the e1000 until the machine names another.
    card.set(boxcraft_model::NetworkCard::Pcnet);
    assert!(argv(Network::Nat, None).iter().any(|arg| arg.starts_with("pcnet,id=nic0,netdev=nat0,mac=")));
    card.set(boxcraft_model::NetworkCard::E1000);
    assert!(argv(Network::Nat, None).iter().any(|arg| arg.starts_with("e1000,id=nic0,netdev=nat0,mac=")));
    // So does the saved serial port.
    let disk = argv(Network::Nat, None);
    assert!(has(&disk, "-chardev", "file,id=serial0,path=serial.fifo") && has(&disk, "-serial", "chardev:serial0"));
    assert!(!argv(Network::Nat, Some(true)).iter().any(|arg| arg.contains("serial0")));
    // A host-local clock is asked for by name.
    assert!(has(&disk, "-rtc", "base=localtime"));
    // A disk boot with sound plays through an output-only codec and opens no capture stream. An install has no card.
    assert!(
        disk.iter().any(|arg| arg.starts_with("pa,id=sound,in.voices=0"))
            && has(&disk, "-device", "hda-output,audiodev=sound")
    );
    assert!(!disk.iter().any(|arg| arg.contains("hda-duplex") || arg.contains("hda-micro")));
    assert!(!argv(Network::Nat, Some(true)).iter().any(|arg| arg.contains("audiodev") || arg.contains("hda")));
    // Only a session started with a balloon has the device.
    assert!(has(&disk, BALLOON[0], BALLOON[1]));
    assert!(!argv(Network::Nat, Some(true)).iter().any(|arg| arg.contains("balloon")));
    // The saved delay is one filter-buffer on the adapter, in microseconds, and never part of an install.
    let filter = r#"{"id":"delay0","interval":50000,"netdev":"nat0","position":"head","qom-type":"filter-buffer","queue":"all"}"#;
    assert!(has(&disk, "-object", filter));
    assert!(!argv(Network::Nat, Some(true)).iter().any(|arg| arg.contains("filter-buffer")));
    // A disk boot has the closed, password-only remote display, created before BoxCraft's own display,
    // and nothing in the arguments names an address or a password. Guided setup has no such display.
    let vnc: Vec<_> = disk.iter().filter(|arg| arg.contains("unix:display") || arg.contains("id=remote")).collect();
    assert_eq!(vnc, ["none,id=remote,password=on", "unix:display"]);
    assert_eq!(disk.iter().filter(|arg| *arg == "-vnc").count(), 2);
    for setup in [false, true] {
        let install = argv(Network::Nat, Some(setup));
        assert!(has(&install, "-vnc", "unix:display") && install.iter().filter(|arg| *arg == "-vnc").count() == 1);
    }
    let offline = argv(Network::Nat, Some(false));
    assert!(has(&offline, "-nic", "none") && !offline.iter().any(|arg| arg == "-netdev"));
    let online = argv(Network::Nat, Some(true));
    assert!(has(&online, "-netdev", "user,id=nat0") && !online.iter().any(|arg| arg.contains("hostfwd")));
    // Setup never inherits Host-only or Internal either, and a disk boot applies each saved mode.
    for (mode, disk) in [
        (Network::HostOnly, "user,id=nat0,restrict=on,hostfwd=tcp:127.0.0.1:2222-:22".to_owned()),
        (Network::Internal, internal(Path::new("/"))),
    ] {
        assert!(has(&argv(mode, None), "-netdev", &disk) && has(&argv(mode, None), "-object", filter));
        assert!(
            has(&argv(mode, Some(false)), "-nic", "none") && has(&argv(mode, Some(true)), "-netdev", "user,id=nat0")
        );
    }
}

// The definitions here take this computer's architecture and check the PC's devices.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_floppy_is_drive_a_boots_first_and_is_write_protected_unless_asked() {
    let dir = tempfile::tempdir().unwrap();
    let sized = |name: &str, bytes: u64| {
        let path = dir.path().join(name);
        fs::File::create(&path).unwrap().set_len(bytes).unwrap();
        path
    };
    let (image, iso, disk, odd) =
        (sized("disk.qcow2", 0), sized("setup.iso", 0), sized("boot,1.img", 1_474_560), sized("odd.img", 1_000_000));
    let config = Definition::default();
    let args = |floppy: Option<(&Path, bool)>, optical: Option<&Path>, guided: bool| {
        let run: Instance = serde_json::from_value(
            json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":guided,"optical":optical.is_some(),"floppy":floppy.is_some() && !guided}),
        )
        .unwrap();
        let plan = Boot {
            id: run.id,
            config: &config,
            dir: dir.path(),
            image: &image,
            data: &[],
            forwards: &[],
            shares: &[],
            efi: None,
            devices: &Passthrough::default(),
            optical,
            installer: optical.is_some(),
            disc_prompt: false,
            floppy,
            setup: None,
            key: None,
        };
        command(&plan, &run).map(|cmd| cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>())
    };
    let has = |args: &[String], part: &str| args.iter().any(|arg| arg.contains(part));
    // No floppy: the arguments are those of a machine saved before the setting existed.
    let none = args(None, Some(&iso), false).unwrap();
    assert!(!has(&none, "floppy") && has(&none, "order=c,once=d,menu=on"));
    let protected = args(Some((&disk, false)), Some(&iso), false).unwrap();
    assert!(
        has(&protected, "if=floppy,index=0,id=floppy0,format=raw,readonly=on,file=") && has(&protected, "boot,,1.img")
    );
    assert!(
        has(&protected, "order=ac,menu=on") && !has(&protected, "once=d"),
        "the floppy boots before the installer disc"
    );
    assert!(has(&args(Some((&disk, true)), None, false).unwrap(), "id=floppy0,format=raw,readonly=off"));
    // A session recorded without a drive, such as guided setup, gets none.
    assert!(!has(&args(Some((&disk, false)), None, true).unwrap(), "floppy"));
    for bad in [odd.as_path(), dir.path(), &dir.path().join("missing.img")] {
        assert!(args(Some((bad, false)), None, false).is_err(), "{}", bad.display());
    }
    assert_eq!(qemu::eject_floppy()["arguments"], json!({"device":"floppy0","force":true}));
    let insert = qemu::insert_floppy("/a.img", false);
    assert_eq!(
        (insert["execute"].as_str(), insert["arguments"]["read-only-mode"].as_str()),
        (Some("blockdev-change-medium"), Some("read-only"))
    );
    assert_eq!(qemu::insert_floppy("/a.img", true)["arguments"]["read-only-mode"], "read-write");
}

#[test]
fn an_arm_disk_guest_gets_the_virt_board_with_virtio_drives_and_boot_indexes_and_unchecked_features_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| {
        let path = dir.path().join(name);
        fs::write(&path, b"").unwrap();
        path
    };
    let (image, iso, data) = (file("disk.qcow2"), file("setup.iso"), [file("data.qcow2")]);
    let efi = (file("code.fd"), file("vars.fd"));
    let config =
        Definition { architecture: Architecture::Aarch64, network: Network::Nat, cpus: 2, ..Default::default() };
    let run: Instance = serde_json::from_value(
        json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":false,"optical":true,"network":true}),
    )
    .unwrap();
    let devices = Passthrough::default();
    let plan = |installer: bool| Boot {
        id: run.id,
        config: &config,
        dir: dir.path(),
        image: &image,
        key: None,
        data: &data,
        forwards: &[],
        shares: &[],
        efi: Some(&efi),
        devices: &devices,
        optical: Some(&iso),
        installer,
        disc_prompt: false,
        floppy: None,
        setup: None,
    };
    let args = |installer: bool| {
        let cmd = command(&plan(installer), &run).unwrap();
        cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    let has = |args: &[String], part: &str| args.iter().any(|arg| arg.contains(part));
    let installer = args(true);
    // The Arm board has no IDE and no boot order. Its firmware starts the disc once, ahead of the disk.
    for part in [
        "virt",
        "virtio-blk-pci,drive=system,bootindex=1",
        "virtio-blk-pci,drive=data0",
        "scsi-cd,drive=optical2,bus=scsi.0,bootindex=0",
        "usb-kbd",
        "virtio-net-pci,id=nic0",
        "if=pflash,unit=1,format=raw,readonly=off",
    ] {
        assert!(has(&installer, part), "{part}");
    }
    assert!(!has(&installer, "ide") && !has(&installer, "-boot") && !has(&installer, "e1000"), "{installer:?}");
    // A saved disc is only inserted: the disk boots first.
    assert!(has(&args(false), "scsi-cd,drive=optical2,bus=scsi.0,bootindex=2"));
    // Windows has no VirtIO storage driver, so its disk is NVMe and its disc a USB drive.
    let windows_guest = Definition { guest: "Windows 11".into(), ..config.clone() };
    let cmd = command(&Boot { config: &windows_guest, ..plan(true) }, &run).unwrap();
    let windows: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    for part in [
        "nvme,drive=system,serial=boxcraft-system,bootindex=1",
        "nvme,drive=data0,serial=boxcraft-data0",
        "usb-storage,drive=optical2,bus=pointer.0,removable=on,bootindex=0",
    ] {
        assert!(has(&windows, part), "{part}");
    }
    assert!(!has(&windows, "virtio-blk") && !has(&windows, "scsi-cd"), "{windows:?}");
    // It has no VirtIO graphics driver either, so Automatic means the plain framebuffer for it and
    // VirtIO graphics for other guests. A display chosen by name is kept.
    assert!(has(&windows, "ramfb") && !has(&windows, "virtio-gpu"), "{windows:?}");
    assert!(has(&installer, "virtio-gpu-pci") && !has(&installer, "ramfb"), "{installer:?}");
    let chosen =
        Definition { guest: "Windows 11".into(), display: boxcraft_model::DisplayAdapter::Virtio, ..config.clone() };
    let cmd = command(&Boot { config: &chosen, ..plan(true) }, &run).unwrap();
    assert!(cmd.get_args().any(|arg| arg == "virtio-gpu-pci"));
    // The board has no ISA bus, so its TPM is the platform device.
    let with_tpm = Definition { guest: "Windows 11".into(), tpm: true, ..config.clone() };
    let cmd = command(&Boot { config: &with_tpm, ..plan(false) }, &run).unwrap();
    let with_tpm: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    assert!(has(&with_tpm, "tpm-tis-device,tpmdev=tpm0,ppi=off") && has(&with_tpm, "path=tpm.sock"), "{with_tpm:?}");
    assert!(!with_tpm.iter().any(|arg| arg.starts_with("tpm-tis,")), "{with_tpm:?}");
    // Guided Windows setup adds the answer disc as a second USB drive that is never booted first,
    // and is the only guided setup the board takes.
    let seed = file("seed.iso");
    let setup = || Setup {
        kernel: None,
        initrd: None,
        restarts: true,
        append: "",
        seed: Some(&seed),
        drivers: None,
        online: false,
        tpm: false,
    };
    let guided: Instance =
        serde_json::from_value(json!({"id":MachineId::nil(),"token":MachineId::nil(),"guided":true,"optical":true}))
            .unwrap();
    let answered = Boot { config: &windows_guest, setup: Some(setup()), ..plan(true) };
    let cmd = command(&answered, &guided).unwrap();
    let args: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    for part in [
        "usb-storage,drive=optical2,bus=pointer.0,removable=on,bootindex=0",
        "usb-storage,drive=optical3,bus=pointer.0,removable=on,bootindex=3",
        "file:install.log",
    ] {
        assert!(has(&args, part), "{part}");
    }
    assert!(has(&args, "none") && !has(&args, "netdev"), "{args:?}");
    assert!(!has(&args, "optical4") && !has(&args, "virtserialport,chardev=installport,name=boxcraft.install"));
    assert_eq!(unavailable_here(&answered, &guided), Ok(()));
    // Setup has no VirtIO graphics driver, so it keeps the framebuffer when guided setup has already
    // picked VirtIO graphics for the starts from disk that follow.
    let picked = Boot { config: &chosen, setup: Some(setup()), ..plan(true) };
    let args: Vec<_> =
        command(&picked, &guided).unwrap().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(has(&args, "ramfb") && !has(&args, "virtio-gpu-pci"), "{args:?}");
    // The driver disc is a third USB drive after the others, and setup still has no network adapter.
    let drivers = file("drivers.iso");
    let with_drivers = || Setup { drivers: Some(&drivers), ..setup() };
    let cmd = command(&Boot { config: &windows_guest, setup: Some(with_drivers()), ..plan(true) }, &guided).unwrap();
    let args: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    for part in [
        "usb-storage,drive=optical2,bus=pointer.0,removable=on,bootindex=0",
        "usb-storage,drive=optical3,bus=pointer.0,removable=on,bootindex=3",
        "usb-storage,drive=optical4,bus=pointer.0,removable=on,bootindex=4",
        "drivers.iso",
        "virtserialport,chardev=installport,name=boxcraft.install",
        "file,id=installport,path=install-port.log",
    ] {
        assert!(has(&args, part), "{part}");
    }
    assert!(has(&args, "none") && !has(&args, "netdev"), "{args:?}");
    // No other guest takes one: it is refused instead of being left out.
    assert!(command(&Boot { setup: Some(with_drivers()), ..plan(true) }, &guided).is_err());
    // Guided Linux setup boots the installer's kernel on the same VirtIO devices a disk boot gets,
    // with the answer disc on the SCSI controller after the installer, and nothing else.
    let kernel = file("vmlinuz");
    let linux =
        || Setup { kernel: Some(&kernel), initrd: Some(&kernel), restarts: false, append: "quiet ---", ..setup() };
    let installing = Boot { setup: Some(linux()), ..plan(true) };
    assert_eq!(unavailable_here(&installing, &guided), Ok(()));
    let cmd = command(&installing, &guided).unwrap();
    let args: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    for part in [
        "-kernel",
        "virtio-blk-pci,drive=system,bootindex=1",
        "scsi-cd,drive=optical2,bus=scsi.0,bootindex=0",
        "scsi-cd,drive=optical3,bus=scsi.0,bootindex=3",
        "file:install.log",
        "-no-reboot",
    ] {
        assert!(has(&args, part), "{part}");
    }
    assert!(!has(&args, "usb-storage") && !has(&args, "netdev"), "{args:?}");
    // Windows takes no kernel, and a PC's guided setup is not offered on this host.
    let windows_kernel = Boot { config: &windows_guest, setup: Some(linux()), ..plan(true) };
    assert!(unavailable_here(&windows_kernel, &guided).unwrap_err().starts_with("Guided setup for a QEMU disk guest"));
    let pc = Definition { architecture: Architecture::X86_64, ..config.clone() };
    let pc_setup = Boot { config: &pc, setup: Some(linux()), ..plan(true) };
    assert!(unavailable_here(&pc_setup, &guided).unwrap_err().starts_with("Guided setup for a QEMU disk guest"));
    if cfg!(target_os = "macos") {
        assert!(has(&installer, "hvf") && !has(&installer, "tcg"));
    }
    // QEMU for Windows has no image locks and cannot detach.
    assert_eq!(has(&installer, r#""locking":"on""#), cfg!(unix));
    assert_eq!(has(&installer, "-daemonize"), cfg!(unix));
    // A manual start from a disc that waits for a key keeps a capped serial log to see the firmware
    // start it, on a machine with no serial port of its own. Other starts get no port they did not ask for.
    let waiting = Boot { disc_prompt: true, ..plan(true) };
    let cmd = command(&waiting, &run).unwrap();
    assert_eq!(cmd.get_args().any(|arg| arg == "chardev:serial0"), cfg!(unix));
    assert!(!has(&installer, "serial0"));
    assert_eq!(unavailable_here(&waiting, &run), Ok(()));
    // The key follows the firmware starting the disc, and nothing else it starts.
    assert!(starts_disc(b"BdsDxe: loading Boot0001\r\nBdsDxe: starting Boot0001 \"UEFI QEMU DVD-ROM\"\r\n"));
    assert!(starts_disc(b"BdsDxe: starting Boot0002 \"UEFI QEMU USB HARDDRIVE\" from PciRoot(0x0)\r\n"));
    for other in [
        &b"BdsDxe: loading Boot0001 \"UEFI QEMU DVD-ROM\"\r\n"[..],
        b"BdsDxe: starting Boot0003 \"UEFI NVMe disk\"\n",
        b"",
    ] {
        assert!(!starts_disc(other));
    }
    // What has only been checked on Linux is refused by name before QEMU starts, never left out.
    assert_eq!(unavailable_here(&plan(true), &run), Ok(()));
    // Off Linux, a start from disk refuses each saved setting with the reason `create` and `edit` give for it.
    // Linux has them all and never asks.
    // A Mac has the serial port too.
    for (config, what, refused) in [
        (
            Definition { balloon: true, ..config.clone() },
            "The memory balloon for a QEMU disk guest",
            cfg!(not(target_os = "linux")),
        ),
        (Definition { sound: true, ..config.clone() }, "Sound for a QEMU disk guest", cfg!(not(target_os = "linux"))),
        (
            Definition { serial: boxcraft_model::Serial::Log, ..config.clone() },
            "A serial port for a QEMU disk guest",
            cfg!(not(any(target_os = "linux", target_os = "macos"))),
        ),
    ] {
        let saved = unsupported(&config).into_iter().next().map(|(_, why)| why);
        assert_eq!(saved.as_ref().is_some_and(|why| why.starts_with(what)), refused, "{saved:?}");
        assert_eq!(saved.is_some(), refused, "{saved:?}");
        assert_eq!(unavailable_here(&Boot { config: &config, ..plan(false) }, &run).err(), saved);
    }
    // A Mac's QEMU relays clipboard text over the console's display connection, as on Linux, and
    // the guest gets the agent port for it. One direction is enough.
    let sharing: Instance = serde_json::from_value(json!({
        "id":MachineId::nil(),"token":MachineId::nil(),"guided":false,"optical":false,"clipboard":{"to_host":true}
    }))
    .unwrap();
    // The start reads the saved setting, which a disk start copies into the instance. Linux never asks.
    let shared_clipboard = Definition { clipboard: sharing.clipboard, ..config.clone() };
    assert_eq!(
        unavailable_here(&Boot { config: &shared_clipboard, ..plan(true) }, &sharing).is_ok(),
        cfg!(any(target_os = "macos", target_os = "linux"))
    );
    let args: Vec<_> =
        command(&plan(true), &sharing).unwrap().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    assert!(has(&args, "virtserialport,chardev=vdagent,name=com.redhat.spice.0"), "{args:?}");
    // QEMU serves folders over 9p on a Mac as on Linux. Elsewhere they are refused, in the plural.
    let folder = dir.path().canonicalize().unwrap();
    let shares = [Share { tag: "docs".into(), path: folder.to_str().unwrap().into(), read_only: true }];
    let shared = Boot { shares: &shares, ..plan(false) };
    let refused = unavailable_here(&shared, &run);
    assert_eq!(refused.is_ok(), cfg!(target_os = "macos"), "{refused:?}");
    match refused {
        Ok(()) => {
            let cmd = command(&shared, &run).unwrap();
            let export = "mount_tag=docs,security_model=none,readonly=on";
            assert!(cmd.get_args().any(|arg| arg.to_string_lossy().contains(export)));
        }
        Err(refused) => assert!(refused.starts_with("Shared folders for a QEMU disk guest need a "), "{refused}"),
    }
}

#[test]
fn a_completion_line_on_the_install_port_counts_as_a_finished_install() {
    let root = tempfile::tempdir().unwrap();
    let id = MachineId::new_v4();
    let run = Instance {
        dir: root.path().into(),
        ..serde_json::from_value(json!({"id":id,"token":id,"guided":true,"optical":true})).unwrap()
    };
    assert!(!run.installed());
    // Windows on Arm writes nothing on the board's serial port, only on its VirtIO serial port.
    fs::write(root.path().join(INSTALL_LOG), "UEFI firmware lines\n").unwrap();
    fs::write(root.path().join(INSTALL_PORT_LOG), "noise\r\nBOXCRAFT_INSTALLED \r\n").unwrap();
    assert!(run.installed());
    fs::write(root.path().join(INSTALL_PORT_LOG), "BOXCRAFT_INSTALLED_NOT").unwrap();
    assert!(!run.installed());
    fs::remove_file(root.path().join(INSTALL_PORT_LOG)).unwrap();
    // As Fedora on the Arm board wrote it, right after the firmware cleared the screen.
    fs::write(
        root.path().join(INSTALL_LOG),
        "Tcg2 - Not Found\r\n\x1b[2J\x1b[001;001H\x1b[=3h\x1b[8;042;160tBOXCRAFT_INSTALLED\r\n",
    )
    .unwrap();
    assert!(run.installed());
    fs::write(root.path().join(INSTALL_LOG), "\x1b[2Jnot BOXCRAFT_INSTALLED\r\n\x1b[2J").unwrap();
    assert!(!run.installed());
}

#[test]
fn a_windows_guest_is_named_by_its_version_not_its_registry_name() {
    let clean = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    // As a Windows 11 guest's agent answered (qemu-ga 0.1.302, build 26300).
    let eleven = json!({"name":"Microsoft Windows","version":"Microsoft Windows 11","pretty-name":"Windows 10 Pro",
        "version-id":"11","id":"mswindows","kernel-release":"26300"});
    assert_eq!(os_name(&eleven, clean), "Windows 11 Pro");
    let ten = json!({"pretty-name":"Windows 10 Pro","version-id":"10","id":"mswindows"});
    assert_eq!(os_name(&ten, clean), "Windows 10 Pro");
    // Other guests keep their own name, and one without it is named from its parts.
    let linux = json!({"pretty-name":"Windows 10 lookalike","version-id":"11","id":"fedora"});
    assert_eq!(os_name(&linux, clean), "Windows 10 lookalike");
    assert_eq!(os_name(&json!({"name":"Alpine Linux","version":"3.25"}), clean), "Alpine Linux 3.25");
}
