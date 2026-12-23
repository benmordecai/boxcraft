//! The native Craft manager. Media selections live in this window. The Linux host also saves them beside the library.
mod activity;
mod appliance;
mod commands;
mod console;
mod credits;
mod download;
mod drives;
mod editor;
mod encryption;
mod existing;
mod export;
mod guest_icons;
mod guest_tools;
mod guests;
mod install;
mod macos;
mod manager;
mod media_library;
mod network;
mod preferences;
pub use preferences::{open_library, open_library_for_profile, path_overlaps_any};
mod raw;
mod remote;
mod remote_display;
mod shares;
mod terminal;
mod updates;
pub use updates::{UPDATE_APP, finish_update};
#[cfg(test)]
mod shots;
mod viewer;
use boxcraft_engine::{Control, Device, Passthrough};
use console::Running;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use boxcraft_engine::{
    Definition, Host, Machine, MachineId, Manager, Serial, Sort, Status, inspect, plan_install_with,
};
use craft_behavior::{IconId, Selection};
use craft_dialogs::{Answer, Dialogs, FileDialog, Wake};
use craft_theme::variant::Tone;
use craft_theme::{AppDefaults, AppId, ComponentSet, ModeChoice, Size, ThemeId, ThemePair, TypeRole, Variant};
use craft_ui::buttons::Button;
use craft_ui::contract::{
    Bind, CollectionEvent, PopupKind, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _,
    Sizing, Trigger,
};
use craft_ui::display::{Badge, Divider, Elide, Icon, Shade, Text};
use craft_ui::list::{List, ListRow};
use craft_ui::menu::{Menu, MenuItem};
use craft_ui::notices::Notice;
use craft_ui::runtime::access::Politeness;
use craft_ui::runtime::frame::FrameInput;
use craft_ui::sections::Section;
use craft_ui::shell::{SuiteFollow, app::ShellApp};
use craft_ui::text::{SelectableText, TextField};
use editor::{AfterSave, Editor, Event};
use egui::{Context, Panel, ScrollArea, Ui};

const PERSISTENT_HOST: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));
// Read once: the kernel module parameter changes only when the module is reloaded.
static NESTED: std::sync::LazyLock<Result<&'static str, String>> =
    std::sync::LazyLock::new(boxcraft_engine::nested_virtualization);
// A guest can run without this window and be shown, controlled and, when QEMU or Hyper-V runs it, opened
// from here: QEMU disk guests on Linux and on Apple silicon, detached Apple guests, and Hyper-V disk guests,
// whose VM runs on in the Hyper-V service. The window also holds several consoles at once on these hosts.
const BACKGROUND_HOST: bool = PERSISTENT_HOST || APPLE_MANAGED_HOST || HYPERV_MANAGED_HOST;
// Linux has the existing QEMU-only device, snapshot and forwarding features.
// Apple silicon runs a managed disk in QEMU or in Apple's framework, whichever created that disk:
// what a page offers there follows the machine's own engine (`Manager::disk_engine`), not the host.
const APPLE_MANAGED_HOST: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));
// Hyper-V runs a managed disk in BoxCraft's own console, with NAT on the Default Switch and no forwarding.
const HYPERV_MANAGED_HOST: bool = cfg!(all(target_os = "windows", target_arch = "x86_64"));
// QEMU offers host folders over virtio-9p on Linux and on a Mac, and Apple's framework over virtiofs.
// Hyper-V has neither.
const SHARES_HOST: bool = PERSISTENT_HOST || APPLE_MANAGED_HOST;
const MANAGED_DISK_HOST: bool = PERSISTENT_HOST || APPLE_MANAGED_HOST || HYPERV_MANAGED_HOST;
/// The preview of a machine with no picture: an unlit screen. It stands where the guest's own pixels do, so it is
/// content like them and stays dark in every theme.
#[expect(clippy::disallowed_methods, reason = "guest display content, not chrome: no theme token names it")]
const UNLIT_SCREEN: egui::Color32 = egui::Color32::from_gray(13);
/// What this host's managed disk is, as shown beside its capacity.
const DISK_FORMAT: &str = if HYPERV_MANAGED_HOST {
    "VHDX"
} else if APPLE_MANAGED_HOST {
    "raw image"
} else {
    "QCOW2"
};
/// What a machine's disk is, as shown beside its capacity. A disk that exists is named by the engine that
/// runs it, which is QEMU for a disk the CLI made on a Mac or on Windows. A disk still to be made is this host's.
fn disk_format(engine: Option<boxcraft_engine::DiskEngine>) -> &'static str {
    use boxcraft_engine::DiskEngine;
    match engine {
        Some(DiskEngine::Qemu) => "QCOW2",
        Some(DiskEngine::Apple) => "raw image",
        Some(DiskEngine::HyperV) => "VHDX",
        None => DISK_FORMAT,
    }
}

#[test]
fn an_existing_disk_is_named_by_its_own_engine_and_a_new_one_by_this_host() {
    use boxcraft_engine::DiskEngine;
    // A QEMU disk on a Mac was shown as a raw image, which is what Apple's framework runs.
    assert_eq!(disk_format(Some(DiskEngine::Qemu)), "QCOW2");
    assert_ne!(disk_format(Some(DiskEngine::Apple)), disk_format(Some(DiskEngine::Qemu)));
    assert_ne!(disk_format(Some(DiskEngine::HyperV)), disk_format(Some(DiskEngine::Qemu)));
    assert_eq!(disk_format(None), DISK_FORMAT);
}

fn virtual_cpus(cpus: u16) -> &'static str {
    if cpus == 1 { "virtual CPU" } else { "virtual CPUs" }
}
// Every disk here takes offline snapshots and full clones: QCOW2 on Linux, whole VHDX copies on Windows.
// A Mac has them for its QEMU disks only, so there each machine's own engine says (`drives::snapshots_supported`).
const DISK_COPY_HOST: bool = PERSISTENT_HOST || HYPERV_MANAGED_HOST;
const DISK_NETWORK_HOST: bool = MANAGED_DISK_HOST;

enum Pick {
    Installer(Option<MachineId>),
    /// A floppy image for the open settings, or for the drive of the running machine named here.
    Floppy(Option<MachineId>),
    Appliance,
    /// A machine or disk made elsewhere, to review before it is imported.
    Existing,
    /// Where the open export page writes.
    Export,
    SharedFolder,
    /// The log text shown when Save was chosen, so the file matches what the user read.
    Log(String),
    SupportBundle,
    /// The library file chosen on the preferences page, for the next start.
    Library,
}

/// Nightly-v1 configuration handed in by `boxcraft` when built on the nightly channel.
#[derive(Clone, Debug)]
pub struct NightlyConfig {
    pub profile_root: PathBuf,
    pub version: String,
    pub previous_unclean: bool,
    pub forbidden_roots: Vec<PathBuf>,
}

pub struct Desktop {
    #[cfg(target_os = "macos")]
    native_menu: Option<craft_menu::NativeMenu>,
    nightly: Option<NightlyConfig>,
    manager: Manager,
    host: Host,
    remote: remote::Page,
    appearance: SuiteFollow,
    selection: Option<MachineId>,
    editor: Option<Editor>,
    /// What the editor's footer asked for this frame, handled with the page's own events.
    editor_action: Option<editor::Event>,
    filter: String,
    /// List order for this window. Not saved.
    sort: Sort,
    /// The groups whose machines the list hides for this window. Not saved.
    closed_groups: std::collections::HashSet<String>,
    /// Last start per machine, read from beside the library. Refreshed on reload and after a start.
    starts: HashMap<MachineId, u64>,
    confirm_remove: bool,
    /// The remove question has moved on to deleting this machine's files.
    confirm_delete_files: Option<MachineId>,
    /// A question just appeared: the keyboard goes to its button that changes nothing, once.
    focus_question: bool,
    confirm_power: Option<Control>,
    /// Remove this machine once its guest has stopped, and delete its files then if asked.
    remove_when_off: Option<RemoveWhenOff>,
    /// Samples the selected background guest. Reset it whenever the selection changes.
    meter: activity::Meter,
    message: String,
    /// The status line as it was last read out, so a new one is announced once.
    announced: String,
    media: HashMap<MachineId, PathBuf>,
    dialogs: Dialogs<Pick>,
    preview: Option<appliance::Preview>,
    /// The review of a machine or disk made elsewhere, shown in place of the selected machine.
    existing: Option<existing::Review>,
    session: Option<Running>,
    /// Guests whose console this window holds while another one is in front. They keep running.
    parked: Vec<Running>,
    /// What the guests running outside this window said about themselves.
    outside: guests::Outside,
    views: HashMap<MachineId, viewer::View>,
    catalog: Option<download::Catalog>,
    /// The Disks and media page, shown in place of the selected machine.
    files: Option<media_library::Page>,
    devices: Option<Vec<Device>>,
    selected_devices: Passthrough,
    about: bool,
    /// The application preferences and their page.
    preferences: preferences::Panel,
    /// Shown in place of About: the keyboard shortcuts.
    shortcuts: bool,
    /// Help → Check for Updates… and its dialogs.
    updates: updates::Updates,
    /// How the About page lists the contributors.
    credits: credits::View,
    /// Shown in place of About: the scope, the gathered bundle and its preview or the error.
    support: Option<(Option<MachineId>, Option<boxcraft_engine::SupportBundle>, String)>,
    /// Shown in place of About: the bundled third-party software and the licence text being read.
    notices: Option<(boxcraft_engine::third_party::ThirdParty, Option<(String, String)>)>,
    page: Option<drives::Page>,
    job: Option<drives::Job>,
    background: std::collections::HashSet<MachineId>,
    /// Machines whose saved state waits for the next start, refreshed with `background`.
    suspended: std::collections::HashSet<MachineId>,
    next_probe: Option<std::time::Instant>,
    /// Results of the starts made when the window opened, then the names started and the failures so far.
    autostart: Option<(AutostartResults, Vec<String>, Vec<String>)>,
}

/// A machine name and how its start went.
type AutostartResults = std::sync::mpsc::Receiver<(String, Result<(), String>)>;

/// The status line for the machines started when the window opened.
fn autostart_line(started: &[String], failed: &[String]) -> String {
    let mut parts = Vec::new();
    if !started.is_empty() {
        parts.push(format!("Autostart: {} started in the background.", started.join(", ")));
    }
    parts.extend(failed.iter().map(|failure| format!("Autostart could not start {}.", failure.trim_end_matches('.'))));
    parts.join("  ")
}

#[test]
fn the_autostart_line_names_what_started_and_every_failure() {
    let (web, db) = ("Web".to_owned(), "Database: The disk is in use".to_owned());
    assert_eq!(autostart_line(&[], &[]), "");
    assert_eq!(autostart_line(&[web.clone(), "Mail".into()], &[]), "Autostart: Web, Mail started in the background.");
    assert_eq!(
        autostart_line(&[web], &[db]),
        "Autostart: Web started in the background.  Autostart could not start Database: The disk is in use."
    );
}

impl Desktop {
    /// A desktop on the default preferences, saved nowhere: what a test or an embedding starts with.
    pub fn new(ctx: &Context, manager: Manager, installer: Option<PathBuf>) -> Self {
        Self::with_preferences(ctx, manager, installer, boxcraft_engine::PreferenceStore::in_memory(), None)
    }

    /// A desktop that follows and saves the user's own preferences. `note` is shown with whatever their load found.
    pub fn with_preferences(
        ctx: &Context,
        manager: Manager,
        installer: Option<PathBuf>,
        preferences: boxcraft_engine::PreferenceStore,
        note: Option<String>,
    ) -> Self {
        Self::with_profile(ctx, manager, installer, preferences, note, None)
    }

    /// A desktop configured for either stable or an isolated nightly profile.
    pub fn with_profile(
        ctx: &Context,
        manager: Manager,
        installer: Option<PathBuf>,
        preferences: boxcraft_engine::PreferenceStore,
        note: Option<String>,
        nightly: Option<NightlyConfig>,
    ) -> Self {
        let selection = manager.machines().first().map(|m| m.id);
        // shortcut: BoxCraft ships one dark theme, so egui's own panels stay dark on a light
        // system. Only the visuals change: switching the window theme leaves Windows with a
        // white title bar and white buttons. Follow the system once a light theme pair exists.
        ctx.set_visuals_of(egui::Theme::Light, egui::Visuals::dark());
        let app = AppId::parse("boxcraft").expect("valid suite app ID");
        let appearance = SuiteFollow::open(
            ctx,
            app,
            AppDefaults {
                theme: ThemePair::same(ThemeId::parse("craft.artcraft").expect("valid theme ID")),
                mode: ModeChoice::Dark,
                size: Size::Comfortable,
                sizes: Default::default(),
                set: ComponentSet::Creative,
            },
        );
        let (ctx, egui_ctx) = (ctx.clone(), ctx.clone());
        let updates = match &nightly {
            Some(cfg) => updates::Updates::nightly(&cfg.profile_root, &cfg.version),
            None => updates::Updates::default(),
        };
        let preferences_panel = match &nightly {
            Some(cfg) => preferences::Panel::new_with_profile(
                preferences,
                Some(cfg.profile_root.join("library.boxcraft.json")),
                cfg.forbidden_roots.clone(),
            ),
            None => preferences::Panel::new(preferences),
        };
        let mut desktop = Self {
            #[cfg(target_os = "macos")]
            native_menu: Self::install_native_menu(&ctx, nightly.is_some()),
            nightly,
            starts: manager.last_starts(),
            manager,
            host: Host::probe(),
            remote: Default::default(),
            appearance,
            selection,
            editor: None,
            editor_action: None,
            filter: String::new(),
            sort: Sort::default(),
            closed_groups: Default::default(),
            confirm_remove: false,
            confirm_delete_files: None,
            focus_question: false,
            confirm_power: None,
            remove_when_off: None,
            meter: Default::default(),
            message: String::new(),
            announced: String::new(),
            media: HashMap::new(),
            dialogs: Dialogs::new(Wake::new(move || ctx.request_repaint())),
            session: None,
            parked: Vec::new(),
            outside: Default::default(),
            views: HashMap::new(),
            catalog: None,
            files: None,
            devices: None,
            selected_devices: Passthrough::default(),
            about: false,
            preferences: preferences_panel,
            shortcuts: false,
            updates,
            credits: Default::default(),
            support: None,
            notices: None,
            page: None,
            job: None,
            background: Default::default(),
            suspended: Default::default(),
            next_probe: None,
            preview: None,
            existing: None,
            autostart: None,
        };
        // shortcut: on Windows this window cannot yet show or control a QEMU disk guest, so its new disks
        // stay Hyper-V's. A Mac and Linux ignore the call.
        boxcraft_engine::keep_hyperv_disks();
        // Only a QEMU guest on Linux keeps running without a console. No console opens and the selection stays.
        if PERSISTENT_HOST && desktop.manager.machines().iter().any(|m| m.config.autostart) {
            let (sender, results) = std::sync::mpsc::channel();
            let (path, ctx) = (desktop.manager.path().to_owned(), egui_ctx);
            std::thread::spawn(move || {
                let Ok(manager) = Manager::open(Some(path)) else { return };
                let _ = manager.autostart(boxcraft_engine::AUTOSTART_DELAY, &mut |machine, result| {
                    let _ = sender.send((machine.config.name.clone(), result));
                    ctx.request_repaint();
                });
            });
            desktop.autostart = Some((results, Vec::new(), Vec::new()));
        }
        // Discs saved on this computer, for the machines whose start inserts them. A missing file is reported when
        // the machine starts.
        let manager = &desktop.manager;
        let kept = manager.machines().iter().filter(|m| PERSISTENT_HOST || manager.kept_disc(m.id).is_ok());
        desktop.media = kept.filter_map(|m| Some((m.id, manager.optical(m.id).ok()??))).collect();
        desktop.start_with_preferences(note);
        if let Some(iso) = installer {
            desktop.editor = Some(Editor::new(None, desktop.new_machine()));
            desktop.attach(None, iso);
        }
        desktop
    }

    /// Finish a "Power off and remove" once the guest has stopped.
    fn remove_stopped(&mut self) {
        let Some(pending) = self.remove_when_off.take() else { return };
        let id = pending.id;
        let message = if pending.delete {
            match self.manager.remove_deleting_files(id) {
                Ok(outcome) => Ok(format!("Machine powered off. {}", manager::removed_note(outcome))),
                // An engine can hold the disk for a moment after its guest has stopped. The engine refuses before it
                // removes anything, so try again at the next probe, and give up with its reason once the wait is over.
                Err(_) if pending.waited.is_none_or(|since| since.elapsed() < RELEASE_WAIT) => {
                    self.remove_when_off =
                        Some(RemoveWhenOff { waited: pending.waited.or(Some(Instant::now())), ..pending });
                    self.message =
                        "Machine powered off. Waiting for the guest to release its disk before deleting its files."
                            .into();
                    return;
                }
                Err(error) => {
                    Err(format!("Machine powered off, but it was not removed and its files were not deleted. {error}"))
                }
            }
        } else {
            self.manager
                .remove(id)
                .map(|kept| format!("Machine powered off and its definition removed. {}", manager::kept_note(kept)))
                .map_err(|error| format!("Machine powered off, but it was not removed. {error}"))
        };
        match message {
            Ok(message) => {
                self.media.remove(&id);
                self.views.remove(&id);
                self.select(self.manager.machines().first().map(|m| m.id));
                self.message = message;
            }
            Err(message) => self.message = message,
        }
    }

    fn select(&mut self, id: Option<MachineId>) {
        if let Some(r) = &mut self.session {
            r.meter = Default::default();
        }
        self.preview = None;
        self.existing = None;
        self.page = None;
        self.selection = id;
        // The selected machine's own console is the one in front.
        if let Some(id) = id {
            self.front(id);
        }
        self.editor = None;
        self.devices = None;
        self.selected_devices = Passthrough::default();
        self.catalog = None;
        self.files = None;
        self.about = false;
        self.preferences.open = false;
        self.shortcuts = false;
        self.notices = None;
        self.confirm_remove = false;
        self.confirm_delete_files = None;
        self.confirm_power = None;
        self.meter = Default::default();
        self.message.clear();
    }

    fn reload(&mut self) {
        if let Err(err) = self.manager.reload() {
            self.message = err.to_string();
            return;
        }
        self.host = Host::probe();
        self.starts = self.manager.last_starts();
        self.next_probe = None;
        let selection = self
            .selection
            .filter(|id| self.manager.get(*id).is_ok())
            .or_else(|| self.manager.machines().first().map(|m| m.id));
        self.select(selection);
        self.media.retain(|id, _| self.manager.get(*id).is_ok());
        self.views.retain(|id, _| self.manager.get(*id).is_ok());
        self.message = "Library reloaded".into();
    }

    fn library(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            Text::new("Machines").role(TypeRole::Title).show(ui);
            Badge::count(self.manager.machines().len() as u32).show(ui);
            let button =
                Button::new("Sort").icon(IconId::new("sort")).popup(PopupKind::Menu).variant(Variant::GHOST).show(ui);
            Menu::new("Sort machines").opened_by(&button.response, Trigger::Click).show(ui, |ui, _| {
                for &order in Sort::ALL {
                    if MenuItem::new(order.label()).radio_mark(self.sort == order).show(ui).ran {
                        self.sort = order;
                    }
                }
            });
        });
        ui.add_space(10.);
        ui.allocate_ui(egui::vec2(ui.available_width(), 32.), |ui| {
            TextField::search("Search machines", Bind::bound(&mut self.filter))
                .placeholder("Search machines")
                .sizing(Sizing::Fill)
                .show(ui);
        });
        ui.add_space(8.);
        let query = self.filter.to_lowercase();
        let visible: Vec<_> = self
            .manager
            .listing(self.sort, &self.starts)
            .into_iter()
            .filter(|m| m.config.name.to_lowercase().contains(&query) || m.config.guest.to_lowercase().contains(&query))
            .collect();
        if visible.is_empty() {
            caption(
                ui,
                if self.manager.machines().is_empty() {
                    "Your machines will appear here."
                } else {
                    "No matching machines"
                },
            );
            return;
        }
        // The status dot takes the theme's status inks, so it follows every theme.
        let tokens = craft_ui::runtime::env::Env::of(ui).tokens.clone();
        let dot = |tone: Tone| craft_ui::style::DataColor::new(craft_ui::style::rgba_color(tone.ink(tokens.tokens())));
        let rows = Rows::new(&visible, &self.closed_groups);
        // No row shows as selected while a page for a machine still to be made is open.
        let shown = self.preview.is_none() && self.editor.as_ref().is_none_or(|e| e.id.is_some());
        let mut selection =
            self.selection.filter(|_| shown).map(Row::Machine).map_or_else(Selection::default, Selection::single);
        // One Tab stop: Up, Down, Home and End move the selection, Left and Right close and open a group,
        // Enter does what a double click does and the Menu key or Shift+F10 opens the row's menu.
        let out = List::<Row>::new("Machines")
            .tree(true)
            .select(SelectMode::Single)
            .enabled(!self.busy())
            .selection(Bind::bound(&mut selection))
            .show_items(ui, &rows, &mut |row, item| match row {
                Row::Group(name) => ListRow::new(name.clone()).depth(0).group(item.row.open).state(item.row.clone()),
                Row::Machine(id) => {
                    let Some(machine) = visible.iter().find(|m| m.id == *id) else { return ListRow::spacer() };
                    let cfg = &machine.config;
                    let status = self.status(machine.id);
                    let row = ListRow::new(cfg.name.clone()).depth(usize::from(!cfg.group.is_empty()));
                    let row = if cfg.favorite { row.trailing_icon(IconId::new("star"), "Favorite") } else { row };
                    row.detail(format!("{}   ·   {status}", cfg.guest))
                        .icon({
                            let icon = guest_icons::icon(&cfg.guest);
                            match status {
                                "Running" | "In background" => icon.badge(dot(Tone::Good)),
                                "Working" | "Paused" => icon.badge(dot(Tone::Warn)),
                                _ => icon,
                            }
                        })
                        .state(item.row.clone())
                }
            });
        let mut chosen = None;
        let mut menu_action = None;
        for event in &out.events {
            match event {
                CollectionEvent::Selection { .. } => {
                    if let Some(Row::Machine(id)) = selection.items.first() {
                        chosen = Some(*id);
                    }
                }
                // A click on the selected row leaves a page such as Settings for the machine's overview.
                CollectionEvent::Picked { key: Row::Machine(id), .. } => chosen = Some(*id),
                // Enter or a double click starts the machine or opens its console, as its primary button does.
                CollectionEvent::Activate(Row::Machine(id)) => menu_action = self.machine_double_click(*id),
                CollectionEvent::Open(change) => {
                    if let Row::Group(name) = &change.key {
                        if change.open {
                            self.closed_groups.remove(name);
                        } else {
                            self.closed_groups.insert(name.clone());
                        }
                    }
                }
                // Enter on a group's row opens or closes it.
                CollectionEvent::Activate(Row::Group(name)) if !self.closed_groups.remove(name) => {
                    self.closed_groups.insert(name.clone());
                }
                _ => {}
            }
        }
        if let Some(Row::Machine(id)) = out.menu.as_ref().map(|request| &request.key)
            && let Some(machine) = visible.iter().find(|m| m.id == *id)
            && let Some(action) = self.machine_context_menu(ui, machine, &self.manager.groups(), &out.response)
        {
            menu_action = Some(action);
        }
        if let Some(request) = menu_action {
            self.run_machine_context(request);
        } else if let Some(id) = chosen {
            self.select(Some(id));
        }
    }

    fn host_info(&mut self, ui: &mut Ui, short: bool) {
        section(ui, "This computer");
        let platform = match self.host.os {
            "windows" => "Windows",
            "macos" => "macOS",
            "linux" => "Linux",
            "freebsd" => "FreeBSD",
            os => os,
        };
        let ready = matches!(self.host.status, Status::Available { .. } | Status::NativeReady);
        if short && ready && self.host.fallback.is_none() {
            ui.horizontal(|ui| {
                Icon::new(IconId::new("check").into()).tone(Tone::Good).show(ui);
                let qemu =
                    self.host.qemu.as_ref().map(|qemu| format!("  ·  {}", qemu.status_line())).unwrap_or_default();
                // The whole line stays the accessible name when it is cut short.
                Text::new(format!("Ready  ·  {platform}  ·  {}{qemu}", self.host.arch)).elide(Elide::End).show(ui);
            });
            self.remote_button(ui);
            return;
        }
        ui.horizontal(|ui| {
            crate::guest_icons::show(ui, platform, platform);
            Text::new(format!("{platform}  ·  {}", self.host.arch)).show(ui);
        });
        let (available, detail) = match &self.host.status {
            Status::Available { .. } | Status::NativeReady => (true, None),
            Status::Unavailable { reason } => (false, Some(reason.clone())),
            Status::Planned => (false, Some("Support for this platform is planned.".to_owned())),
            Status::Unsupported => (false, Some("This platform is not supported.".to_owned())),
        };
        ui.horizontal(|ui| {
            let (icon, tone, label) = if available {
                ("check", Tone::Good, "Virtualization available")
            } else {
                ("x_circle", Tone::Bad, "Virtualization unavailable")
            };
            Icon::new(IconId::new(icon).into()).tone(tone).show(ui);
            Text::new(label).show(ui);
        });
        if let Some(detail) = &detail {
            caption(ui, detail);
        }
        if let Some(qemu) = &self.host.qemu {
            ui.horizontal(|ui| {
                Icon::new(IconId::new("check").into()).tone(Tone::Good).show(ui);
                Text::new(qemu.status_line()).show(ui);
            });
        }
        // Why guests run in Hyper-V rather than QEMU. Its steps come first: QEMU needs only that feature.
        let fallback = self.host.fallback.clone();
        if let Some(fallback) = &fallback {
            caption(ui, fallback);
        }
        // The reasons come from crates/host/native/hyper-v.ps1 and crates/host/src/windows.rs.
        let setup = [fallback.as_deref(), detail.as_deref()].into_iter().flatten().find_map(|reason| {
            if reason.contains("Windows Hypervisor Platform is not turned on") {
                Some((
                    "Windows Features",
                    [
                        "1. Open Windows Features and approve the prompt.",
                        "2. Tick Windows Hypervisor Platform, then choose OK.",
                        "3. Restart Windows and reopen BoxCraft.",
                    ],
                ))
            } else if reason.contains("Hyper-V is not enabled") {
                Some((
                    // "Open Windows Features" does not fit the side panel.
                    "Windows Features",
                    [
                        "1. Open Windows Features and approve the prompt.",
                        "2. Tick Hyper-V, then choose OK.",
                        "3. Restart Windows and reopen BoxCraft.",
                    ],
                ))
            } else if reason.contains("Hyper-V Administrators") {
                Some((
                    "Users and Groups",
                    [
                        "1. Open Users and Groups and approve the prompt.",
                        "2. In Groups, open Hyper-V Administrators and add your account.",
                        "3. Sign out of Windows, sign in and reopen BoxCraft.",
                    ],
                ))
            } else {
                None
            }
        });
        if let Some((button, steps)) = setup {
            for step in steps {
                Text::new(step).show(ui);
            }
            // The fallback's steps can come first, so name the tool by the steps shown, not by `detail`.
            let reason = if button == "Users and Groups" { "Hyper-V Administrators" } else { "Windows Features" };
            if action(ui, button, "settings", Variant::PRIMARY)
                && let Err(error) = boxcraft_engine::open_hypervisor_setup(reason)
            {
                self.message = error;
            }
        }
        self.remote_button(ui);
    }

    /// Whether the body shows the machine editor rather than another page, in the order `body` decides.
    fn editor_page(&self) -> bool {
        self.page.is_none()
            && self.job.is_none()
            && self.files.is_none()
            && self.catalog.is_none()
            && !self.about
            && self.existing.is_none()
            && self.preview.is_none()
            && self.editor.is_some()
    }

    fn remote_button(&mut self, ui: &mut Ui) {
        if Button::new("Remote host…")
            .variant(Variant::SECONDARY)
            .enabled(!self.busy() && !self.confirm_remove && !self.dialogs.is_open() && self.dialogs.queued() == 0)
            .show(ui)
            .clicked()
        {
            self.remote.open();
        }
    }

    fn reveal(&mut self, dir: PathBuf) {
        self.message = format!("Folder: {}", dir.display());
        // The file manager can take seconds to answer. Keep it off the frame loop.
        std::thread::spawn(move || craft_platform::open::reveal(&dir));
    }

    fn choose_iso(&mut self, machine: Option<MachineId>) {
        let dialog = FileDialog::open().title("Choose a trusted installer image").filter("ISO image", &["iso"]);
        // A new machine on a Mac with Apple silicon may also start from a macOS restore image.
        let dialog = if APPLE_MANAGED_HOST && machine.is_none() && self.editor.as_ref().is_some_and(|e| e.id.is_none())
        {
            dialog.filter("macOS restore image", &["ipsw"])
        } else {
            dialog
        };
        self.dialogs.ask(dialog, Pick::Installer(machine));
    }

    fn choose_floppy(&mut self, machine: Option<MachineId>) {
        self.dialogs.ask(
            FileDialog::open()
                .title("Choose a trusted floppy image")
                .filter("Floppy image", &["img", "ima", "flp", "vfd", "dsk"])
                .filter("All files", &["*"]),
            Pick::Floppy(machine),
        );
    }

    /// Put another disk, or none, in the drive of the running machine and remember it. The write
    /// protection chosen in Settings is kept.
    fn swap_floppy(&mut self, id: MachineId, image: Option<PathBuf>) {
        let writable = self.manager.floppy(id).ok().flatten().is_some_and(|floppy| floppy.writable);
        let name = image.as_ref().and_then(|image| image.file_name()).map(|name| name.to_string_lossy().into_owned());
        let text = match self.manager.set_floppy(id, image.as_deref().map(|image| (image, writable))) {
            Ok(_) if name.is_none() => "Floppy ejected".to_owned(),
            Ok(true) => format!("Floppy changed to {}", name.unwrap_or_default()),
            Ok(false) => "Floppy saved for the next start".to_owned(),
            Err(error) => error,
        };
        match self.session.iter_mut().chain(&mut self.parked).find(|active| active.id == id) {
            Some(active) => active.note(text),
            None => self.message = text,
        }
    }

    pub fn preview_appliance(&mut self, path: PathBuf) {
        match inspect(&path) {
            Ok(appliance) => {
                self.message.clear();
                self.preview = Some(appliance::Preview::new(path, appliance, &self.manager));
            }
            Err(err) => self.message = err.to_string(),
        }
    }

    /// Select or clear a machine's disc. Where QEMU runs the disk on Linux or a Mac it is also saved beside the library.
    fn set_media(&mut self, id: MachineId, iso: Option<PathBuf>) {
        let kept = PERSISTENT_HOST || iso.is_none() || self.manager.kept_disc(id).is_ok();
        if kept && let Err(error) = self.manager.set_optical(id, iso.as_deref()) {
            self.message = error;
            return;
        }
        match iso {
            Some(path) => self.media.insert(id, path),
            None => self.media.remove(&id),
        };
    }

    fn attach(&mut self, id: Option<MachineId>, path: PathBuf) {
        self.message.clear();
        if let Some(id) = id {
            self.set_media(id, Some(path));
        } else if let Some(editor) = &mut self.editor
            && editor.id.is_some()
        {
            // Settings for an existing machine: swap the disc and keep its hardware.
            editor.iso = Some(path);
        } else if let Some(editor) = &mut self.editor
            && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ipsw"))
        {
            editor.choose_macos(Some(path));
        } else if let Some(editor) = &mut self.editor {
            match plan_install_with(&path, &self.preferences.get().new_machine()) {
                Ok(plan) => editor.suggest(path, plan),
                Err(err) => self.message = err.to_string(),
            }
        }
    }

    fn save(&mut self) -> Result<(), editor::Refused> {
        let Some(editor) = &self.editor else { return Ok(()) };
        let mut config = editor.checked()?;
        let mut grow = None;
        let id = if let Some(id) = editor.id {
            // An attached disk fixes the saved capacity. Save the rest, then grow it off the frame loop.
            let saved = &self.manager.get(id)?.config;
            // A running guest keeps everything but what the engine lets it change, as its page showed it.
            if editor.running {
                config = boxcraft_engine::running_changes(saved, &config);
            }
            let (current, secure) = (saved.disk_gib, saved.secure_boot);
            if editor.fixed_disk && config.disk_gib != current {
                grow = Some(std::mem::replace(&mut config.disk_gib, current));
            }
            // An attached disk's variables file belongs to its firmware build. Changing that is its own step.
            let mut secure_boot = None;
            if editor.fixed_disk && config.secure_boot != secure {
                if !editor.replace_variables {
                    return Err(editor::Refused {
                        message: "Tick \"Replace this machine's UEFI variables file\" under Secure Boot to change it, or set Secure Boot back.".into(),
                        field: Some(editor::Field::SecureBoot),
                    });
                }
                secure_boot = Some(std::mem::replace(&mut config.secure_boot, secure));
            }
            self.manager.update(id, config)?;
            if let Some(mode) = secure_boot {
                self.manager.set_secure_boot(id, mode, true)?;
            }
            id
        } else {
            self.manager.create(config)?
        };
        let iso = editor.iso.clone();
        let floppy = (editor.fixed_disk && editor.no_floppy.is_none()).then(|| editor.floppy.clone());
        self.filter.clear();
        self.select(Some(id));
        self.message = "Machine definition saved".into();
        // A definition allocates nothing, so it is saved. Creating the disk refuses until the capacity fits.
        if let Ok(machine) = self.manager.get(id)
            && machine.disk.is_none()
            && let Some(reason) = self.manager.disk_space_shortfall(machine.config.disk_gib)
        {
            self.message = format!("Machine definition saved without a disk. {reason}");
        }
        if iso.as_ref() != self.media.get(&id) {
            self.set_media(id, iso);
        }
        if let Some(floppy) = floppy
            && self.manager.floppy(id).ok().flatten().map(|saved| (saved.image, saved.writable)) != floppy
            && let Err(error) =
                self.manager.set_floppy(id, floppy.as_ref().map(|(image, writable)| (image.as_path(), *writable)))
        {
            self.message = error;
        }
        if let Some(gib) = grow {
            self.begin(id, drives::Request::Resize(gib));
        }
        Ok(())
    }

    /// Gather a support bundle for one machine or the whole library and show it. Nothing is written yet.
    fn show_support(&mut self, scope: Option<MachineId>) {
        // shortcut: gathers on the UI thread (four tool version calls), move to a job if it ever stalls a frame.
        let (bundle, text) = match self.manager.support_bundle(scope) {
            Ok(bundle) => {
                let text = bundle.preview();
                (Some(bundle), text)
            }
            Err(error) => (None, error),
        };
        self.support = Some((scope, bundle, text));
        self.about = true;
    }

    fn shortcuts_page(&mut self, ui: &mut Ui) {
        heading(ui, "Keyboard shortcuts");
        if action(ui, "Back", "arrow_left_fixed", Variant::GHOST) {
            self.shortcuts = false;
            return;
        }
        for (group, rows) in manager::shortcuts(self.preferences.get()) {
            ui.add_space(gaps(ui).item);
            section(ui, group);
            // The keys column is the same width in every group, in control heights, so the groups line up.
            const COLUMNS: &[craft_behavior::ColumnWidth] =
                &[craft_behavior::ColumnWidth::Controls(7.), craft_behavior::ColumnWidth::Content];
            craft_ui::layout_components::Grid::new(COLUMNS).fit(craft_ui::layout::GridFit::Fixed).show(ui, |ui, _| {
                for (keys, what) in &rows {
                    Text::new(keys.clone()).show(ui);
                    Text::new(*what).show(ui);
                }
            });
        }
    }

    fn notices_page(&mut self, ui: &mut Ui) {
        heading(ui, "Third-party software");
        if action(ui, "Back", "arrow_left_fixed", Variant::GHOST) {
            self.notices = None;
            return;
        }
        let Some((notices, open)) = &mut self.notices else { return };
        caption(ui, &notices.note);
        match &self.host.qemu {
            Some(qemu) => {
                Text::new(format!("In use: {}", qemu.summary())).show(ui);
                SelectableText::new("QEMU path", &qemu.path.display().to_string()).mono().multiline().show(ui);
            }
            None => {
                Text::new("In use: no QEMU was found.").show(ui);
            }
        }
        let Some(bundle) = &notices.bundle else { return };
        section(ui, "Components");
        for c in &bundle.components {
            Text::new(format!("{} {}   ·   {}", c.name, c.version, c.license)).show(ui);
            if !c.source.is_empty() {
                caption(ui, &c.source);
            }
        }
        section(ui, "Source code");
        SelectableText::new("Source code offer", &bundle.source_offer).mono().multiline().show(ui);
        section(ui, "Licence texts");
        ui.horizontal_wrapped(|ui| {
            for name in &bundle.licenses {
                if Button::new(name.clone()).icon(IconId::new("info")).variant(Variant::SECONDARY).show(ui).clicked() {
                    let text = boxcraft_engine::third_party::license_text(bundle, name).unwrap_or_else(|e| e);
                    *open = Some((name.clone(), text));
                }
            }
        });
        if let Some((name, text)) = open {
            Divider::horizontal().show(ui);
            Text::new(name.clone()).show(ui);
            SelectableText::new(format!("{name} licence text"), text.as_str()).mono().multiline().show(ui);
        }
    }

    fn support_page(&mut self, ui: &mut Ui) {
        let Some((scope, bundle, text)) = &self.support else { return };
        let scope = *scope;
        let name = scope.and_then(|id| self.manager.get(id).ok()).map_or("Whole library", |m| m.config.name.as_str());
        heading(ui, &format!("Support bundle   ·   {name}"));
        caption(
            ui,
            "BoxCraft sends nothing anywhere. Save writes one ZIP file holding exactly the text below, for you to \
             review and share yourself. Your home folder, the library folder, shared-folder paths and MAC addresses \
             are replaced. Machine names are kept. Disk contents, screenshots, serial output, the clipboard and \
             installer media are never included.",
        );
        ui.add_space(12.);
        let (mut back, mut save, mut whole) = (false, false, false);
        ui.horizontal_wrapped(|ui| {
            back = action(ui, "Back", "arrow_left_fixed", Variant::GHOST);
            save = bundle.is_some() && action(ui, "Save bundle…", "save", Variant::SECONDARY);
            whole = scope.is_some() && action(ui, "Include whole library", "folder", Variant::SECONDARY);
        });
        Divider::horizontal().show(ui);
        if bundle.is_some() {
            SelectableText::new("Support bundle contents", text).mono().multiline().show(ui);
        } else {
            problem(ui, text);
        }
        if back {
            self.about = false;
            self.support = None;
        } else if save {
            self.dialogs.ask(
                FileDialog::save()
                    .title("Save support bundle")
                    .file_name("BoxCraft support bundle.zip")
                    .filter("ZIP archive", &["zip"]),
                Pick::SupportBundle,
            );
        } else if whole {
            self.show_support(None);
        }
    }

    fn body(&mut self, ui: &mut Ui) {
        // Each page chooses a reading width; the catalog has a wider grid layout.
        if self.catalog.is_none() || self.page.is_some() || self.job.is_some() {
            ui.set_max_width(ui.available_width().min(920.));
        }
        ui.spacing_mut().item_spacing.y = 7.;
        if self.page.is_some() || self.job.is_some() {
            self.storage_page(ui);
        } else if self.files.is_some() {
            self.media_library_page(ui);
        } else if let Some(catalog) = &mut self.catalog {
            match catalog.show(ui, self.manager.path().with_file_name("Media")) {
                Some(download::Event::Close) => self.catalog = None,
                Some(download::Event::Use { path, pinned }) => {
                    self.catalog = None;
                    if self.editor.is_none() {
                        self.editor = Some(Editor::new(None, self.new_machine()));
                    }
                    self.attach(None, path);
                    self.message = if pinned {
                        "Image verified. Review the configuration before creating the machine."
                    } else {
                        "ISO downloaded. Review the configuration before creating the machine."
                    }
                    .into();
                }
                None => {}
            }
        } else if self.preferences.open {
            self.preferences_page(ui);
        } else if self.about && self.support.is_some() {
            self.support_page(ui);
        } else if self.about && self.shortcuts {
            self.shortcuts_page(ui);
        } else if self.about && self.notices.is_some() {
            self.notices_page(ui);
        } else if self.about {
            match &self.nightly {
                Some(nightly) => {
                    heading(ui, "About BoxCraft Nightly");
                    Text::new(format!("Version {}   ·   Nightly build", nightly.version)).show(ui);
                }
                None => {
                    heading(ui, "About BoxCraft");
                    Text::new(format!("Version {}   ·   Experimental build", env!("CARGO_PKG_VERSION"))).show(ui);
                }
            }
            let engines = match &self.host.qemu {
                Some(qemu) => format!("{}   ·   {}", self.host.backend, qemu.status_line()),
                None => self.host.backend.to_string(),
            };
            caption(ui, &engines);
            ui.add_space(gaps(ui).inline);
            ui.horizontal_wrapped(|ui| {
                if action(ui, "Back", "arrow_left_fixed", Variant::GHOST) {
                    self.about = false;
                }
                if action(ui, "Keyboard shortcuts", "keyboard", Variant::SECONDARY) {
                    self.shortcuts = true;
                }
                if action(ui, "Third-party software", "info", Variant::SECONDARY) {
                    self.notices = Some((boxcraft_engine::third_party::third_party(), None));
                }
            });
            ui.add_space(10.);
            self.credits.show(ui);
        } else if self.existing.is_some() {
            self.existing_page(ui);
        } else if let Some(preview) = &mut self.preview {
            if preview.show(ui, &self.manager, self.session.is_none()) {
                self.preview = None;
            }
        } else if let Some(editor) = &mut self.editor {
            let event = ui.push_id(editor.id, |ui| editor.show(ui)).inner.or(self.editor_action.take());
            match event {
                Some(Event::Catalog) => self.catalog = Some(Default::default()),
                Some(Event::ChooseIso) => self.choose_iso(None),
                Some(Event::ChooseFloppy) => self.choose_floppy(None),
                Some(Event::Open(page)) => self.open_linked(page),
                Some(Event::AddDataDisk(gib)) => {
                    if let Some(id) = self.editor.as_ref().and_then(|editor| editor.id) {
                        self.begin(id, drives::Request::AddDataDisk(gib));
                    }
                }
                Some(Event::RemoveDataDisk(disk)) => {
                    if let Some(id) = self.editor.as_ref().and_then(|editor| editor.id) {
                        self.begin(id, drives::Request::RemoveDataDisk(disk));
                    }
                }
                Some(Event::RevealDisk) => {
                    let id = self.editor.as_ref().and_then(|editor| editor.id);
                    if let Some(dir) = id.and_then(|id| self.manager.disk_dir(id).ok()) {
                        self.reveal(dir);
                    }
                }
                Some(Event::Save(follow_up)) => match self.save() {
                    // Said beside the field it is about, and again in the status line.
                    Err(refused) => {
                        self.message.clone_from(&refused.message);
                        if let Some(editor) = &mut self.editor {
                            editor.refuse(refused);
                        }
                    }
                    Ok(()) => match follow_up {
                        Some(AfterSave::Start) => self.start_selected_live(),
                        Some(AfterSave::ReviewInstall) => {
                            if let Some(id) = self.selection {
                                self.review(id);
                            }
                        }
                        None => {}
                    },
                },
                Some(Event::Cancel) => self.select(self.selection),
                None => {}
            }
        } else if let Some(id) = self.selection {
            self.details(ui, id);
        } else {
            self.welcome(ui)
        }
    }
}

impl ShellApp for Desktop {
    fn frame_input(&mut self) -> FrameInput {
        FrameInput::new(Default::default())
    }

    fn suite_follow(&mut self) -> Option<&mut SuiteFollow> {
        Some(&mut self.appearance)
    }

    fn logic(&mut self, ctx: &Context) {
        self.remote.poll();
        for (pick, answer) in self.dialogs.take_answers() {
            match answer {
                Answer::Paths(paths) => {
                    if let Some(path) = paths.into_iter().next() {
                        match pick {
                            Pick::Installer(id) => self.attach(id, path),
                            Pick::Floppy(Some(id)) => self.swap_floppy(id, Some(path)),
                            Pick::Floppy(None) => {
                                if let Some(editor) = &mut self.editor {
                                    let writable = editor.floppy.as_ref().is_some_and(|(_, writable)| *writable);
                                    editor.floppy = Some((path, writable));
                                }
                            }
                            Pick::Appliance => self.preview_appliance(path),
                            Pick::Existing => self.review_existing(path),
                            Pick::Export => {
                                if let Some(drives::Page::Export(form)) = &mut self.page {
                                    form.chosen(path);
                                }
                            }
                            Pick::Log(text) => {
                                self.message = match std::fs::write(&path, text) {
                                    Ok(()) => format!("Log saved to {}", path.display()),
                                    Err(error) => format!("Could not save the log. {error}"),
                                };
                            }
                            Pick::SupportBundle => {
                                // The save dialog already asked before replacing a file.
                                if let Some((_, Some(bundle), _)) = &self.support {
                                    self.message = match bundle.save(&path, true) {
                                        Ok(()) => format!("Support bundle saved to {}", path.display()),
                                        Err(error) => format!("Could not save the support bundle. {error}"),
                                    };
                                }
                            }
                            Pick::Library => self.choose_library(&path),
                            Pick::SharedFolder => {
                                if let Some(drives::Page::Shares(folders)) = &mut self.page {
                                    folders.add(&path);
                                }
                            }
                        }
                    }
                }
                Answer::Unavailable(err) => self.message = err,
                _ => {}
            }
        }
        if let Some((results, started, failed)) = &mut self.autostart {
            let mut done = false;
            loop {
                match results.try_recv() {
                    Ok((name, Ok(()))) => started.push(name),
                    Ok((name, Err(error))) => failed.push(format!("{name}: {error}")),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
                self.message = autostart_line(started, failed);
                self.starts = self.manager.last_starts();
                self.next_probe = None;
            }
            if done {
                self.autostart = None;
            }
        }
        match self.session.as_mut().and_then(|active| Some((active.id, active.floppy_request.take()?))) {
            Some((id, true)) => self.choose_floppy(Some(id)),
            Some((id, false)) => self.swap_floppy(id, None),
            None => {}
        }
        #[cfg(target_os = "macos")]
        self.poll_native_menu(ctx);
        self.poll_storage(ctx);
        self.poll_appliance_import(ctx);
        self.poll_download(ctx);
        self.poll_existing_import(ctx);
        self.apply_console_rules();
        self.poll_parked(ctx);
        if let Some(active) = &mut self.session {
            // The saved choice answers the close question before it is asked.
            if ctx.input(|i| i.viewport().close_requested())
                && active.session.persistent()
                && self.manager.get(active.id).is_ok_and(|m| self.preferences.get().keeps_running_on_close(&m.config))
            {
                active.keep_running();
            }
            active.update(ctx);
            let result = active.session.try_wait();
            if matches!(result, Ok(None)) {
                ctx.request_repaint_after(Duration::from_millis(if active.visible { 20 } else { 350 }));
                return;
            }
            if let Some(active) = self.session.take() {
                self.ended(ctx, active, result);
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.draw(ui);
        // Over every page, the console included. Nothing installs while a guest runs here or a job works.
        let idle = !self.hosts_guests() && !self.busy();
        self.updates.show(ui, idle);
    }
}

impl Desktop {
    /// A guest in this window has stopped: say how, and finish what waited for it.
    fn ended(&mut self, ctx: &Context, mut active: Running, result: std::io::Result<Option<std::process::ExitStatus>>) {
        match result {
            Ok(None) => {}
            Ok(Some(status)) if status.success() || active.stopping.is_some() => {
                self.message = if active.session.installing() {
                    if self.manager.install_finished(active.id) {
                        self.media.remove(&active.id);
                        if PERSISTENT_HOST {
                            let _ = self.manager.set_optical(active.id, None);
                        }
                        "Installer finished. Choose Start from disk to check the guest login.".into()
                    } else {
                        // The engine's account of it, which says when completion cannot be reported at all,
                        // as for Windows on Arm, instead of claiming that setup stopped early.
                        self.manager
                            .install_state(active.id)
                            .unwrap_or_else(|| "Installation stopped before completion. The disk has been kept.".into())
                    }
                } else if self.manager.is_suspended(active.id) {
                    drives::SUSPENDED.into()
                } else if active.session.has_disk() {
                    "Machine powered off. Changes are saved on the virtual disk.".into()
                } else {
                    "Live session ended".into()
                }
            }
            Ok(Some(status)) => {
                self.message = match active.start_error() {
                    Some(reason) => reason.to_owned(),
                    None => format!("Console ended ({status}). Check firmware, device access and media."),
                }
            }
            Err(err) => self.message = err.to_string(),
        }
        active.finished(ctx);
        let ended = active.id;
        self.next_probe = None;
        if self.remove_when_off.is_some_and(|pending| pending.id == ended) {
            self.remove_stopped();
        }
    }

    fn draw(&mut self, ui: &mut Ui) {
        if self.remote.is_open() {
            egui::CentralPanel::default().show(ui, |ui| self.remote.show(ui));
            return;
        }
        if !self.busy()
            && !self.confirm_remove
            && self.preview.is_none()
            && !self.about
            && !self.preferences.open
            && let Some(r) = &mut self.session
            && !r.visible
            && r.session.console().is_some()
            && commands::return_to_console(ui.ctx())
        {
            r.visible = true;
        }
        #[cfg(target_os = "macos")]
        self.console_app_keys(ui.ctx());
        if let Some(running) = &mut self.session
            && running.visible
        {
            if PERSISTENT_HOST && running.session.persistent() {
                // Keep sampling while the console shows, so its status line can say when the guest is exposed.
                let sample = running.meter.sample(ui.ctx(), &self.manager, running.id);
                running.exposed = sample.and_then(|sample| sample.remote_display.clone());
            } else {
                running.meter = Default::default();
            }
            let view = self.views.entry(running.id).or_default();
            if PERSISTENT_HOST {
                running.sync_traffic(&self.manager);
            }
            // Hardware settings stay as they are while the guest runs, so this is read once. The engine says
            // which hosts give a QEMU disk guest its serial port.
            if running.serial_socket.is_none() {
                let socket = self.manager.get(running.id).is_ok_and(|m| m.config.serial == Serial::Socket);
                running.serial_socket = Some(socket && self.manager.serial_port(running.id).is_ok());
            }
            running.show(ui, self.manager.path(), view);
            return;
        }
        let mut toolbar_frame = egui::Frame::side_top_panel(ui.style());
        toolbar_frame.inner_margin.top = 5;
        toolbar_frame.inner_margin.bottom = 5;
        Panel::top("toolbar").resizable(false).frame(toolbar_frame).show(ui, |ui| self.toolbar(ui));
        // A new status line is read out: it appears away from the keyboard focus.
        if self.message != self.announced {
            self.announced.clone_from(&self.message);
            if !self.message.is_empty() {
                craft_ui::runtime::access::announce(ui.ctx(), self.message.clone(), Politeness::Polite);
            }
        }
        if !self.message.is_empty() {
            Panel::bottom("status").resizable(false).show(ui, |ui| {
                ui.add_space(4.);
                Text::new(self.message.clone()).show(ui);
                ui.add_space(4.);
            });
        }
        Panel::left("sidebar").exact_size(260.).resizable(false).show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            // The settings page's buttons stay in view however short the window is.
            if self.editor_page()
                && let Some(editor) = &mut self.editor
            {
                let session_open = !BACKGROUND_HOST && self.session.is_some();
                let status = &self.host.status;
                Panel::bottom("editor actions").resizable(false).show(ui, |ui| {
                    let footer = egui::Margin::symmetric(PAGE_MARGIN, gaps(ui).item.round() as i8);
                    egui::Frame::NONE.inner_margin(footer).show(ui, |ui| {
                        self.editor_action = ui.push_id(editor.id, |ui| editor.actions(ui, status, session_open)).inner;
                    });
                });
            }
            ScrollArea::vertical().show(ui, |ui| {
                egui::Frame::NONE.inner_margin(PAGE_MARGIN).show(ui, |ui| self.body(ui));
            });
        });
        self.dialogs.show_pending::<eframe::Frame>(None);
    }
}

/// A row of the machine list: a group's heading or a machine.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Row {
    Group(String),
    Machine(MachineId),
}

/// The machine list in its display order, as a tree one level deep: ungrouped machines first, then each group's
/// row and, while the group is open, its machines under it.
struct Rows<'a> {
    rows: Vec<Row>,
    closed: &'a std::collections::HashSet<String>,
}

impl<'a> Rows<'a> {
    /// `listing` keeps each group's machines together, as `Manager::listing` gives them.
    fn new(listing: &[&Machine], closed: &'a std::collections::HashSet<String>) -> Self {
        let mut rows = Vec::new();
        for members in listing.chunk_by(|a, b| a.config.group == b.config.group) {
            let group = &members[0].config.group;
            if !group.is_empty() {
                rows.push(Row::Group(group.clone()));
                if closed.contains(group) {
                    continue;
                }
            }
            rows.extend(members.iter().map(|machine| Row::Machine(machine.id)));
        }
        Rows { rows, closed }
    }
}

impl craft_behavior::DisplayOrder<Row> for Rows<'_> {
    fn len(&self) -> usize {
        self.rows.len()
    }
    fn key(&self, at: usize) -> Row {
        self.rows[at].clone()
    }
    /// A machine under a group's row is one step in.
    fn depth(&self, at: usize) -> usize {
        let group = self.rows[..at].iter().rev().find_map(|row| match row {
            Row::Group(_) => Some(true),
            Row::Machine(_) => None,
        });
        usize::from(matches!(self.rows[at], Row::Machine(_)) && group.is_some())
    }
    fn has_children(&self, at: usize) -> bool {
        matches!(self.rows[at], Row::Group(_))
    }
    fn open(&self, at: usize) -> bool {
        matches!(&self.rows[at], Row::Group(name) if !self.closed.contains(name))
    }
}

impl craft_behavior::ItemSource<Row> for Rows<'_> {}

impl Desktop {
    /// The library over the host panel. The library is laid out first, so Tab reaches the sort, the search and
    /// the list before the host panel, in the order they are read. The host panel keeps the height it took in the
    /// pass before.
    fn sidebar(&mut self, ui: &mut Ui) {
        let id = ui.scope_id().with("host panel height");
        let room = ui.available_rect_before_wrap();
        // In a short window the machine list keeps the height: a host with nothing to fix takes one line.
        let short = room.height() < SHORT_SIDEBAR;
        let height = ui.ctx().data(|data| data.get_temp::<f32>(id)).unwrap_or_default();
        let split = (room.bottom() - height).max(room.top());
        ui.scope_builder(egui::UiBuilder::new().max_rect(room.with_max_y(split)), |ui| {
            egui::Frame::NONE.inner_margin(12).show(ui, |ui| self.library(ui));
        });
        let host = ui.scope_builder(egui::UiBuilder::new().max_rect(room.with_min_y(split)), |ui| {
            egui::Frame::side_top_panel(ui.style()).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                egui::Frame::NONE.inner_margin(12).show(ui, |ui| self.host_info(ui, short));
            });
        });
        // The line a bottom panel draws over its top edge.
        ui.painter().hline(room.x_range(), split, ui.visuals().widgets.noninteractive.bg_stroke);
        let taken = host.response.rect.height();
        if (taken - height).abs() > 0.5 {
            ui.ctx().data_mut(|data| data.insert_temp(id, taken));
            ui.ctx().request_discard("the sidebar's host panel changed height");
        }
    }
}

/// Below this height the sidebar's host panel shrinks to one line, when the host has nothing to fix.
const SHORT_SIDEBAR: f32 = 600.;

/// The room around a page's content, in logical pixels: the scrolling body and the settings footer share it, so the
/// footer's buttons line up with the fields above them.
const PAGE_MARGIN: i8 = 18;

/// The theme's gaps between elements, so spacing follows the size set the person chose.
fn gaps(ui: &Ui) -> craft_theme::Gaps {
    craft_ui::runtime::env::Env::of(ui).tokens.space.gap
}

fn caption(ui: &mut Ui, value: &str) {
    Text::new(value.to_owned()).shade(Shade::Muted).show(ui);
}

/// Something that went wrong, said on the page: the theme's failure mark beside the words, read out as an alert.
fn problem(ui: &mut Ui, message: &str) {
    Notice::new(Tone::Bad, message.to_owned()).announce(Politeness::Assertive).show(ui);
}

fn section(ui: &mut Ui, value: &'static str) {
    Text::new(value).role(TypeRole::SectionCaption).show(ui);
    ui.add_space(6.);
}

fn heading(ui: &mut Ui, value: &str) {
    Text::new(value.to_owned()).role(TypeRole::PageTitle).show(ui);
    ui.add_space(4.);
}

/// A page's Cancel button. Escape presses it too, unless a field, a list or a menu on the page took that Escape.
fn cancel(ui: &mut Ui) -> bool {
    craft_ui::layout_components::Stack::new()
        .show(ui, |ui, body| Button::new("Cancel").show(ui).clicked() | body.take_cancel())
        .inner
        .unwrap_or_default()
}

/// Whether the page that `id` names is shown for the first time since it opened: it was not shown in the pass
/// before. A page opened from a shortcut puts the focus in its first field then.
fn opened(ui: &Ui, id: egui::Id) -> bool {
    let pass = ui.ctx().cumulative_pass_nr();
    let last = ui.ctx().data_mut(|data| {
        let last = data.get_temp::<u64>(id);
        data.insert_temp(id, pass);
        last
    });
    last.is_none_or(|last| last + 1 < pass)
}

/// A machine to remove once its guest has stopped. With `trash` its disk moves to BoxCraft Trash, once its
/// QEMU has exited and released it: `waited` is when the first try found the disk still held.
#[derive(Clone, Copy)]
struct RemoveWhenOff {
    id: MachineId,
    /// Delete the machine's files too.
    delete: bool,
    waited: Option<Instant>,
}

/// How long a disk to be trashed may stay held after its guest has stopped before the removal is given up.
const RELEASE_WAIT: Duration = Duration::from_secs(30);

fn action(ui: &mut Ui, text: &'static str, icon: &'static str, variant: Variant) -> bool {
    Button::new(text).icon(IconId::new(icon)).variant(variant).show(ui).clicked()
}
