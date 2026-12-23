//! A console for one child process. No TCP listener or shared credentials. Clipboard text
//! moves only in the directions the machine allows, on request or, for a machine that
//! chose it, automatically while its console is shown.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{Receiver, SyncSender},
};

/// Host text on its way to the guest clipboard. The text travels with the
/// command, so a send can never take another send's payload, and a command
/// the queue refuses leaves nothing behind for a later one to pick up.
///
/// A manual send, from the Devices command, is delivered whenever the
/// runner reaches it. An automatic send carries the console epoch it was
/// queued in: hiding, parking or reopening the console moves the epoch,
/// and the runner drops an automatic send from an earlier epoch instead
/// of delivering host text to the guest after the console was hidden.
#[derive(Clone, Debug)]
pub struct Paste {
    text: String,
    automatic: Option<(Arc<AtomicU64>, u64)>,
}

impl PartialEq for Paste {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && match (&self.automatic, &other.automatic) {
                (None, None) => true,
                (Some((epoch, queued)), Some((other_epoch, other_queued))) => {
                    Arc::ptr_eq(epoch, other_epoch) && queued == other_queued
                }
                _ => false,
            }
    }
}
impl Eq for Paste {}

impl Paste {
    /// Text the user asked to send, delivered whenever the runner reaches it.
    pub fn manual(text: String) -> Self {
        Self { text, automatic: None }
    }
    /// Text automatic sync offered in the console epoch `epoch` now holds.
    fn automatic(text: String, epoch: &Arc<AtomicU64>) -> Self {
        Self { text, automatic: Some((Arc::clone(epoch), epoch.load(Ordering::SeqCst))) }
    }
    pub(crate) fn text(&self) -> &str {
        &self.text
    }
    /// Whether this send is still wanted when the runner reaches it. A
    /// manual send always is; an automatic one only in its own epoch.
    pub(crate) fn still_wanted(&self) -> bool {
        self.automatic.as_ref().is_none_or(|(epoch, queued)| epoch.load(Ordering::SeqCst) == *queued)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// Offer this host text to the guest clipboard. [`Console::send`]
    /// checks the text the same way [`Console::send_clipboard`] does.
    Paste(Paste),
    /// Show this guest monitor, counted from 0. Frames, pointer positions and size requests follow it.
    Monitor(usize),
    /// Copy this host file into the guest folder, keeping its name.
    /// [`Console::send`] checks the file and the folder the same way
    /// [`Console::send_file`] does.
    SendFile {
        source: String,
        folder: String,
    },
}
#[derive(Debug)]
pub enum Notice {
    /// The guest is running, and when the runner received the transition.
    /// A guest copy the runner received after that moment crossed while
    /// the guest ran, even when the client processes both notices in one
    /// later batch.
    Running {
        at: std::time::Instant,
    },
    Paused,
    Error(String),
    /// Something the guest or the session did, and when the runner
    /// received it. The time tells a guest copy received after a reset
    /// from one queued before it, as with [`Notice::Running`].
    Message {
        text: String,
        at: std::time::Instant,
    },
    /// Text the guest copied, and when the runner received it. The client
    /// decides whether it reaches the host clipboard; the time tells a copy
    /// made while the console was shown and running from one queued before.
    Clipboard {
        text: String,
        at: std::time::Instant,
    },
    /// What the guest reports about itself, when it changed.
    Guest(crate::GuestInfo),
    /// The guest has more than one monitor and the console now shows this one, counted from 0.
    /// Frames taken after this notice belong to it.
    Monitor(usize),
    /// Whether the guest's pointer takes movement only, as a PS/2 mouse does, or positions, as a tablet
    /// does. A QEMU guest changes this when its USB tablet driver starts or stops.
    Relative(bool),
}
impl Notice {
    /// A message notice stamped when the runner received it.
    pub fn message(text: String) -> Self {
        Notice::Message { text, at: std::time::Instant::now() }
    }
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
}

/// Whether host text is longer than [`Console::send_clipboard`] accepts. Automatic sync
/// asks first, so a refusal is told apart from a queue that could not take the text.
pub fn clipboard_text_too_large(text: &str) -> bool {
    text.len() > boxcraft_model::Clipboard::MAX_BYTES
}

/// The most clipboard text, in bytes, that crosses in either direction.
pub fn clipboard_text_limit() -> usize {
    boxcraft_model::Clipboard::MAX_BYTES
}

/// Whether host text may cross to the guest clipboard at all: some text,
/// within the limit both directions share, and no NUL a guest agent could
/// cut the text at. Every path that queues a paste asks here, so the
/// generic [`Console::send`] cannot carry what the helpers refuse.
pub(crate) fn check_clipboard_text(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err("The host clipboard has no text".into());
    }
    if clipboard_text_too_large(text) {
        return Err("The host clipboard text is larger than 64 KiB and was not sent".into());
    }
    if text.contains('\0') {
        return Err("The host clipboard text holds a NUL character and was not sent".into());
    }
    Ok(())
}

/// Whether a host file may be copied into a guest folder: a regular file
/// of up to 64 MiB, and an absolute guest folder, neither holding control
/// characters a line-based helper could read as another command. Returns
/// the file's size. Every path that queues or carries out a copy asks
/// here, so the generic [`Console::send`] cannot carry what
/// [`Console::send_file`] refuses.
pub(crate) fn check_send_file(source: &str, folder: &str) -> Result<u64, String> {
    let unusable = |text: &str| text.chars().any(char::is_control);
    if unusable(source) || unusable(folder) {
        return Err("File names with control characters cannot be sent".into());
    }
    let windows = folder.len() > 2
        && folder.as_bytes()[1] == b':'
        && matches!(folder.as_bytes()[2], b'\\' | b'/')
        && folder.as_bytes()[0].is_ascii_alphabetic();
    if !folder.starts_with('/') && !windows && !folder.starts_with(r"\\") {
        return Err("Enter an absolute guest folder such as /tmp".into());
    }
    let meta = std::fs::metadata(source).map_err(|e| format!("Cannot read {source} ({e})"))?;
    if !meta.is_file() {
        return Err("Choose a regular file to send".into());
    }
    // The same limit as the QEMU guest agent path, so a machine behaves alike on both hosts.
    if meta.len() > 64 << 20 {
        return Err("Files over 64 MiB cannot be sent".into());
    }
    Ok(meta.len())
}

impl Console {
    pub fn send(&self, cmd: Control) -> Result<(), String> {
        // The payload-carrying commands are checked here, not only in
        // their helpers, so this generic path is no way around them.
        match &cmd {
            Control::Paste(paste) => check_clipboard_text(paste.text())?,
            Control::SendFile { source, folder } => {
                check_send_file(source, folder)?;
            }
            _ => {}
        }
        self.tx.try_send(cmd).map_err(|e| match e {
            std::sync::mpsc::TrySendError::Full(_) => "The console is busy; try again".to_owned(),
            std::sync::mpsc::TrySendError::Disconnected(_) => "The console is closed".to_owned(),
        })
    }
    /// Queue host text for the guest clipboard, as the Devices command does.
    /// The session drops it unless the machine allows host to guest sharing.
    /// Returns the number of characters queued.
    pub fn send_clipboard(&self, text: String) -> Result<usize, String> {
        self.queue_paste(Paste::manual(text))
    }
    /// Queue host text automatic sync offered in the console epoch `epoch`
    /// now holds. Moving the epoch, as hiding or reopening the console
    /// does, drops the send if the runner has not reached it yet.
    pub fn send_clipboard_automatic(&self, text: String, epoch: &Arc<AtomicU64>) -> Result<usize, String> {
        self.queue_paste(Paste::automatic(text, epoch))
    }
    fn queue_paste(&self, paste: Paste) -> Result<usize, String> {
        check_clipboard_text(paste.text())?;
        let count = paste.text().chars().count();
        self.send(Control::Paste(paste))?;
        Ok(count)
    }
    /// Queue one host file of up to 64 MiB for a console that copies files itself, which only
    /// Hyper-V's does. The guest path is new and ends with the file's own name. The outcome
    /// arrives as a message or an error notice.
    pub fn send_file(&self, source: &std::path::Path, guest_path: &str) -> Result<(), String> {
        let name = source.file_name().and_then(|name| name.to_str()).ok_or("Expected a Unicode file name")?;
        let folder = copy_folder(name, guest_path)?;
        let source = source.to_str().ok_or("Expected a Unicode file path")?;
        let source = send_file_source(source);
        check_send_file(&source, folder)?;
        self.send(Control::SendFile { source, folder: folder.to_owned() })
    }
    pub fn next_event(&self) -> Option<Notice> {
        self.events.try_recv().ok()
    }
    pub fn frame(&self) -> Option<Frame> {
        self.frame.lock().ok()?.take()
    }
}

/// The host path a copy carries, with a Windows verbatim prefix taken
/// off: the helper that receives the path does not take the prefix, and
/// a verbatim UNC path keeps its leading pair of separators, so
/// `\\?\UNC\server\share\file` becomes `\\server\share\file`
/// rather than the relative `UNC\server\share\file` a plain prefix
/// strip would leave. A verbatim drive path becomes the plain drive
/// path, and any other path is carried as it is.
fn send_file_source(source: &str) -> String {
    if let Some(rest) = source.strip_prefix(r"\\?\")
        && let Some(share) = rest.get(4..)
        && rest[..4].eq_ignore_ascii_case(r"UNC\")
    {
        return format!(r"\\{share}");
    }
    source.strip_prefix(r"\\?\").unwrap_or(source).to_owned()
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
fn a_verbatim_unc_source_keeps_its_leading_separators_and_a_drive_source_its_drive() {
    assert_eq!(send_file_source(r"\\?\UNC\server\share\file.txt"), r"\\server\share\file.txt");
    assert_eq!(send_file_source(r"\\?\unc\server\share\file.txt"), r"\\server\share\file.txt");
    assert_eq!(send_file_source(r"\\?\C:\Users\me\file.txt"), r"C:\Users\me\file.txt");
    assert_eq!(send_file_source(r"\\server\share\file.txt"), r"\\server\share\file.txt");
    assert_eq!(send_file_source("/home/me/file.txt"), "/home/me/file.txt");
    // A folder that merely starts with the letters is not a UNC path.
    assert_eq!(send_file_source(r"\\?\UNCLE\file.txt"), r"UNCLE\file.txt");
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

#[test]
fn the_generic_send_refuses_what_the_clipboard_and_file_helpers_refuse() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Control>(8);
    let (_notices, events) = std::sync::mpsc::channel();
    let console = Console { tx, events, frame: Default::default() };
    // Empty, oversized and NUL-holding text is refused on the generic
    // path exactly as send_clipboard refuses it, and queues nothing.
    for text in ["".to_owned(), "x".repeat(clipboard_text_limit() + 1), "a\0b".to_owned()] {
        assert!(console.send(Control::Paste(Paste::manual(text))).is_err());
    }
    assert!(rx.try_recv().is_err());
    console.send(Control::Paste(Paste::manual("text".into()))).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Control::Paste(_))));
    // A directory, a missing file, a relative guest folder and control
    // characters are refused on the generic path as send_file refuses
    // them; a regular file into an absolute folder queues.
    let dir = std::env::temp_dir();
    let file = dir.join(format!("boxcraft-send-check-{}", std::process::id()));
    std::fs::write(&file, b"12345").unwrap();
    let source = file.to_str().unwrap().to_owned();
    for (source, folder) in [
        (dir.to_str().unwrap().to_owned(), "/tmp".to_owned()),
        ("/no/such/file".to_owned(), "/tmp".to_owned()),
        (source.clone(), "tmp".to_owned()),
        (source.clone(), "/tmp\t/evil".to_owned()),
    ] {
        assert!(console.send(Control::SendFile { source, folder }).is_err());
    }
    assert!(rx.try_recv().is_err());
    console.send(Control::SendFile { source, folder: "/tmp".into() }).unwrap();
    assert!(matches!(rx.try_recv(), Ok(Control::SendFile { .. })));
    let _ = std::fs::remove_file(&file);
    // The recipient-side check names the same refusals.
    assert!(check_clipboard_text("").is_err());
    assert!(check_send_file("/no/such/file", "/tmp").is_err());
}

#[cfg(qemu_host)]
#[path = "qemu.rs"]
pub(crate) mod qemu;

#[test]
fn each_queued_send_keeps_its_own_payload_and_a_refused_one_queues_none() {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Control>(2);
    let (_notices, events) = std::sync::mpsc::channel();
    let console = Console { tx, events, frame: Default::default() };
    let epoch = Arc::new(AtomicU64::new(0));
    // A manual send, then an automatic one before either is consumed: each
    // command carries its own text, so neither can take the other's.
    console.send_clipboard("manual".into()).unwrap();
    console.send_clipboard_automatic("automatic".into(), &epoch).unwrap();
    // The command queue is full, so this send is refused and queues nothing
    // for a later command to pick up by mistake.
    assert!(console.send_clipboard("refused".into()).is_err());
    let Control::Paste(manual) = rx.try_recv().unwrap() else { panic!("a paste") };
    let Control::Paste(automatic) = rx.try_recv().unwrap() else { panic!("a paste") };
    assert!(rx.try_recv().is_err());
    assert_eq!((manual.text(), automatic.text()), ("manual", "automatic"));
    // Hiding the console moves the epoch: the automatic send still queued
    // then is dropped by the runner, and the manual one is not.
    assert!(manual.still_wanted() && automatic.still_wanted());
    epoch.fetch_add(1, Ordering::SeqCst);
    assert!(manual.still_wanted() && !automatic.still_wanted());
}
