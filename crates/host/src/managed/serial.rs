//! One guest serial port for a disk boot. The target is either a capped log file or a Unix
//! socket, both inside the private machine directory. Nothing here listens on the network.
//! A socket port also copies what the guest writes into the same capped log, so recent output
//! can be read while no client is connected. Guided setup keeps its own `install.log` and never
//! reaches this module.
use super::{Instance, channel, checked_path, lock, request, socket as connect};
use boxcraft_model::Serial;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
#[cfg(windows)]
use uds_windows::UnixStream;

pub(super) const NAME: &str = "serial.log";
const OLD: &str = "serial.log.1";
const FIFO: &str = "serial.fifo";
pub const SOCKET: &str = "serial";
/// What a socket port's QEMU argument has for its log. A suspended guest saved without it resumes.
pub(super) const SOCKET_LOG: &str = ",logfile=serial.fifo";
/// Each of the two log files stops at this size. Keep it equal to the number in `DRAIN`.
const CAP: u64 = 1024 * 1024;
const TAIL: usize = 64 * 1024;

// QEMU's file backend has no size limit, so QEMU writes to a FIFO and this detached helper copies
// it into a file it replaces at 1 MiB. It ends when QEMU closes the FIFO. Copying one `dd` block
// at a time flushes each write to `serial.log` while QEMU holds the FIFO open (unlike `head -c`,
// whose stdio buffer hides output until the FIFO closes or fills), and writing via open descriptor
// 4 isolates each helper from a later boot rotating `serial.log`. A background job of a
// non-interactive shell reads /dev/null, hence the spare descriptor.
const DRAIN: &str = "umask 077; exec 3<&0; (exec 4>serial.log; s=0; while :; do b=$((1048576 - s)); if [ \"$b\" -le 0 ]; then mv -f serial.log serial.log.1; exec 4>serial.log; s=0; b=1048576; fi; [ \"$b\" -gt 65536 ] && b=65536; n=$(($(dd bs=\"$b\" count=1 2>/dev/null | tee -a /dev/fd/4 | wc -c) + 0)); [ \"$n\" -le 0 ] && break; s=$((s + n)); done) <&3 3<&- >/dev/null 2>&1 &";

pub(super) fn args(port: Serial) -> &'static [&'static str] {
    match port {
        Serial::Off => &[],
        // Write-only, so the guest's output never comes back as its input.
        Serial::Log => &["-chardev", "file,id=serial0,path=serial.fifo", "-serial", "chardev:serial0"],
        // QEMU serves one client at a time. A second one waits until the first disconnects. QEMU
        // also writes the guest's output, never what a client sends, to the log's pipe.
        Serial::Socket if cfg!(unix) => &[
            "-chardev",
            "socket,id=serial0,path=serial,server=on,wait=off,logfile=serial.fifo",
            "-serial",
            "chardev:serial0",
        ],
        Serial::Socket => {
            &["-chardev", "socket,id=serial0,path=serial,server=on,wait=off", "-serial", "chardev:serial0"]
        }
    }
}

/// Remove endpoints left by an earlier start and, for a log, create the FIFO QEMU will write to.
/// Returns its read end. Call with the startup lease held, before QEMU starts.
pub(super) fn prepare(dir: &Path, port: Serial) -> Result<Option<File>, String> {
    let text = |e: io::Error| e.to_string();
    let fifo = dir.join(FIFO);
    match fifo.symlink_metadata() {
        #[cfg(unix)]
        Ok(md) if std::os::unix::fs::FileTypeExt::is_fifo(&md.file_type()) => fs::remove_file(&fifo).map_err(text)?,
        Ok(_) => return Err(format!("Unexpected session entry {FIFO}. Check the machine directory.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(text(e)),
    }
    let socket = checked_path(dir, SOCKET, true).map_err(text)?;
    if socket.symlink_metadata().is_ok() {
        fs::remove_file(socket).map_err(text)?;
    }
    if port == Serial::Off || (port == Serial::Socket && cfg!(windows)) {
        return Ok(None);
    }
    let (log, old) = (checked_path(dir, NAME, false).map_err(text)?, checked_path(dir, OLD, false).map_err(text)?);
    // Keep the end of the previous boot as the older file.
    if log.metadata().is_ok_and(|md| md.len() > 0) {
        fs::rename(&log, old).map_err(text)?;
    }
    if cfg!(windows) {
        return Err("A serial log needs a Linux or macOS host. Choose a socket or turn the serial port off.".into());
    }
    let made = Command::new("mkfifo").args(["-m", "600", FIFO]).current_dir(dir).output().map_err(text)?;
    if !made.status.success() {
        return Err(format!("Cannot create the serial log pipe. {}", String::from_utf8_lossy(&made.stderr).trim()));
    }
    // Opening only the read end would wait for a writer, so hold one for a moment.
    let writer = File::options().read(true).write(true).open(&fifo).map_err(text)?;
    let reader = File::open(&fifo).map_err(text)?;
    drop(writer);
    Ok(Some(reader))
}

/// Start the helper that copies the FIFO into the capped log. It outlives this process.
pub(super) fn drain(dir: &Path, pipe: File) -> io::Result<()> {
    let mut sh = Command::new("sh");
    // Ctrl+C in the terminal that started the guest must not stop its log.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut sh, 0);
    let status = sh
        .args(["-c", DRAIN])
        .current_dir(dir)
        .stdin(Stdio::from(pipe))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("The serial log helper stopped ({status})"))) }
}

/// The last 64 KiB the guest wrote, previous boot first. The guest chooses these bytes, so every
/// control character except newline and tab is dropped before they reach a terminal or the desktop.
pub fn read(dir: &Path) -> Result<String, String> {
    let tail = read_raw(dir)?;
    Ok(String::from_utf8_lossy(&tail).chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect())
}

/// The same last 64 KiB as the guest wrote them, terminal control included, for a terminal to interpret.
pub fn read_raw(dir: &Path) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    for name in [OLD, NAME] {
        match checked_path(dir, name, false).and_then(File::open) {
            Ok(file) => drop(file.take(CAP).read_to_end(&mut data).map_err(|e| e.to_string())?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(data.split_off(data.len().saturating_sub(TAIL)))
}

/// Where a local tool connects while the guest runs. The path can exceed what a socket address
/// holds, in which case the tool has to connect from inside the folder.
pub fn socket(dir: &Path) -> PathBuf {
    dir.join(SOCKET)
}

/// Said when QEMU reports a client on the serial socket already. It serves one at a time, and a
/// second would wait unseen until the first leaves.
pub const BUSY: &str = "Another program is connected to this guest's serial port, such as a terminal on its socket or another BoxCraft window. QEMU serves one at a time: close the other one, then try again.";
const NO_SOCKET: &str = "This session has no serial socket. Set the machine's serial port to Socket in Settings → Serial port, then start it from disk again.";
/// The most one `Instance::serial_send` writes.
pub const SEND_LIMIT: usize = 4096;
/// The longest `Instance::serial_send` waits for the guest's answer.
pub const WAIT_LIMIT: Duration = Duration::from_secs(10);

/// What a failed connection to or write on the serial socket is called for the user.
fn port_error(err: io::Error) -> String {
    use io::ErrorKind::*;
    match err.kind() {
        ConnectionRefused | NotFound => {
            "The guest's serial socket did not answer, so nothing was sent. QEMU has most likely stopped.".into()
        }
        WouldBlock | TimedOut => {
            "The guest's serial port did not take the text in time. The guest may not be reading it.".into()
        }
        ConnectionReset | ConnectionAborted | BrokenPipe => {
            "The serial port closed. The guest may have stopped.".into()
        }
        _ => err.to_string(),
    }
}

/// Whether a client holds the serial socket, from QEMU's answer to `query-chardev`. None when this QEMU
/// has no serial socket. QEMU names a socket nobody holds with a `disconnected:` prefix.
fn holder(chardevs: &serde_json::Value) -> Option<bool> {
    let port = chardevs.as_array()?.iter().find(|device| device["label"] == "serial0")?;
    let name = port["filename"].as_str()?;
    name.trim_start_matches("disconnected:").starts_with("unix:").then(|| !name.starts_with("disconnected:"))
}

/// A connection to a running guest's serial socket, the only client QEMU serves until it is dropped.
/// A thread reads what the guest writes into a buffer of at most `HELD` bytes; `take` collects it.
pub struct Terminal {
    stream: UnixStream,
    output: std::sync::Arc<std::sync::Mutex<Output>>,
}

/// What the reading thread has collected and not yet taken.
#[derive(Default)]
struct Output {
    bytes: std::collections::VecDeque<u8>,
    closed: bool,
}

/// The most output held between two calls of `Terminal::take`, as while a window is minimized and
/// draws nothing. Older bytes are dropped first.
const HELD: usize = 256 * 1024;

impl Terminal {
    /// Send bytes to the guest's serial port as typed.
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.held().closed {
            return Err("The serial port is closed. The guest may have stopped.".into());
        }
        self.stream.write_all(bytes).map_err(port_error)
    }
    /// What the guest wrote since the last call, at most the last `HELD` bytes, and whether the
    /// connection has ended.
    pub fn take(&mut self) -> (Vec<u8>, bool) {
        let mut output = self.held();
        (output.bytes.drain(..).collect(), output.closed)
    }
    fn held(&self) -> std::sync::MutexGuard<'_, Output> {
        // A thread that panicked holding the lock left whole bytes behind.
        self.output.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Read the guest's side of a connected socket on a thread of its own.
    fn over(stream: UnixStream, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let mut reader = stream.try_clone().map_err(|e| e.to_string())?;
        reader.set_read_timeout(None).map_err(|e| e.to_string())?;
        let output = std::sync::Arc::new(std::sync::Mutex::new(Output::default()));
        let shared = output.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            let keep = |chunk: &[u8], closed: bool| {
                let mut output = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                output.bytes.extend(chunk);
                let over = output.bytes.len().saturating_sub(HELD);
                output.bytes.drain(..over);
                output.closed |= closed;
            };
            while let Ok(read @ 1..) = reader.read(&mut buffer) {
                keep(&buffer[..read], false);
                wake();
            }
            keep(&[], true);
            wake();
        });
        Ok(Self { stream, output })
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Ends the reading thread and lets QEMU serve the next client.
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl Instance {
    /// Connect to this guest's serial socket, refused while QEMU reports another client on it.
    /// `wake` runs each time output arrives, for example to redraw a window.
    pub fn serial_terminal(&self, wake: impl Fn() + Send + 'static) -> Result<Terminal, String> {
        // The lock is held until QEMU reports this connection, so two BoxCraft clients cannot both find
        // the socket free and the second wait unseen behind the first.
        let _guard = lock(&self.dir, "command.lock")?;
        let mut monitor = self.monitor("commands").map_err(|e| self.unanswered(e))?;
        let mut held = || request(&mut monitor, "query-chardev").map(|devices| holder(&devices)).map_err(channel);
        match held()? {
            None => return Err(NO_SOCKET.into()),
            Some(true) => return Err(BUSY.into()),
            Some(false) => {}
        }
        let terminal = Terminal::over(connect(&self.dir, SOCKET).map_err(port_error)?, wake)?;
        // QEMU takes the connection in its own loop, within a moment.
        for _ in 0..50 {
            if held()? == Some(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(terminal)
    }
    /// Write `bytes` to the guest's serial port, then collect what it writes back for `wait`, at most
    /// `WAIT_LIMIT`. Refused while another client holds the socket.
    pub fn serial_send(&self, bytes: &[u8], wait: Duration) -> Result<Vec<u8>, String> {
        if bytes.len() > SEND_LIMIT {
            return Err(format!("Send at most {SEND_LIMIT} bytes at a time to the serial port."));
        }
        let mut terminal = self.serial_terminal(|| {})?;
        terminal.send(bytes)?;
        let until = Instant::now() + wait.min(WAIT_LIMIT);
        let mut answer = Vec::new();
        while Instant::now() < until {
            let (data, closed) = terminal.take();
            answer.extend_from_slice(&data);
            if closed {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        answer.extend_from_slice(&terminal.take().0);
        Ok(answer)
    }
}

#[cfg(unix)]
#[test]
fn a_terminal_passes_typing_and_output_and_notices_the_guest_leaving() {
    let (ours, mut guest) = UnixStream::pair().unwrap();
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = woken.clone();
    let mut terminal = Terminal::over(ours, move || {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })
    .unwrap();
    terminal.send(b"ls\r").unwrap();
    let mut typed = [0; 3];
    guest.read_exact(&mut typed).unwrap();
    assert_eq!(&typed, b"ls\r");
    // More than is held while nobody takes it: the oldest bytes give way.
    let mut flood = vec![b'x'; HELD + 4096];
    flood.extend_from_slice(b"kest> ");
    guest.write_all(&flood).unwrap();
    drop(guest);
    // Nothing is taken until the guest has gone, as while a minimized window draws nothing.
    for _ in 0..250 {
        if terminal.held().closed {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (seen, closed) = terminal.take();
    // Exactly the newest bytes are kept, up to the cap.
    assert!(closed && seen[..] == flood[flood.len() - HELD..], "{}", seen.len());
    assert!(terminal.take().1 && terminal.send(b"x").is_err());
    assert!(woken.load(std::sync::atomic::Ordering::SeqCst) > 0);
}

#[test]
fn only_a_serial_socket_without_the_disconnected_mark_counts_as_held() {
    use serde_json::json;
    // What QEMU 11.2 answered for a guest with a serial socket, before and while `nc -U serial` held it.
    let free = json!([
        {"frontend-open":true,"filename":"unix:commands,server=on","label":"compat_monitor1"},
        {"frontend-open":true,"filename":"disconnected:unix:serial,server=on","label":"serial0"}
    ]);
    let held = json!([{"frontend-open":true,"filename":"unix:serial,server=on","label":"serial0"}]);
    assert_eq!((holder(&free), holder(&held)), (Some(false), Some(true)));
    // A log port is a file to QEMU, and a session without a port has no `serial0`.
    let log = json!([{"frontend-open":true,"filename":"file","label":"serial0"}]);
    assert_eq!((holder(&log), holder(&json!([])), holder(&json!(null))), (None, None, None));
}

#[test]
fn each_target_stays_in_the_machine_folder_and_none_listens_on_the_network() {
    assert!(args(Serial::Off).is_empty());
    for port in [Serial::Log, Serial::Socket] {
        let line = args(port).join(" ");
        assert!(line.contains("-serial chardev:serial0") && line.contains("path=serial"), "{line}");
        assert!(!line.contains('/') && !["tcp", "telnet", "udp", "host=", "port="].iter().any(|n| line.contains(n)));
    }
}

#[cfg(unix)]
#[test]
fn the_log_is_capped_keeps_the_previous_boot_and_strips_terminal_control() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    assert_eq!(read(dir).unwrap(), "");
    assert!(prepare(dir, Serial::Off).unwrap().is_none());
    // A socket port keeps the same capped log of what the guest writes.
    drop(prepare(dir, Serial::Socket).unwrap().expect("a socket port has a log pipe"));

    let boot = |bytes: &[u8], end: &str| {
        let pipe = prepare(dir, Serial::Log).unwrap().unwrap();
        // Stands in for QEMU, which holds the FIFO open until it exits.
        let mut guest = File::options().write(true).open(dir.join(FIFO)).unwrap();
        drain(dir, pipe).unwrap();
        guest.write_all(bytes).unwrap();
        drop(guest);
        // The helper ends at end of input. Wait for it to let go of the folder.
        for _ in 0..500 {
            if read(dir).unwrap().ends_with(end) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("the helper never wrote the end of the output");
    };
    boot(b"first \x1b[31mboot\r\n\x07one\n", "one\n");
    assert_eq!(read(dir).unwrap(), "first [31mboot\none\n");
    let mut flood = vec![b'x'; 2 * CAP as usize + 4096];
    flood.extend_from_slice(b"\ntwo\n");
    boot(&flood, "two\n");
    let sizes = [NAME, OLD].map(|name| dir.join(name).metadata().unwrap().len());
    assert!(sizes.iter().all(|size| *size <= CAP), "{sizes:?}");
    let text = read(dir).unwrap();
    assert!(text.len() <= TAIL && !text.contains("first"), "{}", text.len());
    boot(b"three\n", "three\n");
    assert!(read(dir).unwrap().ends_with("xxxx\ntwo\nthree\n"));

    // A stale endpoint of the wrong kind, or a linked log, stops the start instead of being followed.
    fs::remove_file(dir.join(NAME)).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", dir.join(NAME)).unwrap();
    assert!(read(dir).is_err() && prepare(dir, Serial::Log).is_err());
    fs::write(dir.join(FIFO), b"").unwrap();
    assert!(prepare(dir, Serial::Off).is_err());
}

#[cfg(unix)]
#[test]
fn the_log_is_readable_while_the_guest_holds_the_pipe_open() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let pipe = prepare(dir, Serial::Log).unwrap().unwrap();
    // Keep the writer open, as a running QEMU process does until power-off.
    let mut guest = File::options().write(true).open(dir.join(FIFO)).unwrap();
    drain(dir, pipe).unwrap();
    guest.write_all(b"live line\n").unwrap();
    let mut seen = false;
    for _ in 0..250 {
        if read(dir).unwrap().contains("live line\n") {
            seen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(seen, "serial log stayed empty while the FIFO writer remained open");
    drop(guest);
}
