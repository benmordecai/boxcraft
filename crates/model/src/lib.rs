//! Host-independent VM intent and explicit managed disk identities.
pub mod firmware;
mod network;
mod remote;
mod share;
pub mod tools;
pub use network::{Forward, Transport};
pub use remote::RemoteDisplay;
pub use share::Share;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;
pub use uuid::Uuid as MachineId;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Network {
    Disconnected,
    /// A new machine has an Ethernet adapter behind NAT, so the guest is online without any setup.
    #[default]
    Nat,
    HostOnly,
    Internal,
    Bridged,
}

impl Network {
    pub const ALL: [Self; 5] = [Self::Disconnected, Self::Nat, Self::HostOnly, Self::Internal, Self::Bridged];

    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Nat => "NAT",
            Self::HostOnly => "Host-only",
            Self::Internal => "Internal",
            Self::Bridged => "Bridged",
        }
    }
}

impl std::str::FromStr for Network {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.label().eq_ignore_ascii_case(value))
            .ok_or("choose disconnected, nat, host-only, internal or bridged")
    }
}

macro_rules! choices {
    ($name:ident, $first:ident, $($variant:ident => $label:literal $(| $alias:literal)*),+) => {
        /// Each choice is also read from its `|` aliases, in the command line and in saved or automated JSON.
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name { $($(#[serde(alias = $alias)])* $variant),+ }
        impl Default for $name { fn default() -> Self {Self::$first} }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub fn label(self) -> &'static str {match self {$(Self::$variant => $label),+}}
        }
        impl std::str::FromStr for $name {
            type Err = String;
            fn from_str(value:&str)->Result<Self,String>{
                $(if value.eq_ignore_ascii_case(stringify!($variant)) $(|| value.eq_ignore_ascii_case($alias))* {return Ok(Self::$variant)})+
                let listed: Vec<String> = vec![$({
                    let aliases: &[&str] = &[$($alias),*];
                    let name = stringify!($variant).to_ascii_lowercase();
                    if aliases.is_empty() { name } else { format!("{name} (also {})", aliases.join(", ")) }
                }),+];
                Err(format!("Choose one of {}", listed.join(", ")))
            }
        }
    }
}

/// Sizes of a raw floppy image, in bytes: 160K to 2.88M, with the 1.68M DMF and the 1.72M and 1.84M
/// extended formats that Windows and OS/2 installers ship on.
pub const FLOPPY_BYTES: [u64; 11] =
    [163_840, 184_320, 327_680, 368_640, 737_280, 1_228_800, 1_474_560, 1_720_320, 1_763_328, 1_884_160, 2_949_120];

choices!(Firmware, Auto, Auto => "Auto", Bios => "BIOS", Uefi => "UEFI");
// Virgl gives the guest OpenGL through the host's GPU, and Venus adds Vulkan. Both are QEMU guests on Linux only.
choices!(DisplayAdapter, Auto, Auto => "Automatic", Vga => "Standard VGA", Virtio => "VirtIO", Virgl => "VirtIO 3D (OpenGL)", Venus => "VirtIO 3D (OpenGL and Vulkan)");
choices!(CpuModel, Host, Host => "Host passthrough", Baseline => "Baseline (Nehalem)");
choices!(GuestReset, Restart, Restart => "Restart", Shutdown => "Power off" | "power-off");
choices!(Serial, Off, Off => "Off", Log => "Log file", Socket => "Socket");
// Capable: a Secure Boot firmware build with no keys enrolled, which checks no signatures.
// Enforcing: the same with the keys the host's variables template has enrolled.
choices!(SecureBoot, Off, Off => "Off", Capable => "Supported, not enforcing", Enforcing => "Enforcing");

impl SecureBoot {
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}
// What the guest's hardware clock reads at boot. UTC is what QEMU gives when nothing is asked.
choices!(Clock, Utc, Utc => "UTC", Local => "Host local time");
// The network card of a QEMU guest. Systems older than about 2001 have no driver for the e1000.
choices!(NetworkCard, E1000, E1000 => "Intel e1000", Pcnet => "AMD PCnet");
// Where a 64-bit QEMU guest finds its disks. A 32-bit guest always has IDE. The CD stays on SATA with
// VirtIO block and NVMe, whose labels are also what the Arm board's guests get.
choices!(DiskController, Sata, Sata => "SATA", Ide => "IDE", Virtio => "VirtIO block", Nvme => "NVMe");
// "Added" keeps the order machines were saved in, so an untouched list looks as it always did.
choices!(Sort, Added, Added => "Date added", Name => "Name", Started => "Last started");
// The names people read in the desktop and the docs, and the usual ones elsewhere, also select an architecture.
choices!(Architecture, Native, Native => "Native", X86 => "x86 (32-bit)", X86_64 => "x86-64" | "x86-64" | "amd64", Aarch64 => "Arm64" | "arm64");

impl DisplayAdapter {
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }

    /// A VirtIO adapter that draws with the host's GPU.
    pub fn is_3d(self) -> bool {
        matches!(self, Self::Virgl | Self::Venus)
    }

    /// The adapter a QEMU guest gets. Automatic keeps plain VGA for 32-bit guests, which rarely have a VirtIO driver.
    pub fn resolved(self, architecture: Architecture) -> Self {
        match self {
            Self::Auto if architecture.resolved() == Architecture::X86 => Self::Vga,
            Self::Auto => Self::Virtio,
            chosen => chosen,
        }
    }
}

/// Processor settings beyond the count. Each one is left out while unset, so an untouched machine starts as before.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Processor {
    /// Sockets the virtual CPUs are split across evenly. One socket is what QEMU gives a plain count.
    #[serde(skip_serializing_if = "is_one")]
    pub sockets: u16,
    /// Expose or hide the host's virtualization extension. Unset keeps what the CPU model gives.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested: Option<bool>,
    #[serde(skip_serializing_if = "CpuModel::is_host")]
    pub model: CpuModel,
}

fn is_one(value: &u16) -> bool {
    *value == 1
}

impl CpuModel {
    fn is_host(&self) -> bool {
        *self == Self::Host
    }
}

impl Default for Processor {
    fn default() -> Self {
        Self { sockets: 1, nested: None, model: CpuModel::Host }
    }
}

impl Processor {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the guest sees the virtualization extension, given whether the host lets guests use it.
    /// Host passthrough carries it along unless it is hidden. A baseline model has it only when asked.
    pub fn exposes_virtualization(self, host_allows: bool) -> bool {
        host_allows && self.nested.unwrap_or(self.model == CpuModel::Host)
    }
}

impl Clock {
    fn is_utc(&self) -> bool {
        *self == Self::Utc
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl NetworkCard {
    /// The QEMU device.
    pub fn device(self) -> &'static str {
        match self {
            Self::E1000 => "e1000",
            Self::Pcnet => "pcnet",
        }
    }
}

/// Whether a guest with this label gets the guest agent channel unless its machine says otherwise. DOS, OS/2,
/// ReactOS and Windows before 10 have no agent for it and open a hardware wizard for its unknown device.
pub fn agent_by_default(guest: &str) -> bool {
    let guest = guest.to_lowercase();
    let old_windows = guest.contains("windows") && !["10", "11", "server"].iter().any(|new| guest.contains(new));
    !(old_windows || ["dos", "os/2", "reactos"].iter().any(|system| guest.contains(system)))
}

impl Serial {
    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

impl Architecture {
    pub fn resolved(self) -> Self {
        match self {
            Self::Native if cfg!(target_arch = "aarch64") => Self::Aarch64,
            Self::Native => Self::X86_64,
            other => other,
        }
    }

    /// Why a machine of this architecture cannot have BIOS firmware on this computer, when it cannot.
    /// Arm64 has no BIOS anywhere, and Native is Arm64 on an Arm64 computer.
    pub fn no_bios(self) -> Option<&'static str> {
        match self {
            Self::Aarch64 => Some(
                "Arm64 guests start with UEFI firmware, not BIOS. Choose UEFI or Auto firmware, or an x86 architecture.",
            ),
            Self::Native if self.resolved() == Self::Aarch64 => Some(
                "Native is Arm64 on this computer, and Arm64 guests start with UEFI firmware, not BIOS. Choose UEFI or Auto firmware, or an x86 architecture.",
            ),
            _ => None,
        }
    }

    /// Why a machine of this architecture cannot have UEFI firmware, when it cannot. No disk profile
    /// starts 32-bit x86 with UEFI, so such a machine could never get a disk.
    pub fn no_uefi(self) -> Option<&'static str> {
        (self == Self::X86).then_some(
            "32-bit x86 guests start with BIOS firmware here, not UEFI. Choose BIOS or Auto firmware, or x86-64.",
        )
    }

    /// Why this architecture cannot have this firmware, when it cannot.
    pub fn firmware_refusal(self, firmware: Firmware) -> Option<&'static str> {
        match firmware {
            Firmware::Bios => self.no_bios(),
            Firmware::Uefi => self.no_uefi(),
            Firmware::Auto => None,
        }
    }
}

/// Opt-in text clipboard sharing with the embedded console, one choice per direction. The
/// directions allow the console's Devices commands. Keeping the two clipboards in step
/// automatically is a further choice of its own, off until chosen, so a machine saved before
/// it existed keeps the manual behaviour. Nothing is shared unless the guest runs spice-vdagent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clipboard {
    #[serde(default)]
    pub to_guest: bool,
    #[serde(default)]
    pub to_host: bool,
    /// Keep the host and guest clipboards in step automatically while the console is shown,
    /// in each direction allowed above. Written only with a direction it can act in: on its
    /// own it shares nothing, and leaving it out keeps the library readable by builds that
    /// predate the choice.
    #[serde(default)]
    pub automatic: bool,
}

impl Serialize for Clipboard {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        if self.to_guest {
            map.serialize_entry("to_guest", &true)?;
        }
        if self.to_host {
            map.serialize_entry("to_host", &true)?;
        }
        if self.automatic && !self.is_off() {
            map.serialize_entry("automatic", &true)?;
        }
        map.end()
    }
}

impl Clipboard {
    /// Largest UTF-8 text passed in either direction. Longer text is refused, never truncated.
    pub const MAX_BYTES: usize = 64 * 1024;

    /// The value saving and reloading produces: automatic sync with no direction
    /// it can act in is left out of the file, so it does not survive a round trip.
    /// Retaining the unnormalized value would make the next save through the same
    /// manager compare against a disk state it never wrote and report a conflict.
    pub fn normalized(self) -> Self {
        Self { automatic: self.automatic && !self.is_off(), ..self }
    }

    /// No direction is allowed, so nothing is shared, whatever automatic sync says.
    pub fn is_off(&self) -> bool {
        !(self.to_guest || self.to_host)
    }

    /// No direction is allowed, so the definition leaves the clipboard out altogether.
    /// Automatic sync alone shares nothing and is not kept.
    pub fn is_absent(&self) -> bool {
        self.is_off()
    }

    /// Apple's framework shares in both directions or not at all, so a Mac shares only when both are allowed.
    pub fn both(&self) -> bool {
        self.to_guest && self.to_host
    }

    /// Automatic sync may send host text to the guest: chosen, and that direction allowed.
    pub fn syncs_to_guest(&self) -> bool {
        self.automatic && self.to_guest
    }

    /// Automatic sync may copy guest text to the host: chosen, and that direction allowed.
    pub fn syncs_to_host(&self) -> bool {
        self.automatic && self.to_host
    }
}

#[test]
fn a_host_that_cannot_limit_a_direction_shares_only_when_both_are_allowed() {
    for (to_guest, to_host) in [(false, false), (true, false), (false, true), (true, true)] {
        assert_eq!(Clipboard { to_guest, to_host, automatic: false }.both(), to_guest && to_host);
    }
}

#[test]
fn automatic_clipboard_sync_is_off_until_chosen_and_each_direction_still_gates_it() {
    // A machine saved before automatic sync existed keeps the manual Devices behaviour.
    let saved: Clipboard = serde_json::from_str(r#"{"to_guest":true,"to_host":true}"#).unwrap();
    assert!(!saved.automatic && !saved.syncs_to_guest() && !saved.syncs_to_host());
    for automatic in [false, true] {
        for (to_guest, to_host) in [(false, false), (true, false), (false, true), (true, true)] {
            let clipboard = Clipboard { to_guest, to_host, automatic };
            assert_eq!(clipboard.syncs_to_guest(), automatic && to_guest);
            assert_eq!(clipboard.syncs_to_host(), automatic && to_host);
            // Automatic sync alone shares nothing and asks for no agent channel.
            assert_eq!(clipboard.is_off(), !(to_guest || to_host));
        }
    }
    // The choice is kept as saved with a direction it can act in. On its own it shares
    // nothing, so it is left out and a build that predates it still reads the library;
    // an untouched machine writes no clipboard member at all either.
    let config = Definition {
        clipboard: Clipboard { to_host: true, automatic: true, ..Default::default() },
        ..Default::default()
    };
    let written = serde_json::to_string(&config).unwrap();
    assert!(written.contains(r#""clipboard":{"to_host":true,"automatic":true}"#), "{written}");
    assert_eq!(serde_json::from_str::<Definition>(&written).unwrap(), config);
    let alone = Definition { clipboard: Clipboard { automatic: true, ..Default::default() }, ..Default::default() };
    assert!(!serde_json::to_string(&alone).unwrap().contains("clipboard"));
    // Normalizing is exactly what a save and reload does to that choice, and it
    // leaves a choice with a direction alone.
    assert_eq!(alone.clipboard.normalized(), Clipboard::default());
    assert_eq!(config.clipboard.normalized(), config.clipboard);
    assert!(!serde_json::to_string(&Definition::default()).unwrap().contains("clipboard"));
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    pub guest: String,
    pub cpus: u16,
    pub memory_mib: u32,
    pub disk_gib: u32,
    pub network: Network,
    /// What a Bridged guest joins: a host bridge or a tap device the user owns on Linux, an External virtual
    /// switch on Windows. Kept while another mode is chosen, and left out while empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bridge: String,
    #[serde(default)]
    pub architecture: Architecture,
    #[serde(default)]
    pub firmware: Firmware,
    // Left out while Automatic, so an untouched library still opens in builds that predate the setting.
    #[serde(default, skip_serializing_if = "DisplayAdapter::is_auto")]
    pub display: DisplayAdapter,
    /// The host GPU render node, such as /dev/dri/renderD129, that a 3D display draws with. Left out to let
    /// BoxCraft pick one when the guest starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_node: Option<String>,
    /// Guest monitors on a QEMU disk boot on Linux: 1 or 2. Left out while 1.
    #[serde(default = "one_monitor", skip_serializing_if = "is_one_monitor")]
    pub monitors: u8,
    #[serde(default, skip_serializing_if = "Clipboard::is_absent")]
    pub clipboard: Clipboard,
    /// One guest serial port for a QEMU disk boot on Linux: a capped log file or a private socket in the machine folder.
    #[serde(default, skip_serializing_if = "Serial::is_off")]
    pub serial: Serial,
    /// A TPM 2.0 device for disk guests on a Linux host. Left out while off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tpm: bool,
    /// Secure Boot firmware for a UEFI disk guest on a Linux host. Left out while off.
    #[serde(default, skip_serializing_if = "SecureBoot::is_off")]
    pub secure_boot: SecureBoot,
    /// How many automatic snapshots to keep. One is taken before each start from disk. 0 is off.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_snapshots: u8,
    #[serde(default, skip_serializing_if = "Processor::is_default")]
    pub processor: Processor,
    /// A playback-only sound card on a Linux disk boot. The guest never gets a microphone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound: bool,
    /// A virtio memory balloon on a Linux disk boot, so the guest's memory can be lowered while it runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub balloon: bool,
    /// Start even when the host reports less available memory than the guest is given.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overcommit: bool,
    /// Hold the adapter's packets and release them together every this many milliseconds on a Linux disk boot. 0 is off.
    #[serde(default, skip_serializing_if = "no_delay")]
    pub network_delay_ms: u16,
    /// A password-protected VNC listener for other clients while a Linux disk guest runs. Left out while off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_display: Option<RemoteDisplay>,
    // Organisation only, never read by a hypervisor. Each is left out while empty, so an untouched library stays byte-identical.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// One level, no nesting. Empty means ungrouped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    /// Start this machine in the background when the desktop opens or `autostart` runs. Left out while off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub autostart: bool,
    /// The hardware clock of a QEMU disk guest on Linux. Left out while UTC.
    #[serde(default, skip_serializing_if = "Clock::is_utc")]
    pub clock: Clock,
    /// Closing the desktop window leaves this guest running without asking. Left out while off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_running_on_close: bool,
    /// What a QEMU disk guest does when it requests a reboot. Omitted for the default restart.
    #[serde(default, skip_serializing_if = "is_default")]
    pub guest_reset: GuestReset,
    /// The network card of a QEMU guest. Left out while e1000.
    #[serde(default, skip_serializing_if = "is_default")]
    pub network_card: NetworkCard,
    /// IDE puts a 64-bit QEMU guest on the legacy PC a 32-bit guest always has. Left out while SATA.
    #[serde(default, skip_serializing_if = "is_default")]
    pub disk_controller: DiskController,
    /// Whether a QEMU disk guest has the guest agent channel. Left out to follow the guest label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_agent: Option<bool>,
    /// A VirtIO random number generator fed from the host's /dev/urandom on a QEMU disk boot. A new machine
    /// has it, while one saved without it stays without, so its devices and any saved state keep fitting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rng: bool,
    /// A partition of this computer's GPU for a Windows guest on a Windows host's Hyper-V. Left out while off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gpu_partition: bool,
}

/// A render node path as the kernel names them: /dev/dri/renderD and a number.
pub fn render_node_path(path: &str) -> bool {
    path.strip_prefix("/dev/dri/renderD")
        .is_some_and(|n| !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The least memory a balloon may leave a guest configured with `memory_mib`: a quarter, and never under 256 MiB.
pub fn balloon_floor_mib(memory_mib: u32) -> u32 {
    (memory_mib / 4).max(256).min(memory_mib)
}

fn is_zero(count: &u8) -> bool {
    *count == 0
}

fn no_delay(ms: &u16) -> bool {
    *ms == 0
}

fn one_monitor() -> u8 {
    1
}

fn is_one_monitor(count: &u8) -> bool {
    *count == 1
}

impl Default for Definition {
    fn default() -> Self {
        Self {
            name: String::new(),
            guest: "Linux".into(),
            cpus: 1,
            memory_mib: 2048,
            disk_gib: 30,
            network: Network::default(),
            bridge: String::new(),
            architecture: Architecture::default(),
            firmware: Firmware::default(),
            display: DisplayAdapter::default(),
            render_node: None,
            monitors: 1,
            clipboard: Clipboard::default(),
            auto_snapshots: 0,
            tpm: false,
            secure_boot: SecureBoot::Off,
            processor: Processor::default(),
            serial: Serial::default(),
            sound: false,
            balloon: false,
            overcommit: false,
            network_delay_ms: 0,
            remote_display: None,
            notes: String::new(),
            group: String::new(),
            favorite: false,
            autostart: false,
            clock: Clock::default(),
            keep_running_on_close: false,
            guest_reset: GuestReset::Restart,
            network_card: NetworkCard::default(),
            disk_controller: DiskController::default(),
            guest_agent: None,
            rng: true,
            gpu_partition: false,
        }
    }
}

impl Definition {
    /// A QEMU guest on the legacy PC, with its disks and CD on IDE ports: every 32-bit guest, and a 64-bit
    /// one set to IDE.
    pub fn legacy_pc(&self) -> bool {
        match self.architecture.resolved() {
            Architecture::X86 => true,
            Architecture::X86_64 => self.disk_controller == DiskController::Ide,
            _ => false,
        }
    }

    /// Whether a QEMU disk guest gets the guest agent channel: the saved choice, or what suits the guest label.
    pub fn agent_channel(&self) -> bool {
        self.guest_agent.unwrap_or_else(|| agent_by_default(&self.guest))
    }
}

#[derive(Debug, Error)]
pub enum Invalid {
    #[error("{0} must have 1–80 characters without surrounding spaces or control characters")]
    Label(&'static str),
    #[error("Notes hold up to 2000 characters of plain text")]
    Notes,
    #[error("Choose 1–1024 virtual CPUs")]
    Cpus,
    #[error("Choose a socket count that divides the virtual CPUs evenly")]
    Topology,
    #[error("Choose 4–16777216 MiB of memory")]
    Memory,
    #[error("Choose 1–1048576 GiB of disk space")]
    Disk,
    #[error("Keep at most 32 automatic snapshots")]
    AutoSnapshots,
    #[error("Choose a network delay of 0–1000 ms")]
    NetworkDelay,
    #[error("Name a bridge of at most 100 characters, without line breaks or control characters")]
    Bridge,
    #[error(
        "Secure Boot needs UEFI firmware and a 64-bit machine on a disk controller other than IDE. Choose UEFI, or turn Secure Boot off."
    )]
    SecureBoot,
    #[error("{0}")]
    Monitors(&'static str),
    #[error("{0}")]
    Display(&'static str),
    #[error("Choose a render node such as /dev/dri/renderD128, or none to pick one at start")]
    RenderNode,
    #[error("{0}")]
    Firmware(&'static str),
    #[error("A machine with this name already exists")]
    Duplicate,
    #[error("Missing, duplicate or invalid managed disk identity")]
    DiskIdentity,
    #[error("An attached disk fixes capacity, architecture and firmware")]
    DiskProfile,
    #[error("{0}")]
    DataDisk(&'static str),
    #[error("Use tcp:2222:22 or udp:5353:53 with host and guest port numbers")]
    ForwardFormat,
    #[error("Use host ports 1024–65535 and guest ports 1–65535")]
    ForwardPorts,
    #[error("Choose up to 32 port forwards per machine")]
    ForwardLimit,
    #[error("Choose a remote display port from 1024 to 65535")]
    RemotePort,
    #[error("Multiple rules use {0} host port {1}")]
    ForwardConflict(Transport, u16),
    #[error("{0}")]
    Share(&'static str),
    #[error("Missing or duplicate machine ID")]
    Identity,
    #[error("The library already contains 1024 machines")]
    Full,
}

impl Definition {
    pub const MAX_AUTO_SNAPSHOTS: u8 = 32;
    /// The range measured against a guest. Longer holds mostly time connections out.
    pub const MAX_NETWORK_DELAY_MS: u16 = 1000;
    /// Hyper-V switch names are free text. Linux interface names are at most 15 bytes.
    pub const MAX_BRIDGE_CHARS: usize = 100;

    pub fn validate(&self) -> Result<(), Invalid> {
        for (label, value) in [("Name", &self.name), ("Guest OS", &self.guest), ("Group", &self.group)] {
            if (value.is_empty() && label != "Group")
                || value.trim() != value
                || value.chars().count() > 80
                || value.chars().any(char::is_control)
            {
                return Err(Invalid::Label(label));
            }
        }
        if self.notes.chars().count() > 2000 || self.notes.chars().any(|c| c.is_control() && c != '\n') {
            return Err(Invalid::Notes);
        }
        if !(1..=1024).contains(&self.cpus) {
            return Err(Invalid::Cpus);
        }
        if self.processor.sockets == 0 || !self.cpus.is_multiple_of(self.processor.sockets) {
            return Err(Invalid::Topology);
        }
        if !(4..=16_777_216).contains(&self.memory_mib) {
            return Err(Invalid::Memory);
        }
        if !(1..=1_048_576).contains(&self.disk_gib) {
            return Err(Invalid::Disk);
        }
        if self.auto_snapshots > Self::MAX_AUTO_SNAPSHOTS {
            return Err(Invalid::AutoSnapshots);
        }
        if self.network_delay_ms > Self::MAX_NETWORK_DELAY_MS {
            return Err(Invalid::NetworkDelay);
        }
        if self.bridge.chars().count() > Self::MAX_BRIDGE_CHARS || self.bridge.chars().any(char::is_control) {
            return Err(Invalid::Bridge);
        }
        if let Some(remote) = &self.remote_display {
            remote.validate()?;
        }
        // The saved values, not the resolved ones: a library must validate the same on every host.
        // Secure Boot firmware needs Q35, which a 64-bit machine set to IDE leaves for the legacy PC.
        if !self.secure_boot.is_off()
            && (self.firmware != Firmware::Uefi
                || self.architecture == Architecture::X86
                || self.disk_controller == DiskController::Ide)
        {
            return Err(Invalid::SecureBoot);
        }
        if self.display.is_3d() && self.guest.to_lowercase().contains("windows") {
            return Err(Invalid::Display(
                "Windows has no 3D driver for VirtIO graphics, so a Windows guest gets no 3D display. Choose VirtIO or Automatic under Display.",
            ));
        }
        if let Some(node) = &self.render_node
            && !render_node_path(node)
        {
            return Err(Invalid::RenderNode);
        }
        match self.monitors {
            1 => {}
            2 if self.architecture.resolved() == Architecture::X86 => {
                return Err(Invalid::Monitors("A second monitor is offered for 64-bit guests only. Choose 1 monitor."));
            }
            2 if self.display.resolved(self.architecture) != DisplayAdapter::Virtio => {
                return Err(Invalid::Monitors(
                    "A second monitor needs the VirtIO display adapter. Choose VirtIO or Automatic under Display, or 1 monitor.",
                ));
            }
            2 => {}
            _ => return Err(Invalid::Monitors("Choose 1 or 2 monitors")),
        }
        Ok(())
    }

    /// Whether this computer has the chosen firmware for the chosen architecture. Asked when a definition
    /// is created or edited and not when a library is read, so a library saved before this rule, or on a
    /// computer where Native is x86-64, still opens.
    pub fn check_firmware(&self) -> Result<(), Invalid> {
        self.architecture.firmware_refusal(self.firmware).map_or(Ok(()), |why| Err(Invalid::Firmware(why)))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    pub id: MachineId,
    pub gib: u32,
    pub architecture: Architecture,
    pub firmware: Firmware,
}

/// An extra managed disk without an operating system profile. It lives beside the system disk.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataDisk {
    pub id: MachineId,
    pub gib: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub id: MachineId,
    pub config: Definition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<Disk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forwards: Vec<Forward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shares: Vec<Share>,
    // Left out while empty, so an untouched library still opens in builds that predate data disks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_disks: Vec<DataDisk>,
    /// Seconds since the Unix epoch when this definition was saved. Absent on machines older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
}

/// A Unix time as `2026-12-20 08:31 UTC`, the same for every viewer. The CLI's settings list uses it.
pub fn utc_label(secs: u64) -> String {
    time_label(secs, &chrono::Utc)
}

/// A Unix time in `zone` with its offset from UTC, as `2026-12-20 03:31 UTC-05:00`, or with `UTC`
/// alone when the offset is zero. The caller picks the zone, so the model never looks up the host's.
pub fn time_label<Tz: chrono::TimeZone>(secs: u64, zone: &Tz) -> String {
    use chrono::Offset;
    let Some(at) = i64::try_from(secs).ok().and_then(|secs| zone.timestamp_opt(secs, 0).single()) else {
        return "Time unknown".into();
    };
    let offset = at.offset().fix();
    if offset.local_minus_utc() == 0 {
        format!("{} UTC", at.naive_local().format("%Y-%m-%d %H:%M"))
    } else {
        format!("{} UTC{offset}", at.naive_local().format("%Y-%m-%d %H:%M"))
    }
}

impl Machine {
    /// A disk keeps its boot profile even when the library is opened on another host.
    pub fn validate_disk(&self) -> Result<(), Invalid> {
        let Some(disk) = &self.disk else { return Ok(()) };
        if disk.id.is_nil() {
            return Err(Invalid::DiskIdentity);
        }
        if self.config.disk_gib != disk.gib
            || self.config.architecture != disk.architecture
            || self.config.firmware != disk.firmware
            || !matches!(
                (disk.architecture, disk.firmware),
                (Architecture::X86, Firmware::Bios)
                    | (Architecture::X86_64, Firmware::Bios | Firmware::Uefi)
                    | (Architecture::Aarch64, Firmware::Uefi)
            )
        {
            return Err(Invalid::DiskProfile);
        }
        Ok(())
    }

    /// Data disks use the drive slots the system disk and the two optical drives leave free:
    /// three on SATA and one on the IDE ports of a 32-bit machine or a 64-bit one set to IDE.
    pub fn data_disk_limit(&self) -> usize {
        if self.config.legacy_pc() { 1 } else { 3 }
    }

    fn validate_data_disks(&self) -> Result<(), Invalid> {
        if self.data_disks.is_empty() {
            return Ok(());
        }
        if self.disk.is_none() {
            return Err(Invalid::DataDisk("A data disk needs a machine with a system disk"));
        }
        if self.data_disks.len() > self.data_disk_limit() {
            return Err(Invalid::DataDisk(
                "This machine has no free drive slot. A 64-bit machine takes 3 data disks and a 32-bit machine 1.",
            ));
        }
        if self.data_disks.iter().any(|disk| !(1..=1_048_576).contains(&disk.gib)) {
            return Err(Invalid::Disk);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub machines: Vec<Machine>,
}

impl Library {
    pub fn validate(&self) -> Result<(), Invalid> {
        if self.machines.len() > 1024 {
            return Err(Invalid::Full);
        }
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        let mut disks = HashSet::new();
        for machine in &self.machines {
            machine.config.validate()?;
            machine.validate_disk()?;
            machine.validate_forwards()?;
            machine.validate_shares()?;
            machine.validate_data_disks()?;
            let mut disk_ids = machine.disk.iter().map(|d| d.id).chain(machine.data_disks.iter().map(|d| d.id));
            if disk_ids.any(|id| id.is_nil() || !disks.insert(id)) {
                return Err(Invalid::DiskIdentity);
            }
            if machine.id.is_nil() || !ids.insert(machine.id) {
                return Err(Invalid::Identity);
            }
            if !names.insert(machine.config.name.to_lowercase()) {
                return Err(Invalid::Duplicate);
            }
        }
        Ok(())
    }

    /// Whether a machine already has this name. Names differ by more than case, as `validate` asks.
    pub fn has_name(&self, name: &str) -> bool {
        let name = name.trim().to_lowercase();
        self.machines.iter().any(|machine| machine.config.name.to_lowercase() == name)
    }

    /// `wanted` when no machine has it, else the first of "wanted 2", "wanted 3" and on that is free,
    /// shortened to stay a valid name.
    pub fn free_name(&self, wanted: &str) -> String {
        let wanted = wanted.trim();
        if wanted.is_empty() || !self.has_name(wanted) {
            return wanted.to_owned();
        }
        // A library holds at most 1024 machines, so one of these is free.
        (2..=self.machines.len() + 2)
            .map(|n| {
                let suffix = format!(" {n}");
                let base: String = wanted.chars().take(80 - suffix.chars().count()).collect();
                format!("{}{suffix}", base.trim_end())
            })
            .find(|name| !self.has_name(name))
            .unwrap_or_else(|| wanted.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_free_name_is_one_no_machine_has_and_a_valid_library_accepts() {
        let named = |name: &str| Machine {
            id: MachineId::new_v4(),
            config: Definition { name: name.into(), ..Default::default() },
            disk: None,
            forwards: vec![],
            shares: vec![],
            data_disks: vec![],
            created: None,
        };
        let long = "x".repeat(80);
        let mut library = Library { machines: vec![named("RT"), named(&long)] };
        assert_eq!(library.free_name("Lab"), "Lab", "a free name is kept");
        for wanted in ["RT", "rt", " RT ", long.as_str()] {
            for _ in 0..3 {
                let free = library.free_name(wanted);
                assert!(!library.has_name(&free) && free.starts_with(wanted.trim().chars().next().unwrap()), "{free}");
                library.machines.push(named(&free));
                library.validate().unwrap();
            }
        }
    }

    #[test]
    fn the_architecture_names_people_see_select_the_same_architecture_as_the_stored_ones() {
        for (spellings, expected) in [
            (&["x86_64", "X86_64", "x86-64", "X86-64", "amd64", "AMD64"][..], Architecture::X86_64),
            (&["aarch64", "AArch64", "arm64", "Arm64", "ARM64"][..], Architecture::Aarch64),
        ] {
            for spelling in spellings {
                assert_eq!(spelling.parse::<Architecture>(), Ok(expected), "{spelling}");
                let json = format!("\"{}\"", spelling.to_ascii_lowercase());
                assert_eq!(serde_json::from_str::<Architecture>(&json).expect(&json), expected, "{json}");
            }
        }
        assert_eq!("native".parse(), Ok(Architecture::Native));
        assert_eq!("x86".parse(), Ok(Architecture::X86));
        // What is saved stays the stored spelling.
        assert_eq!(serde_json::to_string(&Architecture::X86_64).unwrap(), "\"x86_64\"");
        assert_eq!(serde_json::to_string(&Architecture::Aarch64).unwrap(), "\"aarch64\"");
        let error = "riscv".parse::<Architecture>().unwrap_err();
        for shown in ["x86-64", "arm64", "x86_64", "aarch64"] {
            assert!(error.contains(shown), "{error}");
        }
    }

    #[test]
    fn an_automatic_display_is_absent_and_a_chosen_one_round_trips() {
        let mut config = Definition::default();
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!untouched.contains("display"), "{untouched}");
        assert_eq!(serde_json::from_str::<Definition>(&untouched).unwrap(), config);
        for (choice, text) in
            [(DisplayAdapter::Vga, "\"display\":\"vga\""), (DisplayAdapter::Virtio, "\"display\":\"virtio\"")]
        {
            config.display = choice;
            let saved = serde_json::to_string(&config).unwrap();
            assert!(saved.contains(text), "{saved}");
            assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        }
        for choice in [DisplayAdapter::Virgl, DisplayAdapter::Venus] {
            config.display = choice;
            config.render_node = Some("/dev/dri/renderD129".into());
            let saved = serde_json::to_string(&config).unwrap();
            assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
            assert_eq!(choice.label().parse::<DisplayAdapter>().ok(), None, "the CLI takes the short name");
        }
        assert_eq!("venus".parse(), Ok(DisplayAdapter::Venus));
        let unknown = untouched.replacen('{', "{\"display\":\"cirrus\",", 1);
        assert!(serde_json::from_str::<Definition>(&unknown).is_err());
        assert_eq!("VirtIO".parse(), Ok(DisplayAdapter::Virtio));
    }

    #[test]
    fn automatic_snapshots_are_absent_while_off_and_bounded() {
        let mut config = Definition { name: "Lab".into(), ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!untouched.contains("auto_snapshots"), "{untouched}");
        config.auto_snapshots = 3;
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"auto_snapshots\":3"), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        config.validate().unwrap();
        config.auto_snapshots = Definition::MAX_AUTO_SNAPSHOTS + 1;
        assert!(config.validate().is_err());
    }

    #[test]
    fn the_tpm_is_off_and_absent_until_chosen() {
        let mut config = Definition::default();
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!config.tpm && !untouched.contains("tpm"), "{untouched}");
        config.tpm = true;
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"tpm\":true"), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        assert!(serde_json::from_str::<Definition>(&saved.replace("true", "\"2.0\"")).is_err());
    }

    #[test]
    fn secure_boot_is_off_and_absent_until_chosen_and_needs_uefi_on_a_64_bit_machine() {
        let mut config = Definition { name: "Lab".into(), firmware: Firmware::Uefi, ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(config.secure_boot.is_off() && !untouched.contains("secure"), "{untouched}");
        for (mode, text) in [(SecureBoot::Capable, "capable"), (SecureBoot::Enforcing, "enforcing")] {
            config.secure_boot = mode;
            let saved = serde_json::to_string(&config).unwrap();
            assert!(saved.contains(&format!("\"secure_boot\":\"{text}\"")), "{saved}");
            assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
            config.validate().unwrap();
            // A label never calls a guest without enrolled keys protected.
            assert_eq!(mode.label().contains("not enforcing"), mode == SecureBoot::Capable);
        }
        for firmware in [Firmware::Auto, Firmware::Bios] {
            assert!(matches!(Definition { firmware, ..config.clone() }.validate(), Err(Invalid::SecureBoot)));
        }
        let legacy = Definition { architecture: Architecture::X86, ..config.clone() };
        assert!(matches!(legacy.validate(), Err(Invalid::SecureBoot)));
        let ide = Definition { disk_controller: DiskController::Ide, ..config.clone() };
        assert!(matches!(ide.validate(), Err(Invalid::SecureBoot)));
    }

    #[test]
    fn untouched_processor_settings_are_absent_and_chosen_ones_round_trip() {
        let mut config = Definition { cpus: 4, ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!untouched.contains("processor"), "{untouched}");
        assert_eq!(serde_json::from_str::<Definition>(&untouched).unwrap(), config);
        config.processor = Processor { sockets: 2, nested: Some(false), model: CpuModel::Baseline };
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains(r#""processor":{"sockets":2,"nested":false,"model":"baseline"}"#), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        config.processor = Processor { nested: Some(true), ..Default::default() };
        assert!(serde_json::to_string(&config).unwrap().contains(r#""processor":{"nested":true}"#));
        let unknown = untouched.replacen('{', "{\"processor\":{\"threads\":2},", 1);
        assert!(serde_json::from_str::<Definition>(&unknown).is_err());
    }

    #[test]
    fn sockets_must_divide_the_cpu_count() {
        let with = |cpus, sockets| {
            Definition {
                name: "a".into(),
                cpus,
                processor: Processor { sockets, ..Default::default() },
                ..Default::default()
            }
            .validate()
        };
        assert!(with(4, 2).is_ok() && with(4, 4).is_ok() && with(1, 1).is_ok());
        for (cpus, sockets) in [(4, 3), (2, 4), (4, 0)] {
            assert!(matches!(with(cpus, sockets), Err(Invalid::Topology)), "{cpus} {sockets}");
        }
    }

    #[test]
    fn the_guest_sees_virtualization_only_when_the_host_allows_it() {
        let with = |nested, model| Processor { nested, model, ..Default::default() };
        assert!(with(None, CpuModel::Host).exposes_virtualization(true));
        assert!(!with(None, CpuModel::Baseline).exposes_virtualization(true));
        assert!(with(Some(true), CpuModel::Baseline).exposes_virtualization(true));
        assert!(!with(Some(false), CpuModel::Host).exposes_virtualization(true));
        assert!(!with(Some(true), CpuModel::Host).exposes_virtualization(false));
    }

    #[test]
    fn data_disks_are_absent_when_empty_and_need_a_system_disk_a_free_slot_and_unique_ids() {
        let disk =
            Disk { id: MachineId::new_v4(), gib: 30, architecture: Architecture::X86_64, firmware: Firmware::Bios };
        let config = Definition {
            name: "Lab".into(),
            architecture: Architecture::X86_64,
            firmware: Firmware::Bios,
            ..Default::default()
        };
        let mut machine = Machine {
            id: MachineId::new_v4(),
            config,
            disk: Some(disk.clone()),
            forwards: vec![],
            shares: vec![],
            data_disks: vec![],
            created: None,
        };
        let check = |machine: &Machine| Library { machines: vec![machine.clone()] }.validate();
        let untouched = serde_json::to_string(&machine).unwrap();
        assert!(!untouched.contains("data_disks"), "{untouched}");
        assert_eq!(serde_json::from_str::<Machine>(&untouched).unwrap(), machine);
        let data = |gib| DataDisk { id: MachineId::new_v4(), gib };
        machine.data_disks = vec![data(1), data(2), data(3)];
        check(&machine).unwrap();
        assert_eq!(serde_json::from_str::<Machine>(&serde_json::to_string(&machine).unwrap()).unwrap(), machine);
        machine.data_disks.push(data(4));
        assert!(matches!(check(&machine), Err(Invalid::DataDisk(_))));
        machine.data_disks = vec![DataDisk { id: disk.id, gib: 1 }];
        assert!(matches!(check(&machine), Err(Invalid::DiskIdentity)));
        machine.data_disks = vec![data(0)];
        assert!(matches!(check(&machine), Err(Invalid::Disk)));
        machine.data_disks = vec![data(1)];
        machine.disk = None;
        assert!(matches!(check(&machine), Err(Invalid::DataDisk(_))));
        // A 32-bit machine has a single free slot.
        machine.disk = Some(Disk { architecture: Architecture::X86, ..disk });
        machine.config.architecture = Architecture::X86;
        check(&machine).unwrap();
        machine.data_disks.push(data(1));
        assert!(matches!(check(&machine), Err(Invalid::DataDisk(_))));
    }

    #[test]
    fn a_serial_port_is_absent_until_chosen_and_unknown_targets_fail_closed() {
        let mut config = Definition::default();
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(config.serial.is_off() && !untouched.contains("serial"), "{untouched}");
        for (choice, text) in [(Serial::Log, "\"serial\":\"log\""), (Serial::Socket, "\"serial\":\"socket\"")] {
            config.serial = choice;
            let saved = serde_json::to_string(&config).unwrap();
            assert!(saved.contains(text), "{saved}");
            assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        }
        // A network target is never a valid choice.
        let unknown = untouched.replacen('{', "{\"serial\":\"tcp\",", 1);
        assert!(serde_json::from_str::<Definition>(&unknown).is_err());
        assert_eq!("socket".parse(), Ok(Serial::Socket));
    }

    #[test]
    fn the_network_delay_is_absent_until_set_and_bounded() {
        let mut config = Definition { name: "Lab".into(), ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!untouched.contains("network_delay"), "{untouched}");
        config.network_delay_ms = Definition::MAX_NETWORK_DELAY_MS;
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"network_delay_ms\":1000"), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        config.validate().unwrap();
        config.network_delay_ms += 1;
        assert!(config.validate().is_err());
    }

    #[test]
    fn a_second_monitor_is_absent_until_chosen_and_needs_a_64_bit_virtio_display() {
        let mut config = Definition { name: "Two".into(), ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(config.monitors == 1 && !untouched.contains("monitors"), "{untouched}");
        assert_eq!(serde_json::from_str::<Definition>(&untouched).unwrap().monitors, 1);
        config.monitors = 2;
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"monitors\":2"), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        for display in [DisplayAdapter::Auto, DisplayAdapter::Virtio] {
            assert!(Definition { display, ..config.clone() }.validate().is_ok());
        }
        let refused = |config: Definition| config.validate().unwrap_err().to_string();
        assert!(
            refused(Definition { display: DisplayAdapter::Vga, ..config.clone() }).contains("VirtIO display adapter")
        );
        for display in [DisplayAdapter::Auto, DisplayAdapter::Virtio] {
            let legacy = Definition { architecture: Architecture::X86, display, ..config.clone() };
            assert!(refused(legacy).contains("64-bit guests only"));
        }
        for monitors in [0, 3] {
            assert!(refused(Definition { monitors, ..config.clone() }).contains("1 or 2 monitors"));
        }
    }

    #[test]
    fn sound_is_off_and_absent_until_chosen() {
        let mut config = Definition::default();
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!config.sound && !untouched.contains("sound"), "{untouched}");
        config.sound = true;
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"sound\":true"), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        assert!(serde_json::from_str::<Definition>(&untouched.replacen('{', "{\"sound\":\"ac97\",", 1)).is_err());
    }

    #[test]
    fn memory_options_are_off_and_absent_until_chosen() {
        let mut config = Definition::default();
        let untouched = serde_json::to_string(&config).unwrap();
        assert!(!untouched.contains("balloon") && !untouched.contains("overcommit"), "{untouched}");
        (config.balloon, config.overcommit) = (true, true);
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains("\"balloon\":true") && saved.contains("\"overcommit\":true"), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        assert_eq!((balloon_floor_mib(4096), balloon_floor_mib(512), balloon_floor_mib(128)), (1024, 256, 128));
    }

    #[test]
    fn old_guest_hardware_is_absent_until_chosen_and_the_agent_channel_follows_the_label() {
        let mut config = Definition { name: "Lab".into(), ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        for field in ["network_card", "disk_controller", "guest_agent"] {
            assert!(!untouched.contains(field), "{untouched}");
        }
        assert!(config.agent_channel());
        assert!(!Definition { architecture: Architecture::X86_64, ..config.clone() }.legacy_pc());
        config.network_card = NetworkCard::Pcnet;
        config.disk_controller = DiskController::Ide;
        config.guest_agent = Some(false);
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains(r#""network_card":"pcnet""#) && saved.contains(r#""disk_controller":"ide""#), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        config.architecture = Architecture::X86_64;
        assert!(config.legacy_pc() && !config.agent_channel());
        assert!(!Definition { architecture: Architecture::Aarch64, ..config.clone() }.legacy_pc());
        assert!(Definition { architecture: Architecture::X86, ..Default::default() }.legacy_pc());
        for (guest, agent) in [
            ("Linux", true),
            ("Other", true),
            ("Debian", true),
            ("FreeBSD", true),
            ("Windows 11", true),
            ("Windows 10", true),
            ("Windows Server", true),
            ("Windows XP", false),
            ("Windows 98", false),
            ("ReactOS", false),
            ("FreeDOS", false),
            ("MS-DOS", false),
            ("OS/2 Warp", false),
        ] {
            assert_eq!(agent_by_default(guest), agent, "{guest}");
            assert_eq!(Definition { guest: guest.into(), ..Default::default() }.agent_channel(), agent);
            assert!(Definition { guest: guest.into(), guest_agent: Some(true), ..Default::default() }.agent_channel());
        }
    }

    #[test]
    fn organisation_fields_are_absent_until_set_and_validated() {
        let mut config = Definition { name: "Lab".into(), ..Default::default() };
        let untouched = serde_json::to_string(&config).unwrap();
        for field in ["notes", "group", "favorite"] {
            assert!(!untouched.contains(field), "{untouched}");
        }
        config.notes = "Build host.\nRebuilt weekly.".into();
        config.group = "Work".into();
        config.favorite = true;
        config.validate().unwrap();
        let saved = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        for (group, notes) in [(" Work", ""), ("a\tb", ""), ("", "bell\u{7}"), ("", "x".repeat(2001).as_str())] {
            let bad = Definition { group: group.into(), notes: notes.into(), ..config.clone() };
            assert!(bad.validate().is_err(), "{group:?} {notes:?}");
        }
        assert!(Definition { group: "g".repeat(81), ..config.clone() }.validate().is_err());
        let machine = |created| Machine {
            id: MachineId::nil(),
            config: config.clone(),
            disk: None,
            forwards: vec![],
            shares: vec![],
            data_disks: vec![],
            created,
        };
        assert!(!serde_json::to_string(&machine(None)).unwrap().contains("created"));
        let dated = serde_json::to_string(&machine(Some(5))).unwrap();
        assert_eq!(serde_json::from_str::<Machine>(&dated).unwrap().created, Some(5));
        assert_eq!("started".parse(), Ok(Sort::Started));
    }

    #[test]
    fn power_settings_are_absent_until_chosen_and_unknown_clocks_fail_closed() {
        let mut config = Definition::default();
        let untouched = serde_json::to_string(&config).unwrap();
        for field in ["autostart", "clock", "keep_running_on_close"] {
            assert!(!untouched.contains(field), "{untouched}");
        }
        config.autostart = true;
        config.clock = Clock::Local;
        config.keep_running_on_close = true;
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains(r#""autostart":true,"clock":"local","keep_running_on_close":true"#), "{saved}");
        assert_eq!(serde_json::from_str::<Definition>(&saved).unwrap(), config);
        assert!(serde_json::from_str::<Definition>(&untouched.replacen('{', "{\"clock\":\"guest\",", 1)).is_err());
        assert_eq!("local".parse(), Ok(Clock::Local));
    }

    #[test]
    fn a_3d_display_is_refused_for_windows_guests_one_monitor_and_odd_render_nodes() {
        let config = Definition { name: "GL".into(), display: DisplayAdapter::Virgl, ..Default::default() };
        assert!(config.validate().is_ok());
        let refused = |config: Definition| config.validate().unwrap_err().to_string();
        for guest in ["Windows 11", "Microsoft Windows XP"] {
            let windows = Definition { guest: guest.into(), ..config.clone() };
            assert!(refused(windows.clone()).contains("no 3D"), "{guest}");
            assert!(Definition { display: DisplayAdapter::Virtio, ..windows }.validate().is_ok());
        }
        assert!(refused(Definition { monitors: 2, ..config.clone() }).contains("VirtIO display adapter"));
        for node in ["/dev/dri/renderD128", "/dev/dri/renderD9"] {
            assert!(Definition { render_node: Some(node.into()), ..config.clone() }.validate().is_ok(), "{node}");
        }
        for node in
            ["/dev/dri/card0", "/dev/dri/renderD", "/dev/dri/renderD12,x", "renderD128", "/dev/dri/renderD128/../card0"]
        {
            assert!(
                refused(Definition { render_node: Some(node.into()), ..config.clone() }).contains("render node"),
                "{node}"
            );
        }
    }

    #[test]
    fn unix_seconds_render_as_a_utc_date() {
        assert_eq!(utc_label(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc_label(951_782_399), "2000-02-28 23:59 UTC");
        assert_eq!(utc_label(951_868_800), "2000-03-01 00:00 UTC");
        assert_eq!(utc_label(1_797_755_460), "2026-12-20 08:31 UTC");
        assert_eq!(utc_label(u64::MAX), "Time unknown");
    }

    #[test]
    fn a_zone_west_of_utc_shows_the_earlier_wall_clock_and_its_offset() {
        let east_coast = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        let utc = utc_label(1_797_755_460);
        let local = time_label(1_797_755_460, &east_coast);
        assert!(local < utc, "{local} should read earlier than {utc}");
        assert!(local.ends_with("UTC-05:00"), "{local}");
        // Just after midnight UTC is still the previous day five hours west.
        assert!(time_label(0, &east_coast).starts_with("1969-12-31"));
        assert_eq!(time_label(60, &chrono::FixedOffset::east_opt(0).unwrap()), utc_label(60));
    }

    #[test]
    fn automatic_display_follows_the_architecture_and_a_choice_overrides_it() {
        use {Architecture::*, DisplayAdapter::*};
        assert_eq!(Auto.resolved(X86), Vga);
        assert_eq!(Auto.resolved(X86_64), Virtio);
        assert_eq!(Vga.resolved(X86_64), Vga);
        assert_eq!(Virtio.resolved(X86), Virtio);
    }
}
