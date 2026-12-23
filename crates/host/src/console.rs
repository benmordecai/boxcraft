//! A console for one child process. No TCP listener or shared credentials. Clipboard text
//! moves only on request, in the directions the machine allows.
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    mpsc::{Receiver, SyncSender},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Pause,
    Resume,
    Shutdown,
    Reset,
    PowerOff,
    CtrlAltDel,
    Eject,
    Link(bool),
    Key(u32, bool),
    Pointer(u16, u16, u8),
    /// Pointer movement in guest pixels with the buttons held, for a guest that takes no positions
    /// (see [`Notice::Relative`]).
    Motion(i16, i16, u8),
    /// Ask the guest for a display of this many pixels. The guest decides whether to follow.
    Resize(u16, u16),
    /// Offer the text queued by [`Console::send_clipboard`] to the guest.
    Paste,
    /// Show this guest monitor, counted from 0. Frames, pointer positions and size requests follow it.
    Monitor(usize),
    /// Copy the file queued by [`Console::send_file`] into the guest.
    SendFile,
}
#[derive(Debug)]
pub enum Notice {
    Running,
    Paused,
    Error(String),
    Message(String),
    /// Text the guest copied. The client decides whether it reaches the host clipboard.
    Clipboard(String),
    /// What the guest reports about itself, when it changed.
    Guest(crate::GuestInfo),
    /// The guest has more than one monitor and the console now shows this one, counted from 0.
    /// Frames taken after this notice belong to it.
    Monitor(usize),
    /// Whether the guest's pointer takes movement only, as a PS/2 mouse does, or positions, as a tablet
    /// does. A QEMU guest changes this when its USB tablet driver starts or stops.
    Relative(bool),
}
#[derive(Default, Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}
pub struct Console {
    pub(crate) tx: SyncSender<Control>,
    pub(crate) events: Receiver<Notice>,
    pub(crate) frame: Arc<Mutex<Option<Frame>>>,
    /// Payloads queued by [`Console::send_clipboard`] and [`Console::send_file`],
    /// one per queued command, in order. Each command takes its own payload, so
    /// a later send cannot replace the text of one still waiting to be consumed,
    /// and a command the queue refuses leaves no payload behind.
    pub(crate) paste: Arc<Mutex<VecDeque<String>>>,
}

/// Whether host text is longer than [`Console::send_clipboard`] accepts. Automatic sync
/// asks first, so a refusal is told apart from a queue that could not take the text.
pub fn clipboard_text_too_large(text: &str) -> bool {
    text.len() > boxcraft_model::Clipboard::MAX_BYTES
}

impl Console {
    pub fn send(&self, cmd: Control) -> Result<(), String> {
        self.tx.try_send(cmd).map_err(|e| e.to_string())
    }
    /// Queue host text for the guest clipboard. The session drops it unless the machine
    /// allows host to guest sharing. Returns the number of characters queued.
    pub fn send_clipboard(&self, text: String) -> Result<usize, String> {
        if text.is_empty() {
            return Err("The host clipboard has no text".into());
        }
        if clipboard_text_too_large(&text) {
            return Err("The host clipboard text is larger than 64 KiB and was not sent".into());
        }
        let count = text.chars().count();
        self.queue_payload(Control::Paste, text)?;
        Ok(count)
    }
    /// Queue one host file of up to 64 MiB for a console that copies files itself, which only
    /// Hyper-V's does. The guest path is new and ends with the file's own name. The outcome
    /// arrives as a message or an error notice.
    pub fn send_file(&self, source: &std::path::Path, guest_path: &str) -> Result<(), String> {
        let unusable = |text: &str| text.chars().any(char::is_control);
        let meta = source.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("Choose a regular file to send".into());
        }
        // The same limit as the QEMU guest agent path, so a machine behaves alike on both hosts.
        if meta.len() > 64 << 20 {
            return Err("Files over 64 MiB cannot be sent".into());
        }
        let name = source.file_name().and_then(|name| name.to_str()).ok_or("Expected a Unicode file name")?;
        let folder = copy_folder(name, guest_path)?;
        let source = source.to_str().ok_or("Expected a Unicode file path")?;
        let source = source.strip_prefix(r"\\?\").unwrap_or(source);
        if unusable(source) || unusable(folder) {
            return Err("File names with control characters cannot be sent".into());
        }
        self.queue_payload(Control::SendFile, format!("copy\t{source}\t{folder}"))
    }
    /// Queue a command and its payload together. The payload lock is held across
    /// the send, so the consumer cannot take the command before its payload is
    /// in place, and a refused command queues no payload for a later one to take.
    fn queue_payload(&self, cmd: Control, payload: String) -> Result<(), String> {
        let mut queue = self.paste.lock().map_err(|e| e.to_string())?;
        self.send(cmd)?;
        queue.push_back(payload);
        Ok(())
    }
    pub fn next_event(&self) -> Option<Notice> {
        self.events.try_recv().ok()
    }
    pub fn frame(&self) -> Option<Frame> {
        self.frame.lock().ok()?.take()
    }
}

/// The guest folder for a file called `name` sent to `guest_path`. Hyper-V takes a folder and
/// names the copy after the host file, and only a Linux guest's side of that was checked.
fn copy_folder<'a>(name: &str, guest_path: &'a str) -> Result<&'a str, String> {
    let Some((folder, last)) = guest_path.rsplit_once('/').filter(|_| guest_path.starts_with('/')) else {
        return Err("Enter an absolute guest path such as /tmp/file. Windows guest paths are not supported yet.".into());
    };
    if last != name {
        return Err(format!("Hyper-V keeps the file's name. End the guest path with /{name}"));
    }
    Ok(if folder.is_empty() { "/" } else { folder })
}

#[test]
fn a_hyperv_copy_goes_to_the_folder_of_a_guest_path_that_keeps_the_file_name() {
    assert_eq!(copy_folder("notes one.txt", "/tmp/notes one.txt"), Ok("/tmp"));
    assert_eq!(copy_folder("a", "/a"), Ok("/"));
    assert_eq!(copy_folder("a", "/srv/in/a"), Ok("/srv/in"));
    assert!(copy_folder("a", "/tmp/b").unwrap_err().contains("End the guest path with /a"));
    for refused in ["", "a", "tmp/a", r"C:\Temp\a", "/tmp/"] {
        assert!(copy_folder("a", refused).is_err(), "{refused}");
    }
}

#[cfg(qemu_host)]
#[path = "qemu.rs"]
pub(crate) mod qemu;

#[test]
fn each_queued_send_keeps_its_own_payload_and_a_refused_one_queues_none() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Control>(2);
    let (_notices, events) = std::sync::mpsc::channel();
    let console = Console { tx, events, frame: Default::default(), paste: Default::default() };
    // A manual send, then an automatic one before either is consumed: the
    // second cannot replace the first send's text.
    console.send_clipboard("manual".into()).unwrap();
    console.send_clipboard("automatic".into()).unwrap();
    // The command queue is full, so this send is refused and queues no payload
    // for a later command to pick up by mistake.
    assert!(console.send_clipboard("refused".into()).is_err());
    assert_eq!(rx.try_recv().unwrap(), Control::Paste);
    assert_eq!(rx.try_recv().unwrap(), Control::Paste);
    assert!(rx.try_recv().is_err());
    let queued: Vec<String> = console.paste.lock().unwrap().drain(..).collect();
    assert_eq!(queued, ["manual", "automatic"]);
}
