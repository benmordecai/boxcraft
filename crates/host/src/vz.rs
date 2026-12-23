//! Apple Virtualization frames and input through the Swift helper, drawn by BoxCraft's own console.
use super::{Control, Frame, Notice};
use std::io::{BufRead, BufReader, Read};
use std::sync::{Mutex, mpsc};

/// The helper's standard output is one end of a socket pair. Frames come back on it and
/// command lines go out on it, which leaves standard input free for the disk lease.
#[cfg(target_os = "macos")]
pub(crate) fn spawn(command: std::process::Command) -> Result<super::LiveSession, String> {
    spawn_with(command, None)
}

/// Spawn with `first` as the first line the helper reads, before any command.
#[cfg(target_os = "macos")]
pub(crate) fn spawn_with(
    mut command: std::process::Command,
    first: Option<&str>,
) -> Result<super::LiveSession, String> {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    let (mut ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    let input = ours.try_clone().map_err(|e| e.to_string())?;
    let mut child = command
        .stdout(std::os::fd::OwnedFd::from(theirs))
        .spawn()
        .map_err(|e| format!("Cannot start the Apple VM console ({e})"))?;
    // Only the helper may hold its end, so that its exit ends the reader.
    drop(command);
    if let Some(first) = first
        && let Err(e) = writeln!(ours, "{first}")
    {
        let _ = child.kill();
        return Err(format!("Cannot reach the Apple VM console ({e})"));
    }
    let (tx, rx) = mpsc::sync_channel::<Control>(256);
    let (notices, events) = mpsc::channel();
    let frame = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&frame);
    let refused = notices.clone();
    std::thread::spawn(move || read(input, &slot, &notices));
    // Apple's framework shares the clipboard itself, so paste and file
    // commands have no line here. One queued anyway is refused out
    // loud, with its payload dropped, rather than dropped in silence
    // after the console said it was on its way.
    std::thread::spawn(move || {
        for control in rx {
            if let Some(reason) = payload_refusal(&control) {
                let _ = refused.send(Notice::Error(reason.into()));
                continue;
            }
            if let Some(line) = line(control)
                && writeln!(ours, "{line}").is_err()
            {
                break;
            }
        }
        // Dropping the console ends this loop. End of input tells the helper to power the
        // guest off, remove its temporary files and exit.
        let _ = ours.shutdown(std::net::Shutdown::Write);
    });
    Ok(super::LiveSession::local(child, Some(super::Console { tx, events, frame })))
}

/// A disk guest that another process started runs detached, with no window and no console of its
/// own. Its helper takes one request at a time on this private socket in the machine folder.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const SOCKET: &str = "apple-console";

/// Send command lines to a detached guest and read what it answers until it hangs up.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn ask(dir: &std::path::Path, lines: &str) -> Result<(Option<Frame>, Option<Notice>), String> {
    use std::io::Write;
    let mut stream = crate::managed::socket(dir, SOCKET)
        .map_err(|_| "This guest has no control channel. It runs in the BoxCraft desktop's console: use it there.")?;
    stream.write_all(lines.as_bytes()).map_err(|e| e.to_string())?;
    stream.shutdown(std::net::Shutdown::Write).map_err(|e| e.to_string())?;
    let slot = Mutex::new(None);
    let (notices, events) = mpsc::channel();
    read(&stream, &slot, &notices);
    match events.try_recv().ok() {
        Some(Notice::Error(reason)) => Err(reason),
        notice => Ok((slot.into_inner().map_err(|e| e.to_string())?, notice)),
    }
}

/// Whether a detached guest is paused. An error means no detached guest answers in this folder.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn paused(dir: &std::path::Path) -> Result<bool, String> {
    match ask(dir, "state\n")? {
        (_, Some(notice)) => Ok(matches!(notice, Notice::Paused)),
        _ => Err("The guest did not answer".into()),
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn capture(dir: &std::path::Path) -> Result<Frame, String> {
    ask(dir, "frame\n")?.0.ok_or_else(|| "The guest did not answer".into())
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn control(dir: &std::path::Path, action: Control) -> Result<(), String> {
    let line = line(action).ok_or("This device is not available in the current session")?;
    ask(dir, &format!("{line}\n")).map(drop)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn send_key(dir: &std::path::Path, key: &crate::GuestKey) -> Result<(), String> {
    if paused(dir)? {
        return Err("Guest input requires a running VM".into());
    }
    ask(dir, &key_lines(key)).map(drop)
}

/// Replay a pointer gesture in a detached guest: a click, a drag or the wheel.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn pointer(dir: &std::path::Path, steps: &[crate::PointerStep]) -> Result<(), String> {
    if paused(dir)? {
        return Err("Guest input requires a running VM".into());
    }
    let frame = capture(dir)?;
    crate::pointer::inside(steps, frame.width, frame.height)?;
    let lines = pointer_lines(steps);
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            std::thread::sleep(crate::pointer::STEP_PAUSE);
        }
        ask(dir, line)?;
    }
    Ok(())
}

/// One helper line per step: the position, then the buttons held as left 1, middle 2 and right 4,
/// with 8 or 16 added for one wheel notch up or down. Every gesture ends with no button held.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn pointer_lines(steps: &[crate::PointerStep]) -> Vec<String> {
    use crate::{PointerButton, PointerStep};
    let (mut x, mut y, mut held) = (0, 0, 0u8);
    steps
        .iter()
        .map(|step| {
            let mut wheel = 0;
            match *step {
                PointerStep::Move(to_x, to_y) => (x, y) = (to_x, to_y),
                PointerStep::Button(button, down) => {
                    let bit = match button {
                        PointerButton::Left => 1,
                        PointerButton::Middle => 2,
                        PointerButton::Right => 4,
                    };
                    held = if down { held | bit } else { held & !bit };
                }
                PointerStep::Wheel(down) => wheel = if down { 16 } else { 8 },
            }
            format!("pointer {x} {y} {}\n", held | wheel)
        })
        .collect()
}

/// Every key of a named combination goes down in order and comes up in reverse.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn key_lines(key: &crate::GuestKey) -> String {
    let codes = key.codes().iter().filter_map(|code| crate::keys::mac_code(code));
    let down = codes.clone().map(|code| format!("key {code} 1\n"));
    down.chain(codes.rev().map(|code| format!("key {code} 0\n"))).collect()
}

/// Why a command carrying a payload has no line here, when it has
/// none: the framework shares the clipboard itself and files reach
/// this guest another way, so neither payload crosses this channel.
/// Commands without a payload that this helper cannot take stay
/// silent, as the console never offers them for this guest.
fn payload_refusal(control: &Control) -> Option<&'static str> {
    match control {
        Control::Paste(_) => Some("This guest has no clipboard channel here, so the text was not sent"),
        Control::SendFile { .. } => Some("Files cannot be sent to this guest through its console"),
        _ => None,
    }
}

#[test]
fn a_payload_with_no_line_here_is_refused_with_its_reason() {
    assert!(payload_refusal(&Control::Paste(crate::Paste::manual("text".into()))).is_some());
    let send = Control::SendFile { source: "/tmp/file".into(), folder: "/tmp".into() };
    assert!(payload_refusal(&send).is_some());
    assert!(payload_refusal(&Control::Pause).is_none());
    assert!(payload_refusal(&Control::Motion(1, 1, 0)).is_none());
}

fn line(control: Control) -> Option<String> {
    Some(match control {
        Control::Key(sym, down) => format!("key {} {}", crate::keys::mac_key(sym)?, u8::from(down)),
        Control::Pointer(x, y, buttons) => format!("pointer {x} {y} {buttons}"),
        Control::CtrlAltDel => "cad".into(),
        Control::Pause => "pause".into(),
        Control::Resume => "resume".into(),
        Control::Shutdown => "shutdown".into(),
        Control::Reset => "reset".into(),
        Control::PowerOff => "off".into(),
        Control::Resize(width, height) => format!("resize {width} {height}"),
        Control::Motion(..)
        | Control::Eject
        | Control::Link(_)
        | Control::Paste(_)
        | Control::Monitor(_)
        | Control::SendFile { .. } => return None,
    })
}

fn read(input: impl Read, slot: &Mutex<Option<Frame>>, notices: &mpsc::Sender<Notice>) {
    let mut input = BufReader::with_capacity(1 << 20, input);
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_or(true, |read| read == 0) {
            return;
        }
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("F") => {
                let mut number = || parts.next().and_then(|n| n.parse::<usize>().ok());
                let (Some(width), Some(height), Some(length)) = (number(), number(), number()) else { return };
                // The viewer's own canvas limit bounds what the helper can make us allocate.
                if width == 0 || height == 0 || width > 8192 || height > 8192 || length != width * height * 4 {
                    return;
                }
                let mut pixels = vec![0; length];
                if input.read_exact(&mut pixels).is_err() {
                    return;
                }
                // BGRA with an unused fourth byte becomes opaque RGBA.
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    *pixel = [pixel[2], pixel[1], pixel[0], 255];
                }
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(Frame { width, height, pixels });
                }
            }
            Some("N") => {
                let notice = if parts.next() == Some("paused") {
                    Notice::Paused
                } else {
                    Notice::Running { at: std::time::Instant::now() }
                };
                let _ = notices.send(notice);
            }
            Some("E") => {
                let _ = notices.send(Notice::Error(line[1..].trim().to_owned()));
            }
            Some("M") => {
                let _ = notices.send(Notice::message(line[1..].trim().to_owned()));
            }
            _ => {}
        }
    }
}

#[test]
fn reads_frames_and_notices_and_stops_at_a_bad_header() {
    let slot = Mutex::new(None);
    let (notices, events) = mpsc::channel();
    let mut stream = b"N running\nF 2 1 8\n".to_vec();
    stream.extend([1, 2, 3, 0, 4, 5, 6, 0]);
    stream.extend(b"N paused\nE No  display\nM Needs macOS 14\nF 9000 1 36000\nN running\n");
    read(&stream[..], &slot, &notices);
    let frame = slot.lock().unwrap().take().unwrap();
    assert_eq!((frame.width, frame.height), (2, 1));
    assert_eq!(frame.pixels, [3, 2, 1, 255, 6, 5, 4, 255]);
    assert!(matches!(events.try_recv(), Ok(Notice::Running { .. })));
    assert!(matches!(events.try_recv(), Ok(Notice::Paused)));
    assert!(matches!(events.try_recv(), Ok(Notice::Error(text)) if text == "No  display"));
    assert!(matches!(events.try_recv(), Ok(Notice::Message { text, .. }) if text == "Needs macOS 14"));
    assert!(events.try_recv().is_err());
    read(&b"F 2 2 8\n12345678"[..], &slot, &notices);
    assert!(slot.lock().unwrap().is_none());
}

#[test]
fn a_named_key_is_pressed_in_order_and_released_in_reverse() {
    assert_eq!(key_lines(&"enter".parse().unwrap()), "key 36 1\nkey 36 0\n");
    assert_eq!(
        key_lines(&"ctrl-alt-del".parse().unwrap()),
        "key 59 1\nkey 58 1\nkey 117 1\nkey 117 0\nkey 58 0\nkey 59 0\n"
    );
}

#[test]
fn key_combinations_and_gestures_become_helper_lines() {
    // Shift goes down before F10 and comes up after it. Super is the Command key.
    assert_eq!(key_lines(&"shift+f10".parse().unwrap()), "key 56 1\nkey 109 1\nkey 109 0\nkey 56 0\n");
    assert_eq!(key_lines(&"super".parse().unwrap()), "key 55 1\nkey 55 0\n");
    assert_eq!(key_lines(&"ctrl+c".parse().unwrap()), "key 59 1\nkey 8 1\nkey 8 0\nkey 59 0\n");
    let lines = |steps: Vec<crate::PointerStep>| pointer_lines(&steps).concat();
    let right = crate::pointer::click(9, 8, crate::PointerButton::Right, 2).unwrap();
    assert_eq!(lines(right), "pointer 9 8 0\npointer 9 8 4\npointer 9 8 0\npointer 9 8 4\npointer 9 8 0\n");
    assert_eq!(lines(crate::pointer::scroll(9, 8, -2).unwrap()), "pointer 9 8 0\npointer 9 8 8\npointer 9 8 8\n");
    assert_eq!(lines(crate::pointer::scroll(9, 8, 1).unwrap()), "pointer 9 8 0\npointer 9 8 16\n");
    // The primary button stays down for the whole way and is let go at the end.
    let drag = pointer_lines(&crate::pointer::drag((0, 0), (80, 16)).unwrap());
    assert_eq!(drag.first().map(String::as_str), Some("pointer 0 0 0\n"));
    assert_eq!(drag.last().map(String::as_str), Some("pointer 80 16 0\n"));
    assert!(drag[1..drag.len() - 1].iter().all(|line| line.ends_with(" 1\n")));
}

#[test]
fn controls_become_helper_lines() {
    assert_eq!(line(Control::Key(0x61, true)).as_deref(), Some("key 0 1"));
    assert_eq!(line(Control::Key(0xff0d, false)).as_deref(), Some("key 36 0"));
    assert_eq!(line(Control::Key(0x1f600, true)), None);
    assert_eq!(line(Control::Pointer(640, 400, 5)).as_deref(), Some("pointer 640 400 5"));
    assert_eq!(line(Control::Resize(1280, 800)).as_deref(), Some("resize 1280 800"));
    assert_eq!(line(Control::PowerOff).as_deref(), Some("off"));
    assert_eq!(line(Control::Link(true)), None);
}

/// Opt-in: boots BOXCRAFT_TEST_ISO, an Arm64 EFI Linux image with a text login, without a window.
#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn apple_console_roundtrip() {
    use std::time::{Duration, Instant};
    let iso = std::env::var_os("BOXCRAFT_TEST_ISO").expect("set BOXCRAFT_TEST_ISO");
    let config = boxcraft_model::Definition { name: "Smoke".into(), memory_mib: 1024, ..Default::default() };
    let mut session = crate::boot_desktop(&config, std::path::Path::new(&iso), &Default::default()).unwrap();
    let console = session.console().unwrap();
    let lit =
        |frame: &Frame| frame.pixels.as_chunks::<4>().0.iter().filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0).count();
    let wait = |what: &str, seconds: u64, done: &dyn Fn(&Frame) -> bool| {
        let until = Instant::now() + Duration::from_secs(seconds);
        loop {
            if let Some(Notice::Error(e)) = console.next_event() {
                panic!("{e}");
            }
            if let Some(frame) = console.frame()
                && done(&frame)
            {
                return frame;
            }
            assert!(Instant::now() < until, "no frame with {what}");
            std::thread::sleep(Duration::from_millis(40));
        }
    };
    let type_keys = |syms: &[u32]| {
        for &sym in syms {
            console.send(Control::Key(sym, true)).unwrap();
            console.send(Control::Key(sym, false)).unwrap();
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    wait("a picture", 30, &|frame| lit(frame) > 0);
    // Let the boot text settle, then compare a quiet screen before and after typing.
    std::thread::sleep(Duration::from_secs(25));
    let before = lit(&wait("a settled picture", 5, &|_| true));
    type_keys(&[0x72, 0x6f, 0x6f, 0x74]);
    wait("typed text", 10, &|frame| lit(frame) > before);
    for (action, expected) in [(Control::Pause, "paused"), (Control::Resume, "running")] {
        console.send(action).unwrap();
        let notice = console.events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!((&notice, expected), (Notice::Paused, "paused") | (Notice::Running { .. }, "running")),
            "{notice:?}"
        );
    }
    // A Linux text console follows a display smaller than the one it booted with. Needs macOS 14.
    console.send(Control::Resize(800, 600)).unwrap();
    wait("the requested size", 10, &|frame| (frame.width, frame.height) == (800, 600));
    console.send(Control::PowerOff).unwrap();
    for _ in 0..200 {
        if let Some(status) = session.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("the helper kept running after power off");
}

/// Opt-in: boots BOXCRAFT_TEST_ISO as a disk guest with one read-only and one writable folder.
/// The guest copies a host file inside the writable folder and must fail to write to the other.
/// `BOXCRAFT_TEST_CLIPBOARD=1` allows the clipboard, and only then may the guest have an agent port.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore]
fn apple_shared_folder_roundtrip() {
    use boxcraft_model::Share;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};
    let iso = std::env::var_os("BOXCRAFT_TEST_ISO").expect("set BOXCRAFT_TEST_ISO");
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let machine = root.join("0190a5c1-7a3e-7d2b-9c41-5e8f00a1b2c3");
    let (docs, work) = (root.join("docs"), root.join("work"));
    for dir in [&machine, &docs, &work] {
        std::fs::create_dir(dir).unwrap();
    }
    let private = |name: &str| {
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(machine.join(name)).unwrap()
    };
    private("disk.raw").set_len(1 << 30).unwrap();
    private("apple-disk.json");
    let lock = std::fs::File::open(machine.join("apple-disk.json")).unwrap();
    std::fs::write(work.join("host.txt"), "from the host").unwrap();
    let share = |tag: &str, path: &std::path::Path, read_only| Share {
        tag: tag.into(),
        path: path.to_str().unwrap().into(),
        read_only,
    };
    let shares = [share("docs", &docs, true), share("work", &work, false)];
    let shared = std::env::var_os("BOXCRAFT_TEST_CLIPBOARD").is_some_and(|value| value == "1");
    let clipboard = boxcraft_model::Clipboard { to_guest: true, to_host: shared, automatic: false };
    let config =
        boxcraft_model::Definition { name: "Shares".into(), memory_mib: 1024, clipboard, ..Default::default() };
    let iso = std::path::Path::new(&iso);
    let efi = machine.join("apple-efi");
    let session =
        crate::boot_apple_disk(&config, &shares, Some(iso), &efi, lock, true, &crate::AppleGuest::Generic).unwrap();
    let console = session.console().unwrap();
    let type_line = |text: &str| {
        for sym in text.bytes().map(u32::from).chain([0xff0d]) {
            console.send(Control::Key(sym, true)).unwrap();
            console.send(Control::Key(sym, false)).unwrap();
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    std::thread::sleep(Duration::from_secs(40));
    type_line("root");
    std::thread::sleep(Duration::from_secs(2));
    type_line("modprobe virtiofs; mount -t virtiofs docs /media; mount -t virtiofs work /mnt");
    type_line("find /dev/virtio-ports -name com.redhat.spice.0 -exec touch /mnt/agent-port \\;");
    type_line("cp /mnt/host.txt /media/refused.txt; cp /mnt/host.txt /mnt/guest.txt");
    let until = Instant::now() + Duration::from_secs(30);
    while !work.join("guest.txt").is_file() {
        assert!(Instant::now() < until, "the guest wrote nothing to the writable folder");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(std::fs::read_to_string(work.join("guest.txt")).unwrap(), "from the host");
    assert_eq!(std::fs::read_dir(&docs).unwrap().count(), 0);
    // One allowed direction is not enough: the framework cannot limit the other.
    assert_eq!(work.join("agent-port").exists(), shared);
}
