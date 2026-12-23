use super::{action, caption, heading};
use boxcraft_engine::{
    Architecture, Clipboard, Clock, CpuModel, DataDisk, Definition, DiskController, DisplayAdapter, Firmware,
    GuestReset, Machine, MachineId, Network, NetworkCard, Place, Processor, SecureBoot, Serial, Setting, SetupPlan,
    Status, agent_by_default, describe, live_compatibility,
};
use craft_behavior::{IconId, Selection, keyed};
use craft_theme::Variant;
use craft_theme::variant::Tone;
use craft_ui::buttons::Button;
use craft_ui::choice::Checkbox;
use craft_ui::contract::{Bind, Entry, Props as _, SelectMode, Show as _, ShowCollection as _, Sizing, TooltipSpec};
use craft_ui::display::Text;
use craft_ui::list::{List, ListRow};
use craft_ui::notices::Notice;
use craft_ui::pickers::ComboBox;
use craft_ui::runtime::access::Politeness;
use craft_ui::runtime::focus::FocusRequest;
use craft_ui::style::TypeRole;
use craft_ui::text::{SelectableText, TextField};
use egui::Ui;
use std::path::PathBuf;

// These are names for the VM definition, not promises of host compatibility.
const GUEST_OS: &[&str] = &[
    "Windows 11",
    "Windows 10",
    "Ubuntu",
    "Ubuntu Server",
    "Fedora",
    "Fedora Silverblue",
    "Debian",
    "Linux Mint",
    "Alpine Linux",
    "Arch Linux",
    "NixOS",
    "Rocky Linux",
    "openSUSE Leap",
    "openSUSE Tumbleweed",
    "Linux",
    "FreeBSD",
    "FreeDOS",
    "macOS",
    "Other",
];

/// The categories of Machine settings, in list order. Every host shows all of them: a category whose settings
/// this computer does not read says so instead of disappearing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Category {
    #[default]
    General,
    System,
    Display,
    Storage,
    Sound,
    Network,
    Ports,
    Devices,
    Shares,
    Security,
}

impl Category {
    const ALL: [Self; 10] = [
        Self::General,
        Self::System,
        Self::Display,
        Self::Storage,
        Self::Sound,
        Self::Network,
        Self::Ports,
        Self::Devices,
        Self::Shares,
        Self::Security,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::System => "System",
            Self::Display => "Display",
            Self::Storage => "Storage",
            Self::Sound => "Sound",
            Self::Network => "Network",
            Self::Ports => "Serial port",
            Self::Devices => "Devices",
            Self::Shares => "Shared folders",
            Self::Security => "Security",
        }
    }

    /// The category that changes a setting, or leads to the page that does. Nothing changes a fixed one.
    fn of(place: Place) -> Option<Self> {
        Some(match place {
            Place::General => Self::General,
            Place::System => Self::System,
            Place::Display | Place::RemoteDisplay => Self::Display,
            Place::Storage | Place::Snapshots => Self::Storage,
            Place::Sound => Self::Sound,
            Place::Network | Place::Forwarding => Self::Network,
            Place::Ports => Self::Ports,
            Place::Devices => Self::Devices,
            Place::Shares => Self::Shares,
            Place::Security => Self::Security,
            Place::Fixed => return None,
        })
    }
}

/// A page of its own that a category leads to. Its editing stays on that page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Linked {
    Forwarding,
    Shares,
    RemoteDisplay,
    Snapshots,
    Encryption,
}

impl Linked {
    /// The page that changes a setting Settings itself only shows.
    fn of(place: Place) -> Option<Self> {
        match place {
            Place::Forwarding => Some(Self::Forwarding),
            Place::Shares => Some(Self::Shares),
            Place::RemoteDisplay => Some(Self::RemoteDisplay),
            Place::Snapshots => Some(Self::Snapshots),
            _ => None,
        }
    }
}

/// What Settings shows of those pages, read when it opens and again when one of them saves or closes.
#[derive(Default)]
struct Links {
    /// Their saved settings in plain words, as the Configuration page says them.
    rows: Vec<Setting>,
    /// Whether the system disk is encrypted. None without a disk, or when its header cannot be read.
    encrypted: Option<bool>,
    /// The pages this machine can open now, as the Machine menu offers them.
    open: Vec<Linked>,
    /// Why this host does not forward ports for this machine. None where it does.
    no_forwarding: Option<String>,
}

/// A field that Save changes can refuse, named by the member of the definition it edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Name,
    Guest,
    Group,
    Notes,
    Cpus,
    Sockets,
    Memory,
    Disk,
    NetworkDelay,
    SecureBoot,
}

impl Field {
    /// The field that edits a member of the definition, such as `config.cpus`, as the engine names it. None for a
    /// member no field of Settings edits.
    pub(super) fn of(setting: &str) -> Option<Self> {
        Some(match setting {
            "config.name" => Self::Name,
            "config.guest" => Self::Guest,
            "config.group" => Self::Group,
            "config.notes" => Self::Notes,
            "config.cpus" => Self::Cpus,
            "config.processor.sockets" => Self::Sockets,
            "config.memory_mib" => Self::Memory,
            "config.disk_gib" => Self::Disk,
            "config.network_delay_ms" => Self::NetworkDelay,
            "config.secure_boot" => Self::SecureBoot,
            _ => return None,
        })
    }

    fn category(self) -> Category {
        match self {
            Self::Name | Self::Guest | Self::Group | Self::Notes => Category::General,
            Self::Cpus | Self::Sockets | Self::Memory => Category::System,
            Self::Disk => Category::Storage,
            Self::NetworkDelay => Category::Network,
            Self::SecureBoot => Category::Security,
        }
    }
}

/// Why Save changes was refused, and the field it is about. One about no field is shown above Save changes.
#[derive(Debug)]
pub(super) struct Refused {
    pub message: String,
    pub field: Option<Field>,
}

impl Refused {
    fn at(field: Field, message: impl Into<String>) -> Self {
        Self { message: message.into(), field: Some(field) }
    }
}

impl From<String> for Refused {
    fn from(message: String) -> Self {
        Self { message, field: None }
    }
}

impl From<boxcraft_engine::Error> for Refused {
    fn from(error: boxcraft_engine::Error) -> Self {
        Self { field: error.setting().and_then(Field::of), message: error.to_string() }
    }
}

/// The last refusal of Save changes, and whether its field still has to take the keyboard focus.
#[derive(Default)]
struct Problem {
    refused: Option<Refused>,
    focus: bool,
}

impl Problem {
    /// The message to show beside `field`, if the refusal is about it.
    fn about(&self, field: Field) -> Option<&str> {
        self.refused.as_ref().filter(|refused| refused.field == Some(field)).map(|refused| refused.message.as_str())
    }

    /// Whether `field` takes the focus in this pass. It asks once.
    fn focus(&mut self, field: Field) -> bool {
        let take = self.focus && self.about(field).is_some();
        self.focus &= !take;
        take
    }

    /// The field was edited: its message no longer describes it.
    fn edited(&mut self, field: Field, changed: bool) {
        if changed && self.about(field).is_some() {
            self.refused = None;
        }
    }
}

/// The category list's column. The widest label, Shared folders, fits on one line.
const CATEGORY_LIST_WIDTH: f32 = 148.;

/// Ends the line about a setting this computer does not read.
/// What a Hyper-V disk does with the saved TPM and Secure Boot.
const HYPERV_SECURITY: &str = "On this computer a Hyper-V disk on a UEFI machine starts with the saved TPM and Secure Boot. Enforcing uses Microsoft's Windows template for a Windows guest and the Microsoft UEFI Certificate Authority template for others, and Supported, not enforcing is refused. The TPM is new at every start, so turn off BitLocker device encryption in the guest or keep its recovery key. Disk encryption is offered for QEMU disk guests on Linux x86-64. The Configuration page and boxcraft-cli edit can change these settings.";
/// Said at the top of Settings while the machine's guest runs.
const RUNNING: &str = "This machine is running. Group, notes, favorite and the starting and closing choices can be changed now. The rest shows what is saved: power off the machine first to change it.";
const ELSEWHERE: &str = "This computer keeps what is saved and does not use it. The Configuration page and boxcraft-cli edit can change it.";

pub struct Editor {
    pub id: Option<MachineId>,
    pub iso: Option<PathBuf>,
    /// A new macOS guest: what Apple's framework said about its restore image, asked off the frame loop.
    macos: Option<crate::macos::MacosPlan>,
    macos_job: Option<std::sync::mpsc::Receiver<Result<crate::macos::MacosPlan, String>>>,
    /// The image in drive A: and whether the guest may write to it. Linux disk guests only.
    pub floppy: Option<(PathBuf, bool)>,
    iso_boot_modes: Option<(bool, bool)>,
    pub fixed_disk: bool,
    /// The machine's guest runs. Only what the engine lets a running guest change is editable; the rest shows
    /// its saved value.
    pub running: bool,
    /// The disk that exists belongs to QEMU: it can grow, and on a Mac shares no clipboard.
    pub qemu_disk: bool,
    /// QEMU runs this machine's disk on this computer, or would run the disk it gets, read when Settings
    /// opens. Off Linux it decides the TPM.
    pub runs_on_qemu: bool,
    /// Why a start from this machine's disk has no serial port here, read when Settings opens. None where it has one.
    pub no_serial_port: Option<String>,
    /// Why this machine cannot have data disks here, read when Settings opens. None where it can.
    pub no_data_disks: Option<String>,
    /// Why this machine has no floppy drive here, read when Settings opens. None where it has one.
    pub no_floppy: Option<String>,
    /// Why a start from this machine's disk has no remote display here, read when Settings opens.
    pub no_remote_display: Option<String>,
    /// Whether this computer keeps the chosen disc for the next starts, read when Settings opens.
    pub kept_disc: bool,
    /// Folder and host bytes of the attached disk, read when Settings opens.
    pub disk_usage: Option<(PathBuf, u64)>,
    /// Data disks as the library holds them. Adding and removing one is its own operation, not part of Save.
    pub data_disks: Vec<DataDisk>,
    pub data_disk_limit: usize,
    new_data_disk: String,
    confirm_data_disk: Option<MachineId>,
    hint: String,
    expanded: bool,
    category: Category,
    problem: Problem,
    links: Links,
    suggested: Definition,
    name: String,
    guest: String,
    guest_options: Vec<Entry<String>>,
    guest_overridden: bool,
    cpus: String,
    memory: String,
    disk: String,
    network: Network,
    architecture: Architecture,
    firmware: Firmware,
    display: DisplayAdapter,
    /// The host render node a 3D display draws with. None lets BoxCraft pick at start.
    render_node: Option<String>,
    /// Whether a 3D display can start here, read when the Display page first needs it.
    readiness_3d: Option<boxcraft_engine::Readiness3d>,
    monitors: u8,
    clipboard: Clipboard,
    auto_snapshots: u8,
    tpm: bool,
    /// Why this host cannot serve a TPM it offers, read once when the settings open.
    tpm_missing: Option<String>,
    secure_boot: SecureBoot,
    /// The saved setting. A machine with a disk needs a new variables file to leave it.
    secure_boot_saved: SecureBoot,
    /// The user agreed to that new variables file.
    pub replace_variables: bool,
    /// Why this host has no firmware for Supported and for Enforcing, for x86-64 and then for Arm64,
    /// read once when the settings open.
    secure_boot_missing: [[Option<String>; 2]; 2],
    /// Whether the enforcing variables template holds Microsoft's keys, for x86-64 and then for Arm64.
    secure_boot_microsoft: [bool; 2],
    sockets: String,
    processor: Processor,
    serial: Serial,
    sound: bool,
    balloon: bool,
    overcommit: bool,
    network_delay: String,
    /// What a Bridged guest joins, by name.
    bridge: String,
    /// What this host offers a Bridged guest, read when the Network page first needs it and on Check again.
    bridging: Option<boxcraft_engine::Bridging>,
    /// Carried through unchanged. It is edited on the Remote display page.
    remote_display: Option<boxcraft_engine::RemoteDisplay>,
    notes: String,
    group: String,
    favorite: bool,
    autostart: bool,
    clock: Clock,
    keep_running_on_close: bool,
    guest_reset: GuestReset,
    network_card: NetworkCard,
    disk_controller: DiskController,
    /// None follows the guest label, as the saved definition does.
    guest_agent: Option<bool>,
    rng: bool,
    gpu_partition: bool,
    /// What Hyper-V reports about GPU partitioning, read once when the settings open on Windows.
    gpu_report: Option<boxcraft_engine::gpu_partition::GpuPartitioning>,
}

pub enum Event {
    ChooseIso,
    ChooseFloppy,
    RevealDisk,
    AddDataDisk(u32),
    RemoveDataDisk(MachineId),
    Catalog,
    /// Show a page of its own over Settings. Settings comes back, with its unsaved edits, when the page closes.
    Open(Linked),
    Save(Option<AfterSave>),
    Cancel,
}

#[derive(Clone, Copy)]
pub(super) enum AfterSave {
    Start,
    ReviewInstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BootOffer {
    None,
    Live,
    LiveAndInstall,
    /// Install only, as for macOS.
    Install,
}

impl Editor {
    pub fn new(id: Option<MachineId>, config: Definition) -> Self {
        Self {
            id,
            iso: None,
            macos: None,
            macos_job: None,
            floppy: None,
            iso_boot_modes: None,
            fixed_disk: false,
            running: false,
            qemu_disk: false,
            runs_on_qemu: false,
            // A new machine's disk is made by the host's own engine off Linux, which has no serial port.
            no_serial_port: (!super::PERSISTENT_HOST).then(|| {
                "A serial port is offered for QEMU disk guests on Linux x86-64 and on an Apple silicon Mac.".into()
            }),
            no_data_disks: (!super::PERSISTENT_HOST).then(|| {
                "Data disks are offered for QEMU disk guests on Linux x86-64 and on an Apple silicon Mac.".into()
            }),
            no_floppy: (!super::PERSISTENT_HOST).then(|| {
                "A floppy drive is offered for x86 QEMU disk guests on Linux x86-64 and on an Apple silicon Mac.".into()
            }),
            kept_disc: super::PERSISTENT_HOST,
            no_remote_display: (!super::PERSISTENT_HOST).then(|| {
                "Remote display is offered for QEMU disk guests on Linux x86-64 and on an Apple silicon Mac.".into()
            }),
            disk_usage: None,
            data_disks: Vec::new(),
            data_disk_limit: 0,
            new_data_disk: String::new(),
            confirm_data_disk: None,
            hint: String::new(),
            expanded: true,
            category: Category::default(),
            problem: Problem::default(),
            links: Links::default(),
            suggested: config.clone(),
            name: config.name,
            guest: config.guest,
            guest_options: GUEST_OS.iter().map(|&name| Entry::new(name.to_owned(), name)).collect(),
            guest_overridden: id.is_some(),
            cpus: config.cpus.to_string(),
            memory: config.memory_mib.to_string(),
            disk: config.disk_gib.to_string(),
            network: config.network,
            architecture: config.architecture,
            firmware: config.firmware,
            display: config.display,
            render_node: config.render_node,
            readiness_3d: None,
            monitors: config.monitors,
            auto_snapshots: config.auto_snapshots,
            clipboard: config.clipboard,
            tpm: config.tpm,
            tpm_missing: boxcraft_engine::swtpm().err(),
            secure_boot: config.secure_boot,
            secure_boot_saved: config.secure_boot,
            replace_variables: false,
            secure_boot_missing: [Architecture::X86_64, Architecture::Aarch64].map(|architecture| {
                [SecureBoot::Capable, SecureBoot::Enforcing]
                    .map(|mode| boxcraft_engine::secure_boot_available(mode, architecture).err())
            }),
            secure_boot_microsoft: [Architecture::X86_64, Architecture::Aarch64].map(|architecture| {
                let enforcing =
                    Definition { architecture, secure_boot: SecureBoot::Enforcing, ..Definition::default() };
                boxcraft_engine::secure_boot_microsoft(&enforcing) == Some(true)
            }),
            sockets: config.processor.sockets.to_string(),
            processor: config.processor,
            serial: config.serial,
            sound: config.sound,
            balloon: config.balloon,
            overcommit: config.overcommit,
            network_delay: config.network_delay_ms.to_string(),
            bridge: config.bridge,
            bridging: None,
            remote_display: config.remote_display,
            notes: config.notes,
            group: config.group,
            favorite: config.favorite,
            autostart: config.autostart,
            clock: config.clock,
            network_card: config.network_card,
            disk_controller: config.disk_controller,
            guest_agent: config.guest_agent,
            rng: config.rng,
            gpu_partition: config.gpu_partition,
            gpu_report: super::HYPERV_MANAGED_HOST.then(boxcraft_engine::gpu_partition::host_report),
            keep_running_on_close: config.keep_running_on_close,
            guest_reset: config.guest_reset,
        }
    }

    /// Show the category that owns a setting.
    pub(super) fn open_on(&mut self, place: Place) {
        self.category = Category::of(place).unwrap_or_default();
    }

    /// Show why Save changes was refused: beside its field, in the category that holds it, with the focus moved
    /// there; above Save changes when it is about no one field.
    pub(super) fn refuse(&mut self, refused: Refused) {
        if let Some(field) = refused.field {
            self.category = field.category();
            // A new machine shows every field on one page once its hardware is open.
            self.expanded = true;
        }
        self.problem = Problem { refused: Some(refused), focus: true };
    }

    /// Take from the library what Settings shows and does not edit: the pages it links to, the disk and the two
    /// settings those pages save. `encrypted` and `open` are read by the caller, off the frame loop.
    pub(super) fn refresh(
        &mut self,
        machine: &Machine,
        encrypted: Option<bool>,
        open: Vec<Linked>,
        forwarding: Result<(), String>,
    ) {
        self.links = Links {
            rows: describe(machine).into_iter().filter(|row| Linked::of(row.place).is_some()).collect(),
            encrypted,
            open,
            no_forwarding: forwarding.err(),
        };
        // Saved by the Remote display and Snapshots pages. Saving Settings must not put the old values back.
        self.remote_display = machine.config.remote_display;
        self.auto_snapshots = machine.config.auto_snapshots;
        // A disk created from the Disk encryption page fixes what a planned disk left open.
        if machine.disk.is_some() && !self.fixed_disk {
            self.fixed_disk = true;
            self.architecture = machine.config.architecture;
            self.firmware = machine.config.firmware;
            self.disk = machine.config.disk_gib.to_string();
        }
    }

    pub fn suggest(&mut self, iso: PathBuf, plan: SetupPlan) {
        let old = &self.suggested;
        let next = plan.config;
        // Switching installers updates untouched defaults, preserving overrides.
        if self.name.is_empty() || self.name == old.name {
            self.name.clone_from(&next.name);
        }
        if !self.guest_overridden {
            self.guest.clone_from(&next.guest);
        }
        if self.cpus == old.cpus.to_string() {
            self.cpus = next.cpus.to_string();
        }
        if self.memory == old.memory_mib.to_string() {
            self.memory = next.memory_mib.to_string();
        }
        if self.disk == old.disk_gib.to_string() {
            self.disk = next.disk_gib.to_string();
        }
        if self.architecture == old.architecture {
            self.architecture = next.architecture;
        }
        if self.firmware == old.firmware {
            self.firmware = next.firmware;
        }
        // Only Windows 11 media suggests these two, and only when this host has both.
        if self.secure_boot == old.secure_boot {
            self.secure_boot = next.secure_boot;
        }
        if self.tpm == old.tpm {
            self.tpm = next.tpm;
        }
        self.expanded = next.name.is_empty()
            || self.architecture != next.architecture
            || self.firmware != next.firmware
            || self.cpus != next.cpus.to_string()
            || self.memory != next.memory_mib.to_string()
            || self.disk != next.disk_gib.to_string();
        self.suggested = next;
        self.iso = Some(iso);
        self.iso_boot_modes = plan.boot.map(|m| (m.bios, m.uefi));
        let modes = match self.iso_boot_modes {
            Some((true, true)) => " · BIOS and UEFI",
            Some((true, false)) => " · BIOS",
            Some((false, true)) => " · UEFI",
            _ => "",
        };
        let architecture = plan
            .architecture
            .and_then(|a| a.parse::<boxcraft_engine::Architecture>().ok().map(|a| a.label()))
            .or(plan.architecture)
            .unwrap_or("Architecture unknown");
        self.hint = format!("{} · {architecture}{modes}\n{}", plan.source, plan.guidance);
    }

    /// Ask Apple's framework about the latest macOS restore image for this Mac, or about a local `.ipsw`.
    /// The answer fills in the page as an installer's suggestions do.
    pub fn choose_macos(&mut self, ipsw: Option<PathBuf>) {
        self.hint = "Asking Apple's framework about the macOS restore image…".into();
        self.macos_job = Some(crate::macos::fetch_macos(ipsw));
    }

    /// Take what a macOS restore image needs, keeping what the user changed, as [`Self::suggest`] does.
    fn suggest_macos(&mut self, plan: crate::macos::MacosPlan) {
        let old = self.suggested.clone();
        let next = boxcraft_engine::suggest_macos(&plan.image, old.clone());
        if self.name.is_empty() || self.name == old.name {
            self.name.clone_from(&next.name);
        }
        self.guest.clone_from(&next.guest);
        self.guest_overridden = false;
        for (field, old, new) in [
            (&mut self.cpus, old.cpus.to_string(), next.cpus.to_string()),
            (&mut self.memory, old.memory_mib.to_string(), next.memory_mib.to_string()),
            (&mut self.disk, old.disk_gib.to_string(), next.disk_gib.to_string()),
        ] {
            if *field == old {
                *field = new;
            }
        }
        self.architecture = next.architecture;
        self.firmware = next.firmware;
        self.network = next.network;
        self.tpm = false;
        self.secure_boot = SecureBoot::Off;
        self.expanded = false;
        self.hint = plan.summary();
        self.iso = plan.ipsw.clone();
        self.iso_boot_modes = None;
        self.suggested = next;
        self.macos = Some(plan);
    }

    pub fn definition(&self) -> Result<Definition, String> {
        self.checked().map_err(|refused| refused.message)
    }

    /// The definition the fields describe, or why it cannot be saved and the field that is about.
    pub(super) fn checked(&self) -> Result<Definition, Refused> {
        let definition = Definition {
            name: self.name.trim().to_owned(),
            guest: self.guest.trim().to_owned(),
            cpus: self.cpus.trim().parse().map_err(|_| Refused::at(Field::Cpus, "Enter a whole CPU count"))?,
            memory_mib: self
                .memory
                .trim()
                .parse()
                .map_err(|_| Refused::at(Field::Memory, "Enter memory in whole MiB"))?,
            disk_gib: self.disk.trim().parse().map_err(|_| Refused::at(Field::Disk, "Enter disk size in whole GiB"))?,
            network: self.network,
            bridge: self.bridge.trim().to_owned(),
            architecture: self.architecture,
            firmware: self.firmware,
            display: self.display,
            render_node: self.render_node.clone(),
            monitors: self.monitors,
            clipboard: self.clipboard,
            auto_snapshots: self.auto_snapshots,
            tpm: self.tpm,
            secure_boot: self.secure_boot,
            processor: Processor {
                sockets: self
                    .sockets
                    .trim()
                    .parse()
                    .map_err(|_| Refused::at(Field::Sockets, "Enter a whole socket count"))?,
                ..self.processor
            },
            serial: self.serial,
            sound: self.sound,
            balloon: self.balloon,
            overcommit: self.overcommit,
            network_delay_ms: self
                .network_delay
                .trim()
                .parse()
                .map_err(|_| Refused::at(Field::NetworkDelay, "Enter the packet delay in whole milliseconds"))?,
            remote_display: self.remote_display,
            notes: self.notes.trim().to_owned(),
            group: self.group.trim().to_owned(),
            favorite: self.favorite,
            autostart: self.autostart,
            clock: self.clock,
            keep_running_on_close: self.keep_running_on_close,
            guest_reset: self.guest_reset,
            network_card: self.network_card,
            disk_controller: self.disk_controller,
            // A choice that matches the label's default is not saved, so it follows a later change of label.
            guest_agent: self.guest_agent.filter(|&on| on != agent_by_default(self.guest.trim())),
            rng: self.rng,
            gpu_partition: self.gpu_partition,
        };
        definition.validate().map_err(|invalid| Refused {
            field: boxcraft_engine::rule_setting(&invalid).and_then(Field::of),
            message: invalid.to_string(),
        })?;
        Ok(definition)
    }

    fn boot_offer(&self, status: &Status, session_open: bool) -> Result<BootOffer, String> {
        // A macOS guest is installed from its restore image and never previewed.
        if self.id.is_none()
            && let Some(plan) = &self.macos
        {
            if session_open {
                return Err("Finish or detach the current session before starting another.".into());
            }
            let config = self.definition()?;
            return match boxcraft_engine::macos_refusal(&config, Some(&plan.image)) {
                Some(refusal) => Err(refusal),
                None => Ok(BootOffer::Install),
            };
        }
        if self.id.is_some() || self.iso.is_none() {
            return Ok(BootOffer::None);
        }
        if session_open {
            return Err("Finish or detach the current session before starting another.".into());
        }
        match status {
            Status::Unavailable { reason } => return Err(reason.clone()),
            Status::Available { .. } | Status::NativeReady => {}
            _ => return Err("Live boot is unavailable on this host.".into()),
        }
        let config = self.definition()?;
        // Apple's framework shows no picture for Windows. QEMU runs Windows on Arm, and emulates x86.
        if cfg!(target_os = "macos")
            && self.suggested.guest.starts_with("Windows")
            && !boxcraft_engine::hypervisor_qemu(&config)
            && !boxcraft_engine::emulates(&config)
        {
            return Err("Apple Virtualization does not run Windows guests. Install QEMU with `brew install qemu` to run Windows on Arm.".into());
        }
        let firmware = live_compatibility(&config)?;
        if let Some((bios, uefi)) = self.iso_boot_modes
            && ((firmware == Firmware::Bios && !bios) || (firmware == Firmware::Uefi && !uefi))
        {
            return Err(format!(
                "This ISO does not advertise {} boot. Check the firmware in Customize hardware.",
                firmware.label()
            ));
        }
        if let Status::Available { max_vcpus, .. } = status
            && usize::from(config.cpus) > *max_vcpus
        {
            return Err(format!("This host allows up to {max_vcpus} virtual CPUs."));
        }
        // An x86 machine on a Mac installs to a QEMU disk under emulation, or runs live only without QEMU.
        Ok(if boxcraft_engine::emulates(&config) && boxcraft_engine::find_qemu().is_err() {
            BootOffer::Live
        } else if (super::PERSISTENT_HOST && matches!(status, Status::Available { .. }))
            || ((super::APPLE_MANAGED_HOST || super::HYPERV_MANAGED_HOST) && matches!(status, Status::NativeReady))
        {
            BootOffer::LiveAndInstall
        } else {
            BootOffer::Live
        })
    }

    /// The page's fields. Its buttons are in [`Self::actions`], which the window keeps in view.
    pub fn show(&mut self, ui: &mut Ui) -> Option<Event> {
        let mut event = None;
        let new = self.id.is_none();
        // A page opened from New or Settings, by its button or its shortcut, starts with the focus in it.
        let focus = super::opened(ui, ui.make_persistent_id("editor opened"));
        if new {
            self.setup(ui, &mut event, focus);
        } else {
            self.settings(ui, &mut event, focus);
        }
        event
    }

    /// What can be done with the page: create, start or save, and cancel, with why starting is off.
    /// Drawn in a footer that does not scroll, so the buttons stay in view in a short window.
    pub fn actions(&mut self, ui: &mut Ui, status: &Status, session_open: bool) -> Option<Event> {
        let mut event = None;
        let new = self.id.is_none();
        let boot = self.boot_offer(status, session_open);
        if new {
            caption(
                ui,
                match &boot {
                    Ok(BootOffer::LiveAndInstall) => {
                        "Install to a writable disk, or preview the ISO without saving guest changes."
                    }
                    Ok(BootOffer::Live) => {
                        "This preview boots the ISO without a writable disk or network. Changes are discarded at power off."
                    }
                    Ok(BootOffer::None) => "Choose or download an ISO to start the machine from here.",
                    Ok(BootOffer::Install) => {
                        "Review the macOS install next: Apple's restore image, the new disk and how setup is finished."
                    }
                    Err(reason) => reason,
                },
            );
        } else if self.fixed_disk {
            caption(ui, "CPU, memory and network changes apply at the next disk boot.");
        }
        ui.add_space(8.);
        // A refusal about no one field, such as the library changing on disk, is said here, where it was asked.
        if let Some(refused) = self.problem.refused.as_ref().filter(|refused| refused.field.is_none()) {
            refusal(ui, &refused.message);
            ui.add_space(super::gaps(ui).stack);
        }
        ui.horizontal_wrapped(|ui| {
            let start = matches!(boot, Ok(BootOffer::Live | BootOffer::LiveAndInstall));
            let install = matches!(boot, Ok(BootOffer::LiveAndInstall | BootOffer::Install));
            if install && action(ui, "Create and Install…", "drive", Variant::PRIMARY) {
                event = Some(Event::Save(Some(AfterSave::ReviewInstall)));
            }
            if start
                && action(
                    ui,
                    "Create and Preview",
                    "play_filled",
                    if install { Variant::SECONDARY } else { Variant::PRIMARY },
                )
            {
                event = Some(Event::Save(Some(AfterSave::Start)));
            }
            if action(
                ui,
                if start {
                    "Create only"
                } else if new {
                    "Create machine"
                } else {
                    "Save changes"
                },
                "save",
                if start { Variant::SECONDARY } else { Variant::PRIMARY },
            ) {
                event = Some(Event::Save(None));
            }
            if super::cancel(ui) {
                event = Some(Event::Cancel);
            }
        });
        event
    }

    fn setup(&mut self, ui: &mut Ui, event: &mut Option<Event>, focus: bool) {
        if let Some(job) = &self.macos_job {
            match job.try_recv() {
                Ok(Ok(plan)) => {
                    self.macos_job = None;
                    self.suggest_macos(plan);
                }
                Ok(Err(why)) => {
                    self.macos_job = None;
                    self.hint = why;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.macos_job = None;
                    self.hint = "Apple's framework did not answer.".into();
                }
            }
        }
        heading(ui, "New virtual machine");
        caption(
            ui,
            if super::APPLE_MANAGED_HOST {
                "Choose an installer or a macOS restore image for suggested settings, or fill in the details yourself."
            } else {
                "Choose an installer for suggested settings, or fill in the details yourself."
            },
        );
        ui.add_space(12.);
        ui.horizontal(|ui| {
            if action(ui, "Choose ISO", "folder_open", Variant::SECONDARY) {
                *event = Some(Event::ChooseIso);
            }
            if action(ui, "Download ISO", "arrow_line_down", Variant::GHOST) {
                *event = Some(Event::Catalog);
            }
            // Apple's framework runs macOS on a Mac with Apple silicon only.
            if super::APPLE_MANAGED_HOST
                && Button::new("macOS from Apple")
                    .icon(IconId::new("monitor"))
                    .variant(Variant::GHOST)
                    .enabled(self.macos_job.is_none())
                    .show(ui)
                    .clicked()
            {
                self.choose_macos(None);
            }
            if let Some(iso) = &self.iso {
                Text::new(iso.file_name().unwrap_or_default().to_string_lossy().into_owned()).show(ui);
            }
        });
        if !self.hint.is_empty() {
            caption(ui, &self.hint);
        }
        ui.add_space(18.);
        super::section(ui, "Machine");
        self.general(ui, focus);
        ui.add_space(14.);
        super::section(ui, "Hardware");
        if self.expanded {
            self.hardware(ui);
            if super::MANAGED_DISK_HOST {
                self.disk_capacity(ui);
            }
            if super::DISK_NETWORK_HOST {
                self.network_choices(ui);
            }
        } else {
            let mut resources = format!(
                "{} {}   ·   {} MiB memory",
                self.cpus,
                if self.cpus == "1" { "virtual CPU" } else { "virtual CPUs" },
                self.memory,
            );
            if super::MANAGED_DISK_HOST {
                resources.push_str(&format!("   ·   {} GiB for installation", self.disk));
            }
            if super::DISK_NETWORK_HOST {
                resources.push_str(&format!("   ·   {}", self.network.label()));
            }
            Text::new(resources).show(ui);
            caption(ui, &format!("{}  ·  Firmware  {}", self.architecture.label(), self.firmware.label()));
            if action(ui, "Customize hardware", "settings", Variant::SECONDARY) {
                self.expanded = true;
            }
        }
    }

    fn settings(&mut self, ui: &mut Ui, event: &mut Option<Event>, focus: bool) {
        heading(ui, "Machine settings");
        caption(ui, &self.suggested.name);
        if self.running {
            ui.add_space(super::gaps(ui).inline);
            caption(ui, RUNNING);
        }
        ui.add_space(12.);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(CATEGORY_LIST_WIDTH);
                self.category_list(ui, focus);
            });
            ui.add_space(super::gaps(ui).item);
            ui.vertical(|ui| {
                Text::new(self.category.label()).role(TypeRole::Title).show(ui);
                ui.add_space(super::gaps(ui).inline);
                self.category_page(ui, event);
            });
        });
    }

    /// The categories as one list: a single Tab stop before the fields, with arrow keys between its rows. With
    /// `focus` it takes the focus, as the first control of the page.
    fn category_list(&mut self, ui: &mut Ui, focus: bool) {
        let rows = keyed(&Category::ALL, |category| *category).with_text(|category| category.label().into());
        let mut selection = Selection::single(self.category);
        let refused = self.problem.refused.as_ref().and_then(|refused| refused.field).map(Field::category);
        let list = List::<Category>::new("Settings category");
        let list = if focus { list.request_focus(FocusRequest::Take) } else { list };
        list.select(SelectMode::Single)
            .sizing(Sizing::FillWidth)
            .natural_height(true)
            .selection(Bind::bound(&mut selection))
            .show_items(ui, &rows, &mut |category, _| {
                let row = ListRow::new(category.label());
                // The words say it as well as the tint, and a screen reader reads them with the row.
                if refused == Some(*category) { row.status_tone(Tone::Bad).detail("Not saved") } else { row }
            });
        // A click that clears the selection keeps the category that is shown.
        if let Some(&picked) = selection.items.first() {
            self.category = picked;
        }
    }

    fn category_page(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        // General holds what a running guest lets change and turns off the rest itself.
        let editable = !self.running || self.category == Category::General;
        ui.add_enabled_ui(editable, |ui| self.category_fields(ui, event));
    }

    fn category_fields(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        match self.category {
            Category::General => self.general_page(ui),
            Category::System => self.system_page(ui),
            Category::Display => self.display_page(ui, event),
            Category::Storage => self.storage(ui, event),
            Category::Sound => {
                // Only the QEMU disk boot on Linux has a sound card.
                if super::PERSISTENT_HOST {
                    Checkbox::new(Bind::bound(&mut self.sound)).label("Play guest sound on this computer").show(ui);
                    caption(
                        ui,
                        "Off by default. Adds an Intel HD Audio card for playback through PulseAudio or PipeWire at the next disk boot. The guest gets no microphone. Adjust or mute it in the host's volume mixer. Guided installs and live ISO sessions have no sound.",
                    );
                } else {
                    elsewhere(ui, "Sound", if self.sound { "On" } else { "Off" }, "Sound is");
                }
            }
            Category::Network => self.network_page(ui, event),
            Category::Ports => {
                // Only a QEMU disk boot has the port, on Linux and on a Mac.
                if let Some(why) = &self.no_serial_port {
                    readout(ui, "Serial port", self.serial.label());
                    caption(ui, &format!("{why} {ELSEWHERE}"));
                } else {
                    choices(ui, "Serial port", &mut self.serial, Serial::ALL, Serial::label);
                    caption(
                        ui,
                        "Off by default. Log file keeps what the guest writes to its first serial port in the VM's folder, up to 2 MiB, shown from the troubleshooting log page. Socket gives one program at a time a private Unix socket in the VM's folder, such as the console's serial terminal or boxcraft-cli serial-send; boxcraft-cli serial-socket prints its path for others. It keeps the same log of what the guest writes. Nothing listens on the network. Serial output can contain anything the guest prints, including passwords. Applies at the next start from disk, never during guided setup.",
                    );
                }
            }
            Category::Devices => self.devices_page(ui),
            Category::Shares => {
                let why = if !super::SHARES_HOST {
                    "Shared folders are offered for disk guests on Linux x86-64 and on a Mac with Apple silicon."
                } else {
                    "Shared folders cannot be changed for this machine right now."
                };
                self.link(ui, event, Linked::Shares, "Shared folders…", why);
            }
            Category::Security => self.security_page(ui, event),
        }
    }

    /// The saved state of a page of its own in plain words, as the Configuration page says it, and the button that
    /// opens that page. `why` says in one line why this machine has no such page here.
    fn link(&self, ui: &mut Ui, event: &mut Option<Event>, page: Linked, button: &'static str, why: &str) {
        if let Some(row) = self.links.rows.iter().find(|row| Linked::of(row.place) == Some(page)) {
            saved(ui, row.label, &row.value);
            caption(ui, row.about);
        }
        self.link_button(ui, event, page, button, why);
    }

    /// swtpm runs beside QEMU only. Other engines keep a saved choice and refuse to start it.
    fn tpm_section(&mut self, ui: &mut Ui) {
        super::section(ui, "Trusted Platform Module");
        Checkbox::new(Bind::bound(&mut self.tpm)).label("Add a TPM 2.0 device").show(ui);
        caption(
            ui,
            "Off by default. Applies at the next start from disk. Its keys stay unencrypted in the machine folder and move to Trash with the disk. While it is on, snapshots and exports are refused, and a clone starts with a new, empty TPM.",
        );
        if let Some(reason) = self.tpm_missing.as_ref().filter(|_| self.tpm) {
            caption(ui, reason);
        }
    }

    fn link_button(&self, ui: &mut Ui, event: &mut Option<Event>, page: Linked, button: &'static str, why: &str) {
        if self.links.open.contains(&page) {
            if Button::new(button).variant(Variant::SECONDARY).show(ui).clicked() {
                *event = Some(Event::Open(page));
            }
            caption(ui, "That page saves on its own. Changes made here are kept, unsaved, until you come back.");
        } else {
            caption(ui, why);
        }
    }

    fn general_page(&mut self, ui: &mut Ui) {
        let editable = !self.running;
        ui.add_enabled_ui(editable, |ui| self.general(ui, false));
        checked_field(ui, "Group", &mut self.group, "No group", &mut self.problem, Field::Group);
        let notes = self.notes.clone();
        ui.horizontal(|ui| {
            field_label(ui, "Notes");
            ui.allocate_ui(egui::vec2(ui.available_width(), 96.), |ui| {
                let field = TextField::new("Notes", Bind::bound(&mut self.notes))
                    .id_salt("Notes")
                    .placeholder("What this machine is for")
                    .lines(4)
                    .wraps()
                    .limit(2000)
                    .sizing(Sizing::Fill);
                take_focus(field, &mut self.problem, Field::Notes).show(ui);
            });
        });
        self.problem.edited(Field::Notes, self.notes != notes);
        beside(ui, &self.problem, Field::Notes);
        Checkbox::new(Bind::bound(&mut self.favorite)).label("Favorite, listed first in its group").show(ui);
        caption(
            ui,
            "Machines with the same group name are listed under one heading. Type a new name to start a group. Group, notes and favorite only organize the list and never touch the disk.",
        );
        ui.add_space(14.);
        ui.add_enabled_ui(editable, |ui| self.clipboard_section(ui));
        ui.add_space(14.);
        super::section(ui, "Starting and closing");
        if self.runs_on_qemu || super::PERSISTENT_HOST {
            ui.add_enabled_ui(editable, |ui| {
                choices(ui, "On guest reset", &mut self.guest_reset, GuestReset::ALL, GuestReset::label);
                caption(
                    ui,
                    "Power off ends a QEMU disk session when the guest resets. Installer restarts are unchanged.",
                );
            });
        }
        // A QEMU disk guest on Linux and on a Mac, and a Hyper-V disk guest on Windows, keeps running without its
        // window. Only Linux starts with BoxCraft.
        let keeps = super::PERSISTENT_HOST
            || (super::APPLE_MANAGED_HOST && self.qemu_disk)
            || (super::HYPERV_MANAGED_HOST && !self.qemu_disk);
        if super::PERSISTENT_HOST {
            Checkbox::new(Bind::bound(&mut self.autostart)).label("Start when BoxCraft opens").show(ui);
            caption(
                ui,
                "Off by default. When the BoxCraft desktop opens, powered-off machines with this setting start from disk in the background, one after another, and the status line names them. Nothing starts before you log in or while BoxCraft is closed: there is no system service. To start them without the desktop, run boxcraft-cli autostart from your own login script.",
            );
        } else if keeps {
            caption(
                ui,
                &format!(
                    "Starting with BoxCraft is offered for QEMU disk guests on Linux x86-64. On this computer, choose Start in background on the machine page. {ELSEWHERE}"
                ),
            );
        }
        if keeps {
            Checkbox::new(Bind::bound(&mut self.keep_running_on_close))
                .label("Keep running when the BoxCraft window closes")
                .show(ui);
            caption(
                ui,
                "Off by default: closing the window while this machine's console is open asks whether to keep it running or cut power. With this on, the guest keeps running in the background without the question.",
            );
        } else {
            caption(
                ui,
                &format!(
                    "Starting with BoxCraft is offered for QEMU disk guests on Linux x86-64, and running without its window also on a Mac with Apple silicon and for Hyper-V disk guests on Windows. {ELSEWHERE}"
                ),
            );
        }
    }

    fn clipboard_section(&mut self, ui: &mut Ui) {
        super::section(ui, "Clipboard");
        // QEMU's console asks for each direction itself, on Linux and on a Mac alike.
        if super::PERSISTENT_HOST || (super::APPLE_MANAGED_HOST && self.qemu_disk) {
            Checkbox::new(Bind::bound(&mut self.clipboard.to_guest))
                .label("Allow sending host clipboard text to the guest")
                .show(ui);
            Checkbox::new(Bind::bound(&mut self.clipboard.to_host))
                .label("Allow copying guest clipboard text to the host")
                .show(ui);
            Checkbox::new(Bind::bound(&mut self.clipboard.automatic))
                .label("Keep the clipboards in step automatically")
                .show(ui);
            caption(
                ui,
                "All off by default. The two directions allow the console's Devices commands, and without the automatic box text moves only when you choose one of them. With it ticked, while the console is shown, text you copy on this computer can be pasted in the guest and text copied in the guest replaces this computer's clipboard, in each direction allowed above. The guest must run spice-vdagent, otherwise nothing is shared. Text only, up to 64 KiB. The automatic box needs a direction allowed; on its own it is not kept. The choices apply after the next disk boot.",
            );
        } else if super::APPLE_MANAGED_HOST {
            // A one-way choice saved on another host stays as it is until this box changes.
            let was = self.clipboard.both();
            let mut both = was;
            Checkbox::new(Bind::bound(&mut both)).label("Share the clipboard with the guest").show(ui);
            if both != was {
                // Only the directions change here. An automatic choice saved for a QEMU
                // disk elsewhere stays while a direction is allowed; with both off it
                // is dropped on save, as everywhere, so older builds can read the file.
                self.clipboard.to_guest = both;
                self.clipboard.to_host = both;
            }
            caption(
                ui,
                "Off by default. While the guest runs in BoxCraft's console after the next disk boot, macOS keeps this Mac's clipboard and the guest's in step by itself, in both directions. Everything you copy on this Mac is offered to the guest, and what the guest copies replaces your clipboard. macOS cannot limit this to one direction or to a size. The guest must run spice-vdagent, otherwise nothing is shared.",
            );
        } else {
            caption(
                ui,
                &format!(
                    "Clipboard sharing is offered for disk guests on Linux x86-64 and on a Mac with Apple silicon. {ELSEWHERE}"
                ),
            );
        }
    }

    fn system_page(&mut self, ui: &mut Ui) {
        self.hardware(ui);
        // A disk boot on Linux or a Mac has the host memory check. Only a QEMU disk boot on Linux has
        // the balloon, and only QEMU reads the clock.
        if !super::PERSISTENT_HOST {
            let offered = if cfg!(target_os = "macos") {
                ui.add_space(super::gaps(ui).section);
                super::section(ui, "Memory management");
                self.overcommit(ui);
                "Sockets, the CPU model, nested virtualization, the memory balloon and the hardware clock"
            } else {
                "Sockets, the CPU model, nested virtualization, the memory balloon, starting without enough free memory and the hardware clock"
            };
            ui.add_space(super::gaps(ui).section);
            caption(ui, &format!("{offered} are offered for QEMU disk guests on Linux x86-64. {ELSEWHERE}"));
            return;
        }
        ui.add_space(14.);
        super::section(ui, "Memory management");
        Checkbox::new(Bind::bound(&mut self.balloon)).label("Add a memory balloon").show(ui);
        caption(
            ui,
            "Off by default. At the next disk boot the console's Devices menu can lower the running guest's memory to as little as a quarter, 256 MiB at least, and give it back. The guest needs the virtio balloon driver, which Linux includes; a guest without it keeps all its memory.",
        );
        self.overcommit(ui);
        ui.add_space(14.);
        super::section(ui, "Clock");
        choices(ui, "Hardware clock", &mut self.clock, Clock::ALL, Clock::label);
        caption(
            ui,
            "What the guest's hardware clock reads at the next start from disk. UTC suits Linux guests. Windows guests expect host local time. When a paused guest is resumed, BoxCraft sets its clock from this computer if the guest runs qemu-guest-agent, and says so when it does not. A host sleep is not detected: run boxcraft-cli sync-time afterwards.",
        );
    }

    fn overcommit(&mut self, ui: &mut Ui) {
        Checkbox::new(Bind::bound(&mut self.overcommit))
            .label("Allow starting without enough free host memory")
            .show(ui);
        caption(
            ui,
            "Off by default. A start is refused when the memory above exceeds what this computer has available, because the computer would swap or the kernel would stop programs.",
        );
    }

    fn display_page(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        // Only QEMU reads the adapter. Hyper-V and Apple guests get their backend's own display.
        if super::PERSISTENT_HOST {
            choices(ui, "Adapter", &mut self.display, DisplayAdapter::ALL, DisplayAdapter::label);
            readout(ui, "This machine gets", self.display.resolved(self.architecture).label());
            caption(
                ui,
                "Standard VGA is the compatible choice for guests without a VirtIO display driver. Resize guest to window needs VirtIO. Automatic gives 64-bit guests VirtIO and 32-bit guests Standard VGA. VirtIO 3D draws the guest's OpenGL, and Vulkan with the second 3D choice, on a GPU of this computer. The setting applies at the next start.",
            );
            ui.add_space(14.);
            choices(ui, "Monitors", &mut self.monitors, &[1, 2], |count| if count == 2 { "2" } else { "1" });
            caption(
                ui,
                "A second monitor needs a 64-bit guest on the VirtIO adapter with a VirtIO display driver, such as a Linux desktop. It applies at the next start from disk. The console shows one monitor at a time: choose View → Monitor 2. The pointer lands correctly while the guest keeps monitor 2 to the right of monitor 1, which is where a Linux desktop puts it. Guided installs, starts from the installer disc and live ISO sessions have one monitor.",
            );
        } else {
            readout(ui, "Saved adapter", self.display.label());
            readout(ui, "Saved monitors", if self.monitors == 2 { "2" } else { "1" });
            caption(
                ui,
                "The adapter and the monitors are offered here for QEMU guests on Linux x86-64. Hyper-V and Virtualization.framework guests get their own display and ignore both. For a QEMU guest on this computer, set the adapter with boxcraft-cli edit --display.",
            );
        }
        self.acceleration(ui);
        ui.add_space(14.);
        super::section(ui, "Remote display");
        match self.no_remote_display.clone() {
            None => self.link(
                ui,
                event,
                Linked::RemoteDisplay,
                "Remote display…",
                "Remote display needs a disk. Create one from the machine overview.",
            ),
            Some(why) => caption(ui, &why),
        }
    }

    /// Whether a 3D display can start on this computer, the render node it uses and what it would draw with.
    fn acceleration(&mut self, ui: &mut Ui) {
        ui.add_space(super::gaps(ui).section);
        super::section(ui, "3D acceleration");
        let ready = self.readiness_3d.get_or_insert_with(|| boxcraft_engine::readiness_3d(false)).clone();
        let state = |why: &Option<String>| if why.is_none() { "Available" } else { "Off" };
        readout(ui, "OpenGL", state(&ready.opengl));
        if let Some(why) = &ready.opengl {
            caption(ui, why);
        }
        readout(ui, "Vulkan", state(&ready.vulkan));
        if let Some(why) = ready.vulkan.as_ref().filter(|why| ready.opengl.as_ref() != Some(*why)) {
            caption(ui, why);
        }
        if let Some(install) = &ready.install {
            caption(ui, install);
        }
        if let Some(command) = &ready.install_command {
            SelectableText::new("Install command", command).mono().show(ui);
            if action(ui, "Copy install command", "copy", Variant::GHOST) {
                ui.ctx().copy_text(command.clone());
            }
        }
        if super::PERSISTENT_HOST && !ready.render_nodes.is_empty() {
            ui.horizontal_wrapped(|ui| {
                field_label(ui, "Render node");
                let automatic = self.render_node.is_none();
                if Button::new("Automatic")
                    .variant(if automatic { Variant::PRIMARY } else { Variant::SECONDARY })
                    .selected(automatic)
                    .show(ui)
                    .clicked()
                {
                    self.render_node = None;
                }
                for node in &ready.render_nodes {
                    let chosen = self.render_node.as_deref() == Some(node.path.as_str());
                    let mut label = node.path.clone();
                    if let Some(name) = node.name.as_ref().or(node.driver.as_ref()) {
                        label.push_str(&format!("  ·  {name}"));
                    }
                    let mut button = Button::new(label)
                        .variant(if chosen { Variant::PRIMARY } else { Variant::SECONDARY })
                        .selected(chosen);
                    if !node.accessible {
                        button = button.enabled(false).tooltip(TooltipSpec::new(node.path.clone()).disabled_text(
                            "BoxCraft cannot open this node. Join the group that owns it, usually render.",
                        ));
                    }
                    if button.show(ui).clicked() {
                        self.render_node = Some(node.path.clone());
                    }
                }
            });
            if self.render_node.is_none() {
                let default = ready.default_node.as_deref().unwrap_or("none that BoxCraft can open");
                caption(ui, &format!("Automatic uses the host's boot GPU when it can, now {default}."));
            }
        } else if let Some(node) = &self.render_node {
            readout(ui, "Saved render node", node);
        }
        if self.display.is_3d() {
            let config = Definition {
                display: self.display,
                architecture: self.architecture,
                render_node: self.render_node.clone(),
                memory_mib: self.memory.trim().parse().unwrap_or(2048),
                ..Default::default()
            };
            match boxcraft_engine::renderer(&config) {
                Some(Ok(renderer)) => readout(ui, "Renderer", &renderer),
                Some(Err(why)) => {
                    readout(ui, "Renderer", "None: this machine will not start with 3D here");
                    // The host's reason is already said above. A reason of this machine's own, such as its node, is not.
                    let host = if self.display == DisplayAdapter::Venus { &ready.vulkan } else { &ready.opengl };
                    if host.is_none() {
                        caption(ui, &why);
                    }
                }
                None => {}
            }
        }
        caption(
            ui,
            "3D gives the guest close access to this computer's GPU: use it only for guests you trust. A Linux guest needs Mesa's virgl driver for OpenGL and its Venus driver for Vulkan, which current desktop distributions include. Windows has no driver for it, so Windows guests are refused. Saving a 3D guest's state to disk is not expected to work.",
        );
        caption(ui, ready.note);
        if ready.supported && action(ui, "Check again", "refresh", Variant::GHOST) {
            self.readiness_3d = Some(boxcraft_engine::readiness_3d(true));
        }
    }

    fn network_page(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        if super::DISK_NETWORK_HOST {
            self.network_choices(ui);
            caption(ui, "This setting takes effect on the next disk boot. Live ISO sessions are offline.");
            if super::HYPERV_MANAGED_HOST {
                caption(
                    ui,
                    "NAT attaches the guest to the Hyper-V Default Switch. Port forwarding is not available on Windows: this computer reaches the guest at the guest's own address.",
                );
            }
        } else {
            readout(ui, "Saved network", self.network.label());
            caption(ui, "Guests on this host run offline. The saved configuration is unchanged.");
        }
        // Only QEMU forwards ports, for the disks it runs on Linux and on a Mac. The line above says so on Windows.
        if super::HYPERV_MANAGED_HOST {
            return;
        }
        ui.add_space(14.);
        super::section(ui, "Port forwarding");
        match &self.links.no_forwarding {
            None => self.link(
                ui,
                event,
                Linked::Forwarding,
                "Port forwarding…",
                "Port forwarding cannot be changed for this machine right now.",
            ),
            Some(why) => caption(ui, why),
        }
    }

    fn devices_page(&mut self, ui: &mut Ui) {
        super::section(ui, "Guest agent");
        // Only a QEMU disk guest has the channel.
        if super::PERSISTENT_HOST {
            let before = self.guest_agent.unwrap_or_else(|| agent_by_default(self.guest.trim()));
            let mut on = before;
            Checkbox::new(Bind::bound(&mut on)).label("Add the guest agent channel").show(ui);
            if on != before {
                self.guest_agent = Some(on);
            }
            caption(
                ui,
                "On by default, except for guests labelled DOS, OS/2, ReactOS or a Windows before 10: they have no agent and ask for a driver for the channel's device. Guest details, sending and fetching files, time sync and guest commands need the channel and qemu-guest-agent running in the guest. It applies at the next start from disk and moves the machine's other devices by one slot, which an installed system notices. A machine that shares its clipboard keeps the channel's controller.",
            );
        } else {
            caption(
                ui,
                &format!("The guest agent channel is offered for QEMU disk guests on Linux x86-64. {ELSEWHERE}"),
            );
        }
        ui.add_space(14.);
        super::section(ui, "Random number generator");
        // Only a QEMU disk guest has the device, on Linux and on a Mac alike.
        if super::PERSISTENT_HOST || self.runs_on_qemu {
            Checkbox::new(Bind::bound(&mut self.rng)).label("Add a random number generator").show(ui);
            caption(
                ui,
                "On for new machines. A VirtIO device on PCI slot 4 gives the guest random numbers from this computer, so it need not wait for its own when it starts. A guest without its driver ignores it. It applies at the next start from disk, and turning it on in a machine saved without it can move devices that have no fixed slot by one, which an installed system notices.",
            );
        } else {
            readout(ui, "Saved random number generator", if self.rng { "On" } else { "Off" });
            caption(ui, &format!("The random number generator is offered for QEMU disk guests. {ELSEWHERE}"));
        }
        ui.add_space(14.);
        super::section(ui, "USB and GPU devices of this computer");
        caption(
            ui,
            if super::PERSISTENT_HOST {
                "Handing a USB device or a GPU of this computer to the guest is chosen for one start at a time and is never saved: choose USB & GPU on the machine overview before starting from disk. Under each GPU it lists the host preparation for this computer, step by step, with the commands to run yourself."
            } else {
                "Handing a USB device or a GPU of this computer to the guest is offered for QEMU disk guests on Linux x86-64. There, USB & GPU on the machine overview and boxcraft-cli gpu-readiness --steps guide the host preparation."
            },
        );
        ui.add_space(super::gaps(ui).section);
        super::section(ui, "GPU partition");
        self.gpu_partition_section(ui);
    }

    /// Hyper-V GPU partitioning: a share of this computer's GPU for a Windows guest, saved with the machine.
    fn gpu_partition_section(&mut self, ui: &mut Ui) {
        use boxcraft_engine::gpu_partition;
        let Some(report) = &self.gpu_report else {
            if self.gpu_partition {
                readout(ui, "Saved GPU partition", "On");
            }
            caption(
                ui,
                &format!("GPU partitioning is a Hyper-V feature for Windows guests on a Windows host. {ELSEWHERE}"),
            );
            return;
        };
        Checkbox::new(Bind::bound(&mut self.gpu_partition))
            .label("Give the guest a partition of this computer's GPU")
            .show(ui);
        // Auto is UEFI for a 64-bit guest on Windows. A 32-bit guest always has BIOS.
        let firmware = match (self.architecture.resolved(), self.firmware) {
            (Architecture::X86, _) | (_, Firmware::Bios) => Firmware::Bios,
            _ => Firmware::Uefi,
        };
        if let Some(reason) = gpu_partition::refusal(self.guest.trim(), firmware) {
            caption(ui, &format!("This machine cannot start with it: {reason}"));
        }
        match (&report.blocked, report.gpus.as_slice()) {
            (Some(reason), _) => caption(ui, reason),
            (None, gpus) => {
                for gpu in gpus {
                    let name = gpu.name.as_deref().unwrap_or(&gpu.instance_path);
                    let driver = gpu.driver_version.as_deref().map_or(String::new(), |v| format!(", driver {v}"));
                    readout(ui, "Partitionable GPU", &format!("{name}{driver}"));
                }
            }
        }
        caption(ui, gpu_partition::SUPPORT);
        for (n, step) in report.steps.iter().enumerate() {
            caption(ui, &format!("{}. {step}", n + 1));
        }
    }

    fn security_page(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        if !super::PERSISTENT_HOST {
            // QEMU gives an Arm64 guest on a Mac a TPM from swtpm, as `create --tpm` and `start` do.
            let tpm = self.runs_on_qemu && boxcraft_engine::tpm_offered(self.architecture).is_ok();
            if tpm {
                self.tpm_section(ui);
                ui.add_space(super::gaps(ui).section);
            } else {
                readout(ui, "Saved TPM", if self.tpm { "On" } else { "Off" });
            }
            // And Secure Boot, from an Arm Secure Boot build when one is installed, as `create --secure-boot` does.
            let secure_boot = self.runs_on_qemu
                && cfg!(all(target_os = "macos", target_arch = "aarch64"))
                && self.architecture.resolved() == Architecture::Aarch64;
            if secure_boot {
                super::section(ui, "Secure Boot");
                self.secure_boot(ui);
                ui.add_space(super::gaps(ui).section);
            } else {
                readout(ui, "Saved Secure Boot", self.secure_boot.label());
                beside(ui, &self.problem, Field::SecureBoot);
            }
            if super::HYPERV_MANAGED_HOST && !self.runs_on_qemu {
                // Not run on hardware yet: see docs/HOSTS.md, TPM and Secure Boot on Hyper-V.
                caption(ui, HYPERV_SECURITY);
                return;
            }
            let limits = if secure_boot {
                "Disk encryption is offered for QEMU disk guests on Linux x86-64, and Secure Boot for x86-64 guests there."
            } else if tpm {
                "Secure Boot is offered for QEMU disk guests on Linux x86-64 and for Arm64 QEMU disk guests on an Apple silicon Mac. Disk encryption is offered for QEMU disk guests on Linux x86-64."
            } else {
                "The TPM and Secure Boot are offered for QEMU disk guests on Linux x86-64 and for Arm64 QEMU disk guests on an Apple silicon Mac. Disk encryption is offered for QEMU disk guests on Linux x86-64."
            };
            caption(ui, &format!("{limits} {ELSEWHERE}"));
            return;
        }
        self.tpm_section(ui);
        // A QEMU disk boot configures it. Other starts refuse a machine that has it on.
        ui.add_space(14.);
        super::section(ui, "Secure Boot");
        self.secure_boot(ui);
        ui.add_space(14.);
        super::section(ui, "Disk encryption");
        saved(
            ui,
            "System disk",
            match self.links.encrypted {
                Some(true) => "Encrypted. BoxCraft asks for the passphrase at every start.",
                Some(false) => "Not encrypted",
                None if self.fixed_disk => "Could not be read",
                None => "No disk yet. Its first disk can be created encrypted.",
            },
        );
        self.link_button(
            ui,
            event,
            Linked::Encryption,
            "Disk encryption…",
            "Disk encryption cannot be changed for this machine right now.",
        );
    }

    /// Data disks of a Linux disk guest. Each action runs at once on the powered-off machine.
    fn data_disk_rows(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        ui.add_space(14.);
        super::section(ui, "Data disks");
        for (index, disk) in self.data_disks.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                field_label(ui, "Data disk");
                Text::new(format!("{}   ·   {} GiB", index + 1, disk.gib)).show(ui);
                if self.confirm_data_disk == Some(disk.id) {
                    Text::new("Delete this disk and everything on it?").show(ui);
                    if action(ui, "Delete disk", "trash", Variant::PRIMARY) {
                        *event = Some(Event::RemoveDataDisk(disk.id));
                        self.confirm_data_disk = None;
                    }
                    if Button::new("Keep").show(ui).clicked() {
                        self.confirm_data_disk = None;
                    }
                } else if action(ui, "Remove…", "trash", Variant::GHOST) {
                    self.confirm_data_disk = Some(disk.id);
                }
            });
        }
        if self.data_disks.len() < self.data_disk_limit {
            field(ui, "New disk (GiB)", &mut self.new_data_disk, "GiB");
            let size = self.new_data_disk.trim().parse().ok().filter(|gib| *gib > 0);
            let add = Button::new("Add data disk").variant(Variant::SECONDARY).enabled(size.is_some()).show(ui);
            if let (true, Some(gib)) = (add.clicked(), size) {
                *event = Some(Event::AddDataDisk(gib));
                self.new_data_disk.clear();
            }
        }
        caption(
            ui,
            "An empty disk the guest partitions and formats itself. Adding or removing one happens at once, while the machine is powered off. Removing a disk deletes its file for good. A 64-bit machine takes 3 data disks, and a 32-bit machine or one with an IDE disk controller takes 1. A machine with data disks cannot create or restore snapshots, be cloned or be exported as an appliance.",
        );
    }

    /// One row per device: the system disk, data disks on Linux and a single optical drive.
    fn storage(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        super::section(ui, "Hard disk");
        self.disk_capacity(ui);
        if let Some((_, used)) = &self.disk_usage {
            readout(ui, "Used", &format!("{} on this computer", super::activity::bytes(*used)));
            if action(ui, "Show folder", "folder_open", Variant::SECONDARY) {
                *event = Some(Event::RevealDisk);
            }
        }
        caption(
            ui,
            if self.fixed_disk && (super::PERSISTENT_HOST || self.qemu_disk) {
                "The disk file grows as the guest writes to it. To enlarge the disk, enter a larger capacity and save while the machine is powered off and has no snapshots. It cannot shrink, and the guest must then extend its own partitions. Architecture and firmware are fixed. Snapshots, Clone and Remove are on the machine overview."
            } else if self.fixed_disk {
                "The disk grows as the guest writes to it. Its capacity, architecture and firmware are fixed. Snapshots, Clone and Remove are on the machine overview."
            } else if super::MANAGED_DISK_HOST {
                "Not created yet. Saving this capacity does not create a disk. Create one from the machine overview."
            } else {
                "This is a planned capacity. This host currently supports live ISOs, not writable virtual disks."
            },
        );
        // Only QEMU has the choice, a 32-bit guest is on the legacy PC already and the Arm board decides for itself.
        let qemu = super::PERSISTENT_HOST || self.runs_on_qemu;
        if qemu && self.architecture.resolved() == Architecture::X86_64 {
            choices(ui, "Disk controller", &mut self.disk_controller, DiskController::ALL, DiskController::label);
            caption(
                ui,
                "SATA by default. IDE gives a 64-bit guest the legacy PC that 32-bit guests always have, for systems that look for their disk and CD on IDE ports only, such as TempleOS. It leaves room for 1 data disk. VirtIO block and NVMe put the disk and data disks on PCI slots 5 to 8 of an x86-64 guest, which then needs a driver for them, and leave the CD on SATA. A choice applies at the next start. A system installed on one controller may not start on another.",
            );
        } else if qemu && self.architecture.resolved() == Architecture::Aarch64 {
            caption(
                ui,
                "An Arm64 machine has its disks on VirtIO block, or on NVMe for Windows, so it has no disk controller choice.",
            );
        } else if qemu {
            caption(
                ui,
                "A 32-bit machine always has its disk and CD on IDE ports, so it has no disk controller choice.",
            );
        }
        match &self.no_data_disks {
            None if self.fixed_disk => self.data_disk_rows(ui, event),
            None if super::PERSISTENT_HOST => {
                caption(ui, "Data disks and the floppy drive are offered once this machine has a disk.")
            }
            None => caption(ui, "Data disks are offered once this machine has a disk."),
            Some(why) => caption(ui, why),
        }
        if !qemu {
            caption(ui, "The disk controller choice is offered for QEMU disk guests.");
        }
        ui.add_space(14.);
        super::section(ui, "Optical drive");
        let disc = self.iso.as_ref().and_then(|iso| iso.file_name()).map(|name| name.to_string_lossy().into_owned());
        readout(ui, "Disc", disc.as_deref().unwrap_or("Empty"));
        ui.horizontal_wrapped(|ui| {
            if action(ui, "Choose ISO…", "folder_open", Variant::SECONDARY) {
                *event = Some(Event::ChooseIso);
            }
            if self.iso.is_some() && action(ui, "Remove disc", "x_circle", Variant::GHOST) {
                self.iso = None;
            }
        });
        caption(
            ui,
            if self.kept_disc {
                "Read-only. The disc applies when you save and is remembered on this computer until you remove it. Start from disk inserts it and boots the disk. Boot installer boots the disc once."
            } else {
                "Read-only. The disc applies when you save and stays selected until you close BoxCraft."
            },
        );
        // Only x86 QEMU disk guests on Linux and on a Mac have the drive. Hyper-V and Apple guests are not offered one.
        match &self.no_floppy {
            None if self.fixed_disk => self.floppy_rows(ui, event),
            Some(why) if !super::PERSISTENT_HOST => {
                ui.add_space(super::gaps(ui).section);
                super::section(ui, "Floppy drive");
                caption(ui, why);
            }
            _ => {}
        }
        ui.add_space(14.);
        super::section(ui, "Snapshots");
        let why = if super::APPLE_MANAGED_HOST {
            "On a Mac, snapshots and automatic snapshots are offered for a disk QEMU runs. Apple's Virtualization framework has no snapshots. The saved number is kept."
        } else if !super::DISK_COPY_HOST {
            "This computer cannot take snapshots. The saved number is kept for one that can."
        } else if !self.fixed_disk {
            "Snapshots need a disk. Create one from the machine overview."
        } else {
            "Snapshots are not available for this machine right now."
        };
        self.link(ui, event, Linked::Snapshots, "Snapshots…", why);
    }

    fn floppy_rows(&mut self, ui: &mut Ui, event: &mut Option<Event>) {
        ui.add_space(14.);
        super::section(ui, "Floppy drive");
        let name = self
            .floppy
            .as_ref()
            .and_then(|(image, _)| image.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        readout(ui, "Disk", name.as_deref().unwrap_or("Empty"));
        ui.horizontal_wrapped(|ui| {
            if action(ui, "Choose floppy image…", "folder_open", Variant::SECONDARY) {
                *event = Some(Event::ChooseFloppy);
            }
            if self.floppy.is_some() && action(ui, "Remove floppy", "x_circle", Variant::GHOST) {
                self.floppy = None;
            }
        });
        if let Some((_, writable)) = &mut self.floppy {
            Checkbox::new(Bind::bound(writable)).label("Let the guest write to this image").show(ui);
        }
        caption(
            ui,
            "Drive A: for installers and boot disks that come on floppies. A raw image of a standard size, from 160 KB to 2.88 MB. Write-protected unless you allow writing. It applies when you save and is remembered on this computer. A floppy in the drive boots before the disk, so remove it when the installer is done. While the guest runs, change or eject the disk from the console's Devices menu.",
        );
    }

    /// The name and guest fields. With `focus` the name takes the focus, as the first field of the page.
    fn general(&mut self, ui: &mut Ui, focus: bool) {
        focused_checked_field(ui, "Name", &mut self.name, "My virtual machine", &mut self.problem, Field::Name, focus);
        self.guest_picker(ui);
    }

    fn guest_picker(&mut self, ui: &mut Ui) {
        let guest = self.guest.clone();
        ui.horizontal(|ui| {
            field_label(ui, "Guest OS");
            ui.allocate_ui(egui::vec2(ui.available_width(), 30.), |ui| {
                let picker = ComboBox::new("Guest OS", Bind::bound(&mut self.guest), &self.guest_options)
                    .id_salt("Guest OS")
                    .placeholder("Choose an operating system")
                    .sizing(Sizing::Fill);
                let picker = take_focus(picker, &mut self.problem, Field::Guest);
                let picked = picker.show(ui);
                self.guest_overridden |= picked.edit.response.changed() || picked.edit.submitted;
            });
        });
        self.problem.edited(Field::Guest, self.guest != guest);
        beside(ui, &self.problem, Field::Guest);
    }

    fn secure_boot(&mut self, ui: &mut Ui) {
        if self.firmware != Firmware::Uefi
            || self.architecture == Architecture::X86
            || self.disk_controller == DiskController::Ide
        {
            caption(ui, "Secure Boot needs UEFI firmware on a 64-bit machine with a disk controller other than IDE.");
            beside(ui, &self.problem, Field::SecureBoot);
            return;
        }
        choices(ui, "Secure Boot", &mut self.secure_boot, SecureBoot::ALL, SecureBoot::label);
        let arm = usize::from(self.architecture.resolved() == Architecture::Aarch64);
        let (about, missing) = match self.secure_boot {
            SecureBoot::Off => ("Off by default. The firmware has no Secure Boot.", None),
            SecureBoot::Capable => (
                "The firmware can do Secure Boot, but no keys are enrolled, so it checks no signatures and the guest reports Secure Boot as off. This protects nothing. Windows 11 Setup accepts it together with a TPM.",
                self.secure_boot_missing[arm][0].as_ref(),
            ),
            SecureBoot::Enforcing => (
                "The machine starts from this computer's variables file with keys enrolled, usually Microsoft's, and its firmware refuses boot loaders those keys did not sign. The guest's firmware setup can still remove the keys.",
                self.secure_boot_missing[arm][1].as_ref(),
            ),
        };
        caption(ui, about);
        if self.secure_boot == SecureBoot::Enforcing && missing.is_none() {
            caption(
                ui,
                if self.secure_boot_microsoft[arm] {
                    "This computer's variables file has Microsoft's keys enrolled, which Windows starts with."
                } else {
                    "This computer's variables file does not have Microsoft's keys enrolled, so it refuses Windows' own boot manager."
                },
            );
        }
        if let Some(reason) = missing {
            caption(ui, reason);
        }
        if self.fixed_disk && self.secure_boot != self.secure_boot_saved {
            caption(ui, boxcraft_engine::SECURE_BOOT_CHANGE);
            let before = self.replace_variables;
            let replace = Checkbox::new(Bind::bound(&mut self.replace_variables))
                .label("Replace this machine's UEFI variables file");
            take_focus(replace, &mut self.problem, Field::SecureBoot).show(ui);
            self.problem.edited(Field::SecureBoot, self.replace_variables != before);
        }
        beside(ui, &self.problem, Field::SecureBoot);
    }

    fn hardware(&mut self, ui: &mut Ui) {
        if self.fixed_disk {
            readout(ui, "Architecture", self.architecture.label());
            readout(ui, "Firmware", self.firmware.label());
            caption(ui, "Architecture and firmware are fixed for the attached virtual disk.");
        } else {
            choices(ui, "Architecture", &mut self.architecture, Architecture::ALL, Architecture::label);
            // Arm64 has no BIOS and 32-bit x86 no UEFI. Such a choice is off and says so, and stays shown so
            // the form does not jump. One that the new architecture rules out is not left selected.
            let architecture = self.architecture;
            if architecture.firmware_refusal(self.firmware).is_some() {
                self.firmware = Firmware::Auto;
            }
            choices_where(ui, "Firmware", &mut self.firmware, Firmware::ALL, Firmware::label, |firmware| {
                architecture.firmware_refusal(firmware)
            });
        }
        checked_field(ui, "Virtual CPUs", &mut self.cpus, "Count", &mut self.problem, Field::Cpus);
        // Only QEMU reads the processor settings. Hyper-V and Apple guests get the count alone.
        if super::PERSISTENT_HOST {
            self.processor(ui);
        }
        checked_field(ui, "Memory (MiB)", &mut self.memory, "MiB", &mut self.problem, Field::Memory);
    }

    fn processor(&mut self, ui: &mut Ui) {
        checked_field(ui, "Sockets", &mut self.sockets, "Count", &mut self.problem, Field::Sockets);
        let cores = match (self.cpus.trim().parse::<u16>(), self.sockets.trim().parse::<u16>()) {
            (Ok(cpus), Ok(sockets)) if sockets > 0 && cpus.is_multiple_of(sockets) => (cpus / sockets).to_string(),
            _ => "The sockets must divide the virtual CPUs evenly".into(),
        };
        readout(ui, "Cores per socket", &cores);
        choices(ui, "CPU model", &mut self.processor.model, CpuModel::ALL, CpuModel::label);
        let host = &*super::NESTED;
        ui.horizontal_wrapped(|ui| {
            field_label(ui, "Nested virtualization");
            for (choice, label) in [(None, "Follow CPU model"), (Some(true), "Expose"), (Some(false), "Hide")] {
                let selected = self.processor.nested == choice;
                if Button::new(label)
                    .variant(if selected { Variant::PRIMARY } else { Variant::SECONDARY })
                    .selected(selected)
                    .enabled(choice != Some(true) || host.is_ok())
                    .show(ui)
                    .clicked()
                {
                    self.processor.nested = choice;
                }
            }
        });
        let exposed = self.processor.exposes_virtualization(host.is_ok());
        readout(ui, "This machine gets", if exposed { "Virtualization exposed" } else { "Virtualization hidden" });
        caption(
            ui,
            match host {
                Ok(_) => {
                    "Host passthrough gives the guest this computer's processor, including its virtualization extension unless hidden. Baseline is a fixed older Intel model for guests that must not depend on this processor. The settings apply at the next start."
                }
                Err(reason) => reason,
            },
        );
    }

    fn disk_capacity(&mut self, ui: &mut Ui) {
        if !self.fixed_disk {
            checked_field(ui, "Planned disk (GiB)", &mut self.disk, "GiB", &mut self.problem, Field::Disk);
        } else if super::PERSISTENT_HOST {
            checked_field(ui, "Disk capacity (GiB)", &mut self.disk, "GiB", &mut self.problem, Field::Disk);
        } else {
            readout(ui, "Disk capacity", &format!("{} GiB", self.disk));
            beside(ui, &self.problem, Field::Disk);
        }
    }

    fn network_choices(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            field_label(ui, "Network");
            for mode in Network::ALL {
                if Button::new(mode.label())
                    .variant(if self.network == mode { Variant::PRIMARY } else { Variant::SECONDARY })
                    .selected(self.network == mode)
                    .enabled(network_offered(mode))
                    .show(ui)
                    .clicked()
                {
                    self.network = mode;
                }
            }
        });
        self.bridge_choices(ui);
        if super::PERSISTENT_HOST {
            caption(ui, network_note(self.network));
            // Only where QEMU builds the adapter. Hidden while Disconnected, which has none.
            if matches!(self.network, Network::Nat | Network::HostOnly | Network::Internal | Network::Bridged) {
                choices(ui, "Network card", &mut self.network_card, NetworkCard::ALL, NetworkCard::label);
                caption(
                    ui,
                    "Intel e1000 by default. AMD PCnet is for DOS and other systems from before about 2001, which have no e1000 driver. It applies at the next start from disk. Guided Ubuntu setup prepares the network for the e1000 only.",
                );
            }
            if self.id.is_some() && matches!(self.network, Network::Nat | Network::HostOnly | Network::Internal) {
                checked_field(
                    ui,
                    "Hold packets (ms)",
                    &mut self.network_delay,
                    "ms",
                    &mut self.problem,
                    Field::NetworkDelay,
                );
                caption(
                    ui,
                    "0 is off. Otherwise QEMU holds this adapter's packets in both directions and releases them together every so many milliseconds, up to 1000. A reply from another computer takes between one and two intervals longer, and transfers slow down sharply. This is not a fixed latency, a bandwidth limit or packet loss.",
                );
            }
        }
    }
    /// The bridges, tap devices or switches a Bridged guest can join, each that cannot be used with its reason.
    /// On a host that cannot bridge, only the reason.
    fn bridge_choices(&mut self, ui: &mut Ui) {
        let found = self.bridging.get_or_insert_with(boxcraft_engine::bridging).clone();
        if !found.supported {
            if let Some(why) = &found.refused {
                caption(ui, why);
            }
            return;
        }
        if self.network != Network::Bridged {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            field_label(ui, "Bridge");
            for uplink in &found.uplinks {
                let chosen = self.bridge == uplink.name;
                if Button::new(format!("{} ({})", uplink.name, uplink.kind.label()))
                    .variant(if chosen { Variant::PRIMARY } else { Variant::SECONDARY })
                    .selected(chosen)
                    .enabled(uplink.refused.is_none())
                    .show(ui)
                    .clicked()
                {
                    self.bridge = uplink.name.clone();
                }
            }
        });
        for uplink in &found.uplinks {
            match (&uplink.refused, &uplink.note) {
                (Some(why), _) => caption(ui, &format!("{} cannot be used: {why}", uplink.name)),
                (None, Some(note)) if self.bridge == uplink.name => caption(ui, note),
                _ => {}
            }
        }
        if let Some(why) = &found.refused {
            caption(ui, why);
        }
        let saved = self.bridge.trim();
        if saved.is_empty() {
            caption(ui, "Choose what the guest joins. A Bridged guest without one does not start.");
        } else if !found.uplinks.iter().any(|uplink| uplink.name == saved) {
            caption(ui, &format!("{saved} is not on this computer now, so the guest would not start."));
        }
        if action(ui, "Check again", "refresh", Variant::GHOST) {
            self.bridging = Some(boxcraft_engine::bridging());
        }
    }
}

/// Whether a disk guest on this host can start with the mode. Only QEMU on Linux goes beyond NAT, and
/// Hyper-V also bridges. A Mac cannot bridge, and says why below the choices.
pub(super) fn network_offered(mode: Network) -> bool {
    match mode {
        Network::Disconnected | Network::Nat => true,
        Network::HostOnly | Network::Internal => super::PERSISTENT_HOST || !super::DISK_NETWORK_HOST,
        Network::Bridged => super::PERSISTENT_HOST || super::HYPERV_MANAGED_HOST || !super::DISK_NETWORK_HOST,
    }
}

/// What the selected mode gives a QEMU disk guest on Linux. Bridged stays disabled there.
fn network_note(mode: Network) -> &'static str {
    match mode {
        Network::Disconnected => "Disconnected: the guest has no network adapter.",
        Network::Nat => {
            "NAT: the guest reaches the internet, the LAN and this computer. This computer reaches the guest through port forwarding."
        }
        Network::HostOnly => {
            "Host-only: no internet or LAN. This computer reaches the guest through port forwarding, and the guest cannot open connections to this computer."
        }
        Network::Internal => {
            "Internal: a private segment shared with the other running Internal guests of this library, with no route to this computer, the LAN or the internet. There is no DHCP, so set addresses in the guests."
        }
        Network::Bridged => {
            "Bridged: the guest joins the LAN as a computer of its own and gets its address from the LAN's DHCP server. Port forwarding does not apply."
        }
    }
}

fn choices<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &'static str,
    current: &mut T,
    all: &[T],
    title: fn(T) -> &'static str,
) {
    choices_where(ui, label, current, all, title, |_| None);
}

/// Choices of which some may be off. `off` gives the reason a choice cannot be made, shown when it is pointed at.
fn choices_where<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &'static str,
    current: &mut T,
    all: &[T],
    title: fn(T) -> &'static str,
    off: impl Fn(T) -> Option<&'static str>,
) {
    ui.horizontal_wrapped(|ui| {
        field_label(ui, label);
        for &choice in all {
            let selected = choice == *current;
            let mut button = Button::new(title(choice))
                .variant(if selected { Variant::PRIMARY } else { Variant::SECONDARY })
                .selected(selected);
            if let Some(reason) = off(choice) {
                button = button.enabled(false).tooltip(TooltipSpec::new(title(choice)).disabled_text(reason));
            }
            if button.show(ui).clicked() {
                *current = choice;
            }
        }
    });
}

/// The label column of a field row.
const FIELD_LABEL_WIDTH: f32 = 118.;

fn field_label(ui: &mut Ui, label: &'static str) {
    ui.vertical(|ui| {
        ui.set_width(FIELD_LABEL_WIDTH);
        Text::new(label).show(ui);
    });
}

/// A saved value that may run to several lines, such as a list of shared folders.
fn saved(ui: &mut Ui, label: &'static str, value: &str) {
    ui.horizontal_top(|ui| {
        field_label(ui, label);
        ui.vertical(|ui| Text::new(value.to_owned()).show(ui));
    });
}

/// A setting only a QEMU disk guest on Linux reads, on any other computer: its saved value and one line of why.
/// `subject` starts that line, as "Sound is".
fn elsewhere(ui: &mut Ui, label: &'static str, value: &str, subject: &str) {
    readout(ui, label, value);
    caption(ui, &format!("{subject} offered for QEMU disk guests on Linux x86-64. {ELSEWHERE}"));
}

fn readout(ui: &mut Ui, label: &'static str, value: &str) {
    ui.horizontal(|ui| {
        field_label(ui, label);
        Text::new(value.to_owned()).show(ui);
    });
}

fn field(ui: &mut Ui, label: &'static str, value: &mut String, hint: &'static str) {
    text_field(ui, label, value, hint, false);
}

/// A field Save changes can refuse: its refusal is shown under it, and it takes the focus once when refused.
fn checked_field(
    ui: &mut Ui,
    label: &'static str,
    value: &mut String,
    hint: &'static str,
    problem: &mut Problem,
    field: Field,
) {
    focused_checked_field(ui, label, value, hint, problem, field, false);
}

/// A field Save changes can refuse, which also takes the focus with `focus`, as the first field of a page.
fn focused_checked_field(
    ui: &mut Ui,
    label: &'static str,
    value: &mut String,
    hint: &'static str,
    problem: &mut Problem,
    field: Field,
    focus: bool,
) {
    let changed = text_field(ui, label, value, hint, problem.focus(field) || focus);
    problem.edited(field, changed);
    beside(ui, problem, field);
}

/// Whether the text changed in this pass.
fn text_field(ui: &mut Ui, label: &'static str, value: &mut String, hint: &'static str, focus: bool) -> bool {
    let before = value.clone();
    ui.horizontal(|ui| {
        field_label(ui, label);
        ui.allocate_ui(egui::vec2(ui.available_width(), 30.), |ui| {
            let text =
                TextField::new(label, Bind::bound(&mut *value)).id_salt(label).placeholder(hint).sizing(Sizing::Fill);
            let text = if focus { text.request_focus(FocusRequest::Take) } else { text };
            text.show(ui);
        });
    });
    *value != before
}

/// Asks for the focus on a field's control when its refusal is new.
fn take_focus<C: craft_ui::contract::Props>(control: C, problem: &mut Problem, field: Field) -> C {
    if problem.focus(field) { control.request_focus(FocusRequest::Take) } else { control }
}

/// The refusal about `field`, under it and lined up with the controls.
fn beside(ui: &mut Ui, problem: &Problem, field: Field) {
    if let Some(message) = problem.about(field) {
        ui.horizontal_top(|ui| {
            ui.add_space(FIELD_LABEL_WIDTH + ui.spacing().item_spacing.x);
            ui.vertical(|ui| refusal(ui, message));
        });
    }
}

/// Something Save changes refused: the theme's failure mark beside the words, read out as an alert when it appears.
fn refusal(ui: &mut Ui, message: &str) {
    Notice::new(Tone::Bad, message.to_owned()).announce(Politeness::Assertive).show(ui);
}

#[cfg(test)]
mod tests {
    use super::{Definition, Editor, Network, SetupPlan};

    fn plan(guest: &str, cpus: u16) -> SetupPlan {
        SetupPlan {
            config: Definition { name: guest.into(), guest: guest.into(), cpus, ..Definition::default() },
            source: "Recognised from its file name",
            volume: None,
            boot: None,
            architecture: None,
            guidance: "",
        }
    }

    #[test]
    fn only_network_modes_that_can_start_are_offered() {
        use super::network_offered;
        assert!(network_offered(Network::Disconnected) && network_offered(Network::Nat));
        let (linux, managed) = (crate::PERSISTENT_HOST, crate::DISK_NETWORK_HOST);
        for mode in [Network::HostOnly, Network::Internal] {
            // Hyper-V and Apple disks refuse these modes, so their hosts keep the buttons disabled.
            assert_eq!(network_offered(mode), linux || !managed);
        }
        // A Mac has disks of its own and cannot bridge them.
        assert_eq!(network_offered(Network::Bridged), linux || crate::HYPERV_MANAGED_HOST || !managed);
    }

    #[test]
    fn the_packet_delay_is_whole_milliseconds_up_to_the_limit() {
        let mut editor = Editor::new(None, Definition { name: "Lab".into(), ..Definition::default() });
        assert_eq!(editor.definition().unwrap().network_delay_ms, 0);
        editor.network_delay = " 250 ".into();
        assert_eq!(editor.definition().unwrap().network_delay_ms, 250);
        for bad in ["", "fast", "1.5", "1001", "-1"] {
            editor.network_delay = bad.into();
            assert!(editor.definition().is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn choosing_a_second_installer_preserves_user_changes() {
        let mut editor = Editor::new(None, Definition::default());
        editor.suggest("debian.iso".into(), plan("Debian", 2));
        assert!(!editor.expanded);
        editor.name = "Lab".into();
        editor.memory = "6144".into();
        editor.network = Network::HostOnly;
        editor.suggest("fedora.iso".into(), plan("Fedora", 4));
        let config = editor.definition().unwrap();
        assert_eq!(config.name, "Lab");
        assert_eq!(config.guest, "Fedora");
        assert_eq!(config.cpus, 4);
        assert_eq!(config.memory_mib, 6144);
        assert_eq!(config.network, Network::HostOnly);
    }

    #[test]
    fn a_manual_guest_selection_survives_subsequent_installer_detection() {
        let mut editor = Editor::new(None, Definition::default());
        editor.suggest("ubuntu.iso".into(), plan("Ubuntu", 2));
        editor.guest = "Windows 11".into();
        editor.guest_overridden = true;
        // Manual selection should remain held, even after a subsequent detection happens to agree.
        editor.suggest("windows.iso".into(), plan("Windows 11", 4));
        editor.suggest("debian.iso".into(), plan("Debian", 4));
        assert_eq!(editor.definition().unwrap().guest, "Windows 11");
    }

    #[test]
    fn dropdown_does_not_rename_existing_custom_guests() {
        let config = Definition { name: "Lab".into(), guest: "Local VM distro".into(), ..Definition::default() };
        let editor = Editor::new(None, config);
        assert_eq!(editor.definition().unwrap().guest, "Local VM distro");
    }

    #[test]
    fn machine_settings_keeps_edits_across_pages_and_preserves_the_disk_profile() {
        use super::{Architecture, Category, Firmware, MachineId};

        let original = Definition {
            name: "Workstation".into(),
            guest: "Ubuntu".into(),
            architecture: Architecture::X86_64,
            firmware: Firmware::Uefi,
            disk_gib: 80,
            network: Network::Nat,
            ..Definition::default()
        };
        let id = MachineId::new_v4();
        let mut editor = Editor::new(Some(id), original.clone());
        editor.fixed_disk = true;
        editor.name = "Development".into();
        editor.category = Category::System;
        editor.cpus = "4".into();
        editor.memory = "8192".into();
        editor.category = Category::Storage;
        editor.category = Category::Network;

        assert_eq!(editor.id, Some(id));
        assert_eq!(
            editor.definition().unwrap(),
            Definition { name: "Development".into(), cpus: 4, memory_mib: 8192, ..original }
        );
    }

    #[test]
    fn every_setting_has_one_category_and_the_way_there_names_it() {
        use super::{Category, Linked, MachineId, describe};
        use boxcraft_engine::Manager;

        let dir = tempfile::tempdir().unwrap();
        let mut manager = Manager::open(Some(dir.path().join("lab.json"))).unwrap();
        let id = manager.create(Definition { name: "Lab".into(), ..Definition::default() }).unwrap();
        let rows = describe(manager.get(id).unwrap());
        assert!(rows.len() > 30, "the description lost its settings");
        let mut editor = Editor::new(Some(MachineId::new_v4()), Definition::default());
        for row in &rows {
            let way = row.place.label();
            editor.category = Category::Security;
            editor.open_on(row.place);
            match (way.strip_prefix("Settings → "), Linked::of(row.place)) {
                // The path the engine prints for the CLI is the name in the category list.
                (Some(name), None) => assert_eq!(editor.category.label(), name, "{}", row.key),
                // A page of its own is reached from one category, never edited in two places.
                (None, Some(_)) => assert!(Category::of(row.place).is_some(), "{}", row.key),
                (None, None) => assert_eq!(Category::of(row.place), None, "{way} for {}", row.key),
                (Some(_), Some(_)) => panic!("{} is both in Settings and on a page of its own", row.key),
            }
        }
        for category in Category::ALL {
            let owned = rows.iter().any(|row| Category::of(row.place) == Some(category));
            assert!(owned, "{} holds no setting", category.label());
        }
    }

    #[test]
    fn what_a_linked_page_saved_survives_saving_settings_with_its_unsaved_edits() {
        use boxcraft_engine::{Manager, RemoteDisplay};

        let dir = tempfile::tempdir().unwrap();
        let mut manager = Manager::open(Some(dir.path().join("lab.json"))).unwrap();
        let id = manager.create(Definition { name: "Lab".into(), ..Definition::default() }).unwrap();
        let mut machine = manager.get(id).unwrap().clone();
        let mut editor = Editor::new(Some(id), machine.config.clone());
        editor.memory = "3072".into();
        // The Snapshots and Remote display pages save on their own while Settings waits under them.
        machine.config.auto_snapshots = 5;
        machine.config.remote_display = Some(RemoteDisplay { port: 5901, address: None });
        editor.refresh(&machine, None, Vec::new(), Ok(()));
        let saved = editor.definition().unwrap();
        assert_eq!(saved.auto_snapshots, 5);
        assert_eq!(saved.remote_display.map(|remote| remote.port), Some(5901));
        assert_eq!(saved.memory_mib, 3072, "the edit made before the page opened is kept");
    }

    #[cfg(any(target_os = "macos", all(any(target_os = "linux", target_os = "windows"), target_arch = "x86_64")))]
    #[test]
    fn preview_needs_bootable_media_and_an_idle_supported_host() {
        use super::{BootOffer, Firmware, Status};

        let mut editor = Editor::new(None, Definition::default());
        assert_eq!(editor.boot_offer(&Status::NativeReady, false), Ok(BootOffer::None));

        let mut media = plan("Fedora", 2);
        let firmware = if cfg!(target_os = "linux") { Firmware::Bios } else { Firmware::Uefi };
        media.config.firmware = firmware;
        editor.suggest("fedora.iso".into(), media);
        let install = super::super::APPLE_MANAGED_HOST || super::super::HYPERV_MANAGED_HOST;
        let expected = if install { BootOffer::LiveAndInstall } else { BootOffer::Live };
        assert_eq!(editor.boot_offer(&Status::NativeReady, false), Ok(expected));
        assert!(editor.id.is_none(), "selecting media never creates or starts a VM");
        assert!(editor.boot_offer(&Status::NativeReady, true).unwrap_err().contains("current session"));
        assert!(editor.boot_offer(&Status::Unsupported, false).unwrap_err().contains("unavailable"));

        // Advertise only the firmware the current configuration does not use.
        editor.iso_boot_modes = Some((firmware != Firmware::Bios, firmware != Firmware::Uefi));
        assert!(editor.boot_offer(&Status::NativeReady, false).unwrap_err().contains(firmware.label()));
    }
}
