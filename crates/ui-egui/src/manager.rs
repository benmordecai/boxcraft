use super::*;
use crate::drives::{Request, clone_supported, snapshots_supported};
use boxcraft_engine::{boot_desktop, live_compatibility, local_label};
use craft_behavior::Proposal;
use craft_ui::contract::{ShowContainer as _, TooltipSpec};
use craft_ui::menu::{Menu, MenuBar, MenuItem, MenuTitle};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Command {
    Home,
    New,
    Settings,
    Download,
    Inspect,
    /// Review a machine or disk made elsewhere, then import a copy.
    AddExisting,
    /// Every disk and disc of the library, with what uses each and what can be deleted.
    DisksAndMedia,
    Reload,
    Remove,
    About,
    Shortcuts,
    Updates,
    Start,
    StartDisk,
    /// Start from disk as `boxcraft-cli start` does: the guest runs without a console in this window.
    StartBackground,
    Install,
    Snapshots,
    Clone,
    Export,
    Encryption,
    Forwarding,
    Shares,
    RemoteDisplay,
    RawConfig,
    Connect,
    Detach,
    Eject,
    Media,
    Console,
    /// Pause, or resume when the selected background guest is paused.
    Pause,
    Shutdown,
    /// Save the running guest's memory to its folder and stop it. The next start resumes it.
    Suspend,
    Reset,
    PowerOff,
    /// Drop a suspended guest's saved memory, after a question.
    DiscardState,
    /// Copy the host's GPU driver into a running Hyper-V guest that has a GPU partition.
    GpuDrivers,
    Reveal,
    Log,
    Captures,
    Support,
    /// The application preferences, which are not a machine's Settings.
    Preferences,
}

impl Command {
    /// Menus draw a separator wherever this changes: create, power, configure, disk, remove.
    fn group(self) -> u8 {
        use Command::*;
        match self {
            Start | StartDisk | StartBackground | Install | Connect | Console | Pause | Shutdown | Suspend | Reset
            | PowerOff | DiscardState => 1,
            Settings | Media | Eject | Forwarding | Shares | RemoteDisplay | RawConfig | GpuDrivers => 2,
            Snapshots | Clone | Export | Encryption | Reveal | Log | Captures => 3,
            Remove => 4,
            _ => 0,
        }
    }

    /// The command key plus this key: Ctrl as in the VirtualBox manager, and Command on a Mac, where
    /// the native menu item carries it.
    fn shortcut(self) -> Option<craft_keymap::Chord> {
        use craft_keymap::{Chord, Key, Mods};
        let key = match self {
            Self::New => Key::N,
            Self::Settings => Key::S,
            Self::Download => Key::D,
            Self::Inspect => Key::I,
            // The letters a VirtualBox user's hands know. The console keeps its own keys while it shows.
            Self::Pause => Key::P,
            Self::Reset => Key::T,
            Self::Clone => Key::O,
            Self::Log => Key::L,
            Self::Remove => Key::R,
            Self::Export => Key::E,
            // Where every desktop keeps its preferences.
            Self::Preferences => Key::Comma,
            Self::StartBackground => Key::B,
            // Command and A alone selects all text in a field, so adding takes Shift as well.
            Self::AddExisting => return Some(Chord::new(Mods { shift: true, ..Mods::CMD }, Key::A)),
            _ => return None,
        };
        Some(Chord::new(Mods::CMD, key))
    }

    /// The shortcut in words: Ctrl+N, or Cmd+N on a Mac. The native menu draws ⌘ itself, and
    /// BoxCraft's own font has no such glyph.
    fn shortcut_text(self) -> Option<String> {
        self.shortcut().map(|chord| chord.spoken(craft_keymap::Platform::current()))
    }
}

/// The Keyboard shortcuts page: each group's keys in this system's notation, with what they do.
/// The preferences decide whether a click on the display captures input and whether a reset asks first.
pub(super) fn shortcuts(
    preferences: &boxcraft_engine::Preferences,
) -> Vec<(&'static str, Vec<(String, &'static str)>)> {
    let key = |command: Command| command.shortcut_text().unwrap_or_default();
    let host = |keys: &str| super::commands::host_keys(keys);
    vec![
        (
            "Manager",
            vec![
                (key(Command::New), "New machine"),
                (key(Command::Settings), "Settings of the selected machine"),
                (key(Command::Download), "Download an ISO"),
                (key(Command::Inspect), "Inspect an appliance"),
                (key(Command::AddExisting), "Add an existing machine or disk"),
                (key(Command::Export), "Export the selected powered-off machine"),
                (key(Command::Preferences), "BoxCraft preferences"),
            ],
        ),
        (
            "Selected machine",
            vec![
                ("Double-click".into(), "Start it, or open its console"),
                (key(Command::Clone), "Clone"),
                (key(Command::Log), "Troubleshooting log"),
                (key(Command::Remove), "Remove, after a question"),
                (key(Command::Pause), "Pause or resume, while it runs in the background"),
                (
                    key(Command::Reset),
                    if preferences.confirmations.reset { "Reset, after a question" } else { "Reset" },
                ),
                (key(Command::StartBackground), "Start from its disk in the background, without its console"),
            ],
        ),
        (
            "Console",
            vec![
                (
                    host(if preferences.console.capture_on_click { "Click or Ctrl+G" } else { "Ctrl+G" }),
                    "Send input to the guest",
                ),
                (host("Ctrl+Alt"), "Release input"),
                ("F10".into(), "Console menus"),
                ("F11".into(), "Full screen"),
            ],
        ),
    ]
}

#[test]
fn manager_shortcuts_use_the_command_key_of_each_system() {
    use craft_keymap::Platform;
    let new = Command::New.shortcut().unwrap();
    assert_eq!(new.display(Platform::Mac), "⌘N");
    assert_eq!(new.spoken(Platform::Mac), "Cmd+N");
    assert_eq!(new.spoken(Platform::Linux), "Ctrl+N");
    assert_eq!(new.spoken(Platform::Windows), "Ctrl+N");
    // egui's command modifier is Ctrl on Linux and Windows and Command on a Mac.
    assert_eq!(new.to_egui_shortcut(), egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::N));
    // The modifiers egui reports for that key on this system reach the shortcut.
    let held = if cfg!(target_os = "macos") { egui::Modifiers::MAC_CMD } else { egui::Modifiers::CTRL };
    assert!((held | egui::Modifiers::COMMAND).matches_logically(new.to_egui_shortcut().modifiers));
    let keys: Vec<_> = [Command::New, Command::Settings, Command::Download, Command::Inspect]
        .into_iter()
        .map(|command| command.shortcut().unwrap().key)
        .collect();
    assert_eq!(keys, [craft_keymap::Key::N, craft_keymap::Key::S, craft_keymap::Key::D, craft_keymap::Key::I]);
    // The machine keys a VirtualBox user expects: pause, reset, clone, log and remove.
    for (command, key) in [
        (Command::Pause, craft_keymap::Key::P),
        (Command::Reset, craft_keymap::Key::T),
        (Command::Clone, craft_keymap::Key::O),
        (Command::Log, craft_keymap::Key::L),
        (Command::Remove, craft_keymap::Key::R),
    ] {
        assert_eq!(command.shortcut(), Some(craft_keymap::Chord::new(craft_keymap::Mods::CMD, key)), "{command:?}");
    }
    // One key runs one command, and cutting power has no key.
    let all = ToolbarState::default().machine_items();
    let mut keys: Vec<_> = all.iter().filter_map(|item| item.2.shortcut()).map(|chord| chord.key).collect();
    keys.extend([Command::Download, Command::Inspect].map(|command| command.shortcut().unwrap().key));
    let count = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), count, "{keys:?}");
    assert_eq!(Command::PowerOff.shortcut(), None);
    // Export's letter is among the keys just counted. Adding keeps Shift, so select-all still works in a text field.
    assert_eq!(Command::Export.shortcut().map(|chord| chord.mods), Some(craft_keymap::Mods::CMD));
    let add = Command::AddExisting.shortcut().unwrap();
    assert!(add.mods.cmd && add.mods.shift && add.key == craft_keymap::Key::A);
    assert_eq!(add.spoken(Platform::Linux), "Ctrl+Shift+A");
    // The shortcuts page names every key in this system's notation, and no row is left without one.
    let preferences = boxcraft_engine::Preferences::default();
    let rows: Vec<_> = shortcuts(&preferences).into_iter().flat_map(|(_, rows)| rows).collect();
    let new = if cfg!(target_os = "macos") { "Cmd+N" } else { "Ctrl+N" };
    assert!(rows.iter().any(|(keys, what)| keys == new && *what == "New machine"), "{rows:?}");
    assert!(rows.iter().all(|(keys, _)| !keys.is_empty()), "{rows:?}");
}

pub(super) struct MachineMenuRequest {
    id: MachineId,
    pick: MenuPick,
}

enum MenuPick {
    Command(Command),
    /// Empty for no group.
    Group(String),
    Favorite(bool),
}

#[derive(Clone, Copy, Default)]
#[cfg_attr(target_os = "macos", derive(craft_ui::contract::MemoProps))]
struct ToolbarState {
    nightly: bool,
    available: bool,
    idle: bool,
    background: bool,
    disk: bool,
    media: bool,
    console: bool,
    start: bool,
    manage: bool,
    snapshots: bool,
    /// The engine of this machine's disk copies it into a clone.
    clone: bool,
    /// A start from this machine's disk can open a remote display on this computer.
    remote_display: bool,
    /// This machine's guest runs outside this window and takes power requests from here.
    connect: bool,
    /// That guest has a console this window can open.
    reconnect: bool,
    paused: bool,
    /// This machine's guest runs in this window's console.
    running: bool,
    /// The machine is off with its memory saved. Starting it resumes.
    suspended: bool,
    /// This host forwards ports for this machine: QEMU runs its disk.
    forwarding: bool,
    /// The machine's disk belongs to the host's own engine. Started in the background, its guest has
    /// no console this window can open.
    no_console: bool,
    /// A macOS guest with no disk yet. Apple's restore image installs it, never an ISO.
    macos: bool,
}

impl ToolbarState {
    fn boot_action(self, persistent_host: bool) -> Option<(&'static str, Command, bool)> {
        if self.suspended {
            Some(("Resume", Command::StartDisk, self.start && persistent_host))
        } else if self.macos {
            Some((MACOS_INSTALL, Command::Install, self.manage))
        } else if self.disk && self.media && persistent_host {
            Some(("Boot installer…", Command::Install, self.start))
        } else if self.disk {
            Some(("Start VM", Command::StartDisk, self.start && persistent_host))
        } else if self.media {
            Some(("Start from ISO", Command::Start, self.start))
        } else {
            None
        }
    }

    /// Settings and the configuration page open on a powered-off machine, and on a running one with only what
    /// the engine lets a running guest change editable.
    fn settings(self) -> bool {
        self.idle || self.running || self.connect || (self.available && self.background)
    }

    fn machine_items(self) -> Vec<(&'static str, &'static str, Command, bool)> {
        let settings = self.settings();
        use Command::*;
        let Self {
            nightly: _,
            available,
            idle,
            background,
            disk,
            media,
            console,
            start,
            manage,
            snapshots,
            clone,
            connect,
            reconnect,
            paused,
            running,
            suspended,
            forwarding,
            no_console,
            remote_display,
            macos,
        } = self;
        [
            ("boxcraft.new", "New…", New, available),
            ("boxcraft.start-live", "Start from ISO", Start, start && media && !disk && !macos),
            (
                "boxcraft.start-disk",
                if suspended { "Resume VM" } else { "Start VM" },
                StartDisk,
                start && disk && MANAGED_DISK_HOST,
            ),
            // Listed on every host. Where no guest outlives its console the item is off and says why.
            (
                "boxcraft.start-background",
                match (suspended, no_console) {
                    (true, _) => "Resume in background",
                    (false, false) => "Start in background",
                    // Said in the choice itself: the system menu and a row's menu show no caption.
                    (false, true) => "Start in background (no console)",
                },
                StartBackground,
                start && disk && BACKGROUND_HOST,
            ),
            (
                "boxcraft.install",
                if disk {
                    "Boot installer…"
                } else if macos {
                    MACOS_INSTALL
                } else if media {
                    "Install OS…"
                } else {
                    "Create disk…"
                },
                Install,
                manage && (!disk || media) && !suspended,
            ),
            ("boxcraft.connect", "Reconnect", Connect, reconnect),
            ("boxcraft.console", "Show console", Console, console),
            ("boxcraft.pause", if paused { "Resume" } else { "Pause" }, Pause, connect),
            // A paused guest cannot answer the ACPI button.
            ("boxcraft.shutdown", "Shut down", Shutdown, connect && !paused),
            // The engine saves the memory of a QEMU disk guest and says why for any other.
            ("boxcraft.suspend", "Suspend", Suspend, (connect || running) && disk),
            ("boxcraft.reset", "Reset…", Reset, connect),
            ("boxcraft.power-off", "Power off…", PowerOff, connect || running),
            ("boxcraft.discard-state", "Discard saved state…", DiscardState, idle && suspended),
            ("boxcraft.settings", "Settings…", Settings, settings),
            ("boxcraft.media", "Choose ISO…", Media, idle && !macos),
            ("boxcraft.eject", "Clear ISO", Eject, idle && media),
            ("boxcraft.forwarding", "Port forwarding…", Forwarding, idle && forwarding),
            ("boxcraft.shares", "Shared folders…", Shares, idle && SHARES_HOST),
            // Works on a running guest too. Only QEMU on Linux and on a Mac has one, so other hosts do not list it.
            ("boxcraft.remote-display", "Remote display…", RemoteDisplay, available && disk && remote_display),
            ("boxcraft.raw-config", "Configuration…", RawConfig, settings),
            // Only Hyper-V has GPU partitions. The engine says so when the machine has none.
            ("boxcraft.gpu-drivers", "Copy GPU driver to guest", GpuDrivers, running && disk && HYPERV_MANAGED_HOST),
            ("boxcraft.snapshots", "Snapshots…", Snapshots, (manage || connect) && snapshots),
            ("boxcraft.clone", "Clone…", Clone, manage && disk && clone),
            // Any powered-off machine with a disk. The engine says which disks and firmware it exports.
            ("boxcraft.export", "Export…", Export, idle && disk),
            ("boxcraft.encryption", "Disk encryption…", Encryption, manage && PERSISTENT_HOST),
            ("boxcraft.reveal", "Show disk folder", Reveal, available && disk),
            ("boxcraft.captures", "Traffic captures…", Captures, available && disk && PERSISTENT_HOST),
            ("boxcraft.log", "Troubleshooting log…", Log, available && disk && PERSISTENT_HOST),
            // In every state. A running guest is powered off first, after its own question.
            ("boxcraft.remove", "Remove…", Remove, idle || running || (available && background)),
        ]
        .into_iter()
        .filter(|item| match item.2 {
            Captures => PERSISTENT_HOST,
            RemoteDisplay => PERSISTENT_HOST || APPLE_MANAGED_HOST,
            GpuDrivers => HYPERV_MANAGED_HOST,
            _ => true,
        })
        .collect()
    }

    /// Why a machine command is off, where one sentence says it for certain. Shown on the disabled control.
    fn unavailable(self, command: Command) -> Option<&'static str> {
        use Command::*;
        let Self { available, idle, background, disk, media, connect, running, .. } = self;
        let live = background || running || connect;
        Some(match command {
            _ if !available => "Close the open page or wait for the current task first.",
            Home | Download | Inspect | AddExisting | DisksAndMedia | Reload | About | Updates | Support | Detach
            | Preferences => {
                return None;
            }
            Pause | Shutdown | Reset | Connect if running => "This guest runs in this window. Use its console.",
            Pause | Shutdown | Reset | PowerOff | Connect if !live => "Select a machine that runs in the background.",
            Console if !self.console => "No guest runs in this window.",
            Reveal | Log | Captures | RemoteDisplay if !disk => "Select a machine that has a disk.",
            Remove if !idle && !live => "Select a machine first.",
            // These work on a running machine too, or depend on more than this state knows.
            New | Pause | Shutdown | Reset | PowerOff | Connect | Console => return None,
            Reveal | Log | Captures | RemoteDisplay | Remove | Snapshots => return None,
            Settings | RawConfig if self.settings() => return None,
            Suspend if !live => "Select a machine that is running.",
            Suspend if !disk => "Only a guest that runs from a disk can be suspended.",
            Suspend => return None,
            GpuDrivers if !running => "Start the machine from disk in this window first.",
            GpuDrivers => return None,
            DiscardState if !self.suspended => "This machine has no saved state.",
            StartBackground if running => {
                "This guest runs in this window. Where its console can be detached, Detach console leaves it running in the background."
            }
            StartBackground if live => "This machine already runs in the background.",
            _ if live => "Power off the machine first.",
            _ if !idle => "Select a powered-off machine first.",
            StartBackground if !BACKGROUND_HOST => NO_BACKGROUND_HOST,
            // A live session is drawn by this window and ends with it.
            StartBackground if !disk && media => {
                "A live ISO session runs only in this window's console. Only a machine with a disk starts in the background."
            }
            Start | Media if self.macos => MACOS_NO_ISO,
            Start if !media && !disk => "Choose an ISO first.",
            Eject if !media => "No ISO is chosen.",
            StartDisk | StartBackground | Clone | Export if !disk => "Create the machine's disk first.",
            // A Mac has two engines, and only the machine's own says what its disk can do.
            Clone if APPLE_MANAGED_HOST && !self.clone => "A disk of Apple Virtualization cannot be cloned.",
            _ => return None,
        })
    }

    /// What a double click on the row runs: the console of a guest that has one, else the start action.
    fn primary(self) -> Option<Command> {
        if self.console {
            Some(Command::Console)
        } else if self.reconnect {
            Some(Command::Connect)
        } else if self.connect {
            // A background guest with no console this window can open: nothing to show.
            None
        } else {
            self.boot_action(MANAGED_DISK_HOST).and_then(|(_, command, enabled)| enabled.then_some(command))
        }
    }

    fn context_items(self) -> impl Iterator<Item = (&'static str, Command)> {
        self.machine_items()
            .into_iter()
            .filter_map(|(_, label, command, enabled)| (enabled && command != Command::New).then_some((label, command)))
    }

    /// The row menu: every available action, and the ones people look for there shown off with the
    /// reason, so Export on a running machine says to power it off instead of being missing.
    fn context_menu_items(self) -> impl Iterator<Item = (&'static str, Command, Option<&'static str>)> {
        self.machine_items().into_iter().filter_map(move |(_, label, command, enabled)| match command {
            Command::New => None,
            _ if enabled => Some((label, command, None)),
            Command::Settings | Command::Snapshots | Command::Clone | Command::Export => {
                self.unavailable(command).map(|why| (label, command, Some(why)))
            }
            _ => None,
        })
    }
}

/// Shown for a guest that runs outside this window and has no console to open, as a detached Apple guest.
/// The start action of a macOS guest with no disk: it opens the review of Apple's restore image.
const MACOS_INSTALL: &str = "Install macOS…";
const MACOS_INSTALL_NOTE: &str =
    "Install macOS… creates this machine's disk and installs macOS on it from Apple's restore image.";
const MACOS_NO_ISO: &str = "A macOS guest installs from Apple's restore image, not an ISO. Use Install macOS….";
const NO_CONSOLE: &str = "This guest runs in the background without a console this window can open. Its power buttons work from here and the preview shows its screen. To use it in this window, shut it down and start it here.";
/// Why no machine starts in the background on a host where a guest ends with its console.
const NO_BACKGROUND_HOST: &str =
    "On this computer a guest runs only while its console is open, so it cannot start in the background.";
/// Said beside the choice, before it is taken, for a disk of the host's own engine.
const BACKGROUND_NO_CONSOLE: &str = "Start in background runs this machine without a console. Its disk uses Apple Virtualization, so this window then shows its screen as a preview and sends power requests, but cannot open its console until the guest is shut down and started with Start VM. A QEMU disk guest can be reconnected instead.";
/// The same for a QEMU disk, which keeps a console that can be opened later.
const BACKGROUND_RECONNECT: &str = "Start in background runs this machine without opening its console. It appears as In background, and Reconnect opens its console later.";
/// Shown for a guest that lives inside this window's console, as an Apple guest or a live session started here.
const NO_DETACH: &str = "This guest cannot be detached: it runs only while this window is open. Other machines can start while it runs, and each keeps its own console here.";

impl Desktop {
    pub(super) fn start_selected_live(&mut self) {
        self.execute(Command::Start);
    }

    /// Leave the configuration page for the place that changes a setting, as its menu item opens it.
    pub(super) fn open_owner(&mut self, place: boxcraft_engine::Place) {
        use boxcraft_engine::Place;
        self.page = None;
        self.execute(match place {
            Place::Forwarding => Command::Forwarding,
            Place::Shares => Command::Shares,
            Place::RemoteDisplay => Command::RemoteDisplay,
            _ => Command::Settings,
        });
        if let Some(editor) = &mut self.editor {
            editor.open_on(place);
        }
    }

    /// Open a page of its own from Settings, as its Machine menu item does. Settings stays open under it.
    pub(super) fn open_linked(&mut self, page: crate::editor::Linked) {
        self.execute(Self::linked_command(page));
    }

    fn linked_command(page: crate::editor::Linked) -> Command {
        use crate::editor::Linked;
        match page {
            Linked::Forwarding => Command::Forwarding,
            Linked::Shares => Command::Shares,
            Linked::RemoteDisplay => Command::RemoteDisplay,
            Linked::Snapshots => Command::Snapshots,
            Linked::Encryption => Command::Encryption,
        }
    }

    /// Read again what Settings shows of the pages it links to: when it opens, and when one of them saves or closes.
    pub(super) fn refresh_settings(&mut self, id: MachineId) {
        use crate::editor::Linked;
        if self.editor.as_ref().is_none_or(|editor| editor.id != Some(id)) {
            return;
        }
        // The Machine menu's own rules for a powered-off machine, as if Settings were not in front of it.
        let offered = self.toolbar_state_for(Some(id), true).machine_items();
        let open = [Linked::Forwarding, Linked::Shares, Linked::RemoteDisplay, Linked::Snapshots, Linked::Encryption]
            .into_iter()
            .filter(|page| {
                let command = Self::linked_command(*page);
                offered.iter().any(|item| item.2 == command && item.3)
            })
            .collect();
        let encrypted = (PERSISTENT_HOST && self.manager.get(id).is_ok_and(|machine| machine.disk.is_some()))
            .then(|| self.manager.disk_encrypted(id).ok())
            .flatten();
        if let (Some(editor), Ok(machine)) = (&mut self.editor, self.manager.get(id)) {
            editor.refresh(machine, encrypted, open, self.manager.forwarding(id));
        }
    }

    fn execute(&mut self, cmd: Command) {
        let selected = self.selection;
        self.about = false;
        self.preferences.open = false;
        self.shortcuts = false;
        self.support = None;
        self.preview = None;
        self.confirm_remove = false;
        self.confirm_delete_files = None;
        self.confirm_power = None;
        self.files = None;
        self.message.clear();
        match cmd {
            Command::DisksAndMedia => self.open_media_library(),
            Command::New => self.editor = Some(Editor::new(None, self.new_machine())),
            Command::Preferences => self.open_preferences(),
            Command::Download => self.catalog = Some(Default::default()),
            Command::Inspect => self.dialogs.ask(
                FileDialog::open().title("Inspect a virtual appliance").filter("Virtual appliance", &["ova", "ovf"]),
                Pick::Appliance,
            ),
            Command::AddExisting => self.dialogs.ask(crate::existing::dialog(), Pick::Existing),
            Command::Export => {
                if selected.is_some() {
                    self.page = Some(drives::Page::Export(Default::default()));
                }
            }
            Command::Home => self.select(None),
            Command::Reload => self.reload(),
            Command::About => self.about = true,
            Command::Shortcuts => {
                self.about = true;
                self.shortcuts = true;
            }
            Command::Updates => self.updates.check_now(),
            Command::Support => self.show_support(selected),
            Command::Remove => {
                self.confirm_remove = true;
                self.focus_question = true;
            }
            Command::Console => {
                if let Some(id) = selected {
                    self.front(id);
                }
                if let Some(r) = &mut self.session {
                    r.visible = r.session.console().is_some()
                }
            }
            Command::Settings => {
                if let Some(id) = selected
                    && let Ok(m) = self.manager.get(id)
                {
                    let mut editor = Editor::new(Some(id), m.config.clone());
                    editor.fixed_disk = m.disk.is_some();
                    editor.running = self.guest(id).is_some() || self.background.contains(&id);
                    editor.qemu_disk = self.manager.disk_engine(id) == Some(boxcraft_engine::DiskEngine::Qemu);
                    editor.runs_on_qemu = self.manager.runs_on_qemu(id);
                    editor.no_serial_port = self.manager.serial_port(id).err();
                    editor.no_data_disks = self.manager.data_disks(id).err();
                    editor.no_floppy = self.manager.floppy_drive(id).err();
                    editor.no_remote_display = self.manager.remote_display_offered(id).err();
                    editor.kept_disc = self.manager.kept_disc(id).is_ok();
                    editor.disk_usage = self.manager.disk_usage(id).ok();
                    editor.iso = self.media.get(&id).cloned();
                    editor.floppy =
                        self.manager.floppy(id).ok().flatten().map(|floppy| (floppy.image, floppy.writable));
                    editor.data_disks = m.data_disks.clone();
                    editor.data_disk_limit = m.data_disk_limit();
                    self.editor = Some(editor);
                    self.refresh_settings(id);
                }
            }
            Command::Media => self.choose_iso(selected),
            Command::Reveal => {
                if let Some(dir) = selected.and_then(|id| self.manager.disk_dir(id).ok()) {
                    self.reveal(dir);
                }
            }
            Command::Log => {
                if let Some(id) = selected {
                    self.page = Some(drives::Page::Log(self.manager.launch_log(id)));
                }
            }
            Command::Captures => {
                if let Some(id) = selected {
                    self.page = Some(drives::Page::Captures(self.manager.captures(id), None));
                }
            }
            Command::Pause | Command::Shutdown => {
                let Some(id) = selected else { return };
                let action = match cmd {
                    Command::Shutdown => Control::Shutdown,
                    _ if self.paused(id) => Control::Resume,
                    _ => Control::Pause,
                };
                self.begin(id, Request::Power(action));
            }
            Command::Suspend => {
                if let Some(id) = selected {
                    self.begin(id, Request::Suspend);
                }
            }
            Command::GpuDrivers => {
                if let Some(id) = selected {
                    self.begin(id, Request::GpuDrivers);
                }
            }
            // Cutting the power of a suspended guest is dropping its saved memory. The question comes first.
            Command::DiscardState => self.confirm_power = Some(Control::PowerOff),
            // Asked first, unless the preferences turned that question off.
            Command::Reset => self.power_request(Control::Reset),
            Command::PowerOff => match self.session.as_mut().filter(|r| Some(r.id) == selected) {
                // The console asks before it cuts power, so the question is the same from either place.
                Some(running) => running.power_off(),
                None => self.power_request(Control::PowerOff),
            },
            Command::Forwarding => {
                if let Some(id) = selected
                    && let Ok(m) = self.manager.get(id)
                {
                    self.page = Some(drives::Page::Forwarding(network::Rules::new(&m.forwards)));
                }
            }
            Command::Shares => {
                if let Some(id) = selected
                    && let Ok(m) = self.manager.get(id)
                {
                    self.page = Some(drives::Page::Shares(shares::Folders::new(
                        &m.shares,
                        self.manager.shares_over_virtiofs(id),
                    )));
                }
            }
            Command::RemoteDisplay => {
                if let Some(id) = selected
                    && let Ok(m) = self.manager.get(id)
                {
                    let listening = self.manager.remote_display(id).ok().flatten();
                    let page = crate::remote_display::Page::new(m, self.manager.is_running(id), listening);
                    self.page = Some(drives::Page::RemoteDisplay(page));
                }
            }
            Command::RawConfig => {
                if let Some(id) = selected {
                    match crate::raw::Raw::new(&self.manager, id) {
                        Ok(raw) => self.page = Some(drives::Page::Raw(raw)),
                        Err(error) => self.message = error,
                    }
                }
            }
            Command::Clone => {
                if let Some(id) = selected
                    && let Ok(m) = self.manager.get(id)
                {
                    let prefix: String = m.config.name.chars().take(75).collect();
                    self.page = Some(drives::Page::Clone(format!("{prefix} copy")));
                }
            }
            Command::Encryption => {
                if let Some(id) = selected {
                    match self.manager.disk_encrypted(id) {
                        Ok(encrypted) => {
                            self.page = Some(drives::Page::Encryption(crate::encryption::Form::new(encrypted)))
                        }
                        Err(error) => self.message = error,
                    }
                }
            }
            Command::Detach => {
                if let Some(active) = &self.session
                    && active.session.persistent()
                {
                    self.background.insert(active.id);
                    self.outside.reconnectable.insert(active.id);
                    self.session = None;
                    self.next_probe = None;
                    self.message = "Console detached. Reconnect from the machine list.".into();
                }
            }
            Command::Install
            | Command::Snapshots
            | Command::StartDisk
            | Command::StartBackground
            | Command::Connect
            | Command::Eject => {
                let Some(id) = selected else { return };
                match cmd {
                    Command::Install => self.review(id),
                    Command::Snapshots => self.begin(id, Request::List),
                    Command::StartDisk => self.begin(
                        id,
                        Request::Start {
                            installer: None,
                            devices: self.selected_devices.clone(),
                            engine: Default::default(),
                        },
                    ),
                    Command::StartBackground => {
                        self.begin(id, Request::StartBackground { devices: self.selected_devices.clone() })
                    }
                    Command::Connect => self.begin(id, Request::Connect),
                    Command::Eject => {
                        self.message = "ISO selection cleared.".into();
                        self.set_media(id, None);
                    }
                    _ => unreachable!(),
                }
            }
            Command::Start => {
                if let Some(id) = selected
                    && let Ok(m) = self.manager.get(id)
                {
                    if !BACKGROUND_HOST && self.session.is_some() {
                        return;
                    }
                    let Some(path) = self.media.get(&id) else {
                        self.choose_iso(Some(id));
                        return;
                    };
                    if m.disk.is_some() {
                        if MANAGED_DISK_HOST {
                            self.review(id);
                        } else {
                            self.message = "This host cannot boot a VM with a writable disk yet.".into();
                        }
                        return;
                    }
                    match boot_desktop(&m.config, path, &self.selected_devices) {
                        Ok(s) => {
                            let running = Running::new(id, m.config.name.clone(), s);
                            // The guest that was in front keeps running behind this one.
                            self.set_aside();
                            self.session = Some(running);
                            self.selected_devices = Default::default();
                            self.devices = None;
                        }
                        Err(e) => self.message = e,
                    }
                }
            }
        }
    }

    fn toolbar_state(&self, available: bool) -> ToolbarState {
        self.toolbar_state_for(self.selection, available)
    }

    fn toolbar_state_for(&self, selection: Option<MachineId>, available: bool) -> ToolbarState {
        // A page about the whole library shows no machine, so none of the machine commands act on one.
        let selected = available
            && selection.is_some()
            && self.preview.is_none()
            && self.files.is_none()
            && !self.about
            && !self.preferences.open;
        let guest = selection.and_then(|id| self.guest(id));
        let active = guest.is_some();
        let machine = selection.and_then(|id| self.manager.get(id).ok());
        let background = selection.is_some_and(|id| self.background.contains(&id));
        let disk = machine.is_some_and(|m| m.disk.is_some());
        let idle = selected && !active && !background;
        let media = selection.is_some_and(|id| self.media.contains_key(&id));
        // Where the window holds several guests, the console is the selected machine's own.
        let shown = if BACKGROUND_HOST { guest } else { self.session.as_ref() };
        let console = available && shown.is_some_and(|r| r.session.console().is_some());
        let reach = crate::guests::Reach {
            several: BACKGROUND_HOST,
            session: self.session.is_some(),
            outside: background,
            openable: selection.is_some_and(|id| self.outside.reconnectable.contains(&id)),
        };
        // Only a host whose window holds one guest at a time makes the others wait for it.
        let held = reach.held();
        let start = idle && !held && matches!(self.host.status, Status::Available { .. } | Status::NativeReady);
        // An x86 machine on a Mac has QEMU's emulation or nothing: without QEMU no engine takes its disk.
        let engine = selection.and_then(|id| self.manager.disk_engine(id));
        let no_engine =
            machine.is_some_and(|m| boxcraft_engine::emulates(&m.config)) && boxcraft_engine::find_qemu().is_err();
        let manage = idle && !held && MANAGED_DISK_HOST && !no_engine;
        // A guest that runs outside this window takes power requests. Only a QEMU session has a console to open.
        let connect = selected && reach.controls();
        let reconnect = selected && reach.reconnect();
        ToolbarState {
            nightly: self.nightly.is_some(),
            available,
            idle,
            background,
            disk,
            media,
            console,
            start,
            manage,
            connect,
            reconnect,
            paused: connect && selection.is_some_and(|id| self.paused(id)),
            running: selected && guest.is_some_and(|r| r.session.console().is_some()),
            suspended: idle && selection.is_some_and(|id| self.suspended.contains(&id)),
            // Not QEMU's: Apple's framework here. Only a QEMU session has a console to open later.
            no_console: engine.is_some_and(|engine| engine != boxcraft_engine::DiskEngine::Qemu),
            macos: APPLE_MANAGED_HOST
                && machine.is_some_and(|m| boxcraft_engine::is_macos(&m.config) && m.disk.is_none()),
            snapshots: machine.is_some_and(|m| snapshots_supported(m, engine)),
            clone: clone_supported(engine),
            forwarding: selection.is_some_and(|id| self.manager.forwarding(id).is_ok()),
            remote_display: selection.is_some_and(|id| self.manager.remote_display_offered(id).is_ok()),
        }
    }

    fn context_state(&self, id: MachineId) -> ToolbarState {
        let available = !self.busy()
            && self.editor.is_none()
            && self.catalog.is_none()
            && self.preview.is_none()
            && !self.about
            && self.files.is_none()
            && !self.preferences.open
            && !self.dialogs.is_open()
            && self.dialogs.queued() == 0
            && self.manager.get(id).is_ok();
        let mut state = self.toolbar_state_for(Some(id), available);
        state.console &= self.guest(id).is_some();
        state
    }

    pub(super) fn machine_context_menu(
        &self,
        ui: &mut Ui,
        machine: &boxcraft_engine::Machine,
        groups: &[&str],
        response: &egui::Response,
    ) -> Option<MachineMenuRequest> {
        let (id, cfg) = (machine.id, &machine.config);
        let name = &cfg.name;
        let state = self.context_state(id);
        state.context_items().next()?;
        let mut picked = None;
        Menu::context(format!("{name} actions"), response).id_salt(id.as_u128()).show(ui, |ui, _| {
            let mut last = None;
            for (label, command, why) in state.context_menu_items() {
                if last.is_some_and(|group| group != command.group()) {
                    Divider::horizontal().show(ui);
                }
                last = Some(command.group());
                let item = MenuItem::new(label);
                let item = match why {
                    Some(why) => item.disabled_reason(why),
                    None => item,
                };
                if item.show(ui).ran && why.is_none() {
                    picked = Some(MenuPick::Command(command));
                }
            }
            Divider::horizontal().show(ui);
            let favorite = if cfg.favorite { "Remove from favorites" } else { "Add to favorites" };
            if MenuItem::new(favorite).show(ui).ran {
                picked = Some(MenuPick::Favorite(!cfg.favorite));
            }
            // A new group starts in Settings, General. This menu only moves between existing ones.
            let others = groups.iter().filter(|group| **group != cfg.group);
            let none = (!cfg.group.is_empty()).then(|| ("Remove from group".to_owned(), ""));
            for (label, group) in others.map(|group| (format!("Move to {group}"), *group)).chain(none) {
                if MenuItem::new(label).show(ui).ran {
                    picked = Some(MenuPick::Group(group.to_owned()));
                }
            }
        });
        picked.map(|pick| MachineMenuRequest { id, pick })
    }

    /// A double click on a row starts that machine or opens its console, as its primary button does.
    pub(super) fn machine_double_click(&self, id: MachineId) -> Option<MachineMenuRequest> {
        let command = self.context_state(id).primary()?;
        Some(MachineMenuRequest { id, pick: MenuPick::Command(command) })
    }

    pub(super) fn run_machine_context(&mut self, request: MachineMenuRequest) {
        // The menu is bound to the row, not whichever machine happened to be selected.
        // Recheck the target and what it can do before touching selection or opening a dialog.
        let command = match request.pick {
            MenuPick::Command(command) => command,
            MenuPick::Group(group) => return self.organize(request.id, Some(group), None),
            MenuPick::Favorite(favorite) => return self.organize(request.id, None, Some(favorite)),
        };
        if !self.context_state(request.id).context_items().any(|(_, cmd)| cmd == command) {
            return;
        }
        if self.selection != Some(request.id) {
            self.select(Some(request.id));
        }
        self.execute(command);
    }

    /// Group and favorite are labels in the inventory. Changing them never opens the disk.
    fn organize(&mut self, id: MachineId, group: Option<String>, favorite: Option<bool>) {
        if let Err(error) = self.manager.organize(id, group, favorite) {
            self.message = error.to_string();
        }
    }

    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        use Command::*;
        let state = self.toolbar_state(!self.busy());
        let ToolbarState { available, idle, background, console, reconnect, .. } = state;
        let (primary_label, primary_action, primary_enabled) = if console {
            ("Show console", Console, true)
        } else if background {
            ("Reconnect", Connect, reconnect)
        } else {
            state.boot_action(MANAGED_DISK_HOST).unwrap_or(("Start from ISO", Start, false))
        };
        let pick = std::cell::Cell::new(None);
        // A command key is the manager's only while nothing else has the keys: not an open menu, not a dialog,
        // and not a text field, where Ctrl+P or Ctrl+R pressed by habit must not pause or remove a machine.
        let keys_free =
            !craft_ui::menu::bar::is_open(ui.ctx()) && !ui.ctx().text_edit_focused() && !self.dialogs.is_open();
        let show_window_menu = {
            #[cfg(target_os = "macos")]
            {
                self.native_menu.is_none()
            }
            #[cfg(not(target_os = "macos"))]
            {
                true
            }
        };
        if show_window_menu {
            let item = |ui: &mut Ui, label: &'static str, cmd: Command, enabled: bool| {
                let mut item = MenuItem::new(label).enabled(enabled);
                if let Some(chord) = cmd.shortcut_text() {
                    item = item.shortcut(chord);
                }
                if let Some(reason) = state.unavailable(cmd).filter(|_| !enabled) {
                    item = item.tooltip(TooltipSpec::new(label).disabled_text(reason));
                }
                if item.show(ui).ran {
                    pick.set(Some(cmd))
                }
            };
            ui.horizontal(|ui| {
                ui.add_space(8.);
                MenuBar::new(
                    "Main menu",
                    vec![
                        MenuTitle::new("&File", |ui| {
                            item(ui, "Get started", Home, available);
                            Divider::horizontal().show(ui);
                            item(ui, "Download ISO…", Download, available);
                            item(ui, "Inspect appliance…", Inspect, available);
                            item(ui, "Add existing machine or disk…", AddExisting, available);
                            item(ui, "Disks and media…", DisksAndMedia, available);
                            item(ui, "Reload library", Reload, available);
                            Divider::horizontal().show(ui);
                            item(ui, "Preferences…", Preferences, available);
                        }),
                        MenuTitle::new("&Machine", |ui| {
                            let mut last = None;
                            for (_, label, command, enabled) in state.machine_items() {
                                if last.is_some_and(|group| group != command.group()) {
                                    Divider::horizontal().show(ui);
                                }
                                last = Some(command.group());
                                item(ui, label, command, enabled);
                            }
                        }),
                        MenuTitle::new("&Help", |ui| {
                            let about_label = if state.nightly { "About BoxCraft Nightly" } else { "About BoxCraft" };
                            item(ui, about_label, About, available);
                            item(ui, "Keyboard shortcuts", Shortcuts, available);
                            item(ui, "Check for Updates…", Updates, available);
                            item(ui, "Support bundle…", Support, available);
                        }),
                    ],
                )
                .show(ui);
            });
            Divider::horizontal().show(ui);
        }
        ui.horizontal_wrapped(|ui| {
            let width = ui.available_width();
            ui.add_space(7.);
            for (name, icon, cmd, enabled) in [
                ("New", "plus", New, available),
                ("Download ISO", "arrow_line_down", Download, available),
                ("Inspect appliance", "file_text", Inspect, available),
                ("Settings", "settings", Settings, idle),
                ("Choose ISO", "folder_open", Media, idle && !state.macos),
            ] {
                let mut button = Button::new(name).icon(IconId::new(icon)).variant(Variant::GHOST).enabled(enabled);
                // A control that is off says why when pointed at.
                let why = state.unavailable(cmd).filter(|_| !enabled);
                if let Some(reason) = why {
                    button = button.tooltip(TooltipSpec::new(name).disabled_text(reason));
                }
                let compact = if matches!(cmd, Download) {
                    // Measure the full label with the live theme, not the total toolbar width.
                    // Under pressure, show the icon with the same accessible name and tooltip.
                    button.measure_in(ui, Proposal::Ideal).x > ui.available_size_before_wrap().x
                } else {
                    width
                        < match cmd {
                            Inspect => 900.,
                            Settings | Media => 620.,
                            _ => 470.,
                        }
                };
                let clicked = if compact {
                    craft_ui::buttons::IconButton::new(IconId::new(icon))
                        .label(name)
                        .tooltip(TooltipSpec::new(name).disabled_text(why.unwrap_or(name)))
                        .variant(Variant::GHOST)
                        .enabled(enabled)
                        .show(ui)
                        .clicked()
                } else {
                    button.show(ui).clicked()
                };
                let pressed = enabled
                    && keys_free
                    && cmd
                        .shortcut()
                        .is_some_and(|chord| ui.input_mut(|i| i.consume_shortcut(&chord.to_egui_shortcut())));
                if clicked || pressed {
                    pick.set(Some(cmd))
                }
            }
            let mut primary = Button::new(primary_label)
                .icon(IconId::new("play_filled"))
                .variant(Variant::PRIMARY)
                .enabled(primary_enabled);
            if let Some(reason) = state.unavailable(primary_action).filter(|_| !primary_enabled) {
                primary = primary.tooltip(TooltipSpec::new(primary_label).disabled_text(reason));
            }
            if primary.show(ui).clicked() {
                pick.set(Some(primary_action));
            }
            // The menus' keys, for the commands with no toolbar button. On a Mac the system menu runs them.
            if show_window_menu && keys_free {
                let others = [(Command::AddExisting, available), (Command::Preferences, available)];
                for (cmd, enabled) in state.machine_items().into_iter().map(|item| (item.2, item.3)).chain(others) {
                    if enabled
                        && let Some(chord) = cmd.shortcut()
                        && ui.input_mut(|i| i.consume_shortcut(&chord.to_egui_shortcut()))
                    {
                        pick.set(Some(cmd));
                    }
                }
            }
        });
        if let Some(cmd) = pick.get() {
            self.execute(cmd)
        }
    }

    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        ui.add_space(14.);
        heading(ui, "Get started with BoxCraft");
        caption(ui, "Create a machine, download an operating system, or bring a machine from VirtualBox or VMware.");
        ui.add_space(18.);
        // Open the remote page after the loop: it is not a manager command.
        let mut remote = false;
        for (label, icon, variant, command, about) in [
            (
                "New machine",
                "plus",
                Variant::PRIMARY,
                Some(Command::New),
                "Choose the hardware and an installer yourself.",
            ),
            (
                "Download an OS",
                "arrow_line_down",
                Variant::SECONDARY,
                Some(Command::Download),
                "Pick an installer from the catalog. Pinned images are verified.",
            ),
            (
                "Open appliance",
                "file_text",
                Variant::SECONDARY,
                Some(Command::Inspect),
                "Preview an OVF or OVA exported from VirtualBox or VMware before importing it.",
            ),
            (
                "Add existing",
                "folder_open",
                Variant::SECONDARY,
                Some(Command::AddExisting),
                "Copy in a VirtualBox or VMware machine, or a VDI, VHD or VMDK disk. The original stays as it is.",
            ),
            ("Remote host", "network", Variant::SECONDARY, None, "Use BoxCraft on another computer over SSH."),
        ] {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(190.);
                    if action(ui, label, icon, variant) {
                        match command {
                            Some(command) => self.execute(command),
                            None => remote = true,
                        }
                    }
                });
                caption(ui, about);
            });
            ui.add_space(6.);
        }
        if remote {
            self.remote.open();
        }
        if !self.manager.machines().is_empty() {
            ui.add_space(12.);
            Divider::horizontal().show(ui);
            caption(ui, "Select a machine in the list to see its details and start it.");
        }
    }
    pub(super) fn details(&mut self, ui: &mut Ui, id: MachineId) {
        // The buttons on this page act on the selected machine's own console.
        self.front(id);
        let Ok(m) = self.manager.get(id) else { return };
        let data_disks: Vec<_> = m.data_disks.iter().map(|d| format!("{} GiB", d.gib)).collect();
        let cfg = m.config.clone();
        let attached = m.disk.is_some();
        // Apple's framework installs it from a restore image. No ISO and no live session apply.
        let macos = APPLE_MANAGED_HOST && !attached && boxcraft_engine::is_macos(&cfg);
        let engine = self.manager.disk_engine(id);
        let snapshots = snapshots_supported(m, engine);
        let forwarding = self.manager.forwarding(id).is_ok();
        let background = self.background.contains(&id);
        let reconnect = background && BACKGROUND_HOST && self.outside.reconnectable.contains(&id);
        // Only a QEMU session reports its activity.
        let meter = if reconnect {
            Some(&mut self.meter)
        } else {
            self.session.as_mut().filter(|s| s.id == id && s.session.persistent() && !s.visible).map(|s| &mut s.meter)
        };
        let (sample, agent) = meter
            .map(|meter| (meter.sample(ui.ctx(), &self.manager, id).cloned(), meter.guest().cloned()))
            .unwrap_or_default();
        let paused = background && self.paused(id);
        // The screen of a guest that runs outside this window, where it gives one.
        let picture = if background && BACKGROUND_HOST {
            self.outside.picture(ui.ctx(), &self.manager, id).cloned()
        } else {
            self.outside.forget_picture(id);
            None
        };
        let running = self.session.as_ref().filter(|s| s.id == id);
        // A Hyper-V guest reports through its console instead of an agent socket.
        let agent = agent.or_else(|| running.and_then(|s| s.guest.clone()).map(Ok));
        ui.horizontal_wrapped(|ui| {
            heading(ui, &cfg.name);
            Badge::new(self.status(id)).show(ui);
            if cfg.favorite {
                Badge::new("Favorite").show(ui);
            }
        });
        if !cfg.notes.is_empty() {
            caption(ui, &cfg.notes);
        }
        let (created, started) = (m.created.map(local_label), self.starts.get(&id).copied().map(local_label));
        let path = self.media.get(&id);
        let file = path.and_then(|p| p.file_name()).map(|p| p.to_string_lossy().into_owned()).unwrap_or("Empty".into());
        let has_iso = path.is_some();
        // An emulated machine also needs QEMU, and says how to get it.
        let firmware = live_compatibility(&cfg);
        let fw = firmware.as_ref().map_or(cfg.firmware.label(), |f| f.label());
        if self.confirm_remove {
            let live = running.is_some() || background;
            // Removing with its files deletes the machine folder of any engine BoxCraft manages here. A running
            // guest's folder goes once its power is off and its engine has released the disk.
            let can_delete = (PERSISTENT_HOST || APPLE_MANAGED_HOST || HYPERV_MANAGED_HOST)
                && engine.is_some()
                && attached
                && self.job.is_none();
            let usage = if attached { self.manager.disk_usage(id).ok() } else { None };
            let size = usage.as_ref().map_or_else(|| "its space".to_owned(), |(_, used)| activity::bytes(*used));
            let deleting = self.confirm_delete_files == Some(id);
            let focus = std::mem::take(&mut self.focus_question);
            let mut result = None;
            // Power off a running guest, and remove it once it has stopped. True deletes its files then.
            let mut stop = None;
            if deleting {
                Text::new(if live {
                    format!("Power off {} and delete its files for good?", cfg.name)
                } else {
                    format!("Delete {} and its files for good?", cfg.name)
                })
                .show(ui);
                caption(
                    ui,
                    &format!(
                        "This frees {size} at once and cannot be undone. The disk, snapshots, firmware variables, TPM \
                         state, saved state and logs in this folder are deleted. External ISOs are kept."
                    ),
                );
                if live {
                    caption(
                        ui,
                        "Power is cut first: unsaved work is lost. The files are deleted once the guest has stopped and released its disk. If it still holds the disk after 30 seconds, nothing is removed and the status line says why.",
                    );
                }
                if let Some((dir, _)) = &usage {
                    folder_line(ui, dir);
                }
                ui.horizontal_wrapped(|ui| {
                    let label = if live { "Power off and delete files" } else { "Delete files" };
                    if action(ui, label, "trash", Variant::DANGER) {
                        if live {
                            stop = Some(true);
                        } else {
                            result = Some(self.manager.remove_deleting_files(id).map(removed_note));
                        }
                    }
                    let back =
                        Button::new("Back").icon(IconId::new("arrow_left_fixed")).variant(Variant::SECONDARY).show(ui);
                    // The keyboard lands on the button that deletes nothing.
                    if focus {
                        back.response.request_focus();
                    }
                    if back.clicked() {
                        self.confirm_delete_files = None;
                        self.focus_question = true;
                    }
                });
            } else {
                Text::new(if live {
                    format!("Power off and remove {}?", cfg.name)
                } else {
                    format!("Remove {}?", cfg.name)
                })
                .show(ui);
                if live {
                    caption(
                        ui,
                        "This machine is running. Removing it cuts power first: unsaved work will be lost and the guest disk may be damaged.",
                    );
                }
                if let Some((dir, _)) = &usage {
                    caption(
                        ui,
                        &format!(
                            "Its files take {size} on this computer. Keep them to restore the machine later from Disks \
                             and media, or delete them to free the space."
                        ),
                    );
                    folder_line(ui, dir);
                } else {
                    caption(ui, "It has no disk. External ISOs are kept.");
                }
                let mut keep = false;
                let mut delete = false;
                let mut cancel = false;
                ui.horizontal_wrapped(|ui| {
                    if attached {
                        let label = if live { "Power off and keep its files" } else { "Keep its files" };
                        keep = action(ui, label, "folder", Variant::SECONDARY);
                        let label = if live { "Power off and delete its files…" } else { "Delete its files…" };
                        delete = can_delete && action(ui, label, "trash", Variant::DANGER);
                    } else {
                        let label = if live { "Power off and remove" } else { "Remove machine" };
                        keep = action(ui, label, "trash", Variant::DANGER);
                    }
                    let stay = Button::new("Cancel").icon(IconId::new("x_circle")).variant(Variant::SECONDARY).show(ui);
                    if focus {
                        stay.response.request_focus();
                    }
                    cancel = stay.clicked();
                });
                // Said beside the choices, not only when pointed at.
                if attached && !can_delete {
                    caption(
                        ui,
                        if self.job.is_some() {
                            "Its files can be deleted once the current task has finished."
                        } else {
                            "BoxCraft cannot delete this machine's files here. Keep them, and delete the folder yourself to free the space."
                        },
                    );
                }
                if keep {
                    if live {
                        stop = Some(false);
                    } else {
                        result = Some(
                            self.manager
                                .remove(id)
                                .map(|kept| format!("Machine removed. {}", kept_note(kept)))
                                .map_err(|err| err.to_string()),
                        );
                    }
                }
                if delete {
                    self.confirm_delete_files = Some(id);
                    self.focus_question = true;
                }
                if cancel {
                    self.confirm_remove = false;
                    self.confirm_delete_files = None;
                }
            }
            if let Some(delete) = stop {
                self.confirm_remove = false;
                self.confirm_delete_files = None;
                match self.session.as_mut().filter(|r| r.id == id) {
                    Some(running) => running.power_off_now(),
                    None => self.begin(id, Request::Power(Control::PowerOff)),
                }
                self.remove_when_off = Some(crate::RemoveWhenOff { id, delete, waited: None });
                self.message = if delete {
                    "Powering off. The machine is removed and its files deleted once it has stopped."
                } else {
                    "Powering off. The machine is removed once it has stopped."
                }
                .into();
            }
            if let Some(result) = result {
                match result {
                    Ok(message) => {
                        self.media.remove(&id);
                        self.views.remove(&id);
                        self.select(self.manager.machines().first().map(|m| m.id));
                        self.message = message;
                    }
                    Err(message) => self.message = message,
                }
            }
            return;
        }
        let suspended = !background && running.is_none() && self.suspended.contains(&id);
        if let Some(control) = self.confirm_power.clone().filter(|_| background || suspended) {
            let reset = control == Control::Reset;
            Text::new(if suspended {
                "Discard the saved state? The guest loses its unsaved work and starts from its disk, as after a power cut."
            } else if reset {
                "Reset the guest now? Unsaved work will be lost."
            } else {
                "Cut power? Unsaved work will be lost and the guest disk may be damaged."
            })
            .show(ui);
            let confirm = match (suspended, reset) {
                (true, _) => "Discard saved state",
                (false, true) => "Reset now",
                (false, false) => "Power off now",
            };
            ui.horizontal(|ui| {
                if action(ui, "Cancel", "x_circle", Variant::SECONDARY) {
                    self.confirm_power = None;
                } else if action(ui, confirm, "square", Variant::DANGER) {
                    self.confirm_power = None;
                    self.begin(id, Request::Power(control));
                }
            });
            return;
        }
        // Every action of this page is in one row under the machine's name, in the same order in every state:
        // the start or console action, Settings, Shared folders, what this state adds, and Remove last.
        enum Choice {
            Run(Command),
            Recover,
            Devices,
        }
        let state = self.toolbar_state(!self.busy());
        let live = running.is_some() || background;
        let console = running.is_some_and(|r| r.session.console().is_some());
        let persistent = running.is_some_and(|r| r.session.persistent());
        // An x86 machine on a Mac has a disk only through QEMU's emulation: without QEMU no engine takes it.
        let no_engine = boxcraft_engine::emulates(&cfg) && boxcraft_engine::find_qemu().is_err();
        // What makes or copies a disk, where this host has a disk engine for the machine and it is free.
        let disk_actions = !live && MANAGED_DISK_HOST && (BACKGROUND_HOST || self.session.is_none()) && !no_engine;
        let pending = disk_actions
            && PERSISTENT_HOST
            && !attached
            && self.manager.disk_dir(id).is_ok_and(|dir| dir.join("spec.json").is_file());
        // Removing a guest that runs asks to power it off first. A suspended machine is not removed.
        let remove =
            if live { state.running || (state.available && background) } else { state.idle && !state.suspended };
        let remove_off = if !state.available {
            state.unavailable(Command::Remove)
        } else if state.suspended {
            Some("Resume the machine and shut it down, or discard its saved state, first.")
        } else {
            Some("Power off the machine first.")
        };
        if suspended {
            caption(
                ui,
                "Suspended: the guest's memory is saved in its folder. Resume continues where it stopped. Settings and disk changes wait until it has been resumed and shut down, or its saved state is discarded.",
            );
        }
        // A button that is off says why when pointed at.
        let offer = |ui: &mut Ui,
                     label: &'static str,
                     icon: &'static str,
                     variant: Variant,
                     on: bool,
                     off: Option<&'static str>| {
            let mut button = Button::new(label).icon(IconId::new(icon)).variant(variant).enabled(on);
            if let Some(reason) = off.filter(|_| !on) {
                button = button.tooltip(TooltipSpec::new(label).disabled_text(reason));
            }
            button.show(ui).clicked()
        };
        // The second start, with no console, beside the first wherever a guest can run without one.
        // A machine that boots only an ISO shows it off, with the reason.
        let quiet_offered = !live && BACKGROUND_HOST && (state.disk || state.media);
        let quiet_on = state.start && state.disk && firmware.is_ok();
        let quiet_off = state.unavailable(Command::StartBackground).filter(|_| !quiet_on);
        let choice = ui
            .horizontal_wrapped(|ui| {
                let mut choice = None;
                if console {
                    if action(ui, "Show console", "monitor", Variant::PRIMARY) {
                        choice = Some(Choice::Run(Command::Console));
                    }
                } else if background {
                    if BACKGROUND_HOST && reconnect && action(ui, "Reconnect", "monitor", Variant::PRIMARY) {
                        choice = Some(Choice::Run(Command::Connect));
                    }
                } else if running.is_none() {
                    if let Some((label, command, enabled)) = state.boot_action(MANAGED_DISK_HOST) {
                        if offer(ui, label, "play_filled", Variant::PRIMARY, enabled && firmware.is_ok(), None) {
                            choice = Some(Choice::Run(command));
                        }
                    } else if state.idle && action(ui, "Choose ISO…", "folder_open", Variant::PRIMARY) {
                        choice = Some(Choice::Run(Command::Media));
                    }
                    if MANAGED_DISK_HOST
                        && state.disk
                        && state.media
                        && offer(
                            ui,
                            "Start from disk",
                            "drive",
                            Variant::SECONDARY,
                            state.start && firmware.is_ok(),
                            None,
                        )
                    {
                        choice = Some(Choice::Run(Command::StartDisk));
                    }
                    if quiet_offered {
                        let label = if state.suspended { "Resume in background" } else { "Start in background" };
                        let about = if state.no_console { BACKGROUND_NO_CONSOLE } else { BACKGROUND_RECONNECT };
                        let mut tip = TooltipSpec::new(about);
                        if let Some(reason) = quiet_off {
                            tip = tip.disabled_text(reason);
                        }
                        if Button::new(label)
                            .icon(IconId::new("play"))
                            .variant(Variant::SECONDARY)
                            .enabled(quiet_on)
                            .tooltip(tip)
                            .show(ui)
                            .clicked()
                        {
                            choice = Some(Choice::Run(Command::StartBackground));
                        }
                    }
                }
                let mut run = |ui: &mut Ui, label, icon, variant, on, command: Command| {
                    if offer(ui, label, icon, variant, on, state.unavailable(command)) {
                        choice = Some(Choice::Run(command));
                    }
                };
                run(ui, "Settings", "settings", Variant::SECONDARY, state.settings(), Command::Settings);
                if console && persistent {
                    run(ui, "Detach console", "arrow_left_fixed", Variant::SECONDARY, true, Command::Detach);
                }
                if HYPERV_MANAGED_HOST && running.is_some() && cfg.gpu_partition {
                    run(ui, "Copy GPU driver to guest", "monitor", Variant::SECONDARY, true, Command::GpuDrivers);
                }
                if background && BACKGROUND_HOST {
                    let toggle = if paused { ("Resume", "play") } else { ("Pause", "pause") };
                    run(ui, toggle.0, toggle.1, Variant::SECONDARY, true, Command::Pause);
                    // A paused guest cannot answer the request.
                    if offer(ui, "Shut down", "circle", Variant::SECONDARY, !paused, Some("Resume the guest first.")) {
                        choice = Some(Choice::Run(Command::Shutdown));
                    }
                    let mut run = |ui: &mut Ui, label, icon, command: Command| {
                        if offer(ui, label, icon, Variant::SECONDARY, true, None) {
                            choice = Some(Choice::Run(command));
                        }
                    };
                    run(ui, "Reset…", "refresh", Command::Reset);
                    run(ui, "Power off…", "square", Command::PowerOff);
                }
                if disk_actions {
                    let off = state.unavailable(Command::Install);
                    if pending {
                        if offer(ui, "Recover disk", "drive", Variant::SECONDARY, state.manage, off) {
                            choice = Some(Choice::Recover);
                        }
                    } else if !attached && !macos {
                        // A macOS guest's install is its start action.
                        let title = if has_iso { "Install OS…" } else { "Create disk…" };
                        if offer(ui, title, "drive", Variant::SECONDARY, state.manage, off) {
                            choice = Some(Choice::Run(Command::Install));
                        }
                    }
                    if snapshots && offer(ui, "Snapshots", "camera", Variant::SECONDARY, state.manage, off) {
                        choice = Some(Choice::Run(Command::Snapshots));
                    }
                    // A clone copies one disk, so a machine with data disks has no Clone button.
                    if clone_supported(engine)
                        && attached
                        && data_disks.is_empty()
                        && offer(ui, "Clone…", "cube", Variant::SECONDARY, state.manage, off)
                    {
                        choice = Some(Choice::Run(Command::Clone));
                    }
                }
                if !live {
                    let off = state.unavailable(Command::Forwarding);
                    if forwarding && offer(ui, "Port forwarding…", "network", Variant::SECONDARY, state.idle, off) {
                        choice = Some(Choice::Run(Command::Forwarding));
                    }
                    if cfg!(all(target_os = "linux", target_arch = "x86_64"))
                        && offer(ui, "USB & GPU", "settings", Variant::SECONDARY, state.idle, off)
                    {
                        choice = Some(Choice::Devices);
                    }
                    if has_iso && offer(ui, "Clear ISO", "x_circle", Variant::GHOST, state.idle, off) {
                        choice = Some(Choice::Run(Command::Eject));
                    }
                    if state.suspended && state.idle && action(ui, "Discard saved state…", "trash", Variant::SECONDARY)
                    {
                        choice = Some(Choice::Run(Command::DiscardState));
                    }
                }
                // With the machine's other actions, and red: it is the one that cannot be taken back.
                if offer(ui, "Remove…", "trash", Variant::DANGER, remove, remove_off) {
                    choice = Some(Choice::Run(Command::Remove));
                }
                choice
            })
            .inner;
        // What the row cannot say in a button's name stays in words under it.
        if running.is_some() {
            if !console {
                if APPLE_MANAGED_HOST && attached {
                    caption(ui, "The native console opens separately. Shut down the guest from its window.");
                } else {
                    caption(ui, "The native console opens separately. Close it to end the session.");
                }
            } else if BACKGROUND_HOST && !persistent {
                caption(ui, NO_DETACH);
            }
        } else if background {
            if !BACKGROUND_HOST {
                caption(ui, "This machine is running in a separate native console.");
            } else if !reconnect {
                caption(ui, NO_CONSOLE);
            }
        } else {
            // A start button that is grey says why, in words beside it.
            let offered = state.boot_action(MANAGED_DISK_HOST).is_some();
            if offered
                && !(state.start && firmware.is_ok())
                && let Some(why) = self.start_blocked(Some(id))
            {
                caption(ui, &why);
            }
            // What the background choice gives up is said before it is taken, not only afterwards.
            // Off while the ordinary start is on, it says why in words: a tooltip needs a pointer.
            if quiet_offered && quiet_on && state.no_console {
                caption(ui, BACKGROUND_NO_CONSOLE);
            } else if quiet_offered
                && state.start
                && firmware.is_ok()
                && let Some(why) = quiet_off
            {
                caption(ui, why);
            }
            if pending {
                caption(
                    ui,
                    "An earlier disk creation was interrupted. Recover the existing disk to reattach it without starting the machine.",
                );
            }
        }
        match choice {
            Some(Choice::Run(command)) => {
                self.execute(command);
                return;
            }
            Some(Choice::Recover) => {
                self.begin(id, Request::Recover);
                return;
            }
            Some(Choice::Devices) => self.devices = Some(boxcraft_engine::devices()),
            None => {}
        }
        // The devices USB & GPU lists, under the row that opened them.
        let mut refresh = false;
        if !live && let Some(devices) = &self.devices {
            caption(
                ui,
                "Optional for this boot only. Selected devices leave the host and become accessible to the guest.",
            );
            if devices.is_empty() {
                caption(ui, "No devices found.")
            }
            for d in devices {
                let target = if d.gpu { &mut self.selected_devices.gpu } else { &mut self.selected_devices.usb };
                let chosen = target.as_ref() == Some(&d.id);
                let label = format!("{}   ·   {}", d.id, d.label);
                if Button::new(label)
                    .selected(chosen)
                    .enabled(d.blocked.is_none())
                    .variant(if chosen { Variant::PRIMARY } else { Variant::SECONDARY })
                    .show(ui)
                    .clicked()
                {
                    *target = if chosen { None } else { Some(d.id.clone()) };
                }
                if let Some(msg) = &d.blocked {
                    caption(ui, msg);
                }
                for warning in &d.warnings {
                    caption(ui, &format!("Note: {warning}"));
                }
                // The full preparation replaces the short list for a GPU that has one.
                if d.guide.is_empty() {
                    for (n, step) in d.steps.iter().enumerate() {
                        caption(ui, &format!("{}. {step}", n + 1));
                    }
                } else {
                    refresh |= passthrough_guide(ui, d);
                }
                if !d.steps.is_empty() && d.guide.is_empty() {
                    caption(
                        ui,
                        "Run these yourself, then choose USB & GPU again. BoxCraft does not change host drivers.",
                    );
                }
            }
        }
        if refresh {
            self.devices = Some(boxcraft_engine::devices());
        }
        // What a 3D display draws with, or that it cannot start here. Only QEMU on Linux reads the adapter.
        let renderer = (PERSISTENT_HOST && cfg.display.is_3d())
            .then(|| boxcraft_engine::renderer(&cfg))
            .flatten()
            .map(|renderer| renderer.unwrap_or_else(|_| "None: 3D cannot start here, see Settings → Display".into()));
        let width = ui.available_width();
        let column = if width >= 570. { (width * 0.6).floor() } else { width };
        // Rules nothing here applies are not counted.
        let network = if m.forwards.is_empty() || !forwarding {
            cfg.network.label().to_owned()
        } else {
            let noun = if m.forwards.len() == 1 { "rule" } else { "rules" };
            format!("{}   ·   {} {noun}", cfg.network.label(), m.forwards.len())
        };
        // What QEMU reports wins over the saved setting, and a running guest is never called closed before it answers.
        let listening = sample.as_ref().map(|sample| sample.remote_display.as_deref());
        let saved = cfg.remote_display.map(|s| std::net::SocketAddr::new(s.address(), s.port));
        let remote = match (listening, saved, background || running.is_some()) {
            (Some(Some(address)), ..) => Some(format!("Listening on {address}   ·   Weak password, not encrypted")),
            (Some(None), Some(saved), _) => Some(format!("Not listening   ·   Set to {saved}")),
            (None, Some(saved), true) => Some(format!("Checking…   ·   Set to {saved}")),
            (None, Some(saved), false) => Some(format!("Off until started   ·   {saved}")),
            _ => None,
        };
        // A click on the preview opens this machine's console, as Show console or Reconnect does.
        let open_console = std::cell::Cell::new(false);
        // The Shared folders section's own button, acted on once the sections are drawn.
        let edit_shares = std::cell::Cell::new(false);
        let shares_state = self.toolbar_state(!self.busy());
        let shares_on = (shares_state.idle, shares_state.unavailable(Command::Shares));
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(column);
                let mut general =
                    vec![("Guest OS", cfg.guest.as_str()), ("Architecture", cfg.architecture.resolved().label())];
                if !cfg.group.is_empty() {
                    general.push(("Group", &cfg.group));
                }
                // Machines saved before these times were recorded show neither.
                general.extend(created.as_deref().map(|time| ("Created", time)));
                general.extend(started.as_deref().map(|time| ("Last started", time)));
                group(ui, "General", "cube", &general);
                let (memory, mut cpus) = (format!("{} MiB", cfg.memory_mib), cfg.cpus.to_string());
                let sockets = cfg.processor.sockets;
                let cpu = format!(
                    "{}, virtualization {}",
                    cfg.processor.model.label(),
                    if cfg.processor.exposes_virtualization(super::NESTED.is_ok()) { "exposed" } else { "hidden" }
                );
                if super::PERSISTENT_HOST && sockets > 1 {
                    cpus = format!("{cpus} ({sockets} sockets × {} cores)", cfg.cpus / sockets);
                }
                let mut system = vec![("Memory", memory.as_str()), ("Processors", &cpus), ("Firmware", fw)];
                if macos {
                    system.push(("Engine", boxcraft_engine::DiskEngine::Apple.label()));
                } else if boxcraft_engine::emulates(&cfg) {
                    system.push(("Engine", "Software emulation (slow)"));
                } else if cfg!(target_os = "macos")
                    && (engine == Some(boxcraft_engine::DiskEngine::Qemu)
                        || (!attached && boxcraft_engine::hypervisor_qemu(&cfg)))
                {
                    // A live ISO, and a disk QEMU made. With no disk yet the review page picks the disk's engine.
                    system.push(("Engine", "QEMU, Apple hypervisor"));
                } else if !cfg!(target_os = "linux")
                    && let Some(engine) = engine
                {
                    // Linux has one engine. Elsewhere a disk stays with the engine that made it.
                    system.push(("Engine", engine.label()));
                }
                // Only QEMU reads the processor model and display adapter settings.
                if super::PERSISTENT_HOST {
                    system.insert(2, ("CPU", &cpu));
                    system.push(("Display", cfg.display.resolved(cfg.architecture).label()));
                    if let Some(renderer) = &renderer {
                        system.push(("Renderer", renderer));
                    }
                    if cfg.monitors == 2 {
                        system.push(("Monitors", "2"));
                    }
                    if cfg.tpm {
                        system.push(("TPM", "2.0"));
                    }
                    // Says whether signatures are checked. A firmware without keys is never shown as protection.
                    match cfg.secure_boot {
                        boxcraft_engine::SecureBoot::Off => {}
                        boxcraft_engine::SecureBoot::Capable => {
                            system.push(("Secure Boot", "Not enforcing, no keys enrolled"));
                        }
                        boxcraft_engine::SecureBoot::Enforcing => {
                            system.push(("Secure Boot", "Enforcing, keys enrolled"))
                        }
                    }
                }
                group(ui, "System", "settings", &system);
                if attached {
                    let optical = match sample.as_ref() {
                        Some(s) if s.optical_media => ("Optical drive", "ISO inserted"),
                        Some(_) => ("Optical drive", "Empty"),
                        // "Empty" is a drive's word. No ISO is chosen here.
                        None => ("Selected ISO", if has_iso { file.as_str() } else { "None" }),
                    };
                    let disk = match self.manager.disk_usage(id) {
                        Ok((_, used)) => {
                            format!("{} GiB   ·   {} on this computer", cfg.disk_gib, activity::bytes(used))
                        }
                        Err(_) => format!("{} GiB", cfg.disk_gib),
                    };
                    let data = data_disks.join("   ·   ");
                    let mut storage = vec![("Virtual disk", disk.as_str())];
                    if !data_disks.is_empty() {
                        storage.push(("Data disks", &data));
                    }
                    storage.push(optical);
                    group(ui, "Storage", "drive", &storage);
                    if super::HYPERV_MANAGED_HOST {
                        // Saved forwarding rules are kept, but nothing on this host applies them.
                        group(ui, "Network", "network", &[("Disk boot", cfg.network.label())]);
                    } else if PERSISTENT_HOST && running.is_some_and(|r| !r.session.has_network()) {
                        group(ui, "Network", "network", &[("This session", "Offline   ·   Rules inactive")]);
                    } else {
                        group(ui, "Network", "network", &[("Disk boot", &network)]);
                    }
                } else {
                    let disk = if MANAGED_DISK_HOST {
                        ("Virtual disk", format!("Not created yet   ·   {} GiB planned", cfg.disk_gib))
                    } else {
                        ("Virtual disk", "Not attached in live preview".to_owned())
                    };
                    if macos {
                        group(ui, "Storage", "drive", &[(disk.0, &disk.1)]);
                        group(ui, "Network", "network", &[("Planned mode", &network)]);
                    } else {
                        group(ui, "Storage", "drive", &[("Optical drive", &file), (disk.0, &disk.1)]);
                        group(
                            ui,
                            "Network",
                            "network",
                            &[("Planned mode", &network), ("Live session", "Offline   ·   Rules inactive")],
                        );
                    }
                }
                if let Some(remote) = &remote {
                    group(ui, "Remote display", "monitor", &[("VNC", remote)]);
                }
                if SHARES_HOST && !boxcraft_engine::emulates(&cfg) {
                    edit_shares.set(shares_section(ui, &m.shares, shares_on));
                }
                // The engine names QEMU's packages or Hyper-V's daemons for this host. Apple guests have neither.
                if PERSISTENT_HOST || HYPERV_MANAGED_HOST {
                    guest_tools::show(ui, &cfg.guest, agent.as_ref());
                }
            });
            if width >= 570. {
                ui.vertical(|ui| {
                    section(ui, "Preview");
                    let size = egui::vec2(ui.available_width(), ui.available_width() * 0.60);
                    // What a screen reader is told the picture is: the machine and its state, which the
                    // placeholder shows as text and a frame of the guest does not show at all.
                    let pictured = format!("Preview of {}: {}", cfg.name, self.status(id));
                    let frame = running.and_then(|r| r.texture.as_ref()).or(picture.as_ref());
                    let preview = if let Some(t) = frame {
                        let fit = t.size_vec2() * (size.x / t.size_vec2().x).min(size.y / t.size_vec2().y);
                        ui.add(egui::Image::new((t.id(), fit)).alt_text(pictured.as_str()))
                    } else {
                        let radius = craft_ui::runtime::env::Env::of(ui).tokens.shape.radius.surface;
                        let frame = egui::Frame::NONE.fill(UNLIT_SCREEN).corner_radius(radius);
                        frame
                            .show(ui, |ui| {
                                ui.set_min_size(size);
                                ui.vertical_centered(|ui| {
                                    ui.add_space(size.y * 0.35);
                                    Icon::new(IconId::new("monitor").into()).show(ui);
                                    Text::new(self.status(id)).show(ui);
                                });
                            })
                            .response
                    };
                    // Only while there is a console to open. The buttons below do the same by keyboard.
                    let reachable = running.is_some_and(|r| r.session.console().is_some()) || reconnect;
                    let region = ui.scope_id().with("preview");
                    if reachable {
                        // A button by role and name, so a screen reader and a click by name reach it.
                        #[expect(
                            clippy::disallowed_methods,
                            reason = "the preview is drawn here, not a craft-ui component yet, so it has no tooltip prop"
                        )]
                        let preview = ui
                            .interact(preview.rect, region, egui::Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Open the console");
                        preview.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Open the console"));
                        open_console.set(preview.clicked());
                    } else if frame.is_none() {
                        // The drawn placeholder is a picture too. A frame or a saved picture is named above.
                        ui.interact(preview.rect, region, egui::Sense::hover())
                            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &pictured));
                    }
                    ui.add_space(10.);
                    if attached && (APPLE_MANAGED_HOST || running.is_none_or(|r| r.session.has_disk())) {
                        if let Some(sample) = &sample {
                            activity::show(ui, sample);
                        } else {
                            section(ui, "Persistent storage");
                            if background && BACKGROUND_HOST {
                                caption(ui, "Running from this disk. Changes are kept.");
                            } else if running.is_none() {
                                if !MANAGED_DISK_HOST {
                                    caption(ui, "This host cannot boot a VM with a writable disk yet.");
                                } else if has_iso {
                                    caption(ui, "Boot installer uses the attached ISO and writable disk.");
                                } else {
                                    caption(ui, "Start VM boots from this disk and keeps changes.");
                                }
                            }
                        }
                        if let Some(state) = self.manager.install_state(id) {
                            caption(ui, &state);
                        }
                    } else if macos {
                        section(ui, "Installation");
                        caption(ui, MACOS_INSTALL_NOTE);
                    } else {
                        section(ui, "Live session");
                        caption(ui, "Read-only ISO. No writable guest disk or network. Changes are lost at power off.");
                    }
                });
            }
        });
        if open_console.get() {
            let command = if running.is_some() { Command::Console } else { Command::Connect };
            self.execute(command);
            return;
        }
        if edit_shares.get() {
            self.execute(Command::Shares);
            return;
        }
        if running.is_some() {
            if width < 570.
                && let Some(sample) = &sample
            {
                activity::show(ui, sample);
            }
            return;
        }
        if background {
            return;
        }
        if let Err(reason) = firmware {
            caption(ui, &reason);
        }
        if macos {
            // Said under the preview where the page is wide enough for one.
            if width < 570. {
                caption(ui, MACOS_INSTALL_NOTE);
            }
        } else if !has_iso && !attached {
            caption(ui, "Choose an ISO to install a guest or start a live session.");
        }
        if width < 570. {
            if attached {
                if let Some(state) = self.manager.install_state(id) {
                    caption(ui, &state);
                }
                if !MANAGED_DISK_HOST {
                    caption(ui, "This host cannot boot a VM with a writable disk yet.");
                } else if has_iso {
                    caption(ui, "Boot installer uses the attached ISO and writable disk.");
                }
            } else {
                caption(ui, "Live boot has no writable disk or network. Changes are discarded.");
            }
        }
    }
}
#[cfg(target_os = "macos")]
impl Desktop {
    pub(super) fn install_native_menu(ctx: &Context, nightly: bool) -> Option<craft_menu::NativeMenu> {
        craft_menu::mac::install(
            ctx,
            &native_layout(ToolbarState { nightly, available: true, ..Default::default() }, None).bar,
        )
    }

    pub(super) fn poll_native_menu(&mut self, ctx: &Context) {
        let blocked = self.native_menu_blocked();
        let (state, console) = self.native_state(blocked);
        let Some(menu) = &mut self.native_menu else { return };
        menu.set_gate(craft_menu::Gate::default().modal(blocked));
        menu.poll(ctx);
        let clicks = menu.take_clicks(ctx);
        let _ = menu.sync_with(&(state, &console), || native_layout(state, console.as_deref()));

        // At most one app command per pass: opening a dialog or setup must not allow a
        // second queued click to run against the previous state.
        if let Some(pick) =
            clicks.into_iter().find_map(|command| native_pick(&command.id, blocked, state, console.as_deref()))
        {
            self.run_native(pick);
        }
    }

    /// A dialog, a job or the remote host page holds the menu bar. A console does not: while one
    /// shows, the bar carries its menus.
    fn native_menu_blocked(&self) -> bool {
        self.remote.is_open() || self.busy() || self.dialogs.is_open() || self.dialogs.queued() != 0
    }

    /// What the menu bar shows: the selected machine's state, or while a console shows, its menus and
    /// the app's own items, which are on when Console → Manager is.
    fn native_state(&self, blocked: bool) -> (ToolbarState, Option<crate::viewer::Menus>) {
        let Some(running) = self.session.as_ref().filter(|running| running.visible) else {
            return (self.toolbar_state(!blocked), None);
        };
        let options = running.options();
        let menus = match self.views.get(&running.id) {
            Some(view) => view.entries(options),
            None => crate::viewer::View::default().entries(options),
        };
        let leave = !blocked && crate::commands::Command::Manager.enabled(options);
        (ToolbarState { nightly: self.nightly.is_some(), available: leave, ..Default::default() }, Some(menus))
    }

    fn run_native(&mut self, pick: NativePick) {
        match pick {
            NativePick::App(command) => self.execute(command),
            NativePick::Console(id) => {
                if let Some(running) = &mut self.session {
                    running.choose(&id);
                }
            }
            NativePick::Leave(command) => {
                // Back to the manager as Console → Manager goes, where the command shows its page or dialog.
                if let Some(running) = &mut self.session {
                    running.choose(crate::commands::Command::Manager.native_id());
                }
                self.execute(command);
            }
        }
    }

    /// While a console shows and the guest does not have input, the keys of the menu bar's app items,
    /// which the manager page reads from its toolbar.
    pub(super) fn console_app_keys(&mut self, ctx: &Context) {
        let blocked = self.native_menu_blocked();
        let Some(running) = self.session.as_ref().filter(|running| running.visible) else { return };
        if blocked || running.options().captured || craft_ui::menu::bar::is_open(ctx) {
            return;
        }
        let (state, _) = self.native_state(blocked);
        let keyed = [Command::New, Command::Download, Command::Inspect, Command::AddExisting, Command::Preferences];
        let pressed = keyed.into_iter().find(|command| {
            state.available
                && command
                    .shortcut()
                    .is_some_and(|chord| ctx.input_mut(|i| i.consume_shortcut(&chord.to_egui_shortcut())))
        });
        if let Some(command) = pressed {
            self.run_native(NativePick::Leave(command));
        }
    }

    /// For the offscreen walk, which cannot click the system menu bar: run what this native menu
    /// item runs. False while the item is unavailable.
    #[cfg(test)]
    pub(super) fn choose_native_menu_item(&mut self, id: &str) -> bool {
        let blocked = self.native_menu_blocked();
        let (state, console) = self.native_state(blocked);
        let pick = native_pick(id, blocked, state, console.as_deref());
        let found = pick.is_some();
        if let Some(pick) = pick {
            self.run_native(pick);
        }
        found
    }
}

/// What a system menu item runs.
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
enum NativePick {
    App(Command),
    /// An item of the shown console's menus, by its id.
    Console(String),
    /// An app item chosen while a console shows: leave the console, then run it.
    Leave(Command),
}

/// The item `id` runs, if it is on. While a console shows, its menus take the place of the Machine
/// menu and the app's items leave the console first.
#[cfg(target_os = "macos")]
fn native_pick(
    id: &str,
    blocked: bool,
    state: ToolbarState,
    console: Option<&[(&'static str, Vec<crate::viewer::Entry>)]>,
) -> Option<NativePick> {
    let Some(menus) = console else { return native_command(id, blocked, state).map(NativePick::App) };
    if blocked {
        return None;
    }
    match menus.iter().flat_map(|(_, items)| items).find(|item| item.id == id) {
        Some(item) => item.enabled.then(|| NativePick::Console(id.to_owned())),
        // The state has no machine, so only the app's own items run, while the console can be left.
        None => native_command(id, !state.available, state).map(NativePick::Leave),
    }
}

/// What removing a machine with its files freed, for the status line, which reads it out.
pub(super) fn removed_note(outcome: boxcraft_engine::DiskRemoval) -> String {
    match outcome {
        boxcraft_engine::DiskRemoval::Deleted { bytes_freed, .. } => {
            format!("Machine removed and its files deleted. {} freed.", activity::bytes(bytes_freed))
        }
        boxcraft_engine::DiskRemoval::Kept { path, reason } => format!(
            "Machine removed, but its files were not all deleted. {reason} Disks and media lists what is left at {}.",
            path.display()
        ),
        boxcraft_engine::DiskRemoval::NoFolder => "Machine removed. It had no files to delete.".into(),
    }
}

/// What removing a definition left on this computer, for the status line.
pub(super) fn kept_note(kept: Option<boxcraft_engine::KeptDisk>) -> String {
    match kept {
        Some(kept) => format!(
            "Its files were kept at {} ({} on this computer). File → Disks and media lists kept disks, restores one as a machine or deletes it, as `boxcraft-cli kept-disks` does.",
            kept.path.display(),
            activity::bytes(kept.bytes_on_host)
        ),
        None => "It had no disk folder. External ISOs were kept.".into(),
    }
}

/// A machine folder's path, on one line, whole when pointed at. A path has no spaces to wrap at.
fn folder_line(ui: &mut Ui, dir: &std::path::Path) {
    Text::new(dir.display().to_string()).shade(Shade::Muted).elide(craft_ui::display::Elide::Middle).show(ui);
}

#[cfg(target_os = "macos")]
fn native_command(id: &str, blocked: bool, state: ToolbarState) -> Option<Command> {
    use Command::*;
    match id {
        "boxcraft.new" if !blocked => Some(New),
        "boxcraft.download" if !blocked => Some(Download),
        "boxcraft.home" if !blocked => Some(Home),
        "boxcraft.inspect" if !blocked => Some(Inspect),
        "boxcraft.add-existing" if !blocked => Some(AddExisting),
        "boxcraft.disks-and-media" if !blocked => Some(DisksAndMedia),
        "boxcraft.reload" if !blocked => Some(Reload),
        "boxcraft.about" if !blocked => Some(About),
        "boxcraft.help" if !blocked => Some(Shortcuts),
        "boxcraft.updates" if !blocked => Some(Updates),
        "boxcraft.support" if !blocked => Some(Support),
        "boxcraft.preferences" if !blocked => Some(Preferences),
        id => state
            .machine_items()
            .into_iter()
            .find_map(|(action, _, command, enabled)| (action == id && enabled).then_some(command)),
    }
}

#[cfg(target_os = "macos")]
fn native_layout(
    state: ToolbarState,
    console: Option<&[(&'static str, Vec<crate::viewer::Entry>)]>,
) -> craft_menu::Layout {
    use crate::viewer::{Choice, Mark};
    use craft_menu::{Item, ItemRole, LayoutOptions, Menu, MenuBar, MenuRole, Node, mac_layout};
    let keyed = |item: Item, command: Command| match command.shortcut() {
        Some(chord) => item.shortcut(chord),
        None => item,
    };
    let item = |id, title| Item::new(id, title).enabled(state.available).into();
    let file = |id, title, command| keyed(Item::new(id, title).enabled(state.available), command).into();
    let app_title = if state.nightly { "BoxCraft Nightly" } else { "BoxCraft" };
    let about_title = if state.nightly { "About BoxCraft Nightly" } else { "About BoxCraft" };
    let mut menus = vec![
        Menu::new(
            app_title,
            vec![
                Item::new("boxcraft.about", about_title).role(ItemRole::About).into(),
                // The Mac layout names it Settings… and gives it Command and comma, as the system does.
                Item::new("boxcraft.preferences", "Preferences…")
                    .role(ItemRole::Settings)
                    .enabled(state.available)
                    .into(),
            ],
        )
        .role(MenuRole::App),
        Menu::new(
            "File",
            vec![
                file("boxcraft.new", "New Machine…", Command::New),
                file("boxcraft.download", "Download ISO…", Command::Download),
                file("boxcraft.inspect", "Inspect Appliance…", Command::Inspect),
                file("boxcraft.add-existing", "Add Existing Machine or Disk…", Command::AddExisting),
                item("boxcraft.disks-and-media", "Disks and Media…"),
                item("boxcraft.home", "Get Started"),
                Node::Separator,
                item("boxcraft.reload", "Reload Library"),
            ],
        )
        .role(MenuRole::File),
        Menu::new(
            "Help",
            vec![
                item("boxcraft.help", "Keyboard Shortcuts"),
                item("boxcraft.updates", "Check for Updates…"),
                item("boxcraft.support", "Support Bundle…"),
            ],
        )
        .role(MenuRole::Help),
    ];
    // A console's menus take the Machine menu's place while it shows, with its own keys.
    let middle = match console {
        Some(console) => console
            .iter()
            .map(|(title, items)| {
                let nodes = items
                    .iter()
                    .map(|entry| {
                        let mut item = Item::new(&*entry.id, entry.label).enabled(entry.enabled);
                        item = match entry.mark {
                            Mark::None => item,
                            Mark::Check(on) => item.check(on),
                            Mark::Radio(on) => item.radio(on),
                        };
                        if let Choice::Host(command) = entry.choice
                            && let Some(chord) = command.chord()
                        {
                            item = item.shortcut(chord);
                        }
                        item.into()
                    })
                    .collect();
                let menu = Menu::new(title.replace('&', ""), nodes);
                if *title == "View" { menu.role(MenuRole::View) } else { menu }
            })
            .collect(),
        None => vec![Menu::new("Machine", {
            let mut nodes = Vec::new();
            let mut last = None;
            for (id, label, command, enabled) in state.machine_items() {
                if id == "boxcraft.new" {
                    continue;
                }
                if last.is_some_and(|group| group != command.group()) {
                    nodes.push(Node::Separator);
                }
                last = Some(command.group());
                nodes.push(keyed(Item::new(id, label).enabled(enabled), command).into());
            }
            nodes
        })],
    };
    let at = menus.len() - 1;
    menus.splice(at..at, middle);
    mac_layout(&MenuBar::new(menus), &LayoutOptions::new("BoxCraft"))
}

/// The host folders the guest may mount, each with its access, and the button that changes them.
/// The button is on while the machine is powered off, and says why otherwise. Returns whether it was pressed.
fn shares_section(ui: &mut Ui, shares: &[boxcraft_engine::Share], (on, reason): (bool, Option<&'static str>)) -> bool {
    let rows: Vec<(String, String)> = shares
        .iter()
        .map(|share| {
            let access = if share.read_only { "Read-only" } else { "Read and write" };
            // The access first, then the host folder on a line of its own: paths are long.
            let home = std::env::var("HOME").ok().filter(|home| !home.is_empty());
            let path = match home.as_deref().and_then(|home| share.path.strip_prefix(home)) {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
                _ => share.path.clone(),
            };
            (share.tag.clone(), format!("{access}\n{path}"))
        })
        .collect();
    let rows: Vec<(&str, &str)> = rows.iter().map(|(tag, what)| (tag.as_str(), what.as_str())).collect();
    let none = [("Folders", "None shared with the guest")];
    group(ui, "Shared folders", "folder", if rows.is_empty() { &none } else { &rows });
    let label = if shares.is_empty() { "Add a folder…" } else { "Change shared folders…" };
    let mut button = Button::new(label).icon(IconId::new("folder")).variant(Variant::SECONDARY).enabled(on);
    if let Some(reason) = reason.filter(|_| !on) {
        button = button.tooltip(TooltipSpec::new(label).disabled_text(reason));
    }
    button.show(ui).clicked()
}

fn group(ui: &mut Ui, name: &'static str, icon: &'static str, items: &[(&str, &str)]) {
    Divider::horizontal().show(ui);
    ui.horizontal(|ui| {
        Icon::new(IconId::new(icon).into()).show(ui);
        Text::new(name).role(TypeRole::Title).show(ui);
    });
    for &(key, value) in items {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(118.);
                caption(ui, key);
            });
            Text::new(value.to_string()).show(ui);
        });
    }
    ui.add_space(3.);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn native_menu_keeps_system_items_and_disables_unavailable_actions() {
    use craft_menu::{Builtin, MenuRole};

    let idle = native_layout(ToolbarState { available: true, ..Default::default() }, None);
    let app = idle.bar.menus.first().expect("app menu");
    assert_eq!(app.title, "BoxCraft");
    assert_eq!(app.role, MenuRole::App);
    assert!(idle.bar.menus.iter().any(|menu| menu.role == MenuRole::Window));
    let items = idle.bar.items();
    assert!(items.iter().any(|item| item.label == "About BoxCraft" && item.enabled));
    assert!(items.iter().any(|item| matches!(Builtin::of(&item.command), Some(Builtin::Quit))));
    // The preferences carry the system's own key for them, which is not the key of a machine's Settings.
    let preferences = items.iter().find(|item| item.command.id == "boxcraft.preferences").expect("preferences");
    assert_eq!(preferences.shortcut, Command::Preferences.shortcut());
    assert_ne!(preferences.shortcut, Command::Settings.shortcut());
    assert!(items.iter().any(|item| item.command.id == "boxcraft.download" && item.enabled));
    // The Command shortcuts sit on the native items, so the menu shows them and AppKit delivers them.
    for (id, command) in [
        ("boxcraft.new", Command::New),
        ("boxcraft.download", Command::Download),
        ("boxcraft.inspect", Command::Inspect),
        ("boxcraft.settings", Command::Settings),
        ("boxcraft.pause", Command::Pause),
        ("boxcraft.reset", Command::Reset),
        ("boxcraft.clone", Command::Clone),
        ("boxcraft.log", Command::Log),
        ("boxcraft.remove", Command::Remove),
    ] {
        let item = items.iter().find(|item| item.command.id == id).expect(id);
        assert_eq!(item.shortcut, command.shortcut(), "{id}");
        assert!(item.shortcut.is_some_and(|chord| chord.mods == craft_keymap::Mods::CMD), "{id}");
    }
    assert!(items.iter().any(|item| item.command.id == "boxcraft.power-off" && item.shortcut.is_none()));
    for (id, command) in [("boxcraft.add-existing", Command::AddExisting), ("boxcraft.export", Command::Export)] {
        let item = items.iter().find(|item| item.command.id == id).expect(id);
        assert_eq!(item.shortcut, command.shortcut(), "{id}");
    }
    assert!(items.iter().any(|item| item.command.id == "boxcraft.console" && !item.enabled));

    assert!(idle.bar.menus.iter().any(|menu| menu.title == "Machine"));
    let started = native_layout(
        ToolbarState { available: true, idle: true, media: true, start: true, ..Default::default() },
        None,
    );
    for command in ["boxcraft.settings", "boxcraft.media", "boxcraft.eject", "boxcraft.remove", "boxcraft.start-live"] {
        assert!(started.bar.items().iter().any(|item| item.command.id == command && item.enabled), "{command}");
        assert!(items.iter().any(|item| item.command.id == command && !item.enabled), "{command}");
    }

    let blocked = native_layout(ToolbarState::default(), None);
    assert!(blocked.bar.items().iter().any(|item| item.command.id == "boxcraft.download" && !item.enabled));
    let available = native_layout(ToolbarState { available: true, console: true, ..Default::default() }, None);
    assert!(available.bar.items().iter().any(|item| item.command.id == "boxcraft.console" && item.enabled));
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_shown_console_puts_its_own_commands_in_the_system_menu() {
    use crate::commands::Options;
    use crate::viewer::View;

    let running = Options { active: true, frame: true, suspend: true, ..Default::default() };
    let leave = |options: Options| ToolbarState {
        available: crate::commands::Command::Manager.enabled(options),
        ..Default::default()
    };
    for options in [running, Options { blocked: true, ..running }, Options { paused: true, active: false, ..running }] {
        let menus = View::default().entries(options);
        let state = leave(options);
        let layout = native_layout(state, Some(&menus));
        // The console's menus replace the Machine menu, and the app's own items stay.
        assert!(layout.bar.menus.iter().all(|menu| menu.title != "Machine"));
        let items = layout.bar.items();
        assert!(items.iter().any(|item| item.command.id == "boxcraft.about"));
        for entry in menus.iter().flat_map(|(_, entries)| entries) {
            // Each item is on in the system menu exactly when it is in the console's own menus, and runs it.
            let item = items.iter().find(|item| item.command.id == entry.id).expect("console item");
            assert_eq!(item.enabled, entry.enabled, "{}", entry.id);
            let pick = native_pick(&entry.id, false, state, Some(&menus));
            assert_eq!(pick.is_some(), entry.enabled, "{}", entry.id);
            assert!(pick.is_none_or(|pick| matches!(pick, NativePick::Console(_))), "{}", entry.id);
            // A dialog or job holds the bar.
            assert_eq!(native_pick(&entry.id, true, state, Some(&menus)), None);
        }
        // An app item leaves the console first, and only when the console lets it go.
        let preferences = native_pick("boxcraft.preferences", false, state, Some(&menus));
        assert_eq!(preferences.is_some(), !options.blocked);
        assert!(preferences.is_none_or(|pick| pick == NativePick::Leave(Command::Preferences)));
        // No machine page command runs behind the console.
        assert_eq!(native_pick("boxcraft.settings", false, state, Some(&menus)), None);
    }
    // Suspend, Pause and Power off reach the shown guest under the ids the Machine menu gives them.
    let menus = View::default().entries(running);
    for id in ["boxcraft.suspend", "boxcraft.pause", "boxcraft.power-off"] {
        assert_eq!(native_pick(id, false, leave(running), Some(&menus)), Some(NativePick::Console(id.into())));
    }
}

#[test]
fn machine_start_routes_iso_and_disk_to_the_reviewed_installer() {
    assert!(ToolbarState::default().boot_action(true).is_none());
    let live = ToolbarState { media: true, start: true, ..Default::default() };
    assert!(matches!(live.boot_action(true), Some(("Start from ISO", Command::Start, true))));
    let busy = ToolbarState { start: false, ..live };
    assert!(matches!(busy.boot_action(true), Some(("Start from ISO", Command::Start, false))));
    let installed = ToolbarState { disk: true, media: false, ..live };
    assert!(matches!(installed.boot_action(true), Some(("Start VM", Command::StartDisk, true))));
    let installer = ToolbarState { media: true, ..installed };
    assert!(matches!(installer.boot_action(true), Some(("Boot installer…", Command::Install, true))));
    assert!(matches!(installer.boot_action(false), Some(("Start VM", Command::StartDisk, false))));
}

#[test]
fn a_macos_guest_without_a_disk_starts_its_install_and_offers_no_iso() {
    // With or without a chosen file, the start action is the install review, and nothing boots or picks an ISO.
    for media in [false, true] {
        let state = ToolbarState {
            available: true,
            idle: true,
            start: true,
            manage: true,
            media,
            macos: true,
            ..Default::default()
        };
        let (label, command, enabled) = state.boot_action(true).expect("a start action");
        assert!(command == Command::Install && enabled && label.contains("macOS"), "{label}");
        assert_eq!(state.primary(), Some(Command::Install));
        let menu: Vec<_> = state.context_items().collect();
        assert!(menu.contains(&(label, Command::Install)), "{menu:?}");
        assert!(!menu.iter().any(|item| matches!(item.1, Command::Media | Command::Start)), "{menu:?}");
        // The system menu lists the same items, off, and says why.
        for command in [Command::Media, Command::Start] {
            let item = state.machine_items().into_iter().find(|item| item.2 == command).expect("listed");
            assert!(!item.3 && state.unavailable(command).is_some(), "{command:?}");
        }
        // The same machine as an ISO guest still picks and boots ISOs.
        let iso = ToolbarState { macos: false, ..state };
        assert!(iso.context_items().any(|item| item.1 == Command::Media));
    }
}

#[cfg(test)]
#[test]
fn row_menu_shows_export_off_with_the_reason_on_a_running_machine() {
    let running = ToolbarState {
        available: true,
        connect: true,
        reconnect: true,
        disk: true,
        running: true,
        ..Default::default()
    };
    let items: Vec<_> = running.context_menu_items().collect();
    let export = items.iter().find(|(_, command, _)| *command == Command::Export).expect("Export is listed");
    assert!(export.2.is_some_and(|why| why.contains("Power off")), "{export:?}");
    // Everything it offers is what the row can run, and only those run when picked.
    let offered: Vec<_> = items.iter().filter(|item| item.2.is_none()).map(|item| item.1).collect();
    assert_eq!(offered, running.context_items().map(|(_, command)| command).collect::<Vec<_>>());
}

#[test]
fn row_context_lists_only_the_available_machine_actions() {
    let commands = |state: ToolbarState| state.context_items().map(|(_, command)| command).collect::<Vec<_>>();
    let idle = commands(ToolbarState { available: true, idle: true, start: true, media: true, ..Default::default() });
    for command in [Command::Settings, Command::Media, Command::Start, Command::Eject, Command::Remove] {
        assert!(idle.contains(&command));
    }
    assert!(!idle.contains(&Command::New));
    assert!(!idle.contains(&Command::StartDisk));
    let with_disk = commands(ToolbarState {
        available: true,
        idle: true,
        start: true,
        disk: true,
        media: true,
        ..Default::default()
    });
    assert!(!with_disk.contains(&Command::Start));
    // Export is for a powered-off machine that has a disk.
    assert!(with_disk.contains(&Command::Export) && !idle.contains(&Command::Export));

    assert!(!idle.contains(&Command::Console));
    assert_eq!(commands(ToolbarState { available: true, console: true, ..Default::default() }), [Command::Console]);
    let background = ToolbarState { available: true, connect: true, reconnect: true, ..Default::default() };
    assert_eq!(
        commands(background),
        [
            Command::Connect,
            Command::Pause,
            Command::Shutdown,
            Command::Reset,
            Command::PowerOff,
            Command::Settings,
            Command::RawConfig
        ]
    );
    let paused = ToolbarState { paused: true, ..background };
    assert!(paused.context_items().any(|item| item == ("Resume", Command::Pause)));
    assert!(!commands(paused).contains(&Command::Shutdown));
    for command in [Command::Pause, Command::Shutdown, Command::Reset, Command::PowerOff] {
        assert!(!idle.contains(&command));
    }
    // A detached guest without a console to open still takes every power request.
    let detached = ToolbarState { reconnect: false, ..background };
    assert_eq!(
        commands(detached),
        [Command::Pause, Command::Shutdown, Command::Reset, Command::PowerOff, Command::Settings, Command::RawConfig]
    );
    assert!(ToolbarState { paused: true, ..detached }.context_items().any(|item| item == ("Resume", Command::Pause)));
    // A guest in this window's console can be powered off or removed from its row.
    let running = commands(ToolbarState { available: true, console: true, running: true, ..Default::default() });
    for command in [Command::Console, Command::PowerOff, Command::Remove] {
        assert!(running.contains(&command), "{command:?}");
    }
    // Settings opens on a running guest too, with only what the engine lets it change editable.
    assert!(running.contains(&Command::Settings) && running.contains(&Command::RawConfig));
    assert!(commands(ToolbarState { background: true, ..background }).contains(&Command::Remove));
    assert!(commands(ToolbarState::default()).is_empty());

    // Each group is one contiguous run, so menus need a single separator between groups.
    let groups: Vec<u8> = ToolbarState::default().machine_items().iter().map(|item| item.2.group()).collect();
    assert!(groups.is_sorted(), "{groups:?}");
    let stored = commands(ToolbarState { available: true, disk: true, connect: true, ..Default::default() });
    assert!(stored.contains(&Command::Reveal), "a running guest can still show where its disk lives");
    assert_eq!(stored.contains(&Command::Captures), PERSISTENT_HOST, "only QEMU on Linux records traffic");
}

#[test]
fn a_disk_guest_is_suspended_from_the_console_or_the_background_and_a_suspended_machine_resumes_first() {
    let commands = |state: ToolbarState| -> Vec<_> { state.context_items().map(|item| item.1).collect() };
    let background =
        ToolbarState { available: true, background: true, connect: true, disk: true, ..Default::default() };
    let shown = ToolbarState { available: true, console: true, running: true, disk: true, ..Default::default() };
    for state in [background, shown] {
        assert!(commands(state).contains(&Command::Suspend));
        assert!(
            !commands(ToolbarState { disk: false, ..state }).contains(&Command::Suspend),
            "a live session has no disk"
        );
        assert!(!commands(state).contains(&Command::DiscardState));
    }
    // Off with saved memory: a double click resumes, even with an installer disc chosen, and the state can be dropped.
    let off = ToolbarState {
        available: true,
        idle: true,
        disk: true,
        media: true,
        start: true,
        manage: true,
        ..Default::default()
    };
    let suspended = ToolbarState { suspended: true, ..off };
    assert_eq!(suspended.primary(), MANAGED_DISK_HOST.then_some(Command::StartDisk));
    assert_eq!(suspended.context_items().any(|item| item == ("Resume VM", Command::StartDisk)), MANAGED_DISK_HOST);
    assert!(commands(suspended).contains(&Command::DiscardState));
    assert!(!commands(suspended).contains(&Command::Install) && !commands(suspended).contains(&Command::Suspend));
    assert!(!commands(off).contains(&Command::DiscardState));
    assert!(off.unavailable(Command::DiscardState).is_some() && off.unavailable(Command::Suspend).is_some());
}

#[test]
fn a_disk_machine_starts_in_the_background_only_where_a_guest_outlives_its_console() {
    let item = |state: ToolbarState| {
        let found = state.machine_items().into_iter().find(|item| item.2 == Command::StartBackground);
        found.expect("listed on every host, so a host without it can say why")
    };
    let listed = |state: ToolbarState| state.context_items().any(|(_, command)| command == Command::StartBackground);
    let off = ToolbarState { available: true, idle: true, disk: true, start: true, ..Default::default() };
    assert_eq!(item(off).3, BACKGROUND_HOST);
    assert_eq!(listed(off), BACKGROUND_HOST);
    assert_eq!(off.unavailable(Command::StartBackground), (!BACKGROUND_HOST).then_some(NO_BACKGROUND_HOST));
    // Wherever it is on, the ordinary start is on as well: it is a second choice, not a replacement.
    for state in [off, ToolbarState { media: true, ..off }, ToolbarState { suspended: true, ..off }] {
        let start = state.machine_items().into_iter().find(|item| item.2 == Command::StartDisk).expect("start");
        assert!(start.3 || !item(state).3);
        assert_ne!(state.primary(), Some(Command::StartBackground), "a double click still opens the console");
    }
    // The choice names what it gives up before it is taken, and a suspended machine resumes.
    assert!(item(ToolbarState { no_console: true, ..off }).1.contains("no console"));
    assert!(!item(off).1.contains("no console"));
    assert!(item(ToolbarState { suspended: true, ..off }).1.starts_with("Resume"));
    // Each state that cannot start in the background is off, with its own sentence.
    let live = ToolbarState { disk: false, media: true, ..off };
    let empty = ToolbarState { disk: false, ..off };
    let shown = ToolbarState { available: true, console: true, running: true, disk: true, ..Default::default() };
    let outside = ToolbarState { available: true, background: true, connect: true, disk: true, ..Default::default() };
    let busy = ToolbarState { start: false, ..off };
    assert!(!item(busy).3, "whatever holds the ordinary start holds this one");
    let mut reasons = Vec::new();
    for state in [live, empty, shown, outside, ToolbarState::default()] {
        assert!(!item(state).3 && !listed(state));
        reasons.push(state.unavailable(Command::StartBackground).expect("a reason"));
    }
    if BACKGROUND_HOST {
        assert!(reasons[0].contains("live ISO"), "{}", reasons[0]);
        reasons.sort();
        reasons.dedup();
        assert_eq!(reasons.len(), 5, "{reasons:?}");
    }
    let key = Command::StartBackground.shortcut().expect("a key");
    assert_eq!(key, craft_keymap::Chord::new(craft_keymap::Mods::CMD, craft_keymap::Key::B));
    let listed = shortcuts(&boxcraft_engine::Preferences::default())
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .any(|(keys, _)| Some(keys) == Command::StartBackground.shortcut_text());
    assert!(listed, "the shortcuts page names the background start's key");
}

#[test]
fn double_click_runs_the_primary_action_and_disabled_commands_say_why() {
    let nothing = ToolbarState { available: true, ..Default::default() };
    assert_eq!(nothing.primary(), None);
    let live = ToolbarState { available: true, idle: true, media: true, start: true, ..Default::default() };
    assert_eq!(live.primary(), Some(Command::Start));
    assert_eq!(ToolbarState { start: false, ..live }.primary(), None, "a start that is off stays off");
    let background =
        ToolbarState { available: true, background: true, connect: true, reconnect: true, ..Default::default() };
    assert_eq!(background.primary(), Some(Command::Connect));
    let detached = ToolbarState { reconnect: false, ..background };
    assert_eq!(detached.primary(), None, "a background guest without a console here has nothing to open");
    let shown = ToolbarState { available: true, console: true, running: true, ..Default::default() };
    assert_eq!(shown.primary(), Some(Command::Console));
    // Whatever a double click runs is also in the row's menu, which rechecks it before running.
    for state in [live, background, shown] {
        assert!(state.context_items().any(|(_, command)| Some(command) == state.primary()));
    }

    // A reason is only ever given for a command that is off, and differs by what is missing.
    for state in [nothing, live, background, shown, ToolbarState::default(), ToolbarState { disk: true, ..live }] {
        for (_, label, command, enabled) in state.machine_items() {
            assert!(!enabled || state.unavailable(command).is_none(), "{label} is on, yet gives a reason");
        }
    }
    let idle = ToolbarState { media: false, ..live };
    let reasons = [
        nothing.unavailable(Command::Settings),
        background.unavailable(Command::Export),
        idle.unavailable(Command::Start),
        idle.unavailable(Command::Clone),
        nothing.unavailable(Command::Pause),
        shown.unavailable(Command::Pause),
        ToolbarState::default().unavailable(Command::Settings),
    ];
    assert!(reasons.iter().all(Option::is_some), "{reasons:?}");
    let mut distinct = reasons.to_vec();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), reasons.len(), "each missing thing has its own sentence: {reasons:?}");
}

#[cfg(test)]
#[test]
fn clone_follows_the_selected_machines_engine_and_shared_folders_do_not() {
    let commands = |state: ToolbarState| state.context_items().map(|(_, command)| command).collect::<Vec<_>>();
    let apple = ToolbarState { available: true, idle: true, manage: true, disk: true, ..Default::default() };
    let qemu = ToolbarState { clone: true, ..apple };
    assert!(commands(qemu).contains(&Command::Clone) && !commands(apple).contains(&Command::Clone));
    // Both engines of a Mac serve folders: QEMU over 9p and Apple's framework over virtiofs.
    for state in [apple, qemu] {
        assert_eq!(commands(state).contains(&Command::Shares), SHARES_HOST);
    }
    // Where a host has both engines, the control that is off says which engine it needs.
    assert_eq!(apple.unavailable(Command::Clone).is_some(), APPLE_MANAGED_HOST);
    assert_eq!(qemu.unavailable(Command::Clone), None);
}

/// The host preparation for one GPU: each step with whether it is done and the commands to paste, which
/// BoxCraft never runs. True when the owner asks to read the host again.
fn passthrough_guide(ui: &mut Ui, device: &boxcraft_engine::Device) -> bool {
    use craft_ui::text::SelectableText;
    Text::new(format!("Host preparation for {}", device.id)).show(ui);
    for (n, step) in device.guide.iter().enumerate() {
        ui.add_space(gaps(ui).stack);
        // Done or not is said in words, never by colour alone.
        let state = if step.done { "Done" } else { "To do" };
        Text::new(format!("{}. {}   ·   {state}", n + 1, step.title)).show(ui);
        caption(ui, &step.detail);
        if !step.commands.is_empty() {
            SelectableText::new(format!("Commands for step {}", n + 1), &step.commands.join("\n"))
                .mono()
                .multiline()
                .show(ui);
        }
    }
    let remaining: Vec<_> =
        device.guide.iter().filter(|step| !step.done).flat_map(|step| step.commands.iter().cloned()).collect();
    let again = ui
        .horizontal_wrapped(|ui| {
            if !remaining.is_empty() && action(ui, "Copy the remaining commands", "copy", Variant::SECONDARY) {
                ui.ctx().copy_text(remaining.join("\n"));
            }
            action(ui, "Check again", "refresh", Variant::GHOST)
        })
        .inner;
    caption(
        ui,
        &format!(
            "BoxCraft runs none of these and changes nothing on this computer. Run them yourself in a terminal, restart where a step says so, then choose Check again. {}",
            boxcraft_engine::NOT_CHECKED_ON_HARDWARE
        ),
    );
    again
}

#[cfg(test)]
mod guide_tests {
    use boxcraft_engine::{Device, SetupStep};
    use std::{cell::Cell, rc::Rc};

    fn step(title: &str, done: bool, command: &str) -> SetupStep {
        SetupStep { title: title.into(), done, detail: "Why.".into(), commands: vec![command.into()] }
    }

    /// Each stage says Done or To do in words, the copy button appears only while something is left, and
    /// Check again asks for the host to be read again.
    #[test]
    fn the_guide_says_each_state_in_words_and_check_again_asks_for_a_new_reading() {
        use craft_ui::testing::Fixture;
        let device = |done: bool| Device {
            id: "0000:01:00.0".into(),
            label: "Card".into(),
            gpu: true,
            blocked: None,
            steps: Vec::new(),
            warnings: Vec::new(),
            guide: vec![step("Turn on the IOMMU", true, "sudo true"), step("Raise the limit", done, "sudo false")],
        };
        for done in [false, true] {
            let asked = Rc::new(Cell::new(false));
            let seen = Rc::clone(&asked);
            let shown = device(done);
            let mut fixture = Fixture::new(move |ui| {
                if super::passthrough_guide(ui, &shown) {
                    seen.set(true);
                }
            });
            fixture.room(egui::vec2(900., 900.)).settle();
            let tree = fixture.tree();
            let names: Vec<String> =
                tree.keys().into_iter().filter_map(|key| Some(tree.name_of(key)?.to_owned())).collect();
            assert!(names.iter().any(|n| n.contains("Turn on the IOMMU") && n.ends_with("Done")), "{names:?}");
            let last = if done { "Done" } else { "To do" };
            assert!(names.iter().any(|n| n.contains("Raise the limit") && n.ends_with(last)), "{names:?}");
            assert_eq!(fixture.by_label("Copy the remaining commands").is_some(), !done);
            let again = fixture.by_label("Check again").expect("Check again");
            fixture.click(&again).settle();
            assert!(asked.get());
        }
    }
}
