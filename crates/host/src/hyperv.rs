//! Hyper-V frames and keys through the management script, drawn by BoxCraft's own console.
//! Off Windows only the parts the WMI console shares are built, for its tests.
use super::Frame;
#[cfg(target_os = "windows")]
use super::{Console, Control, Notice};
#[cfg(target_os = "windows")]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(target_os = "windows")]
use std::process::{Child, ChildStdout};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex, mpsc};

#[cfg(target_os = "windows")]
pub(crate) fn attach(child: &mut Child) -> Result<Console, String> {
    let stdout = child.stdout.take().ok_or("The Hyper-V console has no output")?;
    let mut stdin = child.stdin.take().ok_or("The Hyper-V console has no input")?;
    let (tx, rx) = mpsc::sync_channel::<Control>(256);
    let (notices, events) = mpsc::channel();
    let frame = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&frame);
    // The writer reports a refused copy on the same channel the reader
    // reports the guest on, so a copy the console said was sending is
    // never dropped without a word.
    let refused = notices.clone();
    std::thread::spawn(move || read(stdout, &slot, &notices));
    std::thread::spawn(move || {
        // Dropping the console ends this loop and closes stdin. The script then powers off
        // and removes the VM it created.
        let mut held = 0;
        for control in rx {
            let line = match control {
                Control::Key(sym, down) => match crate::keys::virtual_key(sym) {
                    Some(key) => format!("key {key} {}", u8::from(down)),
                    None => continue,
                },
                Control::CtrlAltDel => "cad".into(),
                Control::Pause => "pause".into(),
                Control::Resume => "resume".into(),
                Control::Shutdown => "shutdown".into(),
                Control::Reset => "reset".into(),
                Control::PowerOff => "off".into(),
                Control::Pointer(x, y, buttons) => pointer(&mut held, x, y, buttons),
                // The script ignores this unless the VM has the NAT adapter.
                Control::Link(up) => format!("link {}", u8::from(up)),
                // The script's copy line: the host file and the guest folder.
                // Checked here as well as where it was queued, so this
                // recipient never carries what the helper refuses; a
                // refused copy is reported, never written as a line and
                // never dropped in silence after the console said the
                // file was sending.
                Control::SendFile { source, folder } => match copy_line(&source, &folder) {
                    Ok(line) => line,
                    Err(e) => {
                        let _ = refused.send(Notice::Error(e));
                        continue;
                    }
                },
                // No clipboard channel here, and a paste queued anyway is
                // refused out loud rather than dropped after the console
                // said the text was offered.
                Control::Paste(_) => {
                    let _ = refused
                        .send(Notice::Error("This guest has no clipboard channel, so the text was not sent".into()));
                    continue;
                }
                Control::Motion(..) | Control::Eject | Control::Resize(..) | Control::Monitor(_) => {
                    continue;
                }
            };
            if writeln!(stdin, "{line}").and_then(|()| stdin.flush()).is_err() {
                break;
            }
        }
    });
    Ok(Console { tx, events, frame })
}

/// The script's copy line for one host file into one guest folder,
/// checked the way the queue checked it: a file that has gone, grown or
/// stopped being a regular file since it was queued, or a folder that
/// is not absolute, is refused with the reason instead of copied.
fn copy_line(source: &str, folder: &str) -> Result<String, String> {
    super::check_send_file(source, folder)?;
    Ok(format!("copy\t{source}\t{folder}"))
}

#[test]
fn a_copy_the_recipient_refuses_is_refused_with_its_reason_not_dropped() {
    // The file is gone by the time the recipient reaches the copy, or
    // the folder was never absolute: either way the reason is what the
    // console shows, in place of the sending line it already put up.
    assert!(copy_line("/no/such/file", "/tmp").unwrap_err().contains("Cannot read"));
    let dir = std::env::temp_dir();
    let file = dir.join(format!("boxcraft-copy-line-{}", std::process::id()));
    std::fs::write(&file, b"12345").unwrap();
    let source = file.to_str().unwrap();
    assert!(copy_line(source, "tmp").unwrap_err().contains("absolute guest folder"));
    assert_eq!(copy_line(source, "/tmp").unwrap(), format!("copy\t{source}\t/tmp"));
    let _ = std::fs::remove_file(&file);
}

/// The console's mask is left 1, middle 2, right 4, wheel up 8 and wheel down 16. Hyper-V
/// numbers the buttons left 1, right 2 and middle 3, and counts one wheel notch as 120.
fn pointer(held: &mut u8, x: u16, y: u16, buttons: u8) -> String {
    let mut lines = format!("move {x} {y}");
    for (bit, index) in [(1, 1), (2, 3), (4, 2)] {
        if (buttons ^ *held) & bit != 0 {
            lines += &format!("\nbutton {index} {}", u8::from(buttons & bit != 0));
        }
    }
    for (bit, delta) in [(8, 120), (16, -120)] {
        if buttons & !*held & bit != 0 {
            lines += &format!("\nwheel {delta}");
        }
    }
    *held = buttons;
    lines
}

#[cfg(target_os = "windows")]
fn read(stdout: ChildStdout, slot: &Mutex<Option<Frame>>, notices: &mpsc::Sender<Notice>) {
    let mut input = BufReader::with_capacity(1 << 20, stdout);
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
                if width == 0 || height == 0 || width > 8192 || height > 8192 || length > width * height * 2 + 4 {
                    return;
                }
                let mut raw = vec![0; length];
                if input.read_exact(&mut raw).is_err() {
                    return;
                }
                if let Some(frame) = decode(width, height, &raw)
                    && let Ok(mut slot) = slot.lock()
                {
                    *slot = Some(frame);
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
            Some("G") => {
                let _ = notices.send(Notice::Guest(guest(line.get(2..).unwrap_or_default())));
            }
            Some("M") => {
                let _ = notices.send(Notice::message(line[1..].trim().to_owned()));
            }
            _ => {}
        }
    }
}

/// The OS name, release, host name and address lists the guest's key-value daemon gave Hyper-V,
/// separated by tabs. The guest writes all of it.
pub(crate) fn guest(line: &str) -> crate::GuestInfo {
    let clean = |field: &str| field.chars().filter(|c| !c.is_control()).take(120).collect::<String>().trim().to_owned();
    let mut fields = line.trim_end_matches(['\r', '\n']).split('\t');
    let mut next = || fields.next().unwrap_or_default();
    let (name, release) = (clean(next()), clean(next()));
    // Windows names its edition. Linux daemons put the distribution release in the next field.
    let os = if name.starts_with("Windows") { name } else { format!("{name} {release}").trim().to_owned() };
    let hostname = clean(next());
    let addresses = [next(), next()]
        .iter()
        .flat_map(|list| list.split(';'))
        .filter_map(|address| address.trim().parse::<std::net::IpAddr>().ok())
        .filter(|ip| match ip {
            std::net::IpAddr::V4(ip) => !ip.is_loopback() && !ip.is_link_local(),
            std::net::IpAddr::V6(ip) => !ip.is_loopback() && ip.segments()[0] & 0xffc0 != 0xfe80,
        })
        .take(16)
        .map(|ip| ip.to_string())
        .collect();
    crate::GuestInfo { os, hostname, addresses }
}

#[test]
fn guest_report_keeps_routable_addresses_and_drops_what_is_not_text_or_an_address() {
    // As an Alpine 3.25 guest reported through hv_kvp_daemon.
    let alpine = guest("Alpine Linux\t3.25.1\tlocalhost\t172.26.239.30\tfe80::5054:ff:fea4:ecf4\n");
    assert_eq!(alpine.os, "Alpine Linux 3.25.1");
    assert_eq!(alpine.hostname, "localhost");
    assert_eq!(alpine.addresses, ["172.26.239.30"]);
    let several = guest("Debian GNU/Linux\t13\tdebian\t127.0.0.1;10.0.0.5;not an address\t::1;fd00::2");
    assert_eq!(several.addresses, ["10.0.0.5", "fd00::2"]);
    assert_eq!(guest("Windows 11 Pro\t10\tpc\t\t").os, "Windows 11 Pro");
    let hostile = guest(&format!("{}\u{1b}[2J\t\t\t", "x".repeat(500)));
    assert_eq!(hostile.os.len(), 120);
    assert_eq!(guest(""), crate::GuestInfo::default());
}

/// RGB565 rows, after the four-byte length WMI puts before the image.
pub(crate) fn decode(width: usize, height: usize, raw: &[u8]) -> Option<Frame> {
    let data = raw.get(raw.len().checked_sub(width * height * 2)?..)?;
    let mut pixels = Vec::with_capacity(width * height * 4);
    for pixel in data.as_chunks::<2>().0 {
        let value = u16::from_le_bytes(*pixel);
        let (red, green, blue) = ((value >> 11) & 31, (value >> 5) & 63, value & 31);
        pixels.extend([(red * 255 / 31) as u8, (green * 255 / 63) as u8, (blue * 255 / 31) as u8, 255]);
    }
    Some(Frame { width, height, pixels })
}

#[test]
fn decodes_rgb565_after_the_wmi_length_prefix() {
    let raw = [0, 0, 0, 8, 0x00, 0xf8, 0xe0, 0x07, 0x1f, 0x00, 0xff, 0xff];
    let frame = decode(2, 2, &raw).unwrap();
    assert_eq!(frame.pixels, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
    assert!(decode(2, 2, &raw[..6]).is_none());
}

#[test]
fn pointer_sends_position_then_only_the_buttons_that_changed() {
    let mut held = 0;
    assert_eq!(pointer(&mut held, 10, 20, 0), "move 10 20");
    assert_eq!(pointer(&mut held, 10, 20, 1), "move 10 20\nbutton 1 1");
    // A drag keeps the left button down. Right is Hyper-V button 2 and middle is 3.
    assert_eq!(pointer(&mut held, 30, 40, 1 | 4), "move 30 40\nbutton 2 1");
    assert_eq!(pointer(&mut held, 30, 40, 2), "move 30 40\nbutton 1 0\nbutton 3 1\nbutton 2 0");
    assert_eq!(pointer(&mut held, 30, 40, 0), "move 30 40\nbutton 3 0");
    // The console presses and releases a wheel bit for each notch. Only the press scrolls.
    assert_eq!(pointer(&mut held, 5, 6, 8), "move 5 6\nwheel 120");
    assert_eq!(pointer(&mut held, 5, 6, 0), "move 5 6");
    assert_eq!(pointer(&mut held, 5, 6, 16), "move 5 6\nwheel -120");
}
