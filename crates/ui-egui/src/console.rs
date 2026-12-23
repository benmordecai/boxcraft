use super::*;
use crate::commands::{self, Command, Options};
use crate::viewer::{self, Choice, View};
use boxcraft_engine::{Control, Frame, LiveSession, Notice};
use craft_ui::display::Elide;
use egui::{Color32, Event as Input, Key, TextureHandle, TextureOptions, ViewportCommand};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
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
    /// The one worker every host clipboard read and write runs on,
    /// automatic and manual alike, in the order they were asked for,
    /// so none of them stalls a frame and a later copy cannot be
    /// overwritten by an earlier one finishing after it. Created on
    /// first use.
    clipboard_worker: Option<ClipboardWorker>,
    /// The gate automatic clipboard work is checked against: an epoch
    /// counted up whenever work from before must not apply (the console
    /// hidden, parked or reopened, the guest paused or reset, or a
    /// manual Devices transfer), and what the host clipboard was last
    /// seen to hold, so a guest copy queued before a newer host copy
    /// does not replace it. Worker jobs carry the epoch they were asked
    /// in and are dropped, by the worker before it writes and by the
    /// console when a result lands, once the epoch has moved. The gate
    /// is held only to compare and count, never across a clipboard
    /// read or write, so cancelling never waits on the native
    /// clipboard: a write the worker has already claimed may still
    /// land, and no write is claimed after a cancellation returns.
    clipboard_gate: Arc<ClipboardGate>,
    /// The same, for automatic sends already queued for the guest: a newer
    /// offer, a guest copy written to the host, hiding the console or a
    /// manual transfer moves it, and the runner drops a queued automatic
    /// send from an earlier epoch instead of delivering superseded text.
    paste_epoch: Arc<AtomicU64>,
    /// A host clipboard read is with the worker, and whether focus returned
    /// while it ran, so the next read re-offers the current text.
    clipboard_read_pending: bool,
    clipboard_returned: bool,
    /// The host clipboard has been read once for a baseline since this
    /// console was created, for a machine that syncs to the host alone.
    clipboard_observe_asked: bool,
    /// Whether the console was shown at the last update, and since when a
    /// guest copy may cross automatically: notices the runner received
    /// before the console was shown, before it was running, or before
    /// focus last returned stay for the Devices command.
    clipboard_shown: bool,
    clipboard_automatic_since: Instant,
    /// A host read failure and an oversized host clipboard have each been
    /// reported for the current streak, so neither repeats every poll.
    clipboard_read_failed: bool,
    clipboard_too_large: bool,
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
    /// The machine's serial port is a socket this host gives a QEMU disk guest. The desktop reads it once.
    pub serial_socket: Option<bool>,
    /// The serial terminal, and whether it shows instead of the display.
    serial: crate::terminal::SerialView,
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
            clipboard_worker: None,
            clipboard_gate: Arc::new(ClipboardGate::new()),
            paste_epoch: Arc::new(AtomicU64::new(0)),
            clipboard_read_pending: false,
            clipboard_returned: false,
            clipboard_observe_asked: false,
            clipboard_shown: visible,
            clipboard_automatic_since: Instant::now(),
            clipboard_read_failed: false,
            clipboard_too_large: false,
            clipboard_poll: None,
            was_focused: false,
            sync_time: false,
            monitor: None,
            #[cfg(target_os = "macos")]
            options: Options::default(),
            chosen: None,
            serial_socket: None,
            serial: Default::default(),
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
        self.clipboard_shown = false;
        self.serial.close();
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
        // Let go of the serial socket while the console is away, so another program can have it.
        self.serial.close();
        if self.fullscreen {
            self.toggle_fullscreen(ctx);
        }
        self.cancel_clipboard_work();
        self.clipboard_shown = false;
        self.visible = false;
    }
    /// Drop automatic clipboard work in flight, so none of it applies
    /// after the console is shown again, after the guest pauses or
    /// resets, or after a manual transfer: moving both epochs makes
    /// worker jobs and queued automatic sends from before stale
    /// wherever they are still waiting. This never waits on the native
    /// clipboard. A guest copy whose automatic crossing is cancelled
    /// here stays for the Devices command, and its prompt is shown
    /// again through the pause, reset, hide and resume that cancelled
    /// it, until the copy crosses or a newer guest copy replaces it.
    /// A manual Devices copy already with the worker is the user's own
    /// command and is not cancelled: it lands when the worker reaches
    /// it, after any automatic write that had already started, so the
    /// manual copy is the final write of the two.
    fn cancel_clipboard_work(&mut self) {
        self.clipboard_gate.advance();
        self.paste_epoch.fetch_add(1, Ordering::SeqCst);
        self.sync.cancel_pending();
        self.clipboard_read_pending = false;
        self.clipboard_returned = false;
        self.show_clipboard_fallback();
    }
    /// Show the Devices prompt for a guest copy still waiting to cross
    /// by hand, when there is one. True when the prompt is what the
    /// console now says, so a transition that would clear or replace
    /// the line keeps the prompt instead.
    fn show_clipboard_fallback(&mut self) -> bool {
        match self.sync.fallback_prompt() {
            Some(prompt) => {
                self.info = prompt;
                true
            }
            None => false,
        }
    }
    /// Read the host clipboard once, on the worker, to know what it
    /// holds before a guest copy is judged against it. The poll that
    /// offers host text to the guest already reads it a few times a
    /// second; a machine that syncs only to the host has no poll, so
    /// showing the console, focus returning and the guest running or
    /// resetting each ask for one read. The text is compared locally
    /// and never sent to the guest: the direction the machine chose
    /// still gates what crosses.
    fn observe_host_clipboard(&mut self, ctx: &Context) {
        let clipboard = self.session.clipboard();
        if self.visible && clipboard.syncs_to_host() && !clipboard.syncs_to_guest() {
            let epoch = self.clipboard_gate.epoch();
            let _ = self.clipboard_job(ctx, ClipboardJob::Observe { epoch });
        }
    }
    /// Ask the clipboard worker for one job, starting it on first use. The
    /// queue is bounded: a guest copying in a loop, or a clipboard owner
    /// that does not answer, cannot pile jobs up without limit. A worker
    /// that died is replaced once; the jobs it held are lost, and dropping
    /// its results keeps any it might still send from applying.
    fn clipboard_job(&mut self, ctx: &Context, job: ClipboardJob) -> bool {
        for _ in 0..2 {
            if self.clipboard_worker.is_none() {
                let (jobs, asked) = mpsc::sync_channel::<ClipboardJob>(16);
                let (done, results) = mpsc::channel::<ClipboardResult>();
                let gate = Arc::clone(&self.clipboard_gate);
                let wake = ctx.clone();
                std::thread::spawn(move || {
                    let clipboard = std::cell::RefCell::new(host_clipboard_limited());
                    clipboard_worker_loop(
                        asked,
                        &done,
                        &gate,
                        &|| wake.request_repaint(),
                        &mut || match clipboard.borrow_mut().read_text() {
                            Ok(text) => Ok(text),
                            Err(craft_platform::clipboard::ClipboardError::TooLarge { .. }) => {
                                Err(ReadFailure::TooLarge)
                            }
                            Err(e) => Err(ReadFailure::Failed(e.to_string())),
                        },
                        &mut |text| clipboard.borrow_mut().write_text(text).map(|_| ()).map_err(|e| e.to_string()),
                    );
                });
                self.clipboard_worker = Some(ClipboardWorker { jobs, results });
            }
            let worker = self.clipboard_worker.as_ref().expect("just started");
            match worker.jobs.try_send(job.clone()) {
                Ok(()) => return true,
                // Full is not dead: the worker is behind, and replacing it
                // would run two workers and break their order.
                Err(mpsc::TrySendError::Full(_)) => return false,
                Err(mpsc::TrySendError::Disconnected(_)) => {}
            }
            self.clipboard_worker = None;
            self.clipboard_read_pending = false;
        }
        false
    }
    pub fn update(&mut self, ctx: &Context) {
        if self.session.console().is_none() {
            return;
        }
        // Hiding or reopening the console cancels automatic clipboard work
        // from before the change, and reopening re-offers the host text:
        // the guest clipboard may have moved on while it was hidden. The
        // cutoff only ever moves forward: a transition the runner
        // received earlier, processed in a later batch, does not reopen
        // automatic crossing for copies made before the console was
        // shown or focus returned.
        if self.visible != self.clipboard_shown {
            self.clipboard_shown = self.visible;
            self.cancel_clipboard_work();
            if self.visible {
                self.clipboard_automatic_since = automatic_since(self.clipboard_automatic_since, Instant::now());
                self.clipboard_returned = true;
                self.observe_host_clipboard(ctx);
            }
        }
        // Returning focus re-offers the host text, and a guest copy the
        // runner received before the return stays for the Devices command:
        // it was made while this window was not the one being used.
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused {
            self.clipboard_returned = true;
            self.clipboard_automatic_since = automatic_since(self.clipboard_automatic_since, Instant::now());
            self.observe_host_clipboard(ctx);
        }
        self.was_focused = focused;
        if self.visible && !self.clipboard_observe_asked {
            self.clipboard_observe_asked = true;
            self.observe_host_clipboard(ctx);
        }
        // Clipboard results from the worker, in the order the jobs were
        // asked for. A result from an earlier epoch was cancelled by
        // hiding, reopening, pausing, resetting or a manual transfer:
        // its message is dropped and the guest text it carried stays
        // for the Devices command, except that a write which had
        // already started when the cancellation landed still counts
        // as the host clipboard's contents, so the prompt for it goes
        // away and the next poll does not offer it back to the guest.
        let mut results = Vec::new();
        if let Some(worker) = &self.clipboard_worker {
            loop {
                match worker.results.try_recv() {
                    Ok(result) => results.push(result),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.clipboard_worker = None;
                        self.clipboard_read_pending = false;
                        break;
                    }
                }
            }
        }
        for result in results {
            match result {
                ClipboardResult::Read { returned, generation, epoch, outcome } => {
                    self.clipboard_read_pending = false;
                    if epoch != self.clipboard_gate.epoch() {
                        continue;
                    }
                    self.clipboard_poll = Some(Instant::now());
                    // A read that started before the last transfer may hold
                    // the host clipboard as it was then. It is dropped, not
                    // offered over that transfer.
                    let applied = self.visible
                        && self.status == "Running"
                        && self.session.clipboard().syncs_to_guest()
                        && generation == self.sync.generation;
                    match outcome {
                        ReadOutcome::Text(text) => {
                            self.clipboard_read_failed = false;
                            self.clipboard_too_large = false;
                            if !applied {
                                // The focus return that asked for this read
                                // still gets its re-offer from the next one.
                                self.clipboard_returned |= returned;
                            } else if let Some(send) = self.sync.host_offer(&text, returned) {
                                if send.contains('\0') {
                                    // A guest agent may cut the text at the
                                    // NUL and report the cut back as a fresh
                                    // copy. Refuse it whole, once, until the
                                    // clipboard changes.
                                    if self.sync.fallback_prompt().is_none() {
                                        self.info =
                                            "The host clipboard text holds a NUL character and was not sent".into();
                                    }
                                    self.sync.offer_refused(send);
                                } else {
                                    // This offer supersedes any automatic send
                                    // still queued for the guest, so only the
                                    // latest host text is delivered.
                                    self.paste_epoch.fetch_add(1, Ordering::SeqCst);
                                    let sent = self.session.console().map(|console| {
                                        console.send_clipboard_automatic(send.clone(), &self.paste_epoch)
                                    });
                                    match sent {
                                        Some(Ok(_)) => self.sync.offered(send),
                                        Some(Err(e)) if self.sync.offer_failed(send) => {
                                            if self.sync.fallback_prompt().is_none() {
                                                self.info = e;
                                            }
                                        }
                                        Some(Err(_)) => {}
                                        None => {}
                                    }
                                }
                            }
                        }
                        ReadOutcome::TooLarge => {
                            // The read was capped at what the guest accepts,
                            // so oversized text is refused without holding
                            // it, and reported once until the clipboard
                            // changes to something readable. The oversized
                            // copy is a host change all the same: text
                            // seen before it, copied again after it, is
                            // new and is offered again, and an earlier
                            // refusal no longer suppresses its message.
                            if applied {
                                self.sync.host_copy_too_large();
                                if !self.clipboard_too_large {
                                    self.clipboard_too_large = true;
                                    if !self.show_clipboard_fallback() {
                                        self.info =
                                            "The host clipboard text is larger than 64 KiB and was not sent".into();
                                    }
                                }
                            }
                        }
                        ReadOutcome::Failed(e) => {
                            // A clipboard that refuses every read would
                            // otherwise fail silently forever. Report the
                            // first failure of a streak; polls keep trying.
                            if applied && !self.clipboard_read_failed {
                                self.clipboard_read_failed = true;
                                if !self.show_clipboard_fallback() {
                                    self.info = format!(
                                        "Cannot read the host clipboard ({e}). Automatic sync to the guest will keep trying."
                                    );
                                }
                            }
                            self.clipboard_returned |= returned;
                        }
                        ReadOutcome::Cancelled => {}
                    }
                }
                ClipboardResult::GuestCopy { text, epoch, outcome } => {
                    let current = epoch == self.clipboard_gate.epoch();
                    match outcome {
                        WriteOutcome::Wrote => {
                            // The write landed, in its epoch or already
                            // started when a cancellation moved the epoch:
                            // the host clipboard holds this text either
                            // way, and a prompt asking for it by hand is
                            // no longer needed.
                            self.sync.guest_copy_wrote(&text, current);
                            self.clipboard_too_large = false;
                            if current {
                                // The guest copy supersedes any automatic
                                // send still queued for the guest.
                                self.paste_epoch.fetch_add(1, Ordering::SeqCst);
                                if self.visible
                                    && self.session.clipboard().syncs_to_host()
                                    && !self.show_clipboard_fallback()
                                {
                                    self.info = format!(
                                        "Copied {} characters from the guest to the host clipboard.",
                                        text.chars().count()
                                    );
                                }
                            } else if self.sync.fallback_prompt().is_none()
                                && self.info.ends_with(&guest_copy_prompt(&text))
                            {
                                self.info.clear();
                            }
                        }
                        WriteOutcome::Echo => {
                            // The host already held the guest's text.
                            self.sync.guest_copy_wrote(&text, current);
                            if !current
                                && self.sync.fallback_prompt().is_none()
                                && self.info.ends_with(&guest_copy_prompt(&text))
                            {
                                self.info.clear();
                            }
                        }
                        WriteOutcome::Superseded => {
                            // A newer host copy stands: it is not
                            // replaced, and the guest copy stays for the
                            // Devices command.
                            if current {
                                self.sync.guest_copy_kept(&text);
                                if self.visible {
                                    self.info = format!(
                                        "The guest copied {} characters. The host clipboard changed since, so it was not replaced. Devices \u{2192} Copy guest clipboard text to host.",
                                        text.chars().count()
                                    );
                                }
                            }
                        }
                        WriteOutcome::Failed(e) => {
                            if current {
                                self.sync.guest_copy_kept(&text);
                                if self.visible {
                                    self.info = format!(
                                        "The guest copied {} characters. Cannot write the host clipboard ({e}). Devices \u{2192} Copy guest clipboard text to host.",
                                        text.chars().count()
                                    );
                                }
                            }
                        }
                        WriteOutcome::ReadFailed => {
                            if current {
                                self.sync.guest_copy_kept(&text);
                                if self.visible {
                                    self.info = guest_copy_prompt(&text);
                                }
                            }
                        }
                        WriteOutcome::Cancelled => {}
                    }
                }
                ClipboardResult::Manual { text, outcome } => match outcome {
                    WriteOutcome::Wrote => {
                        self.sync.manual_copy_wrote(&text);
                        self.clipboard_too_large = false;
                        if !self.show_clipboard_fallback() {
                            self.info = format!(
                                "Copied {} characters from the guest to the host clipboard.",
                                text.chars().count()
                            );
                        }
                    }
                    WriteOutcome::Failed(e) => {
                        let current = self.guest_text.as_deref() == Some(text.as_str());
                        self.sync.manual_copy_failed(&text, current);
                        if !self.show_clipboard_fallback() {
                            self.info = format!(
                                "Cannot write the host clipboard ({e}). Devices \u{2192} Copy guest clipboard text to host."
                            );
                        }
                    }
                    _ => {}
                },
                ClipboardResult::Observed => {}
            }
        }
        // Guest notices, a bounded batch a frame. A guest copying in a loop
        // cannot stall the frame or thrash the host clipboard: only the
        // latest clipboard notice in the batch can cross automatically,
        // because it is the guest clipboard's current text.
        let mut events = Vec::new();
        if let Some(console) = self.session.console() {
            while events.len() < 256 {
                match console.next_event() {
                    Some(event) => events.push(event),
                    None => break,
                }
            }
        }
        if events.len() == 256 {
            ctx.request_repaint();
        }
        let latest_clipboard = events.iter().rposition(|event| matches!(event, Notice::Clipboard { .. }));
        for (index, event) in events.into_iter().enumerate() {
            match event {
                Notice::Running { at } => {
                    // The guest's clock stood still while it was paused.
                    self.sync_time = self.status == "Paused";
                    if self.status != "Running" {
                        // Copies the runner received before the guest was
                        // running stay for the Devices command, and the
                        // host text is offered again: the guest clipboard
                        // may be new since it last ran. The cutoff is
                        // when the runner received the transition, not
                        // when this frame processes it, so a copy that
                        // arrived after the guest resumed crosses even
                        // when both notices land in one batch. It only
                        // moves forward: a resume received before the
                        // console was shown or focus returned, processed
                        // after either, does not reopen crossing for
                        // copies made before then.
                        self.clipboard_automatic_since = automatic_since(self.clipboard_automatic_since, at);
                        self.clipboard_returned = true;
                        self.observe_host_clipboard(ctx);
                    }
                    self.status = "Running";
                    // A guest copy kept for the Devices command through
                    // the pause is still kept: its prompt survives the
                    // resume instead of being cleared with the rest.
                    if !self.show_clipboard_fallback() {
                        self.info.clear();
                    }
                }
                Notice::Paused => {
                    // Queued automatic work does not cross while the
                    // guest stands still, and does not land after it
                    // resumes either: the guest text stays for the
                    // Devices command, with its prompt shown through
                    // the pause, and resuming re-offers the host text
                    // afresh.
                    self.cancel_clipboard_work();
                    self.status = "Paused";
                    if !self.show_clipboard_fallback() {
                        self.info.clear();
                    }
                }
                Notice::Message { text: m, at } => {
                    if m == "Guest reset" {
                        // A reset cancels queued automatic work the way
                        // a pause does: a guest copy queued before the
                        // reset does not cross after it, and stays for
                        // the Devices command with its prompt. The
                        // cutoff is when the runner received the reset,
                        // as with the running transition, and only moves
                        // forward. The host text is offered again: the
                        // guest clipboard may be new since the reset.
                        self.cancel_clipboard_work();
                        self.clipboard_automatic_since = automatic_since(self.clipboard_automatic_since, at);
                        self.clipboard_returned = true;
                        self.observe_host_clipboard(ctx);
                        self.info = match self.sync.fallback_prompt() {
                            Some(prompt) => format!("{m}. {prompt}"),
                            None => m,
                        };
                    } else {
                        self.info = m;
                    }
                }
                Notice::Error(m) => self.info = m,
                Notice::Guest(info) => self.guest = Some(info),
                Notice::Relative(relative) => {
                    // Held buttons are let go the way they were pressed.
                    if self.pointer.2 != 0
                        && let Some(console) = self.session.console()
                        && console.send(self.buttons(0)).is_ok()
                    {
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
                Notice::Clipboard { text, at } => {
                    // For a machine that chose automatic sync, with this
                    // direction allowed, the console shown and the guest
                    // running, the guest's copy reaches the host clipboard
                    // at once, on the worker. Otherwise the Devices command
                    // is how it crosses, and it stays as the retry when the
                    // write fails or a newer host copy stands in its way.
                    // The worker reads the host clipboard before it
                    // writes and compares it with what the host held when
                    // the copy was made: a host copy made after the guest
                    // copy is not replaced by the older guest text, and
                    // the guest copy stays for the Devices command. That
                    // comparison is also what tells the echo of text just
                    // offered to the guest from a fresh guest copy of the
                    // same text: the echo finds the host holding the
                    // text, a fresh copy finds it holding what it held
                    // when the copy was made, and either one arriving
                    // after a newer host copy leaves that copy standing
                    // and keeps the guest text for the Devices command,
                    // where the two could not be told apart. A later
                    // copy of the same text is fresh either way, because
                    // the host clipboard may have moved on since it was
                    // last shared.
                    let latest = Some(index) == latest_clipboard;
                    let automatic = latest
                        && self.visible
                        && self.status == "Running"
                        && copy_crosses_automatically(at, self.clipboard_automatic_since)
                        && self.session.clipboard().syncs_to_host();
                    // The echo is expected once, whenever it comes; the
                    // worker's host check decides what it was.
                    self.sync.guest_notice(&text);
                    if automatic {
                        // This copy supersedes automatic work queued
                        // before it: moving both epochs cancels earlier
                        // worker jobs and any automatic send still queued
                        // for the guest, so only the latest guest text
                        // can cross. The baseline is what the host
                        // clipboard was last seen to hold when the copy
                        // was made, taken before the epoch moves.
                        let baseline = self.clipboard_gate.baseline(at);
                        self.sync.generation += 1;
                        self.paste_epoch.fetch_add(1, Ordering::SeqCst);
                        let epoch = self.clipboard_gate.advance_copy();
                        let job = ClipboardJob::GuestCopy { text: text.clone(), epoch, baseline };
                        if self.clipboard_job(ctx, job) {
                            self.sync.guest_copy_queued(text.clone());
                        } else {
                            self.sync.guest_copy_kept(&text);
                            self.info = guest_copy_prompt(&text);
                        }
                    } else if latest {
                        // A newer guest copy that stays for the Devices
                        // command still supersedes an older one queued
                        // to cross automatically: the older text is no
                        // longer the guest clipboard's, and writing it
                        // after this notice would put stale text on the
                        // host clipboard.
                        if self.sync.pending_guest_copy() {
                            self.cancel_clipboard_work();
                        }
                        self.sync.guest_copy_kept(&text);
                        self.info = guest_copy_prompt(&text);
                    }
                    self.guest_text = Some(text);
                }
            }
        }
        // Automatic clipboard sync to the guest, for a machine that chose
        // it. The host clipboard is read a few times a second while the
        // console is shown; a change goes to the guest, and returning focus
        // re-offers the current text in case the guest clipboard moved on
        // meanwhile. The read runs on the worker, capped at what the guest
        // accepts: a clipboard owner that does not answer can hold a
        // synchronous read for seconds, and the console must not stall.
        let due = self.clipboard_poll.is_none_or(|read| read.elapsed() >= Duration::from_millis(400));
        if self.visible
            && self.status == "Running"
            && self.session.clipboard().syncs_to_guest()
            && due
            && !self.clipboard_read_pending
        {
            self.clipboard_poll = Some(Instant::now());
            let returned = std::mem::take(&mut self.clipboard_returned);
            let job =
                ClipboardJob::Read { returned, generation: self.sync.generation, epoch: self.clipboard_gate.epoch() };
            if self.clipboard_job(ctx, job) {
                self.clipboard_read_pending = true;
            } else {
                self.clipboard_returned = returned;
            }
        }
        let Some(console) = self.session.console() else { return };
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
            Command::Terminal => {
                self.serial.shown = !self.serial.shown;
                if !self.serial.shown {
                    self.serial.close();
                }
            }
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
                Ok(text) => {
                    self.clipboard_gate.observe(Observed::Text(text.clone()));
                    match Typing::new(&text.unwrap_or_default()) {
                        Ok(typing) => self.typing = Some(typing),
                        Err(e) => self.info = e,
                    }
                }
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
                // The manual send supersedes automatic work still
                // queued. Cancelling only moves the epochs, so it does
                // not wait for an automatic write already started; that
                // write may still land on the host clipboard, and its
                // result then counts as the host clipboard's contents.
                // The host text is read here, as the Devices command
                // always has, so the text offered is the text the user
                // asked to send when they chose it.
                self.cancel_clipboard_work();
                let Some(console) = self.session.console() else { return };
                self.info = match host_clipboard().read_text() {
                    Ok(text) => {
                        self.clipboard_gate.observe(Observed::Text(text.clone()));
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
            Choice::CopyTerminal => {
                let text = self.serial.text();
                self.info = match host_clipboard().write_text(&text) {
                    Ok(_) => {
                        format!("Copied {} lines of the serial terminal to the host clipboard.", text.lines().count())
                    }
                    Err(e) => format!("Cannot write the host clipboard ({e})"),
                };
            }
            Choice::Copy => {
                // The manual copy supersedes automatic work still
                // queued, which must not overwrite the host clipboard
                // after it. It goes through the same worker as every
                // automatic write, behind any write already started
                // and ahead of nothing it must beat: queued automatic
                // work is stale by epoch when the worker reaches it,
                // and the manual write lands after a started automatic
                // one, so the manual copy is the final write. The
                // console never waits on the native clipboard here;
                // the outcome arrives as a worker result. A worker
                // too far behind to take the copy leaves the guest
                // text for the Devices command to retry, rather than
                // writing here where a started automatic write could
                // still land after it.
                self.cancel_clipboard_work();
                let Some(text) = self.guest_text.clone() else { return };
                if self.clipboard_job(ctx, ClipboardJob::Manual { text: text.clone() }) {
                    self.sync.manual_copy_queued(text.clone());
                    self.info = format!(
                        "Copying {} characters from the guest to the host clipboard\u{2026}",
                        text.chars().count()
                    );
                } else {
                    self.sync.guest_copy_kept(&text);
                    self.info = guest_copy_prompt(&text);
                }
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
        // Only a guest started from its disk here has the serial socket.
        let serial = self.serial_socket == Some(true) && persistent && disk && !self.session.installing();
        if !serial && self.serial.shown {
            self.serial.shown = false;
            self.serial.close();
        }
        let terminal = serial && self.serial.shown;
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
            terminal: serial.then_some(self.serial.shown),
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
                    } else if terminal && !self.serial.connected() {
                        "The serial terminal is not connected"
                    } else if terminal && self.captured {
                        "Serial terminal has input  ·  Ctrl+Alt to release"
                    } else if terminal && self.rules.click_captures {
                        "Click or Ctrl+G to type in the serial terminal"
                    } else if terminal {
                        "Ctrl+G to type in the serial terminal"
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
                    if !terminal && let Some(frame) = self.frame.as_ref() {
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
        // A command above may have switched to the display or the manager, which let go of the socket.
        if terminal && self.visible && self.serial.shown {
            self.serial.open(library, self.id, ui.ctx());
            self.serial.poll(ui.ctx());
            egui::CentralPanel::default().show(ui, |ui| self.terminal(ui, block_input));
            return;
        }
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
    /// The serial terminal in the console's central area. Typing goes to the guest's serial port while
    /// the console has input, as it goes to the display otherwise, and Ctrl+Alt takes it back.
    fn terminal(&mut self, ui: &mut Ui, block_input: bool) {
        let available =
            !block_input && self.confirm.is_none() && !self.closing && self.transfer.is_none() && self.typing.is_none();
        let (area, retry) = self.serial.show(ui, self.captured);
        if retry {
            self.serial.close();
            ui.ctx().request_repaint();
        }
        if self.status == "Running" && available && self.serial.connected() {
            self.serial_input(ui, area);
        } else if self.captured && !self.serial.connected() {
            self.release();
        }
        // As for the display: the terminal owns the keyboard while it has input, so Tab cannot arm a toolbar button.
        let target = egui::Id::unique(("serial terminal", self.id));
        if self.captured {
            let region = ui.interact(area, target, egui::Sense::focusable_noninteractive());
            region.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Terminal, true, "Serial terminal input"));
            if !region.has_focus() {
                region.request_focus();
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
    }
    fn serial_input(&mut self, ui: &mut Ui, area: egui::Rect) {
        let keys = craft_ui::runtime::keys::pass_events(ui.ctx());
        if self.wait_for_ctrl_release {
            // The Ctrl of Ctrl+G is still down: its next key is not for the guest.
            self.wait_for_ctrl_release = ui.input(|i| i.modifiers.ctrl);
            if self.wait_for_ctrl_release {
                return;
            }
        }
        for (_, event) in &keys {
            if let Input::PointerButton { pos, pressed: true, .. } = event {
                if !area.contains(*pos) {
                    self.release();
                    return;
                }
                self.captured |= self.rules.click_captures;
            }
        }
        if !self.captured {
            return;
        }
        let text = ui.input(|i| i.events.clone());
        let bytes = crate::terminal::typed(&keys, &text);
        if !bytes.is_empty()
            && let Err(error) = self.serial.send(&bytes)
        {
            self.info = error;
        }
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

/// The host clipboard for automatic sync, read no further than the guest
/// accepts: oversized text is refused from the limit, not read whole and
/// kept. The Devices commands read without this cap, so their refusal can
/// name the size they found.
fn host_clipboard_limited() -> craft_platform::clipboard::Clipboard {
    let mut limits = craft_platform::clipboard::ClipboardLimits::default();
    limits.text_bytes = boxcraft_engine::clipboard_text_limit() as u64;
    craft_platform::clipboard::Clipboard::new(craft_platform::clipboard::SystemClipboard::new()).limits(limits)
}

/// Detaching the console, or dropping it any other way while the guest
/// runs on, cancels automatic clipboard work the same way hiding does:
/// a queued automatic send never reaches the guest after the detach,
/// and no queued automatic write replaces the host clipboard after it.
/// A write already started may still land, and a manual Devices copy
/// already with the worker still lands: the user asked for it, and the
/// worker drains its queue after the console is gone. A replacement
/// console has its own gate, so nothing here can leak into it.
impl Drop for Running {
    fn drop(&mut self) {
        self.cancel_clipboard_work();
    }
}

/// Whether a guest copy the runner received at `at` may cross
/// automatically, given automatic sync has been open since `since`:
/// the running transition's reception time, so a copy received after
/// the guest resumed crosses even when the console processes the
/// transition and the copy in one later batch, and a copy received
/// before it stays for the Devices command.
fn copy_crosses_automatically(at: Instant, since: Instant) -> bool {
    at >= since
}

/// The cutoff after a transition received at `at`: automatic crossing
/// opens at the later of the cutoff already standing and the
/// transition, so a running or reset notice received before the
/// console was shown or focus returned, processed after either, does
/// not move the cutoff back past it and reopen crossing for copies
/// made before then.
fn automatic_since(since: Instant, at: Instant) -> Instant {
    since.max(at)
}

/// What the host clipboard was last seen to hold. Oversized text is a
/// state of its own: the text is not held, and it cannot be the
/// guest's text, which is within the limit.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Observed {
    Text(Option<String>),
    TooLarge,
}

/// What the host clipboard held when a guest copy was made, as far as
/// the last observation can say. A guest copy crosses automatically
/// only over the host state it was made against: a host copy made
/// after it is newer and stands, and the guest copy stays for the
/// Devices command.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Baseline {
    /// The host held this when the copy was made.
    Known(Observed),
    /// The host clipboard changed after the copy was made, so what it
    /// holds now is newer than the guest copy whatever it is.
    Changed,
    /// The host clipboard had not been seen when the copy was made,
    /// so nothing can say whether what it holds is newer. The copy
    /// stays for the Devices command rather than replacing a host
    /// copy it cannot be ordered against; the read that found that
    /// out is the observation the next copy is judged against.
    Unknown,
}

/// The gate automatic clipboard work is checked against, shared by the
/// console and its worker. It carries the epoch automatic jobs are
/// asked in and what the host clipboard was last seen to hold, and
/// when it was first seen to hold that. The lock is held only to
/// compare and count, never across a clipboard read or write, so
/// cancelling advances the epoch at once even while a native write
/// is blocked: the worker claims a write under the gate immediately
/// before it starts, a claimed write may still land after a
/// cancellation, and no write is claimed after one.
struct ClipboardGate {
    state: Mutex<GateState>,
}

struct GateState {
    /// Counted up when automatic work is cancelled: the console
    /// hidden, parked or reopened, the guest paused or reset, or a
    /// manual Devices transfer.
    cancel_epoch: u64,
    /// Counted up when a newer guest copy supersedes earlier
    /// automatic work. A baseline read asked for before the copy is
    /// not cancelled by it, so what it finds still stands for the
    /// copies after it; only cancellation stops it.
    copy_epoch: u64,
    observed: Option<(Observed, Instant)>,
}

/// The epoch automatic work was asked in: the cancellation count and
/// the guest-copy count standing then. Work starts only while both
/// still stand, except a baseline read, which only cancellation
/// stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Epoch {
    cancel: u64,
    copy: u64,
}

impl ClipboardGate {
    fn new() -> Self {
        Self { state: Mutex::new(GateState { cancel_epoch: 0, copy_epoch: 0, observed: None }) }
    }
    /// The lock, taken even if a holder panicked: a poisoned lock must
    /// not turn every later clipboard job into a panic of its own.
    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn epoch(&self) -> Epoch {
        let state = self.lock();
        Epoch { cancel: state.cancel_epoch, copy: state.copy_epoch }
    }
    /// Cancel automatic work asked before now, and return the epoch
    /// standing after the cancellation.
    fn advance(&self) -> Epoch {
        let mut state = self.lock();
        state.cancel_epoch += 1;
        Epoch { cancel: state.cancel_epoch, copy: state.copy_epoch }
    }
    /// Supersede automatic work asked before a newer guest copy, and
    /// return the epoch the copy itself is asked in. Baseline reads
    /// asked for before the copy still run.
    fn advance_copy(&self) -> Epoch {
        let mut state = self.lock();
        state.copy_epoch += 1;
        Epoch { cancel: state.cancel_epoch, copy: state.copy_epoch }
    }
    /// Whether work asked in `epoch` may still start: the claim a
    /// worker makes immediately before a write, so a cancellation
    /// that returned first is never followed by a write starting.
    fn claim(&self, epoch: Epoch) -> bool {
        let state = self.lock();
        state.cancel_epoch == epoch.cancel && state.copy_epoch == epoch.copy
    }
    /// Whether a baseline read asked in `epoch` may still start:
    /// only a cancellation stops it, not a newer guest copy.
    fn claim_observe(&self, epoch: Epoch) -> bool {
        self.lock().cancel_epoch == epoch.cancel
    }
    /// Record what the host clipboard holds now. Seeing the same state
    /// again keeps the moment it was first seen, so a baseline taken
    /// against a copy made since then still knows the host held this
    /// when the copy was made.
    fn observe(&self, seen: Observed) {
        let mut state = self.lock();
        if state.observed.as_ref().is_none_or(|(held, _)| *held != seen) {
            state.observed = Some((seen, Instant::now()));
        }
    }
    /// What the host clipboard held when a guest copy was received at
    /// `at`: the last state seen, when it was already the state then,
    /// and a change since when the state first seen after then is a
    /// different one. A host change made before the copy but first
    /// seen after it cannot be told from one made after it, and is
    /// treated as the newer copy standing: the guest copy stays for
    /// the Devices command instead of replacing it.
    fn baseline(&self, at: Instant) -> Baseline {
        match &self.lock().observed {
            None => Baseline::Unknown,
            Some((seen, since)) if *since <= at => Baseline::Known(seen.clone()),
            Some(_) => Baseline::Changed,
        }
    }
}

/// The prompt for a guest copy waiting to cross by hand.
fn guest_copy_prompt(text: &str) -> String {
    format!("The guest copied {} characters. Devices \u{2192} Copy guest clipboard text to host.", text.chars().count())
}

/// The one worker host clipboard work runs on, automatic and manual
/// alike. Jobs run in the order they were asked for, so a copy cannot
/// be overwritten by an earlier one finishing after it, a manual copy
/// lands after an automatic write that had already started, and no
/// read or write stalls a frame.
struct ClipboardWorker {
    jobs: mpsc::SyncSender<ClipboardJob>,
    results: mpsc::Receiver<ClipboardResult>,
}

#[derive(Clone)]
enum ClipboardJob {
    /// Read the host clipboard for an offer to the guest. `returned` says
    /// focus had come back when the read was asked for, so the current
    /// text is re-offered. A transfer since `generation` makes it stale.
    Read { returned: bool, generation: u64, epoch: Epoch },
    /// Read the host clipboard only to know what it holds, for a
    /// machine that syncs to the host alone and has no poll. The text
    /// is never offered to the guest.
    Observe { epoch: Epoch },
    /// A guest copy that may cross automatically, judged against what
    /// the host clipboard held when the runner received it.
    GuestCopy { text: String, epoch: Epoch, baseline: Baseline },
    /// The manual Devices copy. The user's own command: no epoch
    /// cancels it, and it writes when the worker reaches it.
    Manual { text: String },
}

enum ClipboardResult {
    Read { returned: bool, generation: u64, epoch: Epoch, outcome: ReadOutcome },
    Observed,
    GuestCopy { text: String, epoch: Epoch, outcome: WriteOutcome },
    Manual { text: String, outcome: WriteOutcome },
}

enum ReadOutcome {
    /// The host text, empty when the clipboard holds no text.
    Text(String),
    /// Longer than the guest accepts. The text itself is not held.
    TooLarge,
    Failed(String),
    /// The epoch moved before the read: cancelled work does not read the
    /// host clipboard at all.
    Cancelled,
}

enum ReadFailure {
    TooLarge,
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
enum WriteOutcome {
    Wrote,
    /// The host already held the guest's text: the echo, nothing to do.
    Echo,
    /// The host clipboard changed after the guest copy was made, or
    /// had not been seen when it was: the newer or unorderable host
    /// copy stands and nothing was written.
    Superseded,
    Failed(String),
    /// The host clipboard could not be read to tell what it holds.
    ReadFailed,
    /// The epoch moved before the write: hiding, reopening, pausing,
    /// resetting or a manual transfer cancelled this job, and nothing
    /// was written.
    Cancelled,
}

/// The worker's loop: every job in the order it was asked for, each
/// result reported and the console woken. A console that has gone
/// away does not stop the loop: queued work still drains, cancelled
/// automatic jobs drop at the gate, and a manual copy the user asked
/// for still lands. The loop ends when the queue closes and empties.
fn clipboard_worker_loop(
    jobs: mpsc::Receiver<ClipboardJob>,
    results: &mpsc::Sender<ClipboardResult>,
    gate: &ClipboardGate,
    wake: &dyn Fn(),
    read: &mut dyn FnMut() -> Result<Option<String>, ReadFailure>,
    write: &mut dyn FnMut(&str) -> Result<(), String>,
) {
    for job in jobs {
        let result = run_clipboard_job(job, gate, read, write);
        let _ = results.send(result);
        wake();
    }
}

/// One clipboard job, against the gate. Every read records what the
/// host clipboard holds, and every write that lands does too, so the
/// next guest copy is judged against the state this job left. An
/// automatic write is claimed at the gate immediately before it
/// starts: work cancelled while it waited in the queue, or while it
/// read the host clipboard, writes nothing, and a write already
/// claimed may land after the cancellation that followed it.
fn run_clipboard_job(
    job: ClipboardJob,
    gate: &ClipboardGate,
    read: &mut dyn FnMut() -> Result<Option<String>, ReadFailure>,
    write: &mut dyn FnMut(&str) -> Result<(), String>,
) -> ClipboardResult {
    // Read the host clipboard and record what it holds. A failed read
    // records nothing: what the clipboard holds is still unknown.
    let observe = |read: &mut dyn FnMut() -> Result<Option<String>, ReadFailure>| match read() {
        Ok(text) => {
            gate.observe(Observed::Text(text.clone()));
            Ok(Observed::Text(text))
        }
        Err(ReadFailure::TooLarge) => {
            gate.observe(Observed::TooLarge);
            Ok(Observed::TooLarge)
        }
        Err(ReadFailure::Failed(e)) => Err(e),
    };
    match job {
        ClipboardJob::Read { returned, generation, epoch: asked } => {
            let outcome = if !gate.claim(asked) {
                ReadOutcome::Cancelled
            } else {
                match observe(read) {
                    Ok(Observed::Text(text)) => ReadOutcome::Text(text.unwrap_or_default()),
                    Ok(Observed::TooLarge) => ReadOutcome::TooLarge,
                    Err(e) => ReadOutcome::Failed(e),
                }
            };
            ClipboardResult::Read { returned, generation, epoch: asked, outcome }
        }
        ClipboardJob::Observe { epoch: asked } => {
            if gate.claim_observe(asked) {
                let _ = observe(read);
            }
            ClipboardResult::Observed
        }
        ClipboardJob::GuestCopy { text, epoch: asked, baseline } => {
            let outcome = if !gate.claim(asked) {
                WriteOutcome::Cancelled
            } else {
                match observe(read) {
                    // The host already holds the guest's text: the echo
                    // of an offer, or the user copied the same text.
                    Ok(Observed::Text(host)) if host.as_deref() == Some(text.as_str()) => WriteOutcome::Echo,
                    // The host still holds what it held when the copy
                    // was made, oversized text included: the copy
                    // crosses over it.
                    Ok(host) if matches!(&baseline, Baseline::Known(known) if *known == host) => {
                        if gate.claim(asked) {
                            match write(&text) {
                                Ok(()) => {
                                    gate.observe(Observed::Text(Some(text.clone())));
                                    WriteOutcome::Wrote
                                }
                                Err(e) => WriteOutcome::Failed(e),
                            }
                        } else {
                            WriteOutcome::Cancelled
                        }
                    }
                    // The host holds something else, changed since the
                    // copy or never seen before it: the host copy
                    // stands and the guest copy stays for the Devices
                    // command.
                    Ok(_) => WriteOutcome::Superseded,
                    Err(_) => WriteOutcome::ReadFailed,
                }
            };
            ClipboardResult::GuestCopy { text, epoch: asked, outcome }
        }
        ClipboardJob::Manual { text } => {
            let outcome = match write(&text) {
                Ok(()) => {
                    gate.observe(Observed::Text(Some(text.clone())));
                    WriteOutcome::Wrote
                }
                Err(e) => WriteOutcome::Failed(e),
            };
            ClipboardResult::Manual { text, outcome }
        }
    }
}

#[test]
fn a_guest_copy_crosses_only_over_the_host_state_it_was_made_against() {
    use std::cell::RefCell;
    let gate = ClipboardGate::new();
    let epoch = gate.advance();
    let written = RefCell::new(Vec::new());
    let mut write = |text: &str| {
        written.borrow_mut().push(text.to_owned());
        Ok(())
    };
    let guest_copy = |text: &str, baseline: Baseline| ClipboardJob::GuestCopy { text: text.into(), epoch, baseline };
    // The host already holds the offered text: the echo writes nothing.
    let result = run_clipboard_job(
        guest_copy("hello", Baseline::Known(Observed::Text(Some("hello".into())))),
        &gate,
        &mut || Ok(Some("hello".into())),
        &mut write,
    );
    assert!(matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::Echo, .. }));
    // A fresh guest copy while the host still holds what it held when
    // the copy was made crosses.
    let result = run_clipboard_job(
        guest_copy("hello", Baseline::Known(Observed::Text(Some("other".into())))),
        &gate,
        &mut || Ok(Some("other".into())),
        &mut write,
    );
    assert!(matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::Wrote, .. }));
    // Oversized host text that was already there is crossed over: it
    // cannot be the guest's text, and it is not newer than the copy.
    let result = run_clipboard_job(
        guest_copy("hello", Baseline::Known(Observed::TooLarge)),
        &gate,
        &mut || Err(ReadFailure::TooLarge),
        &mut write,
    );
    assert!(matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::Wrote, .. }));
    // A host copy made after the guest copy, before the queued write
    // commits, is not replaced by the older guest text. The same
    // holds for the echo arriving after a newer host copy, and for a
    // host clipboard that turned oversized or was cleared since.
    for (baseline, host) in [
        (Baseline::Known(Observed::Text(Some("other".into()))), Ok(Some("newer".to_owned()))),
        (Baseline::Known(Observed::Text(Some("hello".into()))), Ok(Some("newer".to_owned()))),
        (Baseline::Known(Observed::Text(Some("other".into()))), Err(ReadFailure::TooLarge)),
        (Baseline::Known(Observed::Text(Some("other".into()))), Ok(None)),
        (Baseline::Changed, Ok(Some("newer".to_owned()))),
        (Baseline::Unknown, Ok(Some("unseen".to_owned()))),
    ] {
        let mut host = Some(host);
        let result = run_clipboard_job(guest_copy("hello", baseline), &gate, &mut || host.take().unwrap(), &mut write);
        assert!(
            matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::Superseded, .. }),
            "a newer or unorderable host copy stands"
        );
    }
    // With no observation at all, a guest copy cannot be ordered
    // against the host clipboard and stays for the Devices command;
    // the read that found that out is the next copy's baseline.
    let fresh = ClipboardGate::new();
    let fresh_epoch = fresh.advance();
    let result = run_clipboard_job(
        ClipboardJob::GuestCopy { text: "hello".into(), epoch: fresh_epoch, baseline: Baseline::Unknown },
        &fresh,
        &mut || Ok(Some("unseen".into())),
        &mut write,
    );
    assert!(matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::Superseded, .. }));
    assert_eq!(fresh.baseline(Instant::now()), Baseline::Known(Observed::Text(Some("unseen".into()))));
    // A read that fails leaves the copy for the Devices command.
    let result = run_clipboard_job(
        guest_copy("hello", Baseline::Known(Observed::Text(Some("other".into())))),
        &gate,
        &mut || Err(ReadFailure::Failed("refused".into())),
        &mut write,
    );
    assert!(matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::ReadFailed, .. }));
    assert_eq!(written.into_inner(), ["hello", "hello"]);
    // Hiding, pausing or resetting moved the epoch while this waited:
    // it does not read the host clipboard, let alone write it.
    gate.advance();
    let result = run_clipboard_job(
        guest_copy("late", Baseline::Known(Observed::Text(Some("other".into())))),
        &gate,
        &mut || panic!("a cancelled copy must not read"),
        &mut |_| panic!("a cancelled copy must not write"),
    );
    assert!(matches!(result, ClipboardResult::GuestCopy { outcome: WriteOutcome::Cancelled, .. }));
    // A cancelled poll read does not read either, and an oversized host
    // clipboard is refused from the limit, not held.
    let result = run_clipboard_job(
        ClipboardJob::Read { returned: false, generation: 0, epoch },
        &gate,
        &mut || panic!("a cancelled read must not read"),
        &mut |_| Ok(()),
    );
    assert!(matches!(result, ClipboardResult::Read { outcome: ReadOutcome::Cancelled, .. }));
    let result = run_clipboard_job(
        ClipboardJob::Read { returned: false, generation: 0, epoch: gate.epoch() },
        &gate,
        &mut || Err(ReadFailure::TooLarge),
        &mut |_| Ok(()),
    );
    assert!(matches!(result, ClipboardResult::Read { outcome: ReadOutcome::TooLarge, .. }));
}

#[test]
fn the_baseline_knows_what_the_host_held_when_a_copy_was_made() {
    let gate = ClipboardGate::new();
    let copied = Instant::now();
    // Nothing seen yet: the copy cannot be ordered against the host.
    assert_eq!(gate.baseline(copied), Baseline::Unknown);
    gate.observe(Observed::Text(Some("host".into())));
    // Seen after the copy was made, and not seen before it: the host
    // state may be newer than the copy.
    assert_eq!(gate.baseline(copied), Baseline::Changed);
    // A copy made after the observation is judged against it, and
    // seeing the same state again does not move when it was first
    // seen, so a copy made between the two sightings keeps it.
    let later = Instant::now();
    gate.observe(Observed::Text(Some("host".into())));
    assert_eq!(gate.baseline(later), Baseline::Known(Observed::Text(Some("host".into()))));
    // A different state is a change from when it is first seen.
    gate.observe(Observed::TooLarge);
    assert_eq!(gate.baseline(later), Baseline::Changed);
    assert_eq!(gate.baseline(Instant::now()), Baseline::Known(Observed::TooLarge));
    // A baseline read asked for before a guest copy still runs when
    // the copy supersedes earlier work, so the copy can be judged
    // against it; a cancellation stops it like any automatic work.
    let asked = gate.epoch();
    gate.advance_copy();
    let result =
        run_clipboard_job(ClipboardJob::Observe { epoch: asked }, &gate, &mut || Ok(Some("host".into())), &mut |_| {
            Ok(())
        });
    assert!(matches!(result, ClipboardResult::Observed));
    assert_eq!(gate.baseline(Instant::now()), Baseline::Known(Observed::Text(Some("host".into()))));
    let asked = gate.epoch();
    gate.advance();
    let result = run_clipboard_job(
        ClipboardJob::Observe { epoch: asked },
        &gate,
        &mut || panic!("a cancelled baseline read must not read"),
        &mut |_| Ok(()),
    );
    assert!(matches!(result, ClipboardResult::Observed));
}

#[test]
fn cancelling_never_waits_on_a_blocked_write_and_the_manual_copy_lands_last() {
    // One worker, one automatic write blocked inside the native
    // clipboard, a second automatic copy and the manual Devices copy
    // queued behind it. Cancelling returns while the write is still
    // blocked; the started write lands, the queued automatic copy is
    // stale and writes nothing, and the manual copy lands after both,
    // so it is the final write.
    let gate = Arc::new(ClipboardGate::new());
    let epoch = gate.advance();
    let (jobs, asked) = mpsc::sync_channel::<ClipboardJob>(16);
    let (done, results) = mpsc::channel::<ClipboardResult>();
    let (started, writing) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let written = Arc::new(Mutex::new(Vec::new()));
    let worker = {
        let gate = Arc::clone(&gate);
        let sink = Arc::clone(&written);
        std::thread::spawn(move || {
            let mut first = true;
            clipboard_worker_loop(asked, &done, &gate, &|| {}, &mut || Ok(Some("host".into())), &mut move |text| {
                if first {
                    first = false;
                    let _ = started.send(());
                    let _ = released.recv();
                }
                sink.lock().unwrap().push(text.to_owned());
                Ok(())
            });
        })
    };
    let baseline = Baseline::Known(Observed::Text(Some("host".into())));
    jobs.send(ClipboardJob::GuestCopy { text: "automatic".into(), epoch, baseline: baseline.clone() }).unwrap();
    writing.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    jobs.send(ClipboardJob::GuestCopy { text: "queued".into(), epoch, baseline }).unwrap();
    jobs.send(ClipboardJob::Manual { text: "manual".into() }).unwrap();
    // The cancellation advances the epoch without waiting for the
    // blocked write: it returns on its own thread well before the
    // write is released below.
    let (cancelled, cancelling) = mpsc::channel::<()>();
    {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            gate.advance();
            let _ = cancelled.send(());
        });
    }
    cancelling.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert_ne!(gate.epoch(), epoch);
    assert!(written.lock().unwrap().is_empty(), "the first write is still blocked");
    release.send(()).unwrap();
    drop(jobs);
    worker.join().unwrap();
    let outcomes: Vec<WriteOutcome> = results
        .try_iter()
        .map(|result| match result {
            ClipboardResult::GuestCopy { outcome, .. } | ClipboardResult::Manual { outcome, .. } => outcome,
            _ => panic!("a write outcome"),
        })
        .collect();
    assert_eq!(outcomes, [WriteOutcome::Wrote, WriteOutcome::Cancelled, WriteOutcome::Wrote]);
    assert_eq!(*written.lock().unwrap(), ["automatic", "manual"]);
}

#[test]
fn a_cutoff_only_moves_forward_and_a_copy_after_a_resume_crosses_when_processed_late() {
    // The runner received the running transition, then the guest copy,
    // and the console processes both in a later batch: the cutoff is the
    // transition's reception time, so the copy crosses. A copy received
    // before the transition stays for the Devices command.
    let resumed = Instant::now();
    let copied_after = resumed + std::time::Duration::from_millis(1);
    let copied_before = resumed - std::time::Duration::from_millis(1);
    assert!(copy_crosses_automatically(copied_after, resumed));
    assert!(!copy_crosses_automatically(copied_before, resumed));
    // A transition received before the console was shown or focus
    // returned, processed after either, does not move the cutoff back
    // past the later moment and reopen crossing for earlier copies.
    let shown = resumed + std::time::Duration::from_secs(1);
    assert_eq!(automatic_since(shown, resumed), shown);
    assert_eq!(automatic_since(resumed, shown), shown);
    assert!(!copy_crosses_automatically(copied_after, automatic_since(shown, resumed)));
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
    /// Text offered to the guest whose report back is still expected. It
    /// does not expire: whenever the report arrives, the host clipboard
    /// tells the echo from a fresh copy of the same text.
    echo: Option<String>,
    /// Text refused as too large, not offered again until the clipboard changes.
    refused: Option<String>,
    /// Text the queue could not take and already reported, retried without
    /// reporting it again on every poll.
    failed: Option<String>,
    /// Counted up on every transfer, so a host read that started before one is
    /// known stale when it finishes.
    generation: u64,
    /// A guest copy with the worker to cross automatically, not yet
    /// resolved. Cancelling it keeps it for the Devices command.
    pending: Option<String>,
    /// A guest copy kept for the Devices command: it did not cross
    /// automatically, because it was made while automatic crossing was
    /// closed, its crossing was cancelled by a pause, reset, hide or
    /// park, a newer host copy stood in its way, or the write failed.
    /// Its prompt is shown through those transitions and the resume
    /// after them, until it crosses or a newer guest copy replaces it.
    fallback: Option<String>,
    /// A manual Devices copy with the worker. Its prompt is not shown
    /// while it runs: it lands when the worker reaches it, and only a
    /// failure brings the prompt back.
    manual_pending: Option<String>,
}

impl ClipboardSync {
    /// Whether a guest copy notice is fresh, or may be the echo of text just
    /// offered to the guest. The echo is expected once, whenever it comes:
    /// the host check decides, so a slow agent cannot turn the echo into a
    /// fresh copy that overwrites newer host text. The same text copied
    /// again after that is fresh.
    fn guest_notice(&mut self, text: &str) -> GuestNotice {
        if self.echo.as_deref() == Some(text) {
            self.echo = None;
            GuestNotice::Echo
        } else {
            GuestNotice::Fresh
        }
    }

    /// Hiding, reopening, pausing or resetting cancels clipboard work
    /// from before the change. Moving the generation makes a read
    /// still running stale when it finishes, so it is dropped instead
    /// of applied after. A guest copy that was crossing automatically
    /// is kept for the Devices command, with its prompt, unless a
    /// copy is already kept there: the kept copy is the one the user
    /// was last told about, and the cancelled one is older. A manual
    /// copy with the worker is not cancelled.
    fn cancel_pending(&mut self) {
        self.generation += 1;
        if let Some(pending) = self.pending.take()
            && self.fallback.is_none()
        {
            self.fallback = Some(pending);
        }
    }

    /// Whether a guest copy is with the worker to cross automatically.
    fn pending_guest_copy(&self) -> bool {
        self.pending.is_some()
    }

    /// The worker took a guest copy to cross automatically. It
    /// replaces any copy kept for the Devices command, which is older
    /// guest text now.
    fn guest_copy_queued(&mut self, text: String) {
        self.pending = Some(text);
        self.fallback = None;
    }

    /// A guest copy did not cross automatically and is kept for the
    /// Devices command: made while crossing was closed, refused by a
    /// full queue, superseded by a newer host copy, or its write or
    /// host check failed. It is the latest guest text, so it replaces
    /// any copy kept before it.
    fn guest_copy_kept(&mut self, text: &str) {
        if self.pending.as_deref() == Some(text) {
            self.pending = None;
        }
        self.fallback = Some(text.to_owned());
    }

    /// A guest copy reached the host clipboard, written by the worker
    /// or already held there. `current` says its epoch still stands:
    /// a write that had already started when a cancellation moved the
    /// epoch lands all the same and counts as the host clipboard's
    /// contents, but it does not resolve a newer copy of the same
    /// text queued since. Either way a prompt asking for this text by
    /// hand is no longer needed.
    fn guest_copy_wrote(&mut self, text: &str, current: bool) {
        if current && self.pending.as_deref() == Some(text) {
            self.pending = None;
        }
        if self.fallback.as_deref() == Some(text) {
            self.fallback = None;
        }
        self.wrote_to_host(text.to_owned());
    }

    /// The worker took the manual Devices copy. The copy is kept as
    /// the fallback until it lands, with its prompt held back while
    /// it runs.
    fn manual_copy_queued(&mut self, text: String) {
        self.fallback = Some(text.clone());
        self.manual_pending = Some(text);
    }

    /// The manual copy landed. A newer guest copy kept for the
    /// Devices command since is still kept, with its prompt.
    fn manual_copy_wrote(&mut self, text: &str) {
        if self.manual_pending.as_deref() == Some(text) {
            self.manual_pending = None;
        }
        if self.fallback.as_deref() == Some(text) {
            self.fallback = None;
        }
        self.wrote_to_host(text.to_owned());
    }

    /// The manual copy failed. It is kept for the Devices command to
    /// retry while it is still the guest clipboard's text; a newer
    /// guest copy since has its own prompt.
    fn manual_copy_failed(&mut self, text: &str, current: bool) {
        if self.manual_pending.as_deref() == Some(text) {
            self.manual_pending = None;
        }
        if current {
            self.fallback = Some(text.to_owned());
        }
    }

    /// The prompt for the guest copy kept for the Devices command,
    /// while no manual copy of it is already with the worker.
    fn fallback_prompt(&self) -> Option<String> {
        self.fallback
            .as_ref()
            .filter(|text| self.manual_pending.as_deref() != Some(text.as_str()))
            .map(|text| guest_copy_prompt(text))
    }

    /// The host clipboard holds text too large to offer. That copy is
    /// an intervening host change: text seen before it, copied again
    /// after it, is new and offered again, and an earlier refusal or
    /// failure for text within the limit no longer suppresses it,
    /// because the oversized text cannot be that text.
    fn host_copy_too_large(&mut self) {
        self.seen = None;
        self.refused = None;
        self.failed = None;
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
        self.echo = Some(text);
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
    // An echo that comes late is still the echo, for the host check to
    // decide, not a fresh copy that overwrites newer host text unchecked.
    sync.offered("stale".into());
    assert_eq!(sync.guest_notice("stale"), GuestNotice::Echo);
    assert_eq!(sync.guest_notice("stale"), GuestNotice::Fresh);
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
    // An oversized host copy in between is a host change too: text seen
    // before it, copied again after it, is offered again instead of
    // being taken for the text already shared, and a refusal from
    // before it no longer suppresses the same text or its message.
    let mut sync = ClipboardSync::default();
    assert_eq!(sync.host_offer("hello", false).as_deref(), Some("hello"));
    sync.offered("hello".into());
    assert_eq!(sync.host_offer("hello", false), None);
    sync.host_copy_too_large();
    assert_eq!(sync.host_offer("hello", false).as_deref(), Some("hello"));
    sync.offer_refused("hello".into());
    assert_eq!(sync.host_offer("hello", true), None);
    sync.host_copy_too_large();
    assert_eq!(sync.host_offer("hello", false).as_deref(), Some("hello"));
}

#[test]
fn a_cancelled_guest_copy_keeps_its_devices_prompt_through_pause_and_resume() {
    let mut sync = ClipboardSync::default();
    // A guest copy crossing automatically is cancelled by the pause:
    // it is kept for the Devices command, prompt and all, and the
    // resume does not clear it. Only crossing, by hand or
    // automatically, or a newer guest copy takes the prompt away.
    sync.guest_copy_queued("guest text".into());
    assert!(sync.pending_guest_copy());
    assert_eq!(sync.fallback_prompt(), None);
    sync.cancel_pending();
    assert!(!sync.pending_guest_copy());
    let prompt = guest_copy_prompt("guest text");
    assert_eq!(sync.fallback_prompt().as_deref(), Some(prompt.as_str()));
    // Resuming and cancelling again keeps the same prompt.
    sync.cancel_pending();
    assert_eq!(sync.fallback_prompt().as_deref(), Some(prompt.as_str()));
    // The manual copy holds the prompt back while it runs, and a
    // failure brings it back for the retry.
    sync.manual_copy_queued("guest text".into());
    assert_eq!(sync.fallback_prompt(), None);
    sync.manual_copy_failed("guest text", true);
    assert_eq!(sync.fallback_prompt().as_deref(), Some(prompt.as_str()));
    sync.manual_copy_queued("guest text".into());
    sync.manual_copy_wrote("guest text");
    assert_eq!(sync.fallback_prompt(), None);
    // A newer guest copy replaces the kept one, and a copy superseded
    // by a newer host copy is kept the same way.
    sync.guest_copy_kept("older");
    sync.guest_copy_queued("newer".into());
    assert_eq!(sync.fallback_prompt(), None);
    sync.guest_copy_kept("newer");
    assert_eq!(sync.fallback_prompt().as_deref(), Some(guest_copy_prompt("newer").as_str()));
    // A write that had already started when its cancellation landed
    // still counts: the prompt for its text goes away.
    sync.guest_copy_wrote("newer", false);
    assert_eq!(sync.fallback_prompt(), None);
    assert_eq!(sync.host_offer("newer", false), None);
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
