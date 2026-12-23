//! QMP on child stdio and the raw framebuffer subset of RFB 3.8 on a private Unix socket.
use super::{Console, Control, Frame, Notice};
use crate::live::LiveSession;
use boxcraft_model::Clipboard;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
#[cfg(windows)]
use uds_windows::UnixStream;

pub(crate) fn launch(mut cmd: Command) -> io::Result<LiveSession> {
    #[cfg(unix)]
    let dir = tempfile::Builder::new()
        .prefix("boxcraft-")
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/tmp")?;
    #[cfg(windows)]
    let dir = crate::windows::TempDir::new()?;
    let socket = dir.path().join("screen");
    #[cfg(unix)]
    {
        let mut child = cmd
            .args(["-S", "-qmp", "stdio", "-vnc"])
            .arg(format!("unix:{}", socket.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().expect("piped");
        let output = child.stdout.take().expect("piped");
        let console = attach(input, output, move || connect(&socket), None, dir, None, Clipboard::default());
        Ok(LiveSession::local(child, Some(console)))
    }
    // QEMU for Windows misreads QMP from a pipe, so its monitor is a second socket in the same private folder.
    #[cfg(windows)]
    {
        let monitor = dir.path().join("monitor");
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, crate::windows::CREATE_NO_WINDOW);
        let mut child = cmd
            .args(["-S", "-qmp"])
            .arg(format!("unix:{},server=on,wait=off", monitor.display()))
            .arg("-vnc")
            .arg(format!("unix:{}", socket.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?;
        // Windows ends QEMU with this job: when the console's writer lets go of it, or when this process dies.
        let opened = crate::windows::job(&child).and_then(|job| {
            let output = connect(&monitor)?;
            output.set_read_timeout(None)?;
            Ok((job, output.try_clone()?, output))
        });
        let (job, input, output) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                let _ = child.kill();
                return Err(e);
            }
        };
        let console = attach(input, output, move || connect(&socket), None, (job, dir), None, Clipboard::default());
        Ok(LiveSession::local(child, Some(console)))
    }
}

/// Which guest monitor the console shows, each monitor's size as width << 16 | height, and whether the
/// guest is drawing on the second one.
#[derive(Default)]
struct Heads {
    shown: AtomicUsize,
    sizes: [AtomicU32; 2],
    second_drawn: AtomicBool,
    /// The guest's pointer takes movement only (a PS/2 mouse), as QEMU last told this viewer.
    relative: AtomicBool,
}
impl Heads {
    fn size(&self, head: usize) -> (u32, u32) {
        let packed = self.sizes[head].load(Ordering::Relaxed);
        (packed >> 16, packed & 0xffff)
    }
    fn set_size(&self, head: usize, width: usize, height: usize) {
        self.sizes[head].store((width << 16 | height) as u32, Ordering::Relaxed);
    }
}

/// QEMU's picture for an output the guest is not drawing on: one line of grey text in the middle of black.
/// It keeps the size of the last picture, so the size says nothing.
fn placeholder(frame: &Frame) -> bool {
    let mut text = false;
    for (index, pixel) in frame.pixels.as_chunks::<4>().0.iter().enumerate() {
        match pixel[..3] {
            [0, 0, 0] => {}
            [170, 170, 170] if (index / frame.width).abs_diff(frame.height / 2) <= 24 => text = true,
            _ => return false,
        }
    }
    text
}

#[test]
fn only_the_unused_output_picture_counts_as_a_placeholder() {
    let picture = |text: &[usize], rgb: [u8; 3]| {
        let mut frame = canvas(4, 100).unwrap();
        for &row in text {
            frame.pixels[row * 16..row * 16 + 3].copy_from_slice(&rgb);
        }
        frame
    };
    assert!(placeholder(&picture(&[44, 50], [170; 3])));
    // A blank screen, text away from the middle and any other colour are the guest's own picture.
    assert!(!placeholder(&picture(&[], [170; 3])));
    assert!(!placeholder(&picture(&[3, 50], [170; 3])));
    assert!(!placeholder(&picture(&[50], [170, 170, 171])));
}

/// The guest has one absolute pointer, and its desktop stretches that pointer across every monitor in use.
/// Place a position on the shown monitor for the usual layout, monitor 2 right of monitor 1 with tops aligned,
/// in the coordinates of monitor 1's connection. A second size of zero means the guest is not drawing on monitor 2.
/// QEMU scales a position by the width of its own copy of the picture, which it rounds up to 16 pixels, so
/// a width that is not a multiple of 16 needs the same stretch with one monitor too.
// shortcut: lands within about two guest pixels on a two-monitor desktop, since RFB carries whole pixels of one monitor; send QMP input-send-event if exact positions matter.
fn spanned((x, y): (u16, u16), shown: usize, [first, second]: [(u32, u32); 2]) -> (u16, u16) {
    if first.0 == 0 || first.1 == 0 {
        return (x, y);
    }
    let across = u32::from(x) + if shown == 1 { first.0 } else { 0 };
    let scale = |at: u32, own: u32, all: u32| ((at * own + all / 2) / all).min(own - 1) as u16;
    (scale(across, first.0.next_multiple_of(16), first.0 + second.0), scale(y.into(), first.1, first.1.max(second.1)))
}

#[test]
fn a_pointer_on_either_monitor_lands_on_the_same_spot_of_a_side_by_side_desktop() {
    let sizes = [(1280, 800), (1024, 768)];
    // What the guest does with a position sent in monitor 1's coordinates: stretch it over the whole desktop.
    let lands = |(x, y): (u16, u16)| (f64::from(x) * 2304. / 1280., f64::from(y));
    for (shown, at, desktop) in
        [(0, (0, 0), (0., 0.)), (0, (640, 15), (640., 15.)), (1, (0, 0), (1280., 0.)), (1, (512, 384), (1792., 384.))]
    {
        let (x, y) = lands(spanned(at, shown, sizes));
        assert!((x - desktop.0).abs() <= 1. && (y - desktop.1).abs() <= 1., "{shown} {at:?} {x} {y}");
    }
    assert_eq!(spanned((1023, 767), 1, sizes), (1279, 767));
    // A shorter first monitor: the desktop is as tall as the taller one.
    assert_eq!(spanned((0, 384), 0, [(1024, 768), (1280, 800)]), (0, 369));
    // One monitor, or a second one the guest is not drawing on, leaves positions alone.
    assert_eq!(spanned((640, 15), 0, [(1280, 800), (0, 0)]), (640, 15));
    // Unless the width is not a multiple of 16: QEMU divides by 1088 here, so the position is stretched to match.
    assert_eq!(spanned((1000, 500), 0, [(1083, 561), (0, 0)]), (1005, 500));
    assert_eq!(spanned((500, 300), 1, [(1083, 561), (1280, 800)]), (729, 210));
}

/// Both ephemeral stdio and reconnectable QMP use the same display and control loop.
/// Keep the private directory or the exclusive console lease until the writer exits.
pub(crate) fn attach(
    mut input: impl Write + Send + 'static,
    output: impl Read + Send + 'static,
    open: impl FnOnce() -> io::Result<UnixStream> + Send + 'static,
    second: Option<UnixStream>,
    guard: impl Send + 'static,
    initial: Option<Notice>,
    clipboard: Clipboard,
) -> Console {
    let (tx, rx) = mpsc::sync_channel(1024);
    let (events, feed) = mpsc::channel();
    let frame = Arc::new(Mutex::new(None));
    let console = Console { tx, events: feed, frame: frame.clone() };
    let notify = events.clone();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let event = if let Some(err) = v["error"]["desc"].as_str() {
                Notice::Error(err.to_owned())
            } else if v.get("return").is_some() {
                match v["id"].as_str() {
                    Some("eject") => Notice::message("Ejected installer media".into()),
                    Some("link-up") => Notice::message("Network connected".into()),
                    Some("link-down") => Notice::message("Network disconnected".into()),
                    _ => continue,
                }
            } else {
                match v["event"].as_str() {
                    Some("STOP") => Notice::Paused,
                    Some("RESUME") => Notice::Running { at: std::time::Instant::now() },
                    Some("RESET") => Notice::message("Guest reset".into()),
                    Some("POWERDOWN") => Notice::message("Power button sent. Waiting for guest shutdown…".into()),
                    Some("SHUTDOWN") => Notice::message("Guest shutting down…".into()),
                    _ => continue,
                }
            };
            if notify.send(event).is_err() {
                break;
            }
        }
    });
    thread::spawn(move || {
        let _guard = guard;
        let result = (|| -> io::Result<()> {
            if initial.is_none() {
                writeln!(input, "{}", json!({"execute":"qmp_capabilities"}))?;
            }
            let mut display = open()?;
            let heads = Arc::new(Heads::default());
            // One reader per monitor. Only the shown monitor's frames reach the console.
            let watch = |head: usize, stream: &mut UnixStream, guest_text: bool| -> io::Result<Arc<Mutex<()>>> {
                let (width, height) = handshake(stream, guest_text)?;
                heads.set_size(head, width, height);
                // QEMU reports a second output to the guest as unplugged until a viewer asks it for a size.
                // An output nobody has asked yet still has the size QEMU starts every output with.
                if head > 0 && (width, height) == (640, 480) {
                    stream.write_all(&resize_request(1280, 800).expect("within the display limits"))?;
                }
                let (reader, feedback, frame, heads) =
                    (stream.try_clone()?, events.clone(), frame.clone(), heads.clone());
                // Both threads write to the display. A long clipboard message must not interleave.
                let gate = Arc::new(Mutex::new(()));
                let turn = gate.clone();
                thread::spawn(move || {
                    let publish = |latest: &Frame| {
                        heads.set_size(head, latest.width, latest.height);
                        if head > 0 {
                            heads.second_drawn.store(!placeholder(latest), Ordering::Relaxed);
                        }
                        // Checked under the lock, so a switch never leaves a frame of the other monitor behind.
                        if let Ok(mut slot) = frame.lock()
                            && heads.shown.load(Ordering::Relaxed) == head
                        {
                            *slot = Some(latest.clone());
                        }
                    };
                    let note = |notice: Notice| {
                        if let Notice::Relative(relative) = notice {
                            heads.relative.store(relative, Ordering::Relaxed);
                        }
                        let _ = feedback.send(notice);
                    };
                    if let Err(e) = receive(reader, width, height, Some(&publish), Some(&note), &turn, guest_text) {
                        let _ = feedback.send(Notice::Error(format!("Display {} closed ({e})", head + 1)));
                    }
                });
                Ok(gate)
            };
            let gate = watch(0, &mut display, clipboard.to_host)?;
            let mut extra = None;
            if let Some(mut stream) = second {
                match watch(1, &mut stream, false) {
                    Ok(gate) => {
                        extra = Some((stream, gate));
                        let _ = events.send(Notice::Monitor(0));
                    }
                    Err(e) => {
                        let _ = events.send(Notice::Error(format!("The second monitor is unavailable ({e})")));
                    }
                }
            }
            if let Some(status) = initial {
                let _ = events.send(status);
            } else {
                writeln!(input, "{}", json!({"execute":"cont"}))?;
            }
            // The buttons last sent with movement, which QMP takes as presses and releases.
            let mut held = 0;
            let mut letters = Letters::default();
            while let Ok(cmd) = rx.recv() {
                use Control::*;
                let request = match cmd {
                    Key(sym, down) => {
                        let sym = letters.sym(sym, down);
                        let mut msg = [4, down as u8, 0, 0, 0, 0, 0, 0];
                        msg[4..].copy_from_slice(&sym.to_be_bytes());
                        display.write_all(&msg)?;
                        continue;
                    }
                    Pointer(x, y, buttons) => {
                        let shown = heads.shown.load(Ordering::Relaxed);
                        let drawn = heads.second_drawn.load(Ordering::Relaxed);
                        let second = if drawn { heads.size(1) } else { (0, 0) };
                        let (x, y) = spanned((x, y), shown, [heads.size(0), second]);
                        let [a, b] = x.to_be_bytes();
                        let [c, d] = y.to_be_bytes();
                        // A position would read as a jump to a guest on a PS/2 mouse. Send the buttons only.
                        let [a, b, c, d] = if heads.relative.load(Ordering::Relaxed) { STILL } else { [a, b, c, d] };
                        display.write_all(&[5, buttons, a, b, c, d])?;
                        continue;
                    }
                    Motion(dx, dy, buttons) => {
                        let changed = std::mem::replace(&mut held, buttons) ^ buttons;
                        match movement(dx, dy, buttons, changed) {
                            Some(request) => request,
                            None => continue,
                        }
                    }
                    Monitor(head) => {
                        let stream = match (head, &mut extra) {
                            (0, _) => Some((&mut display, &gate)),
                            (1, Some((stream, gate))) => Some((stream, &*gate)),
                            _ => None,
                        };
                        if let Some((stream, gate)) = stream {
                            if let Ok(mut slot) = frame.lock() {
                                heads.shown.store(head, Ordering::Relaxed);
                                *slot = None;
                                let _ = events.send(Notice::Monitor(head));
                            }
                            // Frames of a hidden monitor are read and dropped. Ask for the whole picture again.
                            let (w, h) = heads.size(head);
                            let ([a, b], [c, d]) = ((w as u16).to_be_bytes(), (h as u16).to_be_bytes());
                            let _turn = gate.lock();
                            stream.write_all(&[3, 0, 0, 0, 0, 0, a, b, c, d])?;
                        }
                        continue;
                    }
                    Resize(w, h) => {
                        let display = match &mut extra {
                            Some((stream, _)) if heads.shown.load(Ordering::Relaxed) == 1 => stream,
                            _ => &mut display,
                        };
                        match resize_request(w, h) {
                            Some(msg) => display.write_all(&msg)?,
                            None => {
                                let _ = events
                                    .send(Notice::Error("That console size is outside the display limits".into()));
                            }
                        }
                        continue;
                    }
                    CtrlAltDel => {
                        json!({"execute":"send-key","arguments":{"keys":[{"type":"qcode","data":"ctrl"},{"type":"qcode","data":"alt"},{"type":"qcode","data":"delete"}]}})
                    }
                    Pause => json!({"execute":"stop"}),
                    Resume => json!({"execute":"cont"}),
                    Shutdown => json!({"execute":"system_powerdown"}),
                    Reset => json!({"execute":"system_reset"}),
                    PowerOff => json!({"execute":"quit"}),
                    // Files reach a QEMU guest through its agent socket, not
                    // this console. One queued here anyway is refused out
                    // loud rather than dropped after the console said the
                    // file was sending.
                    SendFile { .. } => {
                        let _ =
                            events.send(Notice::Error("Files cannot be sent to this guest through its console".into()));
                        continue;
                    }
                    Paste(paste) => {
                        // The machine's choice is enforced here, not only by the client.
                        // An automatic send from before the console was hidden is
                        // dropped here, where delivery would happen, not only
                        // where it was queued.
                        if clipboard.to_guest && paste.still_wanted() {
                            // The recipient checks the text too, so a
                            // command that reached this queue some other
                            // way carries nothing the helpers refuse.
                            if let Err(e) = super::check_clipboard_text(paste.text()) {
                                let _ = events.send(Notice::Error(e));
                                continue;
                            }
                            let text = paste.text();
                            let mut msg = vec![6, 0, 0, 0];
                            msg.extend((text.len() as u32).to_be_bytes());
                            msg.extend(text.as_bytes());
                            let _turn = gate.lock();
                            // The receive thread holds this gate across
                            // its writes, so the wait for it can outlast
                            // the check above: hiding the console in
                            // that wait moves the epoch, and the send is
                            // dropped here instead of crossing after the
                            // hide. A write already started cannot be
                            // called back; a manual send stays eligible.
                            if paste.still_wanted() {
                                display.write_all(&msg)?;
                            }
                        }
                        continue;
                    }
                    Eject => eject(),
                    Link(up) => link(up),
                };
                writeln!(input, "{request}")?;
            }
            let _ = display.shutdown(std::net::Shutdown::Both);
            Ok(())
        })();
        if let Err(e) = result {
            let _ = events.send(Notice::Error(format!("Console connection failed ({e})")));
        }
    });
    console
}

pub(crate) fn eject() -> Value {
    json!({"execute":"eject","arguments":{"device":"optical2"},"id":"eject"})
}
pub(crate) fn eject_floppy() -> Value {
    json!({"execute":"eject","arguments":{"device":"floppy0","force":true},"id":"floppy"})
}
pub(crate) fn insert_floppy(file: &str, writable: bool) -> Value {
    let mode = if writable { "read-write" } else { "read-only" };
    json!({"execute":"blockdev-change-medium","id":"floppy",
        "arguments":{"device":"floppy0","filename":file,"format":"raw","read-only-mode":mode}})
}
pub(crate) fn link(up: bool) -> Value {
    json!({"execute":"set_link","arguments":{"name":"nic0","up":up},"id":if up{"link-up"}else{"link-down"}})
}

fn connect(path: &Path) -> io::Result<UnixStream> {
    for _ in 0..250 {
        if let Ok(s) = UnixStream::connect(path) {
            s.set_read_timeout(Some(Duration::from_secs(8)))?;
            s.set_write_timeout(Some(Duration::from_secs(2)))?;
            return Ok(s);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "QEMU display unavailable"))
}

fn bytes<const N: usize>(s: &mut impl Read) -> io::Result<[u8; N]> {
    let mut buf = [0; N];
    s.read_exact(&mut buf)?;
    Ok(buf)
}
fn word(s: &mut impl Read) -> io::Result<usize> {
    Ok(u16::from_be_bytes(bytes(s)?) as usize)
}
fn check(valid: bool) -> io::Result<()> {
    if valid { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidData, "Unsupported QEMU display response")) }
}
fn skip_string(s: &mut impl Read) -> io::Result<()> {
    let len = u32::from_be_bytes(bytes(s)?) as usize;
    check(len <= 1024 * 1024)?;
    s.read_exact(&mut vec![0; len])
}
/// QEMU's pointer type change extension (-257): while the guest's pointer is relative, a pointer message
/// carries movement as an offset from 0x7fff on each axis instead of a position. This is no movement.
const STILL: [u8; 4] = [0x7f, 0xff, 0x7f, 0xff];

/// Movement for the guest's mouse with the buttons that changed, as one QMP request so that a click cannot
/// overtake the move before it. QEMU hands movement to the PS/2 mouse even while a tablet takes positions.
fn movement(dx: i16, dy: i16, buttons: u8, changed: u8) -> Option<Value> {
    let moves = [("x", dx), ("y", dy)].into_iter().filter(|&(_, by)| by != 0);
    let moves = moves.map(|(axis, by)| json!({"type":"rel","data":{"axis":axis,"value":by}}));
    let names = [(1, "left"), (2, "middle"), (4, "right"), (8, "wheel-up"), (16, "wheel-down")];
    let presses = names.into_iter().filter(|&(bit, _)| changed & bit != 0);
    let presses = presses.map(|(bit, button)| json!({"type":"btn","data":{"down":buttons & bit != 0,"button":button}}));
    let events: Vec<_> = moves.chain(presses).collect();
    (!events.is_empty()).then(|| json!({"execute":"input-send-event","arguments":{"events":events}}))
}

/// The case of the letters sent to QEMU's display. QEMU compares a letter's case with Shift to guess the
/// guest's Caps Lock, and presses Caps Lock in the guest when the two disagree. The console names a letter key
/// by its lowercase letter, so with Shift held the capital is sent, and the same one is released later.
#[derive(Default)]
struct Letters {
    /// Which Shift keys are down: left, right.
    shift: [bool; 2],
    /// One bit for each letter that went down as a capital.
    capitals: u32,
}

impl Letters {
    fn sym(&mut self, sym: u32, down: bool) -> u32 {
        const SHIFTS: [u32; 2] = [0xffe1, 0xffe2];
        if let Some(side) = SHIFTS.iter().position(|shift| *shift == sym) {
            self.shift[side] = down;
            return sym;
        }
        let Some(bit) = sym.checked_sub(u32::from(b'a')).filter(|letter| *letter < 26).map(|letter| 1 << letter) else {
            return sym;
        };
        let capital = if down { self.shift.contains(&true) } else { self.capitals & bit != 0 };
        if down && capital {
            self.capitals |= bit;
        } else if !down {
            self.capitals &= !bit;
        }
        if capital { sym - 32 } else { sym }
    }
}

#[test]
fn a_letter_typed_with_shift_reaches_qemu_as_its_capital_and_is_released_as_one() {
    const SHIFT: u32 = 0xffe1;
    let mut letters = Letters::default();
    let mut sent = |sym: u32, down: bool| letters.sym(sym, down);
    assert_eq!([sent(0x61, true), sent(0x61, false)], [0x61, 0x61]);
    // Shift and a letter: a lowercase letter here would make QEMU press Caps Lock in the guest.
    assert_eq!([sent(SHIFT, true), sent(0x72, true)], [SHIFT, 0x52]);
    // Shift let go first: the key that went down is the one that comes up.
    assert_eq!([sent(SHIFT, false), sent(0x72, false)], [SHIFT, 0x52]);
    assert_eq!(sent(0x72, true), 0x72);
    assert_eq!(sent(0x72, false), 0x72);
    // The right Shift counts, and digits, symbols and named keys pass as they are.
    assert_eq!(
        [sent(0xffe2, true), sent(0x7a, true), sent(0x34, true), sent(0xff0d, true)],
        [0xffe2, 0x5a, 0x34, 0xff0d]
    );
}

fn handshake(s: &mut UnixStream, clipboard: bool) -> io::Result<(usize, usize)> {
    let version = b"RFB 003.008\n";
    check(bytes::<12>(s)? == *version)?;
    s.write_all(version)?;
    // This endpoint is created by this child only and must offer exactly None.
    check(bytes::<2>(s)? == [1, 1])?;
    s.write_all(&[1])?;
    check(bytes::<4>(s)? == [0; 4])?;
    // All viewers are shared. A separate lease controls who can send input.
    s.write_all(&[1])?;
    let w = word(s)?;
    let h = word(s)?;
    bytes::<16>(s)?;
    skip_string(s)?;
    s.write_all(&[0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0])?;
    // Raw, DesktopSize (-223), ExtendedDesktopSize (-308) and QEMU's pointer type change (-257). No compressed
    // or cursor extensions. QEMU only reports guest clipboard text to a viewer that asks for its extended
    // clipboard (0xC0A1E5CE).
    let mut encodings = vec![2, 0, 0, 4, 0, 0, 0, 0, 255, 255, 255, 33, 255, 255, 254, 204, 255, 255, 254, 255];
    if clipboard {
        encodings[3] = 5;
        encodings.extend([0xc0, 0xa1, 0xe5, 0xce]);
    }
    s.write_all(&encodings)?;
    s.set_read_timeout(None)?;
    Ok((w, h))
}
fn fits(width: usize, height: usize) -> bool {
    width > 0 && height > 0 && width <= 8192 && height <= 8192 && width * height <= 16_777_216
}
fn canvas(width: usize, height: usize) -> io::Result<Frame> {
    check(fits(width, height))?;
    Ok(Frame { width, height, pixels: vec![0; width * height * 4] })
}
/// RFB SetDesktopSize for one screen, or nothing for a size the reader would refuse to draw.
fn resize_request(w: u16, h: u16) -> Option<[u8; 24]> {
    let mut msg = [0; 24];
    msg[0] = 251;
    msg[6] = 1;
    for at in [2, 16] {
        msg[at..at + 2].copy_from_slice(&w.to_be_bytes());
        msg[at + 2..at + 4].copy_from_slice(&h.to_be_bytes());
    }
    fits(w as usize, h as usize).then_some(msg)
}

/// Read a full non-incremental frame without opening an input or control channel.
pub(crate) fn capture(mut display: UnixStream) -> io::Result<Frame> {
    let (w, h) = handshake(&mut display, false)?;
    display.set_read_timeout(Some(Duration::from_secs(8)))?;
    receive(display, w, h, None, None, &Mutex::new(()), false)
}

enum Cut {
    Ignore,
    Request,
    Tell(Notice),
}

/// One extended clipboard message from QEMU: flags, then for a provide the deflated
/// length-prefixed text. Text is the only format read and oversized text is refused whole.
fn guest_cut(data: &[u8]) -> Cut {
    const TEXT: u32 = 1;
    const CAPS: u32 = 1 << 24;
    const NOTIFY: u32 = 1 << 27;
    const PROVIDE: u32 = 1 << 28;
    let Some((flags, packed)) = data.split_first_chunk::<4>() else { return Cut::Ignore };
    let flags = u32::from_be_bytes(*flags);
    if flags & CAPS != 0 || flags & TEXT == 0 {
        return Cut::Ignore;
    }
    if flags & NOTIFY != 0 {
        return Cut::Request;
    }
    if flags & PROVIDE == 0 {
        return Cut::Ignore;
    }
    let mut plain = Vec::new();
    let limit = Clipboard::MAX_BYTES + 4;
    if flate2::read::ZlibDecoder::new(packed).take(limit as u64 + 1).read_to_end(&mut plain).is_err() {
        return Cut::Ignore;
    }
    if plain.len() > limit {
        return Cut::Tell(Notice::message("The guest clipboard text is larger than 64 KiB and was not copied".into()));
    }
    let Some((len, text)) = plain.split_first_chunk::<4>() else { return Cut::Ignore };
    let Some(text) = text.get(..u32::from_be_bytes(*len) as usize) else { return Cut::Ignore };
    let text = String::from_utf8_lossy(text);
    let text = text.trim_end_matches('\0');
    if text.is_empty() {
        Cut::Ignore
    } else if text.contains('\0') {
        // A host clipboard may cut the text at the NUL. Refuse it whole
        // rather than copy a truncation over the host's own text.
        Cut::Tell(Notice::message("The guest clipboard text holds a NUL character and was not copied".into()))
    } else {
        Cut::Tell(Notice::Clipboard { text: text.to_owned(), at: std::time::Instant::now() })
    }
}

fn receive(
    mut s: UnixStream,
    w: usize,
    h: usize,
    latest: Option<&dyn Fn(&Frame)>,
    notes: Option<&dyn Fn(Notice)>,
    gate: &Mutex<()>,
    guest_text: bool,
) -> io::Result<Frame> {
    let mut frame = canvas(w, h)?;
    let mut incremental = false;
    loop {
        let [a, b] = (frame.width as u16).to_be_bytes();
        let [c, d] = (frame.height as u16).to_be_bytes();
        {
            let _turn = gate.lock();
            s.write_all(&[3, incremental as u8, 0, 0, 0, 0, a, b, c, d])?;
        }
        incremental = true;
        loop {
            match bytes::<1>(&mut s)?[0] {
                0 => break,
                2 => continue,
                3 => {
                    bytes::<3>(&mut s)?;
                    // A negative length marks an extended clipboard message.
                    let len = i32::from_be_bytes(bytes(&mut s)?);
                    check(len.unsigned_abs() <= 1024 * 1024)?;
                    let mut data = vec![0; len.unsigned_abs() as usize];
                    s.read_exact(&mut data)?;
                    let reply = if len < 0 { guest_cut(&data) } else { Cut::Ignore };
                    match (reply, notes.filter(|_| guest_text)) {
                        (Cut::Request, Some(_)) => {
                            let _turn = gate.lock();
                            s.write_all(&[6, 0, 0, 0, 255, 255, 255, 252, 2, 0, 0, 1])?;
                        }
                        (Cut::Tell(notice), Some(tell)) => tell(notice),
                        _ => {}
                    }
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "Unexpected RFB message")),
            }
        }
        bytes::<1>(&mut s)?;
        let count = word(&mut s)?;
        // An update that only carries a note about the pointer has no picture to publish.
        let mut pictures = count;
        for _ in 0..count {
            let x = word(&mut s)?;
            let y = word(&mut s)?;
            let w = word(&mut s)?;
            let h = word(&mut s)?;
            match i32::from_be_bytes(bytes(&mut s)?) {
                // x is 1 while the guest's pointer takes positions and 0 while it takes movement only.
                -257 => {
                    pictures -= 1;
                    if let Some(tell) = notes {
                        tell(Notice::Relative(x == 0));
                    }
                }
                -223 => {
                    frame = canvas(w, h)?;
                    incremental = false;
                }
                -308 => {
                    let screens = bytes::<4>(&mut s)?[0] as usize;
                    s.read_exact(&mut vec![0; screens * 16])?;
                    // x is 1 for an answer to our request, and y is then its status. QEMU answers 4 after
                    // passing the size to the guest; a new size arrives later as a change with y 0.
                    if y == 0 {
                        frame = canvas(w, h)?;
                        incremental = false;
                    } else if x == 1
                        && y != 4
                        && let Some(tell) = notes
                    {
                        tell(Notice::Error(
                            "Standard VGA cannot follow the console size. Power the guest off and choose VirtIO under Settings → Display."
                                .into(),
                        ));
                    }
                }
                0 => {
                    check(x + w <= frame.width && y + h <= frame.height)?;
                    for line in y..y + h {
                        let offset = (line * frame.width + x) * 4;
                        let dst = &mut frame.pixels[offset..offset + w * 4];
                        s.read_exact(dst)?;
                        for alpha in dst.iter_mut().skip(3).step_by(4) {
                            *alpha = 255;
                        }
                    }
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "Unexpected RFB message")),
            }
        }
        if pictures > 0 && incremental {
            let Some(publish) = latest else { return Ok(frame) };
            publish(&frame);
        }
        thread::sleep(Duration::from_millis(16));
    }
}

#[test]
fn reject_excessive_or_empty_displays() {
    assert!(canvas(0, 480).is_err());
    assert!(canvas(8192, 8192).is_err());
    assert!(canvas(1920, 1080).is_ok());
}

#[test]
fn guest_resize_requests_a_full_frame_at_the_new_size() {
    let (viewer, mut peer) = UnixStream::pair().unwrap();
    let timeout = Some(Duration::from_secs(2));
    viewer.set_read_timeout(timeout).unwrap();
    peer.set_read_timeout(timeout).unwrap();
    let latest = Arc::new(Mutex::new(None));
    let screen = latest.clone();
    let publish = move |frame: &Frame| *screen.lock().unwrap() = Some(frame.clone());
    let reader = thread::spawn(move || receive(viewer, 2, 1, Some(&publish), None, &Mutex::new(()), false));

    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
    // One DesktopSize pseudo-rectangle of 3 × 2, with no pixel payload.
    peer.write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 3, 0, 2, 255, 255, 255, 33]).unwrap();
    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 0, 0, 0, 0, 0, 0, 3, 0, 2]);
    assert!(latest.lock().unwrap().is_none());

    // Only publish after the full 3 × 2 Raw rectangle is received.
    peer.write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 3, 0, 2, 0, 0, 0, 0]).unwrap();
    peer.write_all(&[17, 34, 51, 0].repeat(6)).unwrap();
    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 1, 0, 0, 0, 0, 0, 3, 0, 2]);
    {
        let frame = latest.lock().unwrap();
        let frame = frame.as_ref().unwrap();
        assert_eq!((frame.width, frame.height), (3, 2));
        assert_eq!(frame.pixels, [17, 34, 51, 255].repeat(6));
    }
    drop(peer);
    assert!(reader.join().unwrap().is_err());
}

#[test]
fn a_two_monitor_console_shows_one_monitor_at_a_time_and_places_the_pointer_on_it() {
    // A display server for one monitor: every frame is one shade, and pointer messages are passed on.
    let serve = |w: u16, h: u16, shade: u8| {
        let (viewer, mut peer) = UnixStream::pair().unwrap();
        let (heard, pointer) = mpsc::channel();
        thread::spawn(move || -> io::Result<()> {
            let size = [w.to_be_bytes(), h.to_be_bytes()].concat();
            peer.write_all(b"RFB 003.008\n")?;
            bytes::<12>(&mut peer)?;
            peer.write_all(&[1, 1])?;
            bytes::<1>(&mut peer)?;
            peer.write_all(&[0; 4])?;
            bytes::<1>(&mut peer)?;
            // The size, a pixel format and an empty name. Then the viewer's pixel format and encodings.
            peer.write_all(&[size.as_slice(), &[0; 20]].concat())?;
            bytes::<40>(&mut peer)?;
            loop {
                match bytes::<1>(&mut peer)?[0] {
                    3 => {
                        bytes::<9>(&mut peer)?;
                        let pixels = [shade, shade, shade, 0].repeat(usize::from(w * h));
                        peer.write_all(&[&[0, 0, 0, 1, 0, 0, 0, 0], size.as_slice(), &[0; 4], &pixels].concat())?;
                    }
                    5 => drop(heard.send(bytes::<5>(&mut peer)?)),
                    _ => return Ok(()),
                }
            }
        });
        (viewer, pointer)
    };
    let ((first, pointer), (second, _)) = (serve(4, 2, 10), serve(2, 2, 20));
    let console = attach(
        io::sink(),
        io::empty(),
        move || Ok(first),
        Some(second),
        (),
        Some(Notice::Running { at: std::time::Instant::now() }),
        Clipboard::default(),
    );
    let wait = Duration::from_secs(5);
    let shows = |head| loop {
        match console.events.recv_timeout(wait).unwrap() {
            Notice::Monitor(shown) => break assert_eq!(shown, head),
            Notice::Error(e) => panic!("{e}"),
            _ => {}
        }
    };
    let frame = || {
        let until = std::time::Instant::now() + wait;
        loop {
            if let Some(frame) = console.frame() {
                break (frame.width, frame.pixels[0]);
            }
            assert!(std::time::Instant::now() < until, "no frame");
            thread::sleep(Duration::from_millis(5));
        }
    };
    shows(0);
    assert_eq!(frame(), (4, 10));
    // After the notice, every frame belongs to the second monitor.
    console.send(Control::Monitor(1)).unwrap();
    shows(1);
    for _ in 0..3 {
        assert_eq!(frame(), (2, 20));
    }
    // (1, 1) on monitor 2 is (5, 1) of the 6 × 2 desktop, sent on monitor 1's connection, which QEMU
    // treats as 16 pixels wide.
    console.send(Control::Pointer(1, 1, 1)).unwrap();
    assert_eq!(pointer.recv_timeout(wait).unwrap(), [1, 0, 13, 0, 1]);
    // A monitor the session does not have changes nothing.
    console.send(Control::Monitor(2)).unwrap();
    console.send(Control::Monitor(0)).unwrap();
    shows(0);
    assert_eq!(frame(), (4, 10));
}

#[test]
fn size_requests_stay_within_the_canvas_and_refusals_are_reported() {
    let msg = resize_request(1024, 768).unwrap();
    assert_eq!(msg, [251, 0, 4, 0, 3, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 3, 0, 0, 0, 0, 0]);
    assert!(resize_request(0, 768).is_none());
    assert!(resize_request(8192, 8192).is_none());

    let (viewer, mut peer) = UnixStream::pair().unwrap();
    let timeout = Some(Duration::from_secs(2));
    viewer.set_read_timeout(timeout).unwrap();
    peer.set_read_timeout(timeout).unwrap();
    let (notes, heard) = mpsc::channel();
    let tell = move |notice| drop(notes.send(notice));
    let reader =
        thread::spawn(move || receive(viewer, 2, 1, Some(&|_: &Frame| ()), Some(&tell), &Mutex::new(()), false));
    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
    let reply =
        |x, y, w| [vec![0, 0, 0, 1, 0, x, 0, y, 0, w, 0, 1, 255, 255, 254, 204, 1, 0, 0, 0], vec![0; 16]].concat();
    // Forwarded to the guest: no note and no size change. Then a refusal, which keeps the old size.
    peer.write_all(&reply(1, 4, 2)).unwrap();
    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 1, 0, 0, 0, 0, 0, 2, 0, 1]);
    assert!(heard.try_recv().is_err());
    peer.write_all(&reply(1, 3, 2)).unwrap();
    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 1, 0, 0, 0, 0, 0, 2, 0, 1]);
    assert!(matches!(heard.recv_timeout(Duration::from_secs(2)), Ok(Notice::Error(_))));
    // QEMU says the guest's pointer takes movement only, then positions again.
    for (absolute, relative) in [(0, true), (1, false)] {
        peer.write_all(&[0, 0, 0, 1, 0, absolute, 0, 0, 0, 0, 0, 0, 255, 255, 254, 255]).unwrap();
        assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 1, 0, 0, 0, 0, 0, 2, 0, 1]);
        assert!(matches!(heard.recv_timeout(Duration::from_secs(2)), Ok(Notice::Relative(r)) if r == relative));
    }
    // Movement and the one button that changed, in that order. Nothing to say is no request.
    assert_eq!(
        movement(-3, 0, 1, 1).unwrap().to_string(),
        r#"{"arguments":{"events":[{"data":{"axis":"x","value":-3},"type":"rel"},{"data":{"button":"left","down":true},"type":"btn"}]},"execute":"input-send-event"}"#
    );
    assert_eq!(
        movement(0, 0, 0, 5).unwrap()["arguments"]["events"].to_string(),
        r#"[{"data":{"button":"left","down":false},"type":"btn"},{"data":{"button":"right","down":false},"type":"btn"}]"#
    );
    assert!(movement(0, 0, 1, 0).is_none());
    // The guest followed: a full frame is requested at the new size.
    peer.write_all(&reply(0, 0, 5)).unwrap();
    assert_eq!(bytes::<10>(&mut peer).unwrap(), [3, 0, 0, 0, 0, 0, 0, 5, 0, 1]);
    drop(peer);
    assert!(reader.join().unwrap().is_err());
}

#[test]
fn guest_clipboard_messages_are_text_only_and_bounded() {
    let provide = |text: &[u8]| {
        let mut packed = flate2::write::ZlibEncoder::new(vec![0x10, 0, 0, 1], flate2::Compression::fast());
        packed.write_all(&(text.len() as u32).to_be_bytes()).unwrap();
        packed.write_all(text).unwrap();
        packed.finish().unwrap()
    };
    // QEMU's capability list names every action. It is not a notification.
    assert!(matches!(guest_cut(&[0x1b, 0, 0, 1, 0, 0, 0, 0]), Cut::Ignore));
    assert!(matches!(guest_cut(&[8, 0, 0, 1]), Cut::Request));
    // Rich text, a truncated header and a corrupt stream are never requested or delivered.
    for ignored in [&[8, 0, 0, 2][..], &[8, 0, 0], &[0x10, 0, 0, 1, 1, 2, 3], &provide(b"")] {
        assert!(matches!(guest_cut(ignored), Cut::Ignore));
    }
    let text = "caf\u{e9}\0";
    assert!(
        matches!(guest_cut(&provide(text.as_bytes())), Cut::Tell(Notice::Clipboard { text: t, .. }) if t == "caf\u{e9}")
    );
    let most = vec![b'a'; Clipboard::MAX_BYTES];
    assert!(
        matches!(guest_cut(&provide(&most)), Cut::Tell(Notice::Clipboard { text: t, .. }) if t.len() == most.len())
    );
    let over = vec![b'a'; Clipboard::MAX_BYTES + 1];
    assert!(matches!(guest_cut(&provide(&over)), Cut::Tell(Notice::Message { .. })));
    // A declared length beyond the payload is dropped, not read out of bounds.
    let mut lying = flate2::write::ZlibEncoder::new(vec![0x10, 0, 0, 1], flate2::Compression::fast());
    lying.write_all(&[0, 0, 1, 0, b'a']).unwrap();
    assert!(matches!(guest_cut(&lying.finish().unwrap()), Cut::Ignore));
}

#[test]
fn only_a_viewer_allowed_guest_text_asks_for_it() {
    let exchange = |allowed: bool| {
        let (viewer, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (events, feed) = mpsc::channel();
        let tell = move |notice| drop(events.send(notice));
        let reader = thread::spawn(move || receive(viewer, 2, 1, None, Some(&tell), &Mutex::new(()), allowed));
        bytes::<10>(&mut peer).unwrap();
        // Text is available in the guest, then one bell so the next read is observable.
        peer.write_all(&[3, 0, 0, 0, 255, 255, 255, 252, 8, 0, 0, 1, 2]).unwrap();
        let asked = allowed && bytes::<12>(&mut peer).unwrap() == [6, 0, 0, 0, 255, 255, 255, 252, 2, 0, 0, 1];
        drop(peer);
        assert!(reader.join().unwrap().is_err());
        (asked, feed.try_recv().is_ok())
    };
    assert_eq!(exchange(true), (true, false));
    assert_eq!(exchange(false), (false, false));
}

#[test]
#[ignore = "requires QEMU"]
fn clipboard_text_crosses_qemu_only_in_the_allowed_direction() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("screen");
    let mut qemu = boxcraft_model::tools::command(boxcraft_model::tools::Tool::QemuX86_64)
        .args(["-nodefaults", "-display", "none", "-vnc"])
        .arg(format!("unix:{}", socket.display()))
        .spawn()
        .unwrap();
    let viewer = |to_guest| {
        let path = socket.clone();
        let allow = Clipboard { to_guest, to_host: !to_guest, automatic: false };
        attach(
            io::sink(),
            io::empty(),
            move || connect(&path),
            None,
            (),
            Some(Notice::Running { at: std::time::Instant::now() }),
            allow,
        )
    };
    let (sender, receiver) = (viewer(true), viewer(false));
    let copied = |console: &Console| loop {
        match console.events.recv_timeout(Duration::from_secs(2)) {
            Ok(Notice::Clipboard { text, .. }) => return Some(text),
            Ok(Notice::Error(e)) => panic!("{e}"),
            Ok(_) => {}
            Err(_) => return None,
        }
    };
    // Both viewers must be registered with QEMU before the first offer.
    thread::sleep(Duration::from_millis(500));
    let text = "caf\u{e9} \u{4e16}\u{754c}\nline 2";
    sender.send_clipboard(text.into()).unwrap();
    let got = copied(&receiver);
    receiver.send_clipboard("must not pass".into()).unwrap();
    let leaked = copied(&sender);
    qemu.kill().unwrap();
    qemu.wait().unwrap();
    assert_eq!(got.as_deref(), Some(text));
    assert_eq!(leaked, None);
}

#[test]
#[ignore = "requires KVM, QEMU and a trusted BIOS ISO in BOXCRAFT_TEST_ISO"]
fn embedded_console_roundtrip() {
    let iso = std::env::var_os("BOXCRAFT_TEST_ISO").expect("set BOXCRAFT_TEST_ISO");
    let config = boxcraft_model::Definition { name: "Smoke".into(), ..Default::default() };
    let mut session = crate::boot_desktop(&config, Path::new(&iso), &Default::default()).unwrap();
    let console = session.console().unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(15);
    let mut got_display = false;
    let mut running = false;
    while std::time::Instant::now() < until {
        if let Some(e) = console.next_event() {
            match e {
                Notice::Running { .. } => running = true,
                Notice::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
        if let Some(frame) = console.frame() {
            got_display |= frame.pixels.as_chunks::<4>().0.iter().any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
        }
        if got_display && running {
            break;
        }

        thread::sleep(Duration::from_millis(40));
    }
    assert!(got_display && running, "running {running} display {got_display}");
    for action in [Control::Pause, Control::Resume, Control::Reset] {
        console.send(action.clone()).unwrap();
        loop {
            let notice = console.events.recv_timeout(Duration::from_secs(3)).unwrap();
            if matches!(
                (&action, &notice),
                (Control::Pause, Notice::Paused) | (Control::Resume, Notice::Running { .. })
            ) || matches!((&action, &notice), (Control::Reset, Notice::Message { text: m, .. }) if m == "Guest reset")
            {
                break;
            }
            assert!(!matches!(notice, Notice::Error(_)), "{notice:?}");
        }
    }
    console.send(Control::PowerOff).unwrap();
    for _ in 0..120 {
        if let Some(status) = session.try_wait().unwrap() {
            assert!(status.success());
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("QEMU did not exit");
}
