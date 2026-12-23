use super::*;
use crate::commands::{self, Command, Options};
use crate::viewer::{self, Choice, View};
use boxcraft_engine::{Control, Frame, LiveSession, Notice};
use craft_ui::display::Elide;
use egui::{Color32, Event as Input, Key, TextureHandle, TextureOptions, ViewportCommand};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::mpsc;
use std::time::Instant;

pub(super) struct Running {
    pub id: MachineId,
    pub name: String,
    pub session: LiveSession,
    pub visible: bool,
    pub texture: Option<TextureHandle>,
    pub meter: activity::Meter,
    /// Where other VNC clients can reach this guest, while its remote display listens.
    pub exposed: Option<String>,
    /// What the guest last reported through the console's own channel, which Hyper-V has.
    pub guest: Option<boxcraft_engine::GuestInfo>,
    frame: Option<Frame>,
    status: &'static str,
    pressed: BTreeSet<u32>,
    pointer: (u16, u16, u8),
    captured: bool,
    /// What the application preferences say about this console. The desktop sets it before each draw.
    pub rules: Rules,
    /// Whether the guest's pointer takes movement only, once a QEMU console has said, and whether
    /// View → Hold pointer in guest sends movement anyway.
    guest_relative: Option<bool>,
    hold: bool,
    /// Where the host pointer was when movement was last sent.
    moved_from: Option<egui::Pos2>,
    menu_open: bool,
    wait_for_ctrl_release: bool,
    fullscreen: bool,
    started: Instant,
    confirm: Option<Control>,
    closing: bool,
    pub stopping: Option<Instant>,
    exit_after_stop: bool,
    info: String,
    /// A floppy change (true) or eject chosen in the Devices menu, for the desktop to carry out.
    pub floppy_request: Option<bool>,
    /// Console → Suspend was chosen, for the desktop to carry out through the engine.
    pub suspend_request: bool,
    /// A Devices menu request to start or stop a traffic capture, the capture now recording
    /// and when the captures folder was last read.
    traffic: (Option<bool>, Option<boxcraft_engine::TrafficCapture>, Option<Instant>),
    /// The last text the guest copied, kept until the user copies it to the host.
    guest_text: Option<String>,
    /// What automatic clipboard sync has shared, refused and failed to offer.
    sync: ClipboardSync,
    /// A host clipboard read running off the UI thread, and whether focus returned
    /// while it ran, so the next read re-offers the current text.
    clipboard_read: Option<mpsc::Receiver<ClipboardRead>>,
    clipboard_returned: bool,
    /// A host clipboard check running off the UI thread for a guest notice that
    /// may be the echo of text just offered, and whether the console was shown
    /// at the last update, so hiding or reopening it cancels clipboard work
    /// from before the change instead of applying it after.
    clipboard_check: Option<mpsc::Receiver<ClipboardCheck>>,
    clipboard_shown: bool,
    /// When the host clipboard was last read for automatic sync to the guest.
    clipboard_poll: Option<Instant>,
    /// Whether the window held focus at the last update, to re-offer the host clipboard
    /// when the user returns to the console.
    was_focused: bool,
    // Requested guest size, when it last changed, and once sent whether a mismatch was reported.
    resize: Option<((u16, u16), Instant, Option<bool>)>,
    transfer: Option<(PathBuf, String)>,
    sending: Option<mpsc::Receiver<String>>,
    /// A resume was seen and the guest clock has not been set from the host yet.
    sync_time: bool,
    typing: Option<Typing>,
    /// The guest monitor being shown, counted from 0, once the session reports more than one.
    monitor: Option<usize>,
    /// What the console's commands and menus could do when it was last drawn, for the system menu bar.
    #[cfg(target_os = "macos")]
    options: Options,
    /// The id of an item of the console's menus chosen in the system menu bar, run at the next draw.
    chosen: Option<String>,
}

/// Host clipboard text on its way to the guest as key presses.
struct Typing {
    keys: std::collections::VecDeque<(u32, bool)>,
    characters: usize,
    lines: usize,
    /// When keys last went out. None while long or multi-line text waits for confirmation.
    sent: Option<Instant>,
}

impl Typing {
    /// Short single-line text is typed at once. Anything else asks first.
    fn new(text: &str) -> Result<Self, String> {
        let keys = boxcraft_engine::typed_keys(text)?;
        let characters = keys.iter().filter(|(sym, down)| *down && *sym != SHIFT).count();
        let lines = 1 + keys.iter().filter(|key| **key == (0xff0d, true)).count();
        let sent = (characters <= 80 && lines == 1).then(Instant::now);
        Ok(Self { keys: keys.into(), characters, lines, sent })
    }
}

const SHIFT: u32 = 0xffe1;

#[test]
fn only_short_single_line_text_is_typed_without_asking() {
    let short = Typing::new("apk add hvtools").unwrap();
    assert!(short.sent.is_some());
    assert_eq!((short.characters, short.lines), (15, 1));
    let command = Typing::new("Echo hi\r\n").unwrap();
    assert!(command.sent.is_none());
    assert_eq!((command.characters, command.lines), (8, 2));
    assert!(Typing::new(&"a".repeat(81)).unwrap().sent.is_none());
    assert!(Typing::new("caf\u{e9}").is_err());
}

/// A file dropped on the window and a suggested guest path for it.
fn dropped(ctx: &Context) -> Option<(PathBuf, String)> {
    let path = ctx.input(|i| i.raw.dropped_files.first().map(|file| file.path().to_owned()))?;
    let dest = format!("/tmp/{}", path.file_name()?.to_string_lossy());
    Some((path, dest))
}

#[test]
fn a_dropped_file_suggests_a_guest_path_and_other_input_does_not() {
    #[derive(Debug)]
    struct Dropped;
    impl egui::DroppedFile for Dropped {
        fn path(&self) -> &Path {
            Path::new("/home/me/notes one.txt")
        }
        fn bytes(&self) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }
    }
    let ctx = Context::default();
    let input = egui::RawInput { dropped_files: vec![std::sync::Arc::new(Dropped)], ..Default::default() };
    let mut frame = ctx.run_ui(input, |ui| {
        assert_eq!(dropped(ui.ctx()), Some(("/home/me/notes one.txt".into(), "/tmp/notes one.txt".into())));
    });
    frame.textures_delta.clear();
    let _ = ctx.run_ui(Default::default(), |ui| assert_eq!(dropped(ui.ctx()), None));
}

/// The application preferences a console follows. The default is what every console did before there were any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// A click on the display gives the guest input. Off: only the capture key does.
    pub click_captures: bool,
    pub ask_before_reset: bool,
    pub ask_before_power_off: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self { click_captures: true, ask_before_reset: true, ask_before_power_off: true }
    }
}

impl Running {
    pub fn new(id: MachineId, name: String, session: LiveSession) -> Self {
        let visible = session.console().is_some();
        Self {
            id,
            name,
            session,
            visible,
            texture: None,
            meter: Default::default(),
            exposed: None,
            guest: None,
            frame: None,
            status: if visible { "Starting" } else { "External console" },
            pressed: BTreeSet::new(),
            pointer: (0, 0, 0),
            captured: false,
            rules: Rules::default(),
            guest_relative: None,
            hold: false,
            moved_from: None,
            menu_open: false,
            wait_for_ctrl_release: false,
            fullscreen: false,
            started: Instant::now(),
            confirm: None,
            closing: false,
            stopping: None,
            traffic: (None, None, None),
            exit_after_stop: false,
            info: String::new(),
            floppy_request: None,
            suspend_request: false,
            resize: None,
            transfer: None,
            sending: None,
            typing: None,
            guest_text: None,
            sync: ClipboardSync::default(),
            clipboard_read: None,
            clipboard_returned: false,
            clipboard_check: None,
            clipboard_shown: visible,
            clipboard_poll: None,
            was_focused: false,
            sync_time: false,
            monitor: None,
            #[cfg(target_os = "macos")]
            options: Options::default(),
            chosen: None,
        }
    }
    /// Apply a Devices menu request, then refresh what the header says about a traffic capture.
    /// The refresh reads the captures folder and sends the guest nothing.
    pub fn sync_traffic(&mut self, manager: &Manager) {
        if let Some(start) = self.traffic.0.take() {
            self.info = match manager.capture_traffic(self.id, start) {
                Ok(_) if start => format!(
                    "Capturing network traffic, up to {}. It can hold passwords and personal data. Keep the file private.",
                    activity::bytes(boxcraft_engine::CAPTURE_LIMIT)
                ),
                Ok(_) => "Traffic capture stopped. Machine → Traffic captures lists the files.".into(),
                Err(error) => error,
            };
            self.traffic.2 = None;
        }
        if self.traffic.2.is_none_or(|read| read.elapsed() > Duration::from_secs(1)) {
            self.traffic.2 = Some(Instant::now());
            self.traffic.1 = manager.captures(self.id).ok().and_then(|all| all.into_iter().find(|c| c.recording));
        }
    }
    pub fn status(&self) -> &'static str {
        self.status
    }
    /// Let the window close without the question. A persistent guest outlives it.
    pub fn keep_running(&mut self) {
        self.exit_after_stop = true;
    }
    /// Step back for another guest's console. The guest runs on and its session stays open in this
    /// window. True when the window was full screen for it.
    pub fn park(&mut self) -> bool {
        self.release();
        self.cancel_clipboard_work();
        self.visible = false;
        std::mem::take(&mut self.fullscreen)
    }
    /// The window was asked to close and this guest still waits for its answer.
    pub fn asking(&self) -> bool {
        self.closing
    }
    /// Show the console with its power-off question, as Console → Power off does.
    pub fn ask_power_off(&mut self) {
        self.release();
        self.visible = true;
        self.confirm = Some(Control::PowerOff);
    }
    /// Cut power as the preferences say: after the question, or at once when it was turned off.
    pub fn power_off(&mut self) {
        if self.rules.ask_before_power_off { self.ask_power_off() } else { self.power_off_now() }
    }
    /// Cut power after the manager has asked. A guest that ignores it is stopped two seconds later.
    pub fn power_off_now(&mut self) {
        self.release();
        self.stopping = Some(Instant::now());
        self.status = "Powering off";
        self.send(Control::PowerOff);
    }
    fn send(&mut self, action: Control) {
        self.dispatch(action);
    }
    fn dispatch(&mut self, action: Control) -> bool {
        let Some(console) = self.session.console() else { return false };
        if let Err(e) = console.send(action) {
            self.info = e;
            return false;
        }
        true
    }
    fn release(&mut self) {
        self.captured = false;
        self.moved_from = None;
        self.wait_for_ctrl_release = false;
        for key in self.pressed.clone() {
            self.key(key, false);
        }
        if self.pointer.2 != 0 && self.dispatch(self.buttons(0)) {
            self.pointer.2 = 0;
        }
    }
    /// Ask for another guest monitor. Held keys and buttons are released first. The session answers with a notice.
    fn show_monitor(&mut self, head: usize) {
        self.release();
        if self.monitor.is_some() {
            self.dispatch(Control::Monitor(head));
        }
    }
    fn toggle_fullscreen(&mut self, ctx: &Context) {
        self.release();
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
    }
    fn hide(&mut self, ctx: &Context) {
        self.release();
        if self.fullscreen {
            self.toggle_fullscreen(ctx);
        }
        self.cancel_clipboard_work();
        self.visible = false;
    }
    /// Drop automatic clipboard work in flight, so none of it applies after
    /// the console is shown again.
    fn cancel_clipboard_work(&mut self) {
        self.clipboard_shown = false;
        self.sync.cancel_pending();
        self.clipboard_read = None;
        self.clipboard_check = None;
        self.clipboard_returned = false;
    }
    pub fn update(&mut self, ctx: &Context) {
        let Some(console) = self.session.console() else { return };
        // Hiding or reopening the console cancels automatic clipboard work
        // from before the change: a read or check still running is dropped,
        // and guest notices already queued at reopening are kept for the
        // Devices command instead of overwriting the host clipboard now.
        let reopened = self.visible && !self.clipboard_shown;
        if self.visible != self.clipboard_shown {
            self.clipboard_shown = self.visible;
            self.sync.cancel_pending();
            self.clipboard_read = None;
            self.clipboard_check = None;
            self.clipboard_returned = false;
        }
        // A finished echo check: the guest reported text just offered to it,
        // and the host clipboard was read off the UI thread to tell the echo
        // from a fresh guest copy of the same text. The host already holding
        // that text is the echo. Holding something else, the guest copy is
        // fresh and crosses. A transfer since the notice, or hiding the
        // console meanwhile, makes the check stale and it is dropped.
        let checked = match self.clipboard_check.as_ref().map(|check| check.try_recv()) {
            Some(Ok(check)) => Some(check),
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.clipboard_check = None;
                None
            }
            _ => None,
        };
        if let Some(check) = checked {
            self.clipboard_check = None;
            if self.visible && self.session.clipboard().syncs_to_host() && check.generation == self.sync.generation {
                match check.host {
                    Some(host) if host == check.text => {}
                    Some(_) => {
                        self.info = match host_clipboard().write_text(&check.text) {
                            Ok(_) => {
                                self.sync.wrote_to_host(check.text.clone());
                                format!(
                                    "Copied {} characters from the guest to the host clipboard.",
                                    check.text.chars().count()
                                )
                            }
                            Err(e) => format!(
                                "The guest copied {} characters. Cannot write the host clipboard ({e}). Devices → Copy guest clipboard text to host.",
                                check.text.chars().count()
                            ),
                        };
                    }
                    None => {
                        self.info = format!(
                            "The guest copied {} characters. Devices → Copy guest clipboard text to host.",
                            check.text.chars().count()
                        );
                    }
                }
            }
        }
        while let Some(event) = console.next_event() {
            match event {
                Notice::Running => {
                    // The guest's clock stood still while it was paused.
                    self.sync_time = self.status == "Paused";
                    self.status = "Running";
                    self.info.clear();
                }
                Notice::Paused => {
                    self.status = "Paused";
                    self.info.clear();
                }
                Notice::Message(m) | Notice::Error(m) => self.info = m,
                Notice::Guest(info) => self.guest = Some(info),
                Notice::Relative(relative) => {
                    // Held buttons are let go the way they were pressed.
                    if self.pointer.2 != 0 && console.send(self.buttons(0)).is_ok() {
                        self.pointer.2 = 0;
                    }
                    (self.guest_relative, self.moved_from) = (Some(relative), None);
                }
                Notice::Monitor(head) => {
                    // The picture and size held so far belong to the monitor shown until now.
                    if self.monitor.replace(head).is_some_and(|shown| shown != head) {
                        (self.texture, self.frame, self.resize) = (None, None, None);
                    }
                }
                Notice::Clipboard(text) => {
                    // For a machine that chose automatic sync, with this direction allowed
                    // and the console shown, the guest's copy reaches the host clipboard at
                    // once. Otherwise the Devices command is how it crosses, and it stays
                    // as the retry when the write fails or the console was not shown.
                    // A notice matching text just offered may be its echo or a fresh
                    // guest copy of the same text while the host holds something else.
                    // Those look alike from the notice alone, so the host clipboard is
                    // checked off the UI thread and the copy crosses only when the host
                    // does not already hold the text. The tradeoff, accepted: an echo
                    // arriving after a newer host copy can replace that copy, where
                    // suppressing every match silently dropped the fresh guest copy.
                    // A later copy of the same text is fresh either way, because the
                    // host clipboard may have moved on since it was last shared.
                    let automatic = self.visible && !reopened && self.session.clipboard().syncs_to_host();
                    match self.sync.guest_notice(&text) {
                        GuestNotice::Echo if automatic && self.clipboard_check.is_none() => {
                            let (sender, check) = mpsc::channel();
                            let wake = ctx.clone();
                            let generation = self.sync.generation;
                            let text = text.clone();
                            std::thread::spawn(move || {
                                let host = match host_clipboard().read_text() {
                                    Ok(text) => Some(text.unwrap_or_default()),
                                    Err(_) => None,
                                };
                                let _ = sender.send(ClipboardCheck { text, generation, host });
                                wake.request_repaint();
                            });
                            self.clipboard_check = Some(check);
                        }
                        GuestNotice::Echo if automatic => {
                            // One check at a time. This copy stays for Devices.
                            self.info = format!(
                                "The guest copied {} characters. Devices → Copy guest clipboard text to host.",
                                text.chars().count()
                            );
                        }
                        GuestNotice::Echo => {}
                        GuestNotice::Fresh if automatic => {
                            self.info = match host_clipboard().write_text(&text) {
                                Ok(_) => {
                                    self.sync.wrote_to_host(text.clone());
                                    format!(
                                        "Copied {} characters from the guest to the host clipboard.",
                                        text.chars().count()
                                    )
                                }
                                Err(e) => format!(
                                    "The guest copied {} characters. Cannot write the host clipboard ({e}). Devices → Copy guest clipboard text to host.",
                                    text.chars().count()
                                ),
                            };
                        }
                        GuestNotice::Fresh => {
                            self.info = format!(
                                "The guest copied {} characters. Devices → Copy guest clipboard text to host.",
                                text.chars().count()
                            );
                        }
                    }
                    self.guest_text = Some(text);
                }
            }
        }
        // Automatic clipboard sync to the guest, for a machine that chose it, inlined so the
        // console borrow and the sync state stay disjoint fields. The host clipboard is read a few
        // times a second while the console is shown; a change goes to the guest,
        // and returning focus re-offers the current text in case the guest
        // clipboard moved on meanwhile. A read that fails, as an unfocused Wayland
        // session can refuse, waits for the next poll or the focus return. The read
        // itself runs on a worker: a clipboard owner that does not answer can hold a
        // synchronous read for seconds, and the console must not stall with it. One
        // read is pending at a time, and its result is applied to this session only.
        {
            let focused = ctx.input(|i| i.focused);
            if focused && !self.was_focused {
                self.clipboard_returned = true;
            }
            self.was_focused = focused;
            let finished = match self.clipboard_read.as_ref().map(|read| read.try_recv()) {
                Some(Ok(read)) => Some(read),
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    self.clipboard_read = None;
                    None
                }
                _ => None,
            };
            if let Some(read) = finished {
                self.clipboard_read = None;
                self.clipboard_poll = Some(Instant::now());
                // A read that started before the last transfer may hold the host
                // clipboard as it was then. It is dropped, not offered over it.
                let applied = self.visible
                    && self.status == "Running"
                    && self.session.clipboard().syncs_to_guest()
                    && read.generation == self.sync.generation;
                if !applied || read.text.is_none() {
                    // The focus return that asked for this read still gets its
                    // re-offer from the next one.
                    self.clipboard_returned |= read.returned;
                }
                if applied
                    && let Some(text) = read.text
                    && let Some(send) = self.sync.host_offer(&text, read.returned)
                {
                    if boxcraft_engine::clipboard_text_too_large(&send) {
                        // Refused before the queue, so the same text is not offered
                        // again until the clipboard changes. The refusal message is
                        // the one send_clipboard gives, from the one place that knows it.
                        if let Err(e) = console.send_clipboard(send.clone()) {
                            self.info = e;
                        }
                        self.sync.offer_refused(send);
                    } else {
                        match console.send_clipboard(send.clone()) {
                            // Marked shared only once the queue has taken it. A queue
                            // that could not is retried on the next poll, and reported
                            // once for that text rather than on every poll.
                            Ok(_) => self.sync.offered(send),
                            Err(e) => {
                                if self.sync.offer_failed(send) {
                                    self.info = e;
                                }
                            }
                        }
                    }
                }
            }
            // Reads are spaced even after a focus return, so a clipboard that
            // refuses every read is asked a few times a second, not in a spin.
            let due = self.clipboard_poll.is_none_or(|read| read.elapsed() >= Duration::from_millis(400));
            if self.visible
                && self.status == "Running"
                && self.session.clipboard().syncs_to_guest()
                && due
                && self.clipboard_read.is_none()
            {
                self.clipboard_poll = Some(Instant::now());
                let returned = std::mem::take(&mut self.clipboard_returned);
                let generation = self.sync.generation;
                let (sender, read) = mpsc::channel();
                let wake = ctx.clone();
                std::thread::spawn(move || {
                    let text = match host_clipboard().read_text() {
                        Ok(text) => Some(text.unwrap_or_default()),
                        Err(_) => None,
                    };
                    let _ = sender.send(ClipboardRead { returned, generation, text });
                    wake.request_repaint();
                });
                self.clipboard_read = Some(read);
            }
        }
        if let Some(done) = &self.sending {
            match done.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                message => {
                    self.info = message.unwrap_or_else(|_| "The request stopped unexpectedly".into());
                    self.sending = None;
                }
            }
        }
        if let Some(typing) = &mut self.typing
            && let Some(sent) = typing.sent
        {
            if self.status != "Running" {
                let _ = console.send(Control::Key(SHIFT, false));
                self.typing = None;
                self.info = "Typing stopped because the guest is not running.".into();
            } else if sent.elapsed() >= Duration::from_millis(20) {
                // Hyper-V's keyboard takes about 50 key events a second. Sending no faster keeps Stop prompt.
                if let Some(&(sym, down)) = typing.keys.front()
                    && console.send(Control::Key(sym, down)).is_ok()
                {
                    typing.keys.pop_front();
                }
                typing.sent = Some(Instant::now());
                if typing.keys.is_empty() {
                    self.info = format!("Typed {} characters into the guest as US keyboard keys.", typing.characters);
                    self.typing = None;
                }
            }
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        if let Some(frame) = console.frame() {
            let image = egui::ColorImage::from_rgba_premultiplied([frame.width, frame.height], &frame.pixels);
            if let Some(handle) = &mut self.texture {
                handle.set(image, TextureOptions::LINEAR)
            } else {
                self.texture = Some(ctx.load_texture("guest", image, TextureOptions::LINEAR));
            }
            self.frame = Some(frame);
        }
        if let Some(started) = self.stopping
            && started.elapsed() > Duration::from_secs(2)
        {
            let _ = self.session.force_stop();
        }
        if !self.exit_after_stop && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.visible = true;
            self.closing = true;
            self.confirm = None;
            self.release();
        }
        // If the bounded queue fills, retry releases before processing fresh input.
        if (!self.captured && (!self.pressed.is_empty() || self.pointer.2 != 0))
            || (self.captured
                && (self.status != "Running" || ctx.input(|i| !i.focused || i.modifiers.ctrl && i.modifiers.alt)))
        {
            self.release();
        }
    }

    pub fn finished(&mut self, ctx: &Context) {
        if self.exit_after_stop {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.fullscreen {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
    }
    /// A button change where the guest's pointer is.
    fn buttons(&self, buttons: u8) -> Control {
        if self.relative() {
            Control::Motion(0, 0, buttons)
        } else {
            Control::Pointer(self.pointer.0, self.pointer.1, buttons)
        }
    }
    /// The console holds the pointer and sends its movement, not its position.
    fn relative(&self) -> bool {
        self.hold || self.guest_relative == Some(true)
    }

    fn snapshot(&mut self, dir: PathBuf) {
        let Some(frame) = self.frame.as_ref() else { return };
        let result = (|| -> Result<PathBuf, Box<dyn std::error::Error>> {
            std::fs::create_dir_all(&dir)?;
            let dest = dir.join(format!("BoxCraft-{}.png", MachineId::new_v4()));
            let file = std::fs::File::create_new(&dest)?;
            craft_png::write_8bit(
                file,
                frame.width as u32,
                frame.height as u32,
                craft_png::Layout::Rgba,
                &frame.pixels,
            )?;
            Ok(dest)
        })();
        self.info = match result {
            Ok(path) => format!("Saved {}", path.display()),
            Err(e) => e.to_string(),
        };
    }
    /// What the console's commands and menus could do when it was last drawn.
    #[cfg(target_os = "macos")]
    pub fn options(&self) -> Options {
        self.options
    }
    /// Run this item of the console's menus at the next draw, as a click on it there would, if it is
    /// on then.
    #[cfg(target_os = "macos")]
    pub fn choose(&mut self, id: &str) {
        self.chosen = Some(id.to_owned());
    }
    /// Show a line under the display.
    pub fn note(&mut self, text: String) {
        self.info = text;
    }
    fn run_command(&mut self, cmd: Command, ctx: &Context, dir: PathBuf) {
        self.release();
        match cmd {
            Command::Manager => self.hide(ctx),
            Command::Capture => {
                self.captured = true;
                self.wait_for_ctrl_release = ctx.input(|i| i.modifiers.ctrl);
            }
            Command::Pause => self.send(if self.status == "Paused" { Control::Resume } else { Control::Pause }),
            Command::SecureAttention => self.send(Control::CtrlAltDel),
            Command::Screenshot => self.snapshot(dir),
            Command::FullScreen => self.toggle_fullscreen(ctx),
            Command::Monitor => self.show_monitor(usize::from(self.monitor == Some(0))),
            Command::Shutdown => {
                if self.dispatch(Control::Shutdown) {
                    self.info = "Shutdown requested. Guest support is required.".into();
                }
            }
            Command::Suspend => self.suspend_request = true,
            Command::Reset if self.rules.ask_before_reset => self.confirm = Some(Control::Reset),
            Command::Reset => self.send(Control::Reset),
            Command::PowerOff => self.power_off(),
        }
    }

    fn transfer_prompt(&mut self, ui: &mut Ui, library: &Path) {
        let Some((path, dest)) = &mut self.transfer else { return };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let needs = if cfg!(target_os = "windows") {
            "The guest must run Hyper-V's file copy daemon, and the file keeps its name."
        } else {
            "The guest must run qemu-guest-agent."
        };
        Text::new(format!("Send {name} to a new path in the guest. {needs}")).show(ui);
        let (mut send, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            TextField::new("Guest path", Bind::bound(dest)).placeholder("Guest path").show(ui);
            send = action(ui, "Send file", "check", Variant::PRIMARY);
            cancel = action(ui, "Cancel", "x_circle", Variant::SECONDARY);
        });
        if send
            && cfg!(target_os = "windows")
            && let Some((path, dest)) = self.transfer.take()
        {
            // Hyper-V copies through the console's own helper, which reports the outcome as a notice.
            let sent = self.session.console().map_or(Ok(()), |console| console.send_file(&path, &dest));
            self.info = sent.map_or_else(|e| e, |()| "Sending the file to the guest…".into());
        } else if send && let Some((path, dest)) = self.transfer.take() {
            let (sender, done) = mpsc::channel();
            let (library, id, ctx) = (library.to_owned(), self.id, ui.ctx().clone());
            std::thread::spawn(move || {
                let result = Manager::open(Some(library))
                    .map_err(|e| e.to_string())
                    .and_then(|manager| manager.send_file(id, &path, &dest));
                let _ = sender.send(result.map_or_else(|e| e, |bytes| format!("Sent {bytes} bytes to {dest}")));
                ctx.request_repaint();
            });
            self.sending = Some(done);
            self.info = "Sending the file to the guest…".into();
        } else if cancel {
            self.transfer = None;
        }
    }

    /// Confirm long or multi-line text, then show progress with a way to stop.
    fn typing_prompt(&mut self, ui: &mut Ui) {
        let Some(typing) = &mut self.typing else { return };
        let (mut start, mut stop) = (false, false);
        if typing.sent.is_some() {
            ui.horizontal(|ui| {
                Text::new(format!("Typing into the guest. {} key events left.", typing.keys.len())).show(ui);
                stop = action(ui, "Stop typing", "x_circle", Variant::SECONDARY);
            });
        } else {
            Text::new(format!(
                "Type {} characters on {} lines into the guest as key presses? Each line break presses Enter. The guest must use a US keyboard layout.",
                typing.characters, typing.lines
            ))
            .show(ui);
            ui.horizontal(|ui| {
                start = action(ui, "Type text", "keyboard", Variant::PRIMARY);
                stop = action(ui, "Cancel", "x_circle", Variant::SECONDARY);
            });
        }
        if start {
            typing.sent = Some(Instant::now());
        } else if stop {
            self.stop_typing();
        }
    }
    /// Drop the keys not yet sent. Shift may be down between two of them.
    fn stop_typing(&mut self) {
        if self.typing.take().is_some_and(|typing| typing.sent.is_some()) {
            self.send(Control::Key(SHIFT, false));
            self.info = "Typing stopped.".into();
        }
    }

    fn menu_choice(
        &mut self,
        choice: Choice,
        view: &mut View,
        command: &mut Option<Command>,
        library: &Path,
        ctx: &Context,
    ) {
        match choice {
            Choice::TypeText => match host_clipboard().read_text() {
                Ok(text) => match Typing::new(&text.unwrap_or_default()) {
                    Ok(typing) => self.typing = Some(typing),
                    Err(e) => self.info = e,
                },
                Err(e) => self.info = format!("Cannot read the host clipboard ({e})"),
            },
            Choice::Memory(percent) => {
                let (sender, done) = mpsc::channel();
                let (library, id, ctx) = (library.to_owned(), self.id, ctx.clone());
                std::thread::spawn(move || {
                    let result = Manager::open(Some(library)).map_err(|e| e.to_string()).and_then(|manager| {
                        let size = manager.get(id).map_err(|e| e.to_string())?.config.memory_mib;
                        // At most 16777216 MiB, so the product fits.
                        let target = (size * percent / 100).max(boxcraft_engine::balloon_floor_mib(size));
                        manager.set_memory(id, target).map(|actual| {
                            format!("Guest memory target {target} MiB. The guest holds {actual} MiB now and follows over the next seconds if it has the virtio balloon driver.")
                        })
                    });
                    let _ = sender.send(result.unwrap_or_else(|e| e));
                    ctx.request_repaint();
                });
                self.sending = Some(done);
            }
            Choice::Host(cmd) => *command = Some(cmd),
            Choice::Fit => view.set_size(false),
            Choice::Actual | Choice::Center => view.set_size(true),
            Choice::Follow => view.set_follow(),
            Choice::Monitor(head) => self.show_monitor(head),
            Choice::HoldPointer => {
                // Held buttons are let go the way they were pressed.
                self.release();
                self.hold = !self.hold;
            }
            Choice::Eject => self.send(Control::Eject),
            Choice::Floppy(change) => self.floppy_request = Some(change),
            Choice::Network(on) => self.send(Control::Link(on)),
            Choice::Traffic(start) => self.traffic.0 = Some(start),
            Choice::Keys(keys) if self.pressed.is_empty() => {
                for (sym, down) in viewer::sequence(keys) {
                    if !self.key(sym, down) {
                        self.release();
                        break;
                    }
                }
            }
            Choice::Keys(_) => {}
            Choice::Paste => {
                let Some(console) = self.session.console() else { return };
                self.info = match host_clipboard().read_text() {
                    Ok(text) => {
                        let text = text.unwrap_or_default();
                        match console.send_clipboard(text.clone()) {
                            Ok(count) => {
                                self.sync.offered(text);
                                format!(
                                    "Offered {count} characters to the guest clipboard. The guest receives them only while spice-vdagent runs."
                                )
                            }
                            Err(e) => e,
                        }
                    }
                    Err(e) => format!("Cannot read the host clipboard ({e})"),
                };
            }
            Choice::Copy => {
                let Some(text) = self.guest_text.clone() else { return };
                self.info = match host_clipboard().write_text(&text) {
                    Ok(_) => {
                        self.sync.wrote_to_host(text.clone());
                        format!("Copied {} characters from the guest to the host clipboard.", text.chars().count())
                    }
                    Err(e) => format!("Cannot write the host clipboard ({e})"),
                };
            }
        }
    }
    /// The helper's own reason when the session ended before it drew anything.
    pub fn start_error(&self) -> Option<&str> {
        (self.frame.is_none() && !self.info.is_empty()).then_some(&self.info)
    }
    pub fn show(&mut self, ui: &mut Ui, library: &Path, view: &mut View) {
        let dir = library.with_file_name("Screenshots");
        let paused = self.status == "Paused";
        let ready = self.status == "Running";
        let persistent = self.session.persistent();
        // Only a QEMU disk guest has the agent channel, and an installer has no agent to answer.
        if std::mem::take(&mut self.sync_time)
            && cfg!(all(target_os = "linux", target_arch = "x86_64"))
            && persistent
            && !self.session.installing()
            && self.sending.is_none()
        {
            let (sender, done) = mpsc::channel();
            let (library, id, ctx) = (library.to_owned(), self.id, ui.ctx().clone());
            std::thread::spawn(move || {
                let result =
                    Manager::open(Some(library)).map_err(|e| e.to_string()).and_then(|manager| manager.sync_time(id));
                let _ = sender.send(result.map_or_else(|e| e, |()| "Guest clock set from this computer.".into()));
                ctx.request_repaint();
            });
            self.sending = Some(done);
        }
        // QEMU disk guests have a guest agent channel, and Hyper-V disk guests a file copy service.
        let receives = if cfg!(target_os = "windows") {
            self.session.has_disk() && self.session.console().is_some()
        } else {
            cfg!(all(target_os = "linux", target_arch = "x86_64")) && persistent
        };
        if receives
            && ready
            && !self.session.installing()
            && self.confirm.is_none()
            && !self.closing
            && self.stopping.is_none()
            && self.sending.is_none()
            && let Some(file) = dropped(ui.ctx())
        {
            self.release();
            self.transfer = Some(file);
        }
        let disk = self.session.has_disk();
        let mode = if self.session.installing() {
            "Guided install"
        } else if disk {
            "Virtual disk"
        } else {
            "Live ISO"
        };
        let elapsed = self.started.elapsed().as_secs();
        let options = Options {
            active: ready,
            paused,
            captured: self.captured,
            frame: self.frame.is_some(),
            fullscreen: self.fullscreen,
            suspend: persistent && self.session.has_disk() && !self.session.installing(),
            blocked: self.confirm.is_some()
                || self.closing
                || self.stopping.is_some()
                || self.transfer.is_some()
                || self.typing.is_some(),
            optical: self.session.can_eject(),
            floppy: self.session.has_floppy(),
            network: self.session.has_network(),
            balloon: self.session.has_balloon() && self.sending.is_none(),
            // Only a QEMU disk guest with an adapter has traffic to record.
            traffic: (PERSISTENT_HOST && persistent && disk && self.session.has_network())
                .then_some(self.traffic.1.is_some()),
            paste: self.session.clipboard().to_guest,
            copy: self.session.clipboard().to_host,
            copied: self.guest_text.is_some(),
            // Keys reach any guest that reads its keyboard. Checked in real guests on Hyper-V only.
            hold_pointer: self.guest_relative.map(|guest| (self.relative(), !guest)),
            type_text: cfg!(target_os = "windows") && self.session.console().is_some() && !self.session.installing(),
            monitor: self.monitor,
        };
        #[cfg(target_os = "macos")]
        {
            self.options = options;
        }
        let mut block_input = self.menu_open;
        let mut command = None;
        if !self.menu_open {
            if options.blocked
                && (!craft_ui::runtime::keys::escape_places(ui.ctx()).is_empty()
                    || ui.input(|i| i.key_pressed(Key::Escape)))
            {
                self.confirm = None;
                self.closing = false;
                self.transfer = None;
                self.stop_typing();
                block_input = true;
            } else {
                command = commands::take_shortcut(ui.ctx(), options);
            }
        }
        // An item chosen in the system menu bar runs as the same item of the in-window menus.
        if let Some(id) = self.chosen.take()
            && let Some(choice) = view
                .entries(options)
                .into_iter()
                .flat_map(|(_, items)| items)
                .find(|item| item.id == id && item.enabled)
        {
            block_input = true;
            self.release();
            self.menu_choice(choice.choice, view, &mut command, library, ui.ctx());
        }
        Panel::top("session_header").resizable(false).show(ui, |ui| {
            egui::Frame::NONE.inner_margin(8).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let width = ui.available_width();
                    if Command::manager(ui, options) {
                        command = Some(Command::Manager);
                    }
                    Divider::vertical().show(ui);
                    if width > 510. {
                        if width >= 760. {
                            Icon::new(IconId::new("monitor").into()).show(ui);
                        }
                        // Reserve space for the status and menus before laying out long VM names.
                        let reserve =
                            if width >= 760. { 435. } else { 350. } + if self.traffic.1.is_some() { 210. } else { 0. };
                        ui.scope(|ui| {
                            ui.set_max_width((ui.available_width() - reserve).max(48.));
                            Text::new(self.name.clone()).role(TypeRole::Heading).elide(Elide::End).show(ui);
                        });
                    }
                    Badge::new(self.status).show(ui);
                    if let Some(capture) = &self.traffic.1 {
                        Badge::new(format!("Capturing traffic · {}", activity::bytes(capture.bytes))).show(ui);
                    }
                    if width >= 760. {
                        caption(ui, &format!("{:02}:{:02}:{:02}", elapsed / 3600, (elapsed / 60) % 60, elapsed % 60));
                    }
                    Divider::vertical().show(ui);
                    let (open, choice) = view.menus(ui, options);
                    self.menu_open = open && choice.is_none();
                    block_input |= open || choice.is_some();
                    if block_input {
                        self.release();
                    }
                    if let Some(choice) = choice {
                        self.menu_choice(choice, view, &mut command, library, ui.ctx());
                    }
                });
                ui.add_space(5.);
                if self.closing || self.confirm.is_some() {
                    let reset = self.confirm == Some(Control::Reset);
                    let label = if self.closing && disk {
                        "Close BoxCraft? Cutting power can damage the guest disk."
                    } else if self.closing {
                        "Close BoxCraft and power off this guest? All live changes will be lost."
                    } else if reset {
                        "Reset the guest now? Unsaved work will be lost."
                    } else if disk {
                        "Cut power? Unsaved work will be lost and the guest disk may be damaged."
                    } else {
                        "Cut power to this guest? All live changes will be lost."
                    };
                    let compact = ui.available_width() < 880.;
                    let warning = |ui: &mut Ui| {
                        Icon::new(IconId::new("warning").into()).show(ui);
                        Text::new(label).show(ui);
                    };
                    let mut buttons = |ui: &mut Ui| {
                        if self.closing && persistent && action(ui, "Keep running", "play", Variant::PRIMARY) {
                            self.closing = false;
                            self.exit_after_stop = true;
                            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                        }
                        if action(ui, "Cancel", "x_circle", Variant::SECONDARY) {
                            self.closing = false;
                            self.confirm = None;
                        }
                        if action(ui, if reset { "Reset now" } else { "Power off now" }, "square", Variant::DANGER) {
                            if reset {
                                self.send(Control::Reset)
                            } else {
                                self.exit_after_stop = self.closing;
                                self.stopping = Some(Instant::now());
                                self.status = "Powering off";
                                self.send(Control::PowerOff);
                            }
                            self.closing = false;
                            self.confirm = None;
                        }
                    };
                    if compact {
                        ui.horizontal(warning);
                        ui.horizontal_wrapped(buttons);
                    } else {
                        // One row as tall as its buttons, so the question sits on their centre line, with
                        // room between the question and Cancel.
                        let mut cancel =
                            Button::new("Cancel").icon(IconId::new("x_circle")).variant(Variant::SECONDARY);
                        let height = cancel.measure_in(ui, craft_behavior::Proposal::Ideal).y;
                        let row = egui::vec2(ui.available_width(), height);
                        ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            warning(ui);
                            ui.add_space(12.);
                            buttons(ui);
                        });
                    }
                } else if self.transfer.is_some() {
                    self.transfer_prompt(ui, library);
                } else if self.typing.is_some() {
                    self.typing_prompt(ui);
                } else {
                    if let Some(cmd) = commands::toolbar(ui, options) {
                        command = Some(cmd);
                    }
                }
            });
        });
        if let Some(cmd) = command {
            self.run_command(cmd, ui.ctx(), dir);
            block_input = true;
        }
        Panel::bottom("capture").resizable(false).show(ui, |ui| {
            egui::Frame::NONE.inner_margin(8).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let width = ui.available_width();
                    if let Some(address) = &self.exposed {
                        Icon::new(IconId::new("warning").into()).show(ui);
                        Text::new(format!("Remote display on {address}")).show(ui);
                        Divider::vertical().show(ui);
                    }
                    Icon::new(IconId::new("keyboard").into()).show(ui);
                    let hint = if self.confirm.is_some() || self.closing || self.transfer.is_some() || self.typing.is_some() {
                        "Esc to cancel"
                    } else if paused {
                        "Paused  ·  Ctrl+P to resume"
                    } else if self.captured && self.relative() {
                        "Guest has input and the pointer  ·  Ctrl+Alt to release"
                    } else if self.captured {
                        "Guest has input  ·  Ctrl+Alt to release"
                    } else if !self.rules.click_captures {
                        "Ctrl+G to send input"
                    } else if view.actual() {
                        "Click to enter   ·   Middle-drag to pan"
                    } else {
                        "Click or Ctrl+G to send input"
                    };
                    Text::new(commands::host_keys(hint)).show(ui);
                    if let Some(frame) = self.frame.as_ref() {
                        Divider::vertical().show(ui);
                        let scale = if view.actual() {
                            "Actual size"
                        } else if view.follow() {
                            "Resize guest"
                        } else {
                            "Fit"
                        };
                        let engine = if self.session.emulated() {
                            "Software emulation (slow)"
                        } else if self.session.hypervisor_qemu()
                            || (cfg!(target_os = "macos") && self.session.persistent())
                        {
                            // A QEMU disk guest on a Mac, started here or reopened from the background.
                            "QEMU, Apple hypervisor"
                        } else if cfg!(target_os = "windows") {
                            "Hyper-V"
                        } else if cfg!(target_os = "macos") {
                            "Apple Virtualization"
                        } else {
                            "KVM"
                        };
                        let network = match (self.session.online(), self.session.notice()) {
                            (false, _) => "Offline",
                            (true, Some(_)) => "NAT without DNS",
                            (true, None) => "NAT",
                        };
                        let keys = if self.captured {
                            "US keyboard"
                        } else if self.fullscreen {
                            "F10 menus   ·   F11 window"
                        } else {
                            "F10 menus   ·   F11 full screen"
                        };
                        let shown = self.monitor.map_or(String::new(), |head| format!("Monitor {}   ·   ", head + 1));
                        let description = if width >= 865. {
                            format!(
                                "{shown}{} × {}    ·    {scale}    ·    {engine}    ·    {mode}    ·    {network}    ·    {keys}",
                                frame.width, frame.height
                            )
                        } else if width >= 660. {
                            format!("{shown}{} × {}   ·   {scale}   ·   {network}   ·   {keys}", frame.width, frame.height)
                        } else {
                            keys.to_string()
                        };
                        Text::new(description).shade(Shade::Muted).elide(Elide::End).show(ui);
                    }
                });
                // What just happened or went wrong, in the normal text colour: it is the answer to a command.
                if !self.info.is_empty() {
                    Text::new(self.info.clone()).elide(Elide::End).show(ui);
                } else if let Some(notice) = self.session.notice() {
                    Text::new(notice).elide(Elide::End).show(ui);
                }
            });
        });
        // design: allow[raw-colour](the guest's screen: black around its picture in every theme, as a monitor is)
        let screen = egui::Frame::NONE.fill(Color32::BLACK);
        egui::CentralPanel::default().frame(screen).show(ui, |ui| {
            let Some(texture) = &self.texture else {
                // craft-ui's `Text` lays out from the left inside a justified layout, so centre it as the machine page's preview does.
                let height = ui.available_height();
                ui.vertical_centered(|ui| {
                    ui.add_space(height * 0.5);
                    Text::new("Connecting to the display…").show(ui);
                });
                return;
            };
            let area = ui.available_rect_before_wrap();
            if !area.is_positive() {
                self.release();
                return;
            }
            let (texture, size) = (texture.id(), texture.size_vec2());
            if view.follow() && ready {
                self.follow(ui.ctx(), area.size() * ui.ctx().pixels_per_point(), size);
            } else {
                self.resize = None;
            }
            let available = !block_input
                && self.confirm.is_none()
                && !self.closing
                && self.transfer.is_none()
                && self.typing.is_none();
            let pan = view.pan_delta(ui, !self.captured && available && ui.rect_contains_pointer(area));
            let rect = view.rect(area, size, ui.ctx().pixels_per_point(), pan.unwrap_or_default());
            ui.painter().with_clip_rect(area).image(
                texture,
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                Color32::WHITE, // design: allow(no tint: the guest's pixels are painted as they are)
            );
            if paused {
                // The theme's scrim, the cover it puts behind a modal surface: the guest waits behind Resume.
                let scrim = craft_ui::runtime::env::Env::of(ui).tokens.color.surface.scrim;
                ui.painter().rect_filled(rect.intersect(area), 0., craft_ui::style::rgba_color(scrim));
                ui.add_space((area.height() * 0.5 - 17.).max(0.));
                if self.confirm.is_none() && !self.closing {
                    ui.vertical_centered(|ui| {
                        if action(ui, "Resume guest", "play", Variant::PRIMARY) {
                            self.send(Control::Resume);
                        }
                    });
                }
            } else if ready && available && pan.is_none() {
                self.input(ui, area, rect, size);
            }
            // The framebuffer owns keyboard navigation while captured. Without this focus lock
            // Tab can arm a host toolbar button and the guest's next Enter activates it.
            let target = egui::Id::unique(("guest keyboard", self.id));
            if self.captured {
                if self.relative() {
                    // Hidden and endless, as a PS/2 mouse needs: the guest draws the only pointer.
                    craft_ui::runtime::pointer_hold::hold_pointer(ui.ctx());
                }
                let display = ui.interact(rect.intersect(area), target, egui::Sense::focusable_noninteractive());
                if !display.has_focus() {
                    display.request_focus();
                }
                ui.memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        target,
                        egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                    )
                });
            } else {
                ui.memory_mut(|memory| memory.surrender_focus(target));
            }
        });
    }
    /// Ask once the console area has held still, then say so once if the guest chose another size.
    fn follow(&mut self, ctx: &Context, area: egui::Vec2, shown: egui::Vec2) {
        let want = (area.x.round().clamp(320., 8192.) as u16, area.y.round().clamp(200., 8192.) as u16);
        let matched = (shown.x as u16, shown.y as u16) == want;
        // A guest whose display driver loads after the request follows late. Drop the stale note.
        if matched && self.info.starts_with("The guest is using") {
            self.info.clear();
        }
        match self.resize {
            Some((size, at, sent)) if size == want => {
                let waited = at.elapsed();
                if sent.is_none() && waited >= Duration::from_millis(400) {
                    if !matched {
                        self.send(Control::Resize(want.0, want.1));
                    }
                    self.resize = Some((size, at, Some(false)));
                } else if sent == Some(false) && !matched && waited >= Duration::from_secs(4) {
                    // Keep a refusal from the display adapter, which says more than this does.
                    if self.info.is_empty() {
                        self.info = format!(
                            "The guest is using {} × {}. Its display driver may not follow the console size.",
                            shown.x, shown.y
                        );
                    }
                    self.resize = Some((size, at, Some(true)));
                }
                if matched || sent == Some(true) {
                    return;
                }
            }
            _ => self.resize = Some((want, Instant::now(), None)),
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    fn input(&mut self, ui: &mut Ui, area: egui::Rect, rect: egui::Rect, size: egui::Vec2) {
        let visible = rect.intersect(area);
        let mods = ui.input(|i| i.modifiers);
        // Craft's keyboard router owns Tab, Escape and menu keys. Its pass record preserves
        // their original order alongside pointer presses, even after host widgets have read them.
        let events = craft_ui::runtime::keys::pass_events(ui.ctx());
        if self.wait_for_ctrl_release {
            self.wait_for_ctrl_release = mods.ctrl;
            if self.wait_for_ctrl_release {
                return;
            }
        }
        for (_, event) in events {
            if let Input::PointerButton { pos, pressed: true, .. } = event {
                // A held pointer has no place on the host: only a free one can click outside the display.
                if !visible.contains(pos) && self.moved_from.is_none() {
                    self.release();
                    return;
                }
                // With click capture off in the preferences, only the capture key hands over input.
                self.captured |= self.rules.click_captures;
            }
            if !self.captured {
                continue;
            }
            if let Input::Key { modifiers, .. } | Input::PointerButton { modifiers, .. } = event
                && !self.modifiers(modifiers)
            {
                return;
            }
            match event {
                Input::Key { key, physical_key, pressed, repeat: false, .. } => {
                    if let Some(sym) = keysym(physical_key.unwrap_or(key))
                        && !self.key(sym, pressed)
                    {
                        self.release();
                        return;
                    }
                }
                Input::PointerMoved(p) if self.relative() => self.motion(p, size / rect.size()),
                // The click that takes the pointer is not for the guest, whose own pointer is somewhere else.
                Input::PointerButton { pos, .. } if self.relative() && self.moved_from.is_none() => {
                    self.moved_from = Some(pos)
                }
                Input::PointerMoved(p) => self.point(visible.clamp(p), rect, size, self.pointer.2),
                Input::PointerButton { pos, button, pressed, .. } => {
                    let mask = match button {
                        egui::PointerButton::Primary => 1,
                        egui::PointerButton::Middle => 2,
                        egui::PointerButton::Secondary => 4,
                        _ => 0,
                    };
                    let buttons = if pressed { self.pointer.2 | mask } else { self.pointer.2 & !mask };
                    if !self.relative() {
                        self.point(visible.clamp(pos), rect, size, buttons);
                    } else if self.dispatch(Control::Motion(0, 0, buttons)) {
                        self.pointer.2 = buttons;
                    }
                }
                _ => {}
            }
        }
        if !self.captured || !self.modifiers(mods) {
            return;
        }
        for event in ui.input(|i| i.events.clone()) {
            if let Input::MouseWheel { delta, .. } = event
                && delta.y != 0.
            {
                let b = self.pointer.2;
                self.send(self.buttons(b | if delta.y > 0. { 8 } else { 16 }));
                self.send(self.buttons(b));
            }
        }
    }
    fn modifiers(&mut self, mods: egui::Modifiers) -> bool {
        if mods.ctrl && mods.alt {
            self.release();
            return false;
        }
        for (sym, on) in [(0xffe1, mods.shift), (0xffe3, mods.ctrl), (0xffe9, mods.alt), (0xffeb, mods.mac_cmd)] {
            if !self.key(sym, on) {
                self.release();
                return false;
            }
        }
        true
    }
    fn key(&mut self, sym: u32, down: bool) -> bool {
        if self.pressed.contains(&sym) == down {
            return true;
        }
        if !self.dispatch(Control::Key(sym, down)) {
            return false;
        }
        if down {
            self.pressed.insert(sym);
        } else {
            self.pressed.remove(&sym);
        }
        true
    }
    /// Send the host pointer's movement since the last call, in guest pixels. A part of a pixel waits for the next move.
    fn motion(&mut self, to: egui::Pos2, scale: egui::Vec2) {
        let from = *self.moved_from.get_or_insert(to);
        let (delta, rest) = guest_motion(to - from, scale);
        if delta != (0, 0) && self.dispatch(Control::Motion(delta.0, delta.1, self.pointer.2)) {
            self.moved_from = Some(to - rest);
        }
    }
    fn point(&mut self, p: egui::Pos2, rect: egui::Rect, size: egui::Vec2, buttons: u8) {
        let (x, y) = guest_position(p, rect, size);
        if self.dispatch(Control::Pointer(x, y, buttons)) {
            self.pointer = (x, y, buttons);
        }
    }
}
// The OS clipboard, opened for automatic sync and the explicit Devices commands. The framework's own clipboard cannot read.
fn host_clipboard() -> craft_platform::clipboard::Clipboard {
    craft_platform::clipboard::Clipboard::new(craft_platform::clipboard::SystemClipboard::new())
}

/// One host clipboard read, done on a worker. `text` is None when the read failed,
/// and empty when the clipboard holds no text. `returned` says focus had come back
/// to the console when the read was asked for, so the current text is re-offered.
struct ClipboardRead {
    returned: bool,
    /// The sync generation when the read was asked for. A transfer since then
    /// makes the result stale.
    generation: u64,
    text: Option<String>,
}

/// One host clipboard check for a guest notice that may be an echo, done on a
/// worker. `host` is None when the read failed, and empty when the clipboard
/// holds no text.
struct ClipboardCheck {
    text: String,
    generation: u64,
    host: Option<String>,
}

/// What a guest copy notice is, as far as the notice alone can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestNotice {
    /// A copy to act on.
    Fresh,
    /// Text just offered to the guest, reported back once. The echo and a
    /// fresh guest copy of the same text look alike here; the host clipboard
    /// tells them apart.
    Echo,
}

/// What automatic clipboard sync remembers between transfers. The last shared text
/// alone cannot say what the host clipboard holds now, so it never suppresses a
/// guest copy: only the echo of text just offered to the guest is suppressed, and
/// only while that echo is still expected.
#[derive(Default)]
struct ClipboardSync {
    /// The last text the queue accepted for the guest, or the host clipboard was
    /// written with, so a poll does not offer it again until focus returns.
    seen: Option<String>,
    /// Text offered to the guest whose report back is still expected, and when.
    echo: Option<(String, Instant)>,
    /// Text refused as too large, not offered again until the clipboard changes.
    refused: Option<String>,
    /// Text the queue could not take and already reported, retried without
    /// reporting it again on every poll.
    failed: Option<String>,
    /// Counted up on every transfer, so a host read that started before one is
    /// known stale when it finishes.
    generation: u64,
}

impl ClipboardSync {
    /// Whether a guest copy notice is fresh, or may be the echo of text just
    /// offered to the guest. The echo is expected once. The same text copied
    /// later, or after the echo was expected and never came, is fresh: the
    /// host clipboard may hold something else by then.
    fn guest_notice(&mut self, text: &str) -> GuestNotice {
        self.guest_notice_at(text, Instant::now())
    }

    fn guest_notice_at(&mut self, text: &str, now: Instant) -> GuestNotice {
        let echo = self
            .echo
            .as_ref()
            .is_some_and(|(offered, at)| offered == text && now.duration_since(*at) <= Duration::from_secs(5));
        if echo {
            self.echo = None;
            GuestNotice::Echo
        } else {
            GuestNotice::Fresh
        }
    }

    /// Hiding or reopening the console cancels clipboard work from before the
    /// change. Moving the generation makes a read or check still running stale
    /// when it finishes, so it is dropped instead of applied after.
    fn cancel_pending(&mut self) {
        self.generation += 1;
    }

    /// The host text to offer the guest: new text, or the current text again when
    /// focus returns to the console. Empty text never clears the guest, and refused
    /// text is not offered again, focus return or not, until the clipboard changes.
    fn host_offer(&mut self, text: &str, returned: bool) -> Option<String> {
        if self.refused.as_deref() != Some(text) {
            self.refused = None;
        }
        if self.failed.as_deref() != Some(text) {
            self.failed = None;
        }
        if text.is_empty() {
            // The host holds no text now, so the same text copied again is
            // new. The guest clipboard keeps its text either way.
            self.seen = None;
            return None;
        }
        // A failed offer stays eligible on the next poll, including a focus
        // re-offer of text already seen, whose return the failed read already
        // consumed. Refused text stays excluded until the clipboard changes.
        (self.refused.is_none()
            && (returned || self.seen.as_deref() != Some(text) || self.failed.as_deref() == Some(text)))
        .then(|| text.to_owned())
    }

    /// The queue took the text for the guest. Its report back is the echo to expect.
    fn offered(&mut self, text: String) {
        self.generation += 1;
        self.seen = Some(text.clone());
        self.echo = Some((text, Instant::now()));
        self.failed = None;
    }

    /// The text was refused before the queue, as too large.
    fn offer_refused(&mut self, text: String) {
        self.refused = Some(text);
    }

    /// The queue could not take the text. True when this failure is the first for
    /// the text and is worth reporting; the text stays unseen, so the next poll
    /// offers it again.
    fn offer_failed(&mut self, text: String) -> bool {
        let first = self.failed.as_deref() != Some(&text);
        self.failed = Some(text);
        first
    }

    /// The host clipboard now holds the guest's text. No echo is expected: the
    /// guest already has it. The write is an intervening host change, so an
    /// earlier refusal or failure for different text no longer suppresses it:
    /// copying that text again is a new offer, refused or reported afresh.
    fn wrote_to_host(&mut self, text: String) {
        self.generation += 1;
        if self.refused.as_deref() != Some(&text) {
            self.refused = None;
        }
        if self.failed.as_deref() != Some(&text) {
            self.failed = None;
        }
        self.seen = Some(text);
        self.echo = None;
    }
}

#[test]
fn automatic_clipboard_sync_does_not_echo_or_suppress_a_fresh_copy() {
    let mut sync = ClipboardSync::default();
    // Host text is offered once, again when focus returns, and never while empty.
    assert_eq!(sync.host_offer("hello", false).as_deref(), Some("hello"));
    sync.offered("hello".into());
    assert_eq!(sync.host_offer("hello", false), None);
    assert_eq!(sync.host_offer("hello", true).as_deref(), Some("hello"));
    assert_eq!(sync.host_offer("", true), None);
    // Clearing the host clipboard forgets the seen text, so copying the same
    // text again offers it as new without waiting for a focus return.
    assert_eq!(sync.host_offer("hello", false).as_deref(), Some("hello"));
    sync.offered("hello".into());
    // The guest reporting the offered text back may be the echo, once, and the
    // host check decides. Copying the same text again is a fresh copy.
    assert_eq!(sync.guest_notice("hello"), GuestNotice::Echo);
    assert_eq!(sync.guest_notice("hello"), GuestNotice::Fresh);
    // A guest copy written to the host does not suppress the same text copied
    // again later, whatever the host clipboard held meanwhile.
    sync.wrote_to_host("copied".into());
    assert_eq!(sync.guest_notice("other"), GuestNotice::Fresh);
    assert_eq!(sync.guest_notice("copied"), GuestNotice::Fresh);
    // Every transfer moves the generation, so a host read from before it is stale.
    let generation = sync.generation;
    sync.wrote_to_host("newer".into());
    assert!(sync.generation > generation);
    // An echo that never came stops being expected.
    sync.offered("stale".into());
    let later = Instant::now() + Duration::from_secs(6);
    assert_eq!(sync.guest_notice_at("stale", later), GuestNotice::Fresh);
    // Hiding or reopening cancels work from before: the generation moves, so
    // a read or check started earlier is stale when it finishes.
    let generation = sync.generation;
    sync.cancel_pending();
    assert!(sync.generation > generation);
}

#[test]
fn a_refused_or_failed_offer_is_retried_only_as_it_should_be() {
    let mut sync = ClipboardSync::default();
    // Oversized text is refused once and not re-offered on a focus return, until
    // the clipboard changes; then the same text is refused again, with its message.
    assert_eq!(sync.host_offer("huge", false).as_deref(), Some("huge"));
    sync.offer_refused("huge".into());
    assert_eq!(sync.host_offer("huge", false), None);
    assert_eq!(sync.host_offer("huge", true), None);
    assert_eq!(sync.host_offer("small", false).as_deref(), Some("small"));
    sync.offered("small".into());
    assert_eq!(sync.host_offer("huge", true).as_deref(), Some("huge"));
    // A queue that could not take the text leaves it unseen, so the next poll
    // offers it again, and the failure is reported once for that text.
    assert_eq!(sync.host_offer("queued", false).as_deref(), Some("queued"));
    assert!(sync.offer_failed("queued".into()));
    assert_eq!(sync.host_offer("queued", false).as_deref(), Some("queued"));
    assert!(!sync.offer_failed("queued".into()));
    sync.offered("queued".into());
    assert_eq!(sync.host_offer("queued", false), None);
    assert_eq!(sync.host_offer("queued", true).as_deref(), Some("queued"));
    // A focus re-offer the queue rejects stays eligible on the next poll,
    // even though the read already consumed the focus return.
    assert!(sync.offer_failed("queued".into()));
    assert_eq!(sync.host_offer("queued", false).as_deref(), Some("queued"));
    sync.offered("queued".into());
    // A guest copy written to the host in between ends a refusal: the refused
    // text copied again is offered, and refused again with its message.
    assert_eq!(sync.host_offer("huge", false).as_deref(), Some("huge"));
    sync.offer_refused("huge".into());
    assert_eq!(sync.host_offer("huge", true), None);
    sync.wrote_to_host("small".into());
    assert_eq!(sync.host_offer("huge", false).as_deref(), Some("huge"));
}

// Use the image rectangle, excluding letterboxing. Clamp drags that end outside the guest.
fn guest_position(p: egui::Pos2, rect: egui::Rect, size: egui::Vec2) -> (u16, u16) {
    let relative = (p - rect.min) / rect.size() * size;
    (relative.x.clamp(0., size.x - 1.) as u16, relative.y.clamp(0., size.y - 1.) as u16)
}

// Whole guest pixels for a host movement in points, and the host movement left over.
fn guest_motion(moved: egui::Vec2, scale: egui::Vec2) -> ((i16, i16), egui::Vec2) {
    let pixels = (moved * scale).clamp(egui::Vec2::splat(-8192.), egui::Vec2::splat(8192.));
    let whole = egui::vec2(pixels.x.trunc(), pixels.y.trunc());
    ((whole.x as i16, whole.y as i16), (pixels - whole) / scale)
}

#[test]
fn movement_for_a_ps2_guest_is_scaled_to_guest_pixels_and_keeps_the_remainder() {
    // A 1280 × 800 guest drawn 640 points wide: one point is two guest pixels.
    let scale = egui::vec2(2., 2.);
    assert_eq!(guest_motion(egui::vec2(10., -4.), scale), ((20, -8), egui::Vec2::ZERO));
    let (sent, rest) = guest_motion(egui::vec2(0.75, -0.25), scale);
    assert_eq!((sent, rest), ((1, 0), egui::vec2(0.25, -0.25)));
    // What was held back is sent with the next move.
    assert_eq!(guest_motion(rest + egui::vec2(0.25, -0.25), scale).0, (1, -1));
}

#[test]
fn scaled_pointer_matches_visible_guest() {
    let rect = egui::Rect::from_min_size(egui::pos2(44., 89.), egui::vec2(912., 570.));
    let size = egui::vec2(1280., 800.);
    assert_eq!(guest_position(rect.min, rect, size), (0, 0));
    assert_eq!(guest_position(rect.center(), rect, size), (640, 400));
    assert_eq!(guest_position(rect.max, rect, size), (1279, 799));
    assert_eq!(guest_position(egui::pos2(13., 690.), rect, size), (0, 799));
}

#[test]
fn actual_pixels_translate_from_the_panned_viewport() {
    let area = egui::Rect::from_min_size(egui::pos2(0., 80.), egui::vec2(640., 320.));
    let size = egui::vec2(1920., 1080.);
    let mut view = View::default();
    view.set_size(true);
    let rect = view.rect(area, size, 2., egui::vec2(-40., 20.));
    assert_eq!(guest_position(area.center(), rect, size), (1040, 500));
    assert_eq!(guest_position(area.min, rect, size), (400, 180));
}

fn keysym(key: Key) -> Option<u32> {
    use Key::*;
    Some(match key {
        Escape => 0xff1b,
        Backspace => 0xff08,
        Tab => 0xff09,
        Enter | NumpadEnter => 0xff0d,
        Space => 32,
        Home => 0xff50,
        ArrowLeft => 0xff51,
        ArrowUp => 0xff52,
        ArrowRight => 0xff53,
        ArrowDown => 0xff54,
        PageUp => 0xff55,
        PageDown => 0xff56,
        End => 0xff57,
        Insert => 0xff63,
        Delete => 0xffff,
        Minus => 45,
        Equals => 61,
        OpenBracket => 91,
        CloseBracket => 93,
        Backslash => 92,
        Semicolon => 59,
        Quote => 39,
        Backtick => 96,
        Comma => 44,
        Period => 46,
        Slash => 47,
        _ => {
            let name = key.name();
            if let Some(n) = name.strip_prefix('F').and_then(|s| s.parse::<u32>().ok()) {
                return Some(0xffbd + n);
            }
            if name.len() != 1 {
                return None;
            }
            name.as_bytes()[0].to_ascii_lowercase() as u32
        }
    })
}

#[test]
fn boot_keys() {
    assert_eq!(keysym(Key::F12), Some(0xffc9));
    assert_eq!(keysym(Key::A), Some(97));
    assert_eq!(keysym(Key::Enter), Some(0xff0d));
}
