//! The console's serial terminal: a text view of a disk guest's serial socket, for a guest whose
//! console is its serial port. It is one client of the socket while it shows, through the engine,
//! as `boxcraft-cli serial-send` and MCP's `serial_send` are.
use super::*;
use boxcraft_engine::SerialTerminal;
use boxcraft_engine::terminal::Screen;
use craft_ui::runtime::access::announce;
use egui::{Event as Input, Key, Modifiers};
use std::path::Path;
use std::sync::mpsc;

/// Where the next character goes while the terminal has input.
const CURSOR: char = '\u{2588}';

#[derive(Default)]
pub(super) struct SerialView {
    /// The console shows this terminal instead of the guest's display.
    pub shown: bool,
    screen: Screen,
    port: Option<SerialTerminal>,
    connecting: Option<mpsc::Receiver<Result<SerialTerminal, String>>>,
    /// Why the terminal is not connected, until the person tries again.
    problem: Option<String>,
}

impl SerialView {
    /// The terminal is connected and takes typing.
    pub fn connected(&self) -> bool {
        self.port.is_some()
    }

    /// Connect in the background unless connected, connecting or stopped by a problem.
    pub fn open(&mut self, library: &Path, id: MachineId, ctx: &Context) {
        if self.port.is_some() || self.connecting.is_some() || self.problem.is_some() {
            return;
        }
        let (sender, done) = mpsc::channel();
        let (library, ctx) = (library.to_owned(), ctx.clone());
        std::thread::spawn(move || {
            let wake = ctx.clone();
            let result = Manager::open(Some(library))
                .map_err(|e| e.to_string())
                .and_then(|manager| manager.serial_terminal(id, move || wake.request_repaint()));
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        self.connecting = Some(done);
    }

    /// Let go of the socket, so another program can have it.
    pub fn close(&mut self) {
        (self.port, self.connecting, self.problem) = (None, None, None);
    }

    /// Read what arrived. A change the person did not ask for at the keyboard is announced.
    pub fn poll(&mut self, ctx: &Context) {
        if let Some(done) = &self.connecting {
            match done.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                Ok(Ok(mut port)) => {
                    self.screen = Screen::default();
                    self.screen.feed(&std::mem::take(&mut port.earlier));
                    self.port = Some(port);
                    self.connecting = None;
                    announce(ctx, "Serial terminal connected".to_owned(), Politeness::Polite);
                }
                result => {
                    let problem = result
                        .ok()
                        .and_then(Result::err)
                        .unwrap_or_else(|| "The connection stopped unexpectedly".into());
                    announce(ctx, problem.clone(), Politeness::Assertive);
                    (self.problem, self.connecting) = (Some(problem), None);
                }
            }
        }
        if let Some(port) = &mut self.port {
            let (data, closed) = port.take();
            self.screen.feed(&data);
            if closed {
                let problem = "The guest's serial port closed. The guest may have stopped.".to_owned();
                announce(ctx, problem.clone(), Politeness::Assertive);
                (self.port, self.problem) = (None, Some(problem));
            }
        }
    }

    /// Send typed bytes. A failure ends the connection and says why.
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        let Some(port) = &mut self.port else { return Err("The serial terminal is not connected.".into()) };
        port.send(bytes)
    }

    /// Everything the terminal holds, for the host clipboard.
    pub fn text(&self) -> String {
        self.screen.text()
    }

    /// Draw the terminal into the console's central area. Returns the area that takes the pointer and
    /// keyboard, and whether Try again was pressed.
    pub fn show(&mut self, ui: &mut Ui, captured: bool) -> (egui::Rect, bool) {
        let mut retry = false;
        if let Some(problem) = &self.problem {
            problem_notice(ui, problem);
            retry = action(ui, "Try again", "refresh", Variant::SECONDARY);
        } else if self.connecting.is_some() {
            caption(ui, "Connecting to the serial port…");
        }
        let area = ui.available_rect_before_wrap();
        let text = if captured { self.screen.text_with_cursor(CURSOR) } else { self.screen.text() };
        ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            drop(SelectableText::new("Serial terminal", &text).mono().multiline().show(ui));
        });
        (area, retry)
    }
}

fn problem_notice(ui: &mut Ui, message: &str) {
    Notice::new(Tone::Bad, message.to_owned()).show(ui);
}

/// The bytes a terminal sends for this pass's typing: text as UTF-8, keys as a VT100 sends them, in
/// the order they arrived. Craft's keyboard router can take a key, such as Tab or Escape, out of the
/// pass's events and keep it in its own record, `routed`: such a key is sent from there, after the rest.
/// Ctrl+Alt is the console's release chord and sends nothing.
pub(super) fn typed(routed: &[(usize, Input)], events: &[Input]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let press = |event: &Input| match event {
        Input::Key { key, pressed: true, modifiers, .. } if !(modifiers.ctrl && modifiers.alt) => {
            key_bytes(*key, *modifiers)
        }
        _ => None,
    };
    for event in events {
        match event {
            Input::Text(text) => bytes.extend_from_slice(text.as_bytes()),
            // A pasted line break is Enter.
            Input::Paste(text) => bytes.extend(text.replace("\r\n", "\r").replace('\n', "\r").bytes()),
            event => bytes.extend(press(event).unwrap_or_default()),
        }
    }
    let kept = |key: &Key| events.iter().any(|e| matches!(e, Input::Key { key: k, pressed: true, .. } if k == key));
    for (_, event) in routed {
        if let Input::Key { key, .. } = event
            && !kept(key)
        {
            bytes.extend(press(event).unwrap_or_default());
        }
    }
    bytes
}

/// What one key sends when it is not text: Enter, the editing keys, the arrows and Ctrl with a letter.
fn key_bytes(key: Key, mods: Modifiers) -> Option<Vec<u8>> {
    use Key::*;
    if mods.ctrl && !mods.alt {
        let name = key.name();
        if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() {
            return Some(vec![name.as_bytes()[0].to_ascii_lowercase() - b'a' + 1]);
        }
        let control = match key {
            OpenBracket => 0x1b,
            Backslash => 0x1c,
            CloseBracket => 0x1d,
            Space => 0,
            _ => return None,
        };
        return Some(vec![control]);
    }
    let sequence: &[u8] = match key {
        Enter | NumpadEnter => b"\r",
        Backspace => b"\x7f",
        Tab if mods.shift => b"\x1b[Z",
        Tab => b"\t",
        Escape => b"\x1b",
        ArrowUp => b"\x1b[A",
        ArrowDown => b"\x1b[B",
        ArrowRight => b"\x1b[C",
        ArrowLeft => b"\x1b[D",
        Home => b"\x1b[H",
        End => b"\x1b[F",
        Insert => b"\x1b[2~",
        Delete => b"\x1b[3~",
        PageUp => b"\x1b[5~",
        PageDown => b"\x1b[6~",
        _ => return None,
    };
    Some(sequence.to_vec())
}

#[test]
fn typing_sends_what_a_serial_terminal_sends() {
    let key = |key, modifiers| Input::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
    let none = Modifiers::NONE;
    let keys =
        [key(Key::C, Modifiers::CTRL), key(Key::Enter, none), key(Key::ArrowUp, none), key(Key::Backspace, none)];
    assert_eq!(typed(&[], &keys), b"\x03\r\x1b[A\x7f");
    // Text keeps the keyboard's own characters and its place among the keys, and a pasted line break is
    // a carriage return.
    let text = [Input::Text("ls é".into()), key(Key::Enter, none), Input::Paste("a\nb\r\n".into())];
    assert_eq!(typed(&[], &text), "ls é\ra\rb\r".as_bytes());
    // A key the router kept is sent once, whether or not the pass's events still hold it.
    let tab = key(Key::Tab, none);
    assert_eq!(typed(&[(1, tab.clone())], &[Input::Text("x".into())]), b"x\t");
    assert_eq!(typed(&[(0, tab.clone())], &[tab]), b"\t");
    // The release chord and a letter key's press without Ctrl, which arrives as text, send nothing more.
    let held = Modifiers { ctrl: true, alt: true, ..none };
    assert!(typed(&[], &[key(Key::A, held), key(Key::A, none)]).is_empty());
}
