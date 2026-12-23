//! JSON on stdout, diagnostics on stderr.
mod rest;
mod rpc;

use boxcraft_engine::{
    Architecture, Definition, DisplayAdapter, Firmware, Host, MachineId, Manager, Network, Serial, Sort,
    check_vm_creation, inspect, plan_install_with,
};
use boxcraft_engine::{Control, SnapshotAction};
use boxcraft_provider::pve::{NodePower, VmId};
use boxcraft_provider::{self as remote, Power};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Read, Write};
use zeroize::Zeroizing;

#[derive(Clone, Copy, ValueEnum)]
enum DeviceAction {
    Connect,
    Disconnect,
    Eject,
}

#[derive(Clone, Copy, ValueEnum)]
enum Traffic {
    Start,
    Stop,
    List,
    Delete,
}

#[derive(Clone, Copy, ValueEnum)]
enum Snapshot {
    List,
    Create,
    Restore,
    Delete,
    Rename,
}

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(version, about = "Manage BoxCraft definitions and inspect the host")]
struct Cli {
    /// Inventory file. Defaults to the per-user BoxCraft data directory.
    #[arg(long, global = true)]
    library: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the local BoxCraft MCP tools over stdio. Read-only by default. Needs --automation-read-root
    /// and --automation-write-root: tools take host files only inside them.
    Mcp {
        /// Existing folder tools may read installer media from. Repeat for more. Required.
        #[arg(long, value_name = "DIR")]
        automation_read_root: Vec<PathBuf>,
        /// Existing folder tools may write downloads to. Required.
        #[arg(long, value_name = "DIR")]
        automation_write_root: Option<PathBuf>,
        /// Restrict inventory and operations to one existing machine UUID.
        #[arg(long)]
        machine: Option<MachineId>,
        /// Allow library changes, disk allocation, power actions and snapshot edits.
        #[arg(long)]
        allow_write: bool,
        /// Allow viewing the current console of a running managed VM.
        #[arg(long)]
        allow_capture: bool,
        /// Allow keys, typed text and pointer gestures in the selected machine. Requires --machine.
        #[arg(long, requires = "machine")]
        allow_input: bool,
        /// Allow keys, typed text and pointer gestures in every machine of the library, including
        /// machines the session creates. With --machine it covers that machine only.
        #[arg(long, conflicts_with = "allow_input")]
        allow_library_input: bool,
        /// Allow guest information, commands and file copies through the QEMU guest agent in the selected
        /// machine. Requires --machine. Commands run as the agent's user, usually root.
        #[arg(long, requires = "machine")]
        allow_guest_agent: bool,
        /// Allow the guest agent tools in every machine of the library. With --machine it covers that machine only.
        #[arg(long, conflicts_with = "allow_guest_agent")]
        allow_library_guest_agent: bool,
    },
    /// Report the native virtualization backend and its availability, and which QEMU is in use.
    Host,
    /// List the third-party software bundled with BoxCraft, its licences and where its source is.
    Licenses {
        /// Print one licence file the list names.
        #[arg(long, value_name = "FILE")]
        show: Option<String>,
    },
    /// List the contributors and AI models credited in this copy. Built in, nothing is fetched.
    Credits,
    /// Create and immediately release an empty VM. No guest code is run.
    Check,
    /// Suggest editable hardware and guest settings from a local ISO.
    Plan { iso: PathBuf },
    /// Preview an OVF or the first descriptor of an OVA without extraction, or say what a .vbox or .vmx
    /// machine or a standalone .vdi, .vhd or .vmdk disk holds. Nothing is copied, started or changed.
    Inspect { path: PathBuf },
    /// Import one local raw or stream-optimized VMDK appliance as a QEMU disk machine. Leaves it powered off
    /// and disconnected. `inspect` shows what the appliance declares and what an import does not carry.
    ImportAppliance {
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// Architecture of the system disk: x86, x86_64 or aarch64. Needed when the appliance does not say.
        #[arg(long)]
        architecture: Option<Architecture>,
        /// Firmware used by the original VM: bios or uefi. Needed when the appliance does not say.
        #[arg(long)]
        firmware: Option<Firmware>,
        /// Guest label, in place of the appliance's. On Arm64 a label that starts with Windows gets an
        /// NVMe disk and a USB disc drive, and any other gets VirtIO.
        #[arg(long)]
        guest: Option<String>,
        /// Proceed without authenticating OVF/OVA signatures or manifests.
        #[arg(long, required = true)]
        trust_source: bool,
    },
    /// Copy a standalone VDI, VHD or sparse VMDK into a new QEMU disk machine. Leaves it powered off and disconnected.
    ImportDisk {
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        /// Architecture of the system disk: x86, x86_64 or aarch64.
        #[arg(long)]
        architecture: Architecture,
        /// Firmware used by the original VM: bios or uefi. Arm64 is UEFI only.
        #[arg(long)]
        firmware: Firmware,
        /// Guest label, which a disk file does not record. On Arm64 a label that starts with Windows
        /// gets an NVMe disk and a USB disc drive, and any other gets VirtIO.
        #[arg(long)]
        guest: Option<String>,
    },
    /// Copy a trusted cold VirtualBox machine with nearby disks into a new QEMU disk machine.
    ImportVirtualbox {
        path: PathBuf,
        /// Override the VM name stored in the source settings.
        #[arg(long)]
        name: Option<String>,
        /// Guest architecture: use aarch64 for an Arm platform, or choose x86 or x86_64 for x86.
        #[arg(long)]
        architecture: Architecture,
        /// Confirm the source VM is shut down and its settings and disk are trusted.
        #[arg(long, required = true)]
        trust_source: bool,
    },
    /// Copy a trusted cold VMware machine with one nearby single-file growable disk into a new QEMU disk machine.
    ImportVmware {
        path: PathBuf,
        /// Override the VM name stored in the source settings.
        #[arg(long)]
        name: Option<String>,
        /// Guest bitness: x86 or x86_64.
        #[arg(long)]
        architecture: Architecture,
        /// Confirm the source VM is shut down and its settings and disk are trusted.
        #[arg(long, required = true)]
        trust_source: bool,
    },
    /// Boot a disposable ISO (no disks or network). Wait for exit. On Linux the guest has no window:
    /// reconnect from the BoxCraft desktop or use capture, send-key and power with the same ID.
    Live {
        id: MachineId,
        iso: PathBuf,
        #[arg(long)]
        usb: Option<String>,
        #[arg(long)]
        gpu: Option<String>,
        /// Use a trusted qemu-system-x86_64 executable for x86 BIOS software emulation. On an Apple silicon
        /// Mac an x86 machine is emulated without this, with QEMU from PATH, Homebrew or MacPorts.
        #[arg(long, conflicts_with_all = ["usb", "gpu"])]
        emulate_with: Option<PathBuf>,
    },
    /// Allocate a new sparse disk. Optionally recover a previously interrupted allocation.
    Disk {
        id: MachineId,
        #[arg(long)]
        recover: bool,
        /// Create the disk encrypted (Linux x86-64). Read one passphrase line from a pipe. It is not saved.
        #[arg(long, conflicts_with = "recover")]
        encrypt_stdin: bool,
        /// Which engine the new disk belongs to, fixed once it exists: auto (QEMU where it can run this
        /// machine, else the host's own), qemu, or native (Apple Virtualization on a Mac, Hyper-V on
        /// Windows). A named engine that cannot run the machine here is refused with the reason.
        #[arg(long, default_value = "auto", value_name = "auto|qemu|native", conflicts_with_all = ["recover", "encrypt_stdin"])]
        engine: boxcraft_engine::EngineChoice,
    },
    /// Show whether a machine's disk is encrypted, or change that while it is powered off (Linux x86-64).
    /// Passphrases are read as lines from a pipe and never saved. Memory, snapshots with memory
    /// and EFI variables are not covered, and the old copy of the disk is not wiped from free space.
    DiskEncryption {
        id: MachineId,
        /// Encrypt the disk. Read the new passphrase.
        #[arg(long)]
        encrypt: bool,
        /// Remove the encryption. Read the current passphrase.
        #[arg(long, conflicts_with_all = ["encrypt", "change"])]
        decrypt: bool,
        /// Change the passphrase. Read the current passphrase, then the new one.
        #[arg(long, conflicts_with = "encrypt")]
        change: bool,
    },
    /// Grow a powered-off QEMU disk to a larger capacity. Never shrinks. Delete its snapshots first.
    Resize { id: MachineId, gib: u32 },
    /// List a machine's data disks. Add an empty one of a size in GiB, or delete one for good,
    /// while the machine is powered off (Linux x86-64, or a QEMU disk on an Apple silicon Mac). Snapshots and clones do not cover data disks.
    DataDisk {
        id: MachineId,
        #[arg(long, value_name = "GIB")]
        add: Option<u32>,
        /// Detach this data disk and delete its file. Requires --confirm.
        #[arg(long, value_name = "DISK_ID", conflicts_with = "add")]
        remove: Option<MachineId>,
        #[arg(long, requires = "remove")]
        confirm: bool,
    },
    /// Show the ISO kept in a machine's optical drive on this computer, save one or clear it (Linux x86-64, or a QEMU disk on an Apple silicon Mac).
    /// A start from disk inserts it and still boots the disk. The path is not stored in the library.
    Optical {
        id: MachineId,
        #[arg(long)]
        iso: Option<PathBuf>,
        #[arg(long, conflicts_with = "iso")]
        clear: bool,
    },
    /// Start in the background. On Windows wait instead: in VMConnect for a Hyper-V disk, with no window for a QEMU disk. Optionally boot a manual installer once with the writable disk attached.
    Start {
        id: MachineId,
        #[arg(long)]
        installer: Option<PathBuf>,
        #[arg(long)]
        usb: Option<String>,
        #[arg(long)]
        gpu: Option<String>,
        /// Unlock an encrypted disk (Linux x86-64). Read one passphrase line from a pipe.
        #[arg(long)]
        passphrase_stdin: bool,
    },
    /// Install a catalog image that has a guided recipe, or stock English (United States) Windows 11 media (x64 on Linux, Arm64 on an Apple silicon Mac), unattended onto a new disk. Read one password line from a pipe.
    Install {
        id: MachineId,
        iso: PathBuf,
        #[arg(long)]
        user: String,
        #[arg(long)]
        hostname: String,
        #[arg(long, required = true)]
        password_stdin: bool,
        /// Agree that this recipe downloads packages from its distribution's servers during setup. Needed only by online recipes.
        #[arg(long)]
        online: bool,
        /// Windows media: the edition as Setup names it, such as "Windows 11 Pro". Without it Setup asks in the console.
        #[arg(long)]
        edition: Option<String>,
        /// Windows media: read a product key from a second line of the pipe. Without it Windows is installed without a key and is not activated.
        #[arg(long)]
        product_key_stdin: bool,
        /// Windows media: you accept the Microsoft Software License Terms. Without it Setup shows them in the console.
        #[arg(long)]
        accept_license: bool,
        /// Windows media: you compared the SHA-256 this command reports with the value Microsoft publishes, and you trust the file.
        #[arg(long)]
        unverified_media: bool,
        /// Windows on an Arm64 machine: do not download or attach the VirtIO driver disc. Windows then has no network until its driver is added.
        #[arg(long)]
        no_virtio_drivers: bool,
    },
    /// Describe Apple's latest macOS restore image for this Mac with Apple silicon, or a local .ipsw: its
    /// version, its download size and the least a guest needs. Nothing is downloaded.
    MacosImage {
        #[arg(long)]
        ipsw: Option<PathBuf>,
    },
    /// Download Apple's latest macOS restore image for this Mac into a folder, from Apple's servers.
    /// macos-image says how large it is first.
    MacosDownload { directory: PathBuf },
    /// Install macOS on a machine labelled macOS, onto a new Apple Virtualization disk (a Mac with Apple
    /// silicon). The guest gets Apple's paravirtualized GPU with Metal. Without --user, start the machine
    /// afterwards and finish Setup Assistant, which shows Apple's licence, in the desktop's console.
    InstallMacos {
        id: MachineId,
        /// A local restore image (.ipsw).
        #[arg(long, required_unless_present = "download", conflicts_with = "download")]
        ipsw: Option<PathBuf>,
        /// Download Apple's latest restore image for this Mac into this folder first.
        #[arg(long, value_name = "DIR")]
        download: Option<PathBuf>,
        /// Unattended setup, for a macOS 27 or later guest on a macOS 27 or later Mac: the account name the
        /// first boot makes. Reads the password as one line from a pipe and starts the guest in the background.
        #[arg(long, requires_all = ["full_name", "password_stdin", "accept_license"])]
        user: Option<String>,
        /// Unattended setup: the account's full name.
        #[arg(long, requires = "user")]
        full_name: Option<String>,
        #[arg(long, requires = "user")]
        password_stdin: bool,
        /// Unattended setup: log in to the account automatically at startup.
        #[arg(long, requires = "user")]
        autologin: bool,
        /// Unattended setup: turn on Remote Login (SSH) in the guest.
        #[arg(long, requires = "user")]
        remote_login: bool,
        /// Unattended setup: you accept Apple's software licence agreement for macOS, which Setup Assistant
        /// would otherwise show you on the first boot.
        #[arg(long, requires = "user")]
        accept_license: bool,
    },
    /// Start every powered-off machine marked with --autostart true, in the background, one after another (Linux
    /// x86-64 disk guests). BoxCraft has no service that runs before login: call this from your own login script.
    /// A machine that fails to start is listed under `failed` and the others still start.
    Autostart,
    /// Set a running disk guest's clock from this computer's, for example after the host slept (on a Linux x86-64 or Apple silicon host).
    /// The guest must run qemu-guest-agent. `power UUID resume` does this by itself.
    SyncTime { id: MachineId },
    /// Query the persistent session and last installer state.
    Status { id: MachineId },
    /// Print the troubleshooting log of a disk guest: start, stop and failure lines and QEMU startup messages.
    Log { id: MachineId },
    /// Write a redacted support bundle (ZIP) for the whole library or one machine. Nothing is sent anywhere.
    /// --dry-run prints every entry in full and writes nothing.
    SupportBundle {
        /// New file to write. An existing file is never replaced.
        #[arg(required_unless_present = "dry_run")]
        file: Option<PathBuf>,
        /// Include only this machine.
        #[arg(long)]
        machine: Option<MachineId>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Print the last 64 KiB a disk guest wrote to its serial port (Linux x86-64 or a QEMU disk on an Apple silicon Mac, serial set to log or socket).
    /// The guest chooses this text. It can contain secrets.
    SerialLog { id: MachineId },
    /// Print the private Unix socket of a disk guest's serial port (Linux x86-64 or a QEMU disk on an Apple silicon Mac, serial set to socket).
    /// On macOS, a long path also gets a directory and relative path for local tools. One client at a time.
    SerialSocket { id: MachineId },
    /// Type text on a running disk guest's serial port (serial set to socket) and print the lines it writes back.
    /// Connects to the socket, sends, reads for --wait-ms and lets go. Refused while another program holds the socket.
    SerialSend {
        id: MachineId,
        /// Sent as UTF-8 bytes, at most 4096. Use --enter to end the line.
        text: String,
        /// Press Enter after the text: a carriage return, as a serial terminal sends.
        #[arg(long)]
        enter: bool,
        /// How long to collect the guest's answer, in milliseconds, at most 10000.
        #[arg(long, default_value_t = 1000)]
        wait_ms: u64,
    },
    /// Read CPU count, memory, disk I/O counters and device presence for the current boot.
    Activity { id: MachineId },
    /// Set the memory target in MiB of a running Linux disk guest started with --balloon true, between a quarter
    /// of its memory (256 MiB at least) and all of it. Prints what the guest holds right after; `activity` follows it.
    Memory { id: MachineId, mib: u32 },
    /// Show, set or turn off the remote display of a QEMU disk guest on Linux or an Apple silicon Mac: a VNC listener for other clients.
    /// VNC's password is weak (8 characters) and the traffic is not encrypted, so keep 127.0.0.1 and use an SSH
    /// tunnel. --port saves the setting and opens nothing. --password-stdin opens it on a running guest with one
    /// 8-character line from a pipe, and is needed again after each start: the password is never saved.
    RemoteDisplay {
        id: MachineId,
        /// Host port from 1024 to 65535.
        #[arg(long, value_parser = clap::value_parser!(u16).range(1024..))]
        port: Option<u16>,
        /// Listen on this IP address instead of 127.0.0.1. Opening it then needs --expose-to-network every time.
        #[arg(long, requires = "port")]
        address: Option<std::net::IpAddr>,
        /// Accept that other computers can reach the guest's screen and keyboard at the saved address.
        #[arg(long, requires = "password_stdin")]
        expose_to_network: bool,
        #[arg(long)]
        password_stdin: bool,
        /// Stop listening, disconnect the clients and clear the setting.
        #[arg(long, conflicts_with_all = ["port", "password_stdin"])]
        off: bool,
    },
    /// Show or replace local NAT port rules. Repeat --rule tcp:2222:22 to set multiple rules.
    Forward {
        id: MachineId,
        #[arg(long)]
        rule: Vec<boxcraft_engine::Forward>,
        #[arg(long, conflicts_with = "rule")]
        clear: bool,
    },
    /// Show or set how many automatic snapshots a disk guest keeps (Linux x86-64, or a QEMU disk on an Apple silicon Mac). One is taken before each
    /// start from disk and the oldest automatic ones are deleted. --keep 0 turns them off.
    AutoSnapshot {
        id: MachineId,
        #[arg(long)]
        keep: Option<u8>,
    },
    /// Show or replace host folders a disk guest may mount on a Linux x86-64 or Apple silicon host. Repeat --folder docs=/host/folder
    /// (read-only) or docs:rw=/host/folder. Prints the mount command to run in the guest.
    Share {
        id: MachineId,
        #[arg(long)]
        folder: Vec<boxcraft_engine::Share>,
        #[arg(long, conflicts_with = "folder")]
        clear: bool,
    },
    /// Show the floppy image kept in a machine's drive A: on this computer, save one or clear it (x86 QEMU disk guests on Linux x86-64 or an Apple silicon Mac).
    /// A start from disk boots the floppy first. A guest running with a floppy drive gets the new disk, or an empty
    /// drive, at once: use this to swap disks during an installation. Write-protected unless --writable.
    Floppy {
        id: MachineId,
        /// A raw image of a standard floppy size. Only its size is read.
        #[arg(long)]
        image: Option<PathBuf>,
        /// Let the guest write to the image file.
        #[arg(long, requires = "image")]
        writable: bool,
        #[arg(long, conflicts_with = "image")]
        clear: bool,
    },
    /// Connect or disconnect the virtual cable, or request optical ejection.
    Device { id: MachineId, action: DeviceAction },
    /// Change the packet delay of a running Linux disk guest now, for this session only: packets are held and
    /// released together every MS milliseconds, 0 (off) to 1000. Save it with edit --network-delay-ms.
    NetworkDelay { id: MachineId, ms: u16 },
    /// Send a power command to a disk guest. Off and reset require --confirm.
    Power {
        id: MachineId,
        action: Power,
        #[arg(long)]
        confirm: bool,
    },
    /// Suspend a running QEMU disk guest to disk: save its memory and devices in its folder and stop it.
    /// `start UUID` resumes it where it was. --discard deletes the saved state of a suspended guest
    /// instead, which then starts from its disk as after a power cut. Not for Apple or Hyper-V disks.
    Suspend {
        id: MachineId,
        #[arg(long)]
        discard: bool,
    },
    /// Make an independent, powered-off copy of a disk guest without snapshot history.
    Clone { id: MachineId, name: String },
    /// Export a stopped QEMU disk as VDI, VHD or VMDK, selected by the filename extension. The result
    /// lists what the file holds and what it leaves out.
    ExportDisk {
        id: MachineId,
        destination: PathBuf,
        /// Export a machine that has a TPM without the TPM's state, which is never exported. The
        /// guest loses what it sealed to the TPM: for Windows, BitLocker keys and Windows Hello.
        #[arg(long)]
        without_tpm: bool,
    },
    /// Export a powered-off BIOS or UEFI machine, x86, x86-64 or Arm64, as OVA or loose OVF, without
    /// snapshots, network configuration or the UEFI variables file. The result lists what is left out.
    ExportAppliance {
        id: MachineId,
        destination: PathBuf,
        /// Write appliance.ovf and disk.vmdk into a new destination directory.
        #[arg(long)]
        loose_ovf: bool,
        /// Export a machine that has a TPM without the TPM's state, which is never exported. The
        /// copy arrives with the TPM off and loses what the guest sealed to it: for Windows,
        /// BitLocker keys and Windows Hello.
        #[arg(long)]
        without_tpm: bool,
    },
    /// Press one guest key, such as enter, up, esc or f12, alone or with ctrl, alt, shift or super held:
    /// shift+f10, ctrl+c, alt+f4, ctrl+alt+f3, super. A key is a name, a lowercase letter, a digit or
    /// an unshifted US-keyboard symbol. Ctrl+alt+delete requires --confirm.
    SendKey {
        id: MachineId,
        key: boxcraft_engine::GuestKey,
        #[arg(long)]
        confirm: bool,
    },
    /// Type text into a running background guest as key presses on a US keyboard: printable ASCII, Tab and
    /// line breaks, up to 2,000 characters. A line break presses Enter. Nothing is typed when the text holds
    /// any other character.
    TypeText { id: MachineId, text: String },
    /// Click a pointer button at a pixel of a running background guest's display, as `capture` shows it.
    Click {
        id: MachineId,
        x: u16,
        y: u16,
        /// left, middle or right.
        #[arg(long, default_value = "left")]
        button: boxcraft_engine::PointerButton,
        /// Presses in quick succession: 2 is a double click.
        #[arg(long, default_value_t = 1)]
        count: u8,
    },
    /// Press the left pointer button at one pixel of a running background guest's display, move to
    /// another and release there.
    Drag { id: MachineId, from_x: u16, from_y: u16, to_x: u16, to_y: u16 },
    /// Turn the pointer wheel over a pixel of a running background guest's display: NOTCHES down when
    /// positive, up when negative, at most 30.
    Scroll {
        id: MachineId,
        x: u16,
        y: u16,
        #[arg(allow_negative_numbers = true)]
        notches: i32,
    },
    /// Save a guest-only PNG without interrupting the desktop console.
    Capture { id: MachineId, file: PathBuf },
    /// Wait until a running guest's display changes, or until it has stopped changing, and say which
    /// happened. `reached` is false when the timeout passed first.
    WaitDisplay {
        id: MachineId,
        /// change: the display differs from how it looked at the start. settle: it stayed the same for --quiet-ms.
        #[arg(long, default_value = "settle")]
        until: boxcraft_engine::DisplayWait,
        /// Seconds to wait at most, up to 120.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// For settle: how long the display must stay the same, in milliseconds, up to 30000.
        #[arg(long, default_value_t = 2000)]
        quiet_ms: u64,
        /// Pixels that must differ for two frames to count as different. By default a thousandth of the
        /// display, which a blinking text cursor stays under. 1 counts any pixel.
        #[arg(long)]
        threshold: Option<usize>,
    },
    /// Record a running disk guest's network traffic as a pcap file for tcpdump or Wireshark (Linux x86-64).
    /// Files go to the captures folder inside the machine's private folder and stop at 256 MiB.
    /// They hold everything the guest sent and received, including passwords and personal data
    /// sent without encryption. Keep them private. Delete takes the file name that list prints.
    CaptureTraffic { id: MachineId, action: Traffic, name: Option<String> },
    /// Copy one host file of up to 64 MiB to a new path in a running disk guest.
    /// The guest must run qemu-guest-agent.
    SendFile { id: MachineId, file: PathBuf, guest_path: String },
    /// Copy one guest file of up to 64 MiB from a running disk guest to a new host path.
    /// The guest must run qemu-guest-agent.
    FetchFile { id: MachineId, guest_path: String, file: PathBuf },
    /// Ask qemu-guest-agent in a running disk guest for its OS, hostname and IP addresses.
    /// Fails within a few seconds when no agent answers.
    GuestInfo { id: MachineId },
    /// Run one command in a running disk guest through qemu-guest-agent and print its exit code and
    /// up to 1 MiB of each output stream. Waits up to 60 seconds. Put the command after `--`.
    GuestExec {
        id: MachineId,
        /// Acknowledge that the command runs as the guest agent's user, usually root.
        #[arg(long)]
        as_agent_user: bool,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Work with QEMU disk snapshots, which on a UEFI disk keep its UEFI variables too, or on Windows full copies of a powered-off Hyper-V disk. On a running Linux BIOS guest they include memory. Restore and delete require --confirm. Rename takes --to and a powered-off guest.
    Snapshot {
        id: MachineId,
        action: Snapshot,
        name: Option<String>,
        /// New name for rename.
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        confirm: bool,
    },
    /// List what a Bridged disk guest can join here: host bridges and tap devices this account owns on Linux,
    /// Hyper-V virtual switches on Windows. Each one that cannot be used says why and what an administrator
    /// would change. Reads only: BoxCraft never creates a bridge, tap or switch, or edits network configuration.
    Bridges,
    /// List Linux USB and display devices and reasons for blocked assignments.
    Devices,
    /// Report what GPU passthrough still needs on this Linux host, with the host steps for each adapter and
    /// what is already done, or on Windows which GPUs Hyper-V can partition for a guest. Reads only and changes
    /// nothing: you run the steps. Not yet checked on physical GPUs.
    GpuReadiness {
        /// Print only the steps, as text to read and paste, instead of the JSON report.
        #[arg(long)]
        steps: bool,
    },
    /// Report whether a 3D display (--display virgl or venus) can start on this host: QEMU's 3D adapter and
    /// offscreen display, the render nodes and the default one. Asks QEMU for its help text and changes nothing.
    #[command(name = "3d-readiness")]
    Readiness3d,
    /// Copy this computer's GPU driver into a running Windows guest that has a Hyper-V GPU partition, through
    /// the Guest Service Interface, into C:\Windows\System32\HostDriverStore\FileRepository. Restart the
    /// guest afterwards. Windows hosts only; nothing runs in the guest and nothing is installed on the host.
    GpuDrivers { id: MachineId },
    /// List pinned images without contacting the network.
    Catalog {
        /// List HTTPS installer references from the bundled osinfo-db.
        #[arg(long, conflicts_with = "osinfo_dir")]
        osinfo: bool,
        /// Browse unverified HTTPS references from an unpacked osinfo-db directory.
        #[arg(long)]
        osinfo_dir: Option<PathBuf>,
    },
    /// Download or verify catalog media without booting it.
    Download { id: String, directory: PathBuf },
    /// List machine definitions, ungrouped first and then by group, favorites first in each.
    /// `created` and `last_started` are seconds since the Unix epoch. `last_started` is local to this computer.
    List {
        /// Order inside a group: added, name or started (most recent first).
        #[arg(long, default_value = "added")]
        sort: Sort,
    },
    /// Show the guest packages QEMU features rely on and the install commands for this machine's guest OS.
    GuestTools { id: MachineId },
    /// Save a definition without allocating any disks.
    Create {
        name: String,
        /// Start with the hardware and OS suggested for this installer.
        #[arg(long)]
        iso: Option<PathBuf>,
        /// A macOS guest (a Mac with Apple silicon): start with what Apple's latest restore image for this Mac
        /// needs. Asks Apple's framework about the image and downloads nothing.
        #[arg(long, conflicts_with = "iso")]
        macos: bool,
        #[command(flatten)]
        options: Options,
    },
    /// Change only the supplied fields of a definition.
    Edit {
        id: MachineId,
        #[arg(long)]
        name: Option<String>,
        /// Confirm that a --secure-boot change on a machine with a disk replaces its UEFI variables file, which
        /// loses the boot entries, boot order and keys saved in it.
        #[arg(long)]
        replace_variables: bool,
        #[command(flatten)]
        options: Options,
    },
    /// Print one machine's definition as JSON. Replace its settings from a file, explain each setting in plain
    /// words, or preview the QEMU arguments.
    Config {
        id: MachineId,
        /// Validate this JSON file and save it. The ID, disk entry, creation time and shared folders must stay as printed.
        #[arg(long, conflicts_with = "qemu")]
        set: Option<PathBuf>,
        /// Preview the QEMU arguments for a start from a QEMU disk (Linux x86-64, an Apple silicon Mac or Windows x64).
        /// Nothing is launched.
        #[arg(long)]
        qemu: bool,
        /// List every setting with its label, value, a short explanation and where to change it, as the
        /// desktop's Configuration page shows them. `here` says what this computer does with the setting for
        /// this machine: used, replaced (with `gets`, what the guest has instead), refused (the machine does
        /// not start from its disk while it is on) or unused.
        #[arg(long, conflicts_with_all = ["qemu", "set"])]
        explain: bool,
    },
    /// Forget a definition by UUID. Without --delete-files the machine's folder and disk stay on this computer:
    /// the result says where and how large. --delete-files --confirm also deletes that folder for good, with
    /// the disk of any engine, its snapshots, firmware variables, TPM state, saved state and logs, and reports
    /// `bytes_freed`. It cannot be undone, and is refused while the machine runs or its folder holds a file
    /// BoxCraft did not put there.
    Remove {
        id: MachineId,
        #[arg(long)]
        delete_files: bool,
        /// Deprecated: the same as --delete-files. Nothing moves to BoxCraft Trash any more.
        #[arg(long, conflicts_with = "delete_files")]
        trash_disk: bool,
        #[arg(long)]
        confirm: bool,
    },
    /// List every disk and disc this library keeps or points at: its kind, path, capacity, host space, format,
    /// the machines that use it and why it can or cannot be deleted. `media remove` and `media empty-trash`
    /// delete for good, only what no machine uses and only inside the library's own folders.
    Media {
        #[command(subcommand)]
        action: Option<MediaAction>,
    },
    /// List the machine folders of this library that no definition points to, as `remove` leaves them, with
    /// the space each takes on this computer and the name, guest, CPUs and memory of the definition `remove`
    /// saved there. Reads only. --delete UUID --confirm deletes one folder for good, whole, with the disk of any
    /// engine, and reports `bytes_freed`; it also finishes a deletion that stopped (`partly_deleted`). --restore
    /// UUID makes one a powered-off machine again in place, disconnected from the network; nothing is copied.
    /// --name renames it, and a folder kept before definitions were saved needs one.
    KeptDisks {
        #[arg(long, conflicts_with_all = ["restore", "trash"])]
        delete: Option<MachineId>,
        /// Deprecated: the same as --delete. Nothing moves to BoxCraft Trash any more.
        #[arg(long, conflicts_with = "restore")]
        trash: Option<MachineId>,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        restore: Option<MachineId>,
        #[arg(long, requires = "restore")]
        name: Option<String>,
    },
    /// Use an SSH-configured host instead of this computer: a BoxCraft provider, or a node that
    /// answers pvesh (compatible with Proxmox VE; untested against a real node).
    Remote {
        destination: remote::Destination,
        /// Use this OpenSSH configuration in place of the default.
        #[arg(long)]
        ssh_config: Option<PathBuf>,
        /// Allow start and power requests to a pvesh node. A BoxCraft provider is allowed on its server.
        #[arg(long)]
        allow_power: bool,
        /// After an error, also print what SSH and the remote shell reported.
        #[arg(long)]
        diagnostics: bool,
        #[command(subcommand)]
        request: RemoteRequest,
    },
    /// Print the application preferences as JSON, with the file they are saved in. They are per user, not
    /// part of a library: what a new machine starts with, which library opens without --library, and how the
    /// desktop checks for updates, closes and asks. `set` and `reset` change them, checked as the desktop checks.
    Preferences {
        #[command(subcommand)]
        action: Option<PreferenceAction>,
    },
    /// Serve read-only, line-delimited JSON-RPC on stdin and stdout.
    Rpc,
    /// Serve the local REST API on 127.0.0.1 until stopped. Read-only by default, no TLS.
    /// Every request needs the bearer token from the token file.
    Rest {
        /// TCP port on 127.0.0.1. 0 picks a free one. The address is printed on start.
        #[arg(long)]
        port: u16,
        /// File holding the bearer token. A missing file is created with a new random token.
        /// An existing one must be readable only by you.
        #[arg(long)]
        token_file: PathBuf,
        /// Restrict inventory and operations to one existing machine UUID.
        #[arg(long)]
        machine: Option<MachineId>,
        /// Allow starting a machine from its disk and power actions.
        #[arg(long)]
        allow_write: bool,
    },
}

#[derive(Subcommand)]
enum MediaAction {
    /// Delete one file from the library's Media folder for good, by its file name there. Refused for a link
    /// and while a machine uses the file. Requires --confirm.
    Remove {
        name: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Delete the disk of one removed machine from BoxCraft Trash for good, or every disk in Trash without an
    /// ID. Nothing moves to Trash any more: this empties what an earlier BoxCraft moved there. Requires --confirm.
    EmptyTrash {
        id: Option<MachineId>,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Args)]
struct Options {
    /// Guest OS label, such as Debian, Windows 11 or FreeDOS. A new machine takes it from --iso when the media
    /// is recognized, and is labelled Other otherwise.
    #[arg(long)]
    guest: Option<String>,
    /// Virtual CPUs, from 1 to the number of CPUs this computer has.
    #[arg(long)]
    cpus: Option<u16>,
    /// Sockets the virtual CPUs are split across evenly, for QEMU guests on Linux. 1 is the default.
    #[arg(long)]
    sockets: Option<u16>,
    /// CPU model for QEMU guests on Linux: host (passthrough, the default) or baseline (Nehalem).
    #[arg(long)]
    cpu_model: Option<boxcraft_engine::CpuModel>,
    /// true or false. Expose or hide the host's virtualization extension in a QEMU guest on Linux.
    /// Unset, host passthrough exposes it when the host kernel allows nesting and baseline does not.
    #[arg(long)]
    nested: Option<bool>,
    /// Memory in MiB, at most what this computer has.
    #[arg(long)]
    memory_mib: Option<u32>,
    #[arg(long)]
    disk_gib: Option<u32>,
    /// native, x86, x86_64 or aarch64
    #[arg(long)]
    architecture: Option<Architecture>,
    /// auto, bios or uefi
    #[arg(long)]
    firmware: Option<Firmware>,
    /// Display adapter for QEMU guests on Linux: auto, vga, virtio, virgl (VirtIO 3D with OpenGL) or venus (VirtIO 3D
    /// with OpenGL and Vulkan). Resize-to-window needs virtio or 3D. 3D needs a Linux host with a GPU and QEMU's 3D
    /// modules, has no Windows guest driver and is not yet checked on physical GPUs: see 3d-readiness.
    #[arg(long)]
    display: Option<DisplayAdapter>,
    /// The host GPU render node a 3D display draws with, such as /dev/dri/renderD129, or auto to let BoxCraft pick
    /// the boot GPU's when the guest starts.
    #[arg(long)]
    render_node: Option<String>,
    /// 1 or 2 guest monitors for a QEMU disk boot on Linux. 2 needs a 64-bit guest on the virtio display adapter.
    #[arg(long)]
    monitors: Option<u8>,
    /// disconnected, nat, host-only (forwarded ports only, no outside access), internal (a segment shared with other
    /// internal guests of this library, no host or outside access) or bridged (the LAN, through --bridge).
    /// Host-only and internal are for Linux disk guests.
    #[arg(long)]
    network: Option<Network>,
    /// What a bridged guest joins: a host bridge or a tap device this account owns on Linux, or an External
    /// Hyper-V virtual switch on Windows, by name. `bridges` lists them. Pass an empty string to clear it.
    /// Not available on a Mac.
    #[arg(long)]
    bridge: Option<String>,
    /// Hold the adapter's packets and release them together every this many milliseconds, 0 (off) to 1000.
    /// Linux disk guests, from the next start. It adds a varying delay and slows transfers; it is not a bandwidth limit.
    #[arg(long)]
    network_delay_ms: Option<u16>,
    /// Guest serial port for a QEMU disk boot on Linux or an Apple silicon Mac: off, log (a capped file) or socket (a private Unix socket).
    #[arg(long)]
    serial: Option<Serial>,
    /// true or false. Let the desktop console send host clipboard text to a guest running spice-vdagent,
    /// with its Devices command, or by itself when --clipboard-automatic is also true.
    /// On a Mac an Apple disk shares the clipboard automatically, and only when both directions are true.
    #[arg(long)]
    clipboard_to_guest: Option<bool>,
    /// true or false. Let the desktop console copy clipboard text from a guest running spice-vdagent,
    /// with its Devices command, or by itself when --clipboard-automatic is also true.
    #[arg(long)]
    clipboard_to_host: Option<bool>,
    /// true or false. Keep the host and guest clipboards in step automatically while the desktop console
    /// is shown, in each direction allowed. Off by default, including for machines saved before it
    /// existed; without it, text moves only with the console's Devices commands. It needs a direction
    /// allowed and is not kept on its own. An Apple disk on a Mac
    /// already shares automatically when both directions are true, so this changes nothing there.
    #[arg(long)]
    clipboard_automatic: Option<bool>,
    /// true or false. Give a disk guest on a Linux host a TPM 2.0 device. Needs swtpm on PATH. Snapshots and exports are refused while it is on.
    #[arg(long)]
    tpm: Option<bool>,
    /// off, capable or enforcing. Secure Boot firmware for a UEFI disk guest on a Linux host. capable enrolls no keys
    /// and checks no signatures. enforcing starts from the host's variables file with keys enrolled. To change it on
    /// a machine with a disk, use edit with --replace-variables.
    #[arg(long)]
    secure_boot: Option<boxcraft_engine::SecureBoot>,
    /// true or false. Give a Linux disk guest a playback-only sound card through PulseAudio or PipeWire. No microphone.
    #[arg(long)]
    sound: Option<bool>,
    /// true or false. Give a Linux disk guest a virtio memory balloon, so `memory` can lower its memory while it runs.
    /// A guest without the virtio balloon driver ignores it.
    #[arg(long)]
    balloon: Option<bool>,
    /// true or false. Start a disk guest on Linux or a Mac even when the host has less memory available than the guest is given.
    #[arg(long)]
    overcommit: Option<bool>,
    /// true or false. Start this Linux disk guest in the background when the BoxCraft desktop opens or
    /// `boxcraft-cli autostart` runs. Nothing starts before login.
    #[arg(long)]
    autostart: Option<bool>,
    /// Hardware clock of a QEMU disk guest on Linux: utc (the default) or local (host local time, which Windows expects).
    #[arg(long)]
    clock: Option<boxcraft_engine::Clock>,
    /// true or false. Closing the desktop window leaves this Linux disk guest running without asking.
    #[arg(long)]
    keep_running_on_close: Option<bool>,
    /// On a QEMU disk guest reset: restart (default) or power-off. Does not change installer restarts.
    #[arg(long)]
    guest_reset: Option<boxcraft_engine::GuestReset>,
    /// Network card of a QEMU disk guest on Linux: e1000 (the default) or pcnet (AMD PCnet, for DOS and other
    /// systems with no e1000 driver).
    #[arg(long)]
    network_card: Option<boxcraft_engine::NetworkCard>,
    /// Where a 64-bit x86 QEMU disk guest finds its disks: sata (the default), ide (the legacy PC that 32-bit
    /// guests always get, with room for 1 data disk), virtio (VirtIO block) or nvme. VirtIO and NVMe put the disk
    /// on PCI slot 5 and data disks on 6 to 8, need the guest's driver for them and keep the CD on SATA.
    /// Arm64 guests have VirtIO block, or NVMe for Windows, whatever is saved.
    #[arg(long)]
    disk_controller: Option<boxcraft_engine::DiskController>,
    /// true or false. Give a QEMU disk guest a VirtIO random number generator fed from the host's /dev/urandom,
    /// at PCI slot 4. On for a new machine; a machine saved before it existed has it off. A guest without the
    /// driver ignores it.
    #[arg(long)]
    rng: Option<bool>,
    /// true or false. Give a Linux disk guest the QEMU guest agent channel. Unset, every guest has it except
    /// those labelled DOS, OS/2, ReactOS or a Windows before 10, which would ask for a driver for it.
    #[arg(long)]
    guest_agent: Option<bool>,
    /// true or false. Give a Windows 10 or 11 disk guest on a Windows host a partition of this computer's GPU
    /// through Hyper-V GPU partitioning, from the next start. Run `gpu-readiness` first. Microsoft supports it
    /// only on Windows Server 2025 with listed GPUs. Linux guests are refused.
    #[arg(long)]
    gpu_partition: Option<bool>,
    /// Free-text description of up to 2000 characters. Pass an empty string to clear it.
    #[arg(long)]
    notes: Option<String>,
    /// Group heading the machine is listed under. Pass an empty string for none. The disk is not touched.
    #[arg(long)]
    group: Option<String>,
    /// true or false. Favorites are listed first in their group.
    #[arg(long)]
    favorite: Option<bool>,
}

#[derive(Subcommand)]
enum PreferenceAction {
    /// Set one preference, such as `set new_machines.network disconnected` or `set updates.check_at_start true`.
    Set { key: String, value: String },
    /// Put one preference (`new_machines.cpus`), one section (`new_machines`) or, with no key, all of them back
    /// to the default.
    Reset { key: Option<String> },
}

/// Print the preferences, after the change when there is one. Only a change creates or writes the file.
fn preferences(
    action: Option<PreferenceAction>,
    open: &dyn Fn() -> Result<Manager, boxcraft_engine::Error>,
) -> Result<Value, Box<dyn std::error::Error>> {
    use boxcraft_engine::PreferenceStore;
    let Some(action) = action else {
        let (current, notes, file) = PreferenceStore::read();
        return Ok(json!({"file": file, "preferences": current, "notes": notes}));
    };
    let mut store = PreferenceStore::open();
    let next = match &action {
        PreferenceAction::Set { key, value } => store.get().with_text(key, value)?,
        PreferenceAction::Reset { key } => store.get().reset(key.as_deref())?,
    };
    let disk = next.new_machines.disk_gib;
    let grew = disk > store.get().new_machines.disk_gib;
    store.replace(next)?;
    // As at create: a size is saved, and a disk the library's volume cannot hold is a warning, not a refusal.
    if grew && let Some(reason) = open().ok().and_then(|manager| manager.disk_space_shortfall(disk)) {
        eprintln!("boxcraft-cli: warning: {reason} The preference was saved.");
    }
    Ok(json!({"file": store.file(), "preferences": store.get(), "notes": store.notes()}))
}

impl Options {
    fn apply(self, current: Definition, name: Option<String>) -> Definition {
        Definition {
            name: name.unwrap_or(current.name),
            guest: self.guest.unwrap_or(current.guest),
            cpus: self.cpus.unwrap_or(current.cpus),
            memory_mib: self.memory_mib.unwrap_or(current.memory_mib),
            disk_gib: self.disk_gib.unwrap_or(current.disk_gib),
            firmware: self.firmware.unwrap_or(current.firmware),
            display: self.display.unwrap_or(current.display),
            render_node: match self.render_node.as_deref() {
                None => current.render_node,
                Some("auto") => None,
                Some(node) => Some(node.to_owned()),
            },
            monitors: self.monitors.unwrap_or(current.monitors),
            architecture: self.architecture.unwrap_or(current.architecture),
            network: self.network.unwrap_or(current.network),
            bridge: self.bridge.unwrap_or(current.bridge),
            processor: boxcraft_engine::Processor {
                sockets: self.sockets.unwrap_or(current.processor.sockets),
                nested: self.nested.or(current.processor.nested),
                model: self.cpu_model.unwrap_or(current.processor.model),
            },
            serial: self.serial.unwrap_or(current.serial),
            sound: self.sound.unwrap_or(current.sound),
            balloon: self.balloon.unwrap_or(current.balloon),
            overcommit: self.overcommit.unwrap_or(current.overcommit),
            network_delay_ms: self.network_delay_ms.unwrap_or(current.network_delay_ms),
            remote_display: current.remote_display,
            clipboard: boxcraft_engine::Clipboard {
                to_guest: self.clipboard_to_guest.unwrap_or(current.clipboard.to_guest),
                to_host: self.clipboard_to_host.unwrap_or(current.clipboard.to_host),
                automatic: self.clipboard_automatic.unwrap_or(current.clipboard.automatic),
            },
            auto_snapshots: current.auto_snapshots,
            tpm: self.tpm.unwrap_or(current.tpm),
            secure_boot: self.secure_boot.unwrap_or(current.secure_boot),
            notes: self.notes.unwrap_or(current.notes),
            group: self.group.unwrap_or(current.group),
            favorite: self.favorite.unwrap_or(current.favorite),
            autostart: self.autostart.unwrap_or(current.autostart),
            clock: self.clock.unwrap_or(current.clock),
            keep_running_on_close: self.keep_running_on_close.unwrap_or(current.keep_running_on_close),
            guest_reset: self.guest_reset.unwrap_or(current.guest_reset),
            network_card: self.network_card.unwrap_or(current.network_card),
            disk_controller: self.disk_controller.unwrap_or(current.disk_controller),
            guest_agent: self.guest_agent.or(current.guest_agent),
            rng: self.rng.unwrap_or(current.rng),
            gpu_partition: self.gpu_partition.unwrap_or(current.gpu_partition),
        }
    }
}

/// The passthrough report as text: each adapter, its warnings, and the host steps with what is done.
fn passthrough_steps(report: &boxcraft_engine::GpuReadiness) -> String {
    use std::fmt::Write as _;
    if !report.supported {
        return "GPU passthrough is offered on Linux x86-64 hosts only.\n".into();
    }
    let mut text = format!(
        "{}\nBoxCraft runs none of these commands. Run them yourself, then run gpu-readiness again.\n",
        report.note
    );
    if report.gpus.is_empty() {
        text.push_str("\nNo display adapters found.\n");
    }
    for gpu in &report.gpus {
        let _ = writeln!(text, "\n{} {}", gpu.address, gpu.name.as_deref().unwrap_or("Display adapter"));
        let _ = writeln!(
            text,
            "  {}",
            gpu.blocked.as_deref().map_or("Ready to pass to a guest".into(), |why| format!("Blocked: {why}"))
        );
        for warning in &gpu.warnings {
            let _ = writeln!(text, "  Note: {warning}");
        }
        if gpu.guide.is_empty() {
            for step in &gpu.steps {
                let _ = writeln!(text, "  - {step}");
            }
        }
        for (n, step) in gpu.guide.iter().enumerate() {
            let _ = writeln!(text, "  {}. {} [{}]", n + 1, step.title, if step.done { "done" } else { "to do" });
            let _ = writeln!(text, "     {}", step.detail);
            for command in &step.commands {
                let _ = writeln!(text, "     $ {command}");
            }
        }
    }
    text
}

/// Read exactly `count` passphrase lines from a pipe, never from a terminal or an argument.
fn passphrases(count: usize) -> Result<Vec<Zeroizing<String>>, Box<dyn std::error::Error>> {
    if std::io::stdin().is_terminal() {
        return Err("Supply the passphrase through a pipe, one line each".into());
    }
    let mut input = Zeroizing::new(String::new());
    std::io::stdin().lock().take(2048).read_to_string(&mut input)?;
    let lines: Vec<_> = input.lines().map(|line| Zeroizing::new(line.to_owned())).collect();
    if lines.len() != count || lines.iter().any(|line| line.is_empty()) {
        return Err(format!("Supply exactly {count} passphrase line(s) through a pipe").into());
    }
    Ok(lines)
}

/// The result of an import: the machine, and what it did not get from its source.
fn imported(manager: &Manager, id: MachineId, tpm_left_out: bool) -> Result<Value, Box<dyn std::error::Error>> {
    let machine = manager.get(id)?;
    let notes = boxcraft_engine::import_notes(machine.config.architecture, machine.config.firmware, tpm_left_out);
    Ok(json!({ "id": id, "machine": machine, "not_carried": notes }))
}

fn serial_socket_response(id: MachineId, socket: &Path, listening: bool, macos: bool) -> Value {
    let mut response = json!({"id":id,"listening":listening,"socket":socket});
    // macOS sockaddr_un.sun_path has 104 bytes including the terminating NUL.
    if macos
        && socket.as_os_str().as_encoded_bytes().len() > 103
        && let (Some(directory), Some(name)) = (socket.parent(), socket.file_name())
    {
        response["socket_relative"] = json!({"directory":directory,"path":Path::new(name)});
        response["hint"] = json!(
            "The absolute path is too long for a Unix socket on macOS. In socket_relative.directory, connect to socket_relative.path with a local tool such as nc -U serial."
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_serial_socket_reports_relative_connection_only_when_absolute_path_is_too_long() {
        let id = "6ca08a5b-259c-46ff-b9a6-5d1b95406f33".parse().unwrap();
        let fits_dir = format!("/{}", "a".repeat(95));
        let long_dir = format!("/{}é", "a".repeat(94));
        let fits = Path::new(&fits_dir).join("serial");
        let long = Path::new(&long_dir).join("serial");
        assert!(serial_socket_response(id, &fits, true, true).get("socket_relative").is_none());
        assert!(serial_socket_response(id, &long, true, false).get("socket_relative").is_none());

        let answer = serial_socket_response(id, &long, true, true);
        assert_eq!(answer["socket"], json!(long));
        assert_eq!(answer["listening"], true);
        let relative = &answer["socket_relative"];
        let directory = Path::new(relative["directory"].as_str().unwrap());
        let name = Path::new(relative["path"].as_str().unwrap());
        assert!(name.is_relative());
        assert_eq!(directory.join(name), long);
    }
}

fn run(cli: Cli) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    // Read only: nothing is created. What is wrong with the file goes to stderr, as every diagnostic does.
    let (preferred, notes, _) = boxcraft_engine::PreferenceStore::read();
    if !matches!(cli.command, Command::Preferences { .. }) {
        notes.iter().for_each(|note| eprintln!("boxcraft-cli: {note}"));
    }
    // --library wins over the library chosen in the preferences, which wins over the per-user default.
    let library = cli.library.clone().or_else(|| preferred.library());
    let open = || Manager::open(library.clone());
    let value = match cli.command {
        Command::Preferences { action } => preferences(action, &open)?,
        Command::Mcp {
            automation_read_root,
            automation_write_root,
            machine,
            allow_write,
            allow_capture,
            allow_input,
            allow_library_input,
            allow_guest_agent,
            allow_library_guest_agent,
        } => {
            let scope = |machine: bool, library: bool| match (machine, library) {
                (_, true) => boxcraft_mcp::Scope::Library,
                (true, false) => boxcraft_mcp::Scope::Machine,
                (false, false) => boxcraft_mcp::Scope::Off,
            };
            let input = scope(allow_input, allow_library_input);
            let guest_agent = scope(allow_guest_agent, allow_library_guest_agent);
            boxcraft_mcp::serve(boxcraft_mcp::Session {
                library,
                machine,
                allow_write,
                allow_capture,
                input,
                guest_agent,
                read_roots: automation_read_root,
                write_roots: automation_write_root.into_iter().collect(),
            })?;
            return Ok(None);
        }
        Command::Host => json!(Host::probe()),
        Command::Licenses { show: None } => json!(boxcraft_engine::third_party::third_party()),
        Command::Licenses { show: Some(name) } => {
            let notices = boxcraft_engine::third_party::third_party();
            let bundle = notices.bundle.ok_or(boxcraft_engine::third_party::NO_BUNDLE)?;
            emit(&boxcraft_engine::third_party::license_text(&bundle, &name)?)?;
            return Ok(None);
        }
        Command::Credits => json!(boxcraft_engine::credits::credits()),
        Command::Check => {
            check_vm_creation()?;
            json!({"empty_vm_created_and_released": true})
        }
        Command::Plan { iso } => json!(plan_install_with(&iso, &preferred.new_machine())?),
        Command::Inspect { path } if boxcraft_engine::ExistingKind::of(&path).is_some() => {
            json!(boxcraft_engine::inspect_existing(&path)?)
        }
        Command::Inspect { path } => {
            let appliance = inspect(&path)?;
            // What an import would not bring, as far as the descriptor lets it be told.
            let notes = appliance.machine.as_ref().and_then(|machine| {
                Some(boxcraft_engine::import_notes(machine.architecture?, machine.firmware?, machine.tpm_left_out))
            });
            let mut value = json!(appliance);
            value["not_carried"] = json!(notes);
            value
        }
        Command::ImportAppliance { path, name, architecture, firmware, guest, trust_source: true } => {
            let mut manager = open()?;
            let appliance = inspect(&path)?;
            let tpm_left_out = appliance.machine.is_some_and(|machine| machine.tpm_left_out);
            // The engine refuses a taken name too. Here the refusal also says how to give another.
            let wanted = name.clone().or_else(|| appliance.systems.first().cloned()).unwrap_or_default();
            if manager.has_name(&wanted) {
                let taken = boxcraft_engine::name_taken(wanted.trim(), &manager.free_name(&wanted));
                return Err(format!("{taken} Pass it with --name.").into());
            }
            let id = manager.import_appliance(&path, name, architecture, firmware, guest)?;
            imported(&manager, id, tpm_left_out)?
        }
        Command::ImportAppliance { trust_source: false, .. } => {
            return Err("An explicit --trust-source is required".into());
        }

        Command::ImportDisk { path, name, architecture, firmware, guest } => {
            let mut manager = open()?;
            let id = manager.import_standalone_disk(&path, name, architecture, firmware, guest)?;
            imported(&manager, id, false)?
        }

        Command::ImportVirtualbox { path, name, architecture, trust_source: true } => {
            let mut manager = open()?;
            let id = manager.import_virtualbox(&path, name, architecture)?;
            json!({ "id": id, "machine": manager.get(id)? })
        }
        Command::ImportVirtualbox { trust_source: false, .. } => {
            return Err("An explicit --trust-source is required".into());
        }

        Command::ImportVmware { path, name, architecture, trust_source: true } => {
            let mut manager = open()?;
            let id = manager.import_vmware(&path, name, architecture)?;
            json!({ "id": id, "machine": manager.get(id)? })
        }
        Command::ImportVmware { trust_source: false, .. } => {
            return Err("An explicit --trust-source is required".into());
        }

        Command::Catalog { osinfo: true, .. } => {
            json!(boxcraft_engine::osinfo::bundled()?)
        }
        Command::Catalog { osinfo_dir: None, .. } => json!(boxcraft_engine::catalog::IMAGES),
        Command::Catalog { osinfo_dir: Some(dir), .. } => json!(boxcraft_engine::osinfo::browse(&dir)?),
        Command::MacosImage { ipsw } => {
            let image = boxcraft_engine::macos_image(ipsw.as_deref())?;
            let size = boxcraft_engine::macos_download_size(&image)?;
            let suggested = boxcraft_engine::suggest_macos(&image, preferred.new_machine());
            json!({
                "version": image.version,
                "build": image.build,
                "url": image.url,
                "download_bytes": size,
                "supported": image.supported,
                "minimum_cpus": image.cpus,
                "minimum_memory_mib": image.memory.div_ceil(1 << 20),
                "suggested": {"cpus": suggested.cpus, "memory_mib": suggested.memory_mib, "disk_gib": suggested.disk_gib},
                "licence": "Apple's software. It is downloaded from Apple at your request and is never bundled or shared by BoxCraft.",
            })
        }
        Command::MacosDownload { directory } => json!({"ipsw": macos_download(&directory, None)?}),
        Command::InstallMacos {
            id,
            ipsw,
            download,
            user,
            full_name,
            password_stdin,
            autologin,
            remote_login,
            accept_license,
        } => {
            let mut manager = open()?;
            // Read the password before anything long starts, so a missing pipe fails at once.
            let password = match &user {
                Some(_) => {
                    if !password_stdin || std::io::stdin().is_terminal() {
                        return Err("Supply one password line through a pipe with --password-stdin".into());
                    }
                    let mut text = Zeroizing::new(String::new());
                    std::io::stdin().lock().take(131).read_to_string(&mut text)?;
                    let line = Zeroizing::new(text.lines().next().unwrap_or_default().to_owned());
                    if text.lines().count() != 1 || line.contains('\r') || line.chars().count() > 128 {
                        return Err("Supply exactly one password line of at most 128 characters".into());
                    }
                    Some(line)
                }
                None => None,
            };
            let account = match (&user, &full_name, &password) {
                (Some(user), Some(full_name), Some(password)) => {
                    Some(boxcraft_engine::MacAccount { user, full_name, password, autologin, remote_login })
                }
                _ => None,
            };
            if let Some(account) = &account {
                boxcraft_engine::validate_mac_account(account)?;
                if !accept_license {
                    return Err(format!("{} Pass --accept-license.", boxcraft_engine::MACOS_LICENSE).into());
                }
            }
            if let Some(refusal) = boxcraft_engine::macos_refusal(&manager.get(id)?.config, None) {
                return Err(refusal.into());
            }
            let ipsw = match (ipsw, download) {
                (Some(ipsw), _) => ipsw,
                (None, Some(directory)) => macos_download(&directory, Some((&manager, id)))?,
                (None, None) => return Err("Pass --ipsw or --download".into()),
            };
            let image = boxcraft_engine::macos_image(Some(&ipsw))?;
            if let Some(refusal) = boxcraft_engine::macos_refusal(&manager.get(id)?.config, Some(&image)) {
                return Err(refusal.into());
            }
            eprintln!("Installing macOS {} ({}) from {}", image.version, image.build, ipsw.display());
            let mut shown = None;
            manager.install_macos(id, &ipsw, &mut |percent| {
                if shown != Some(percent) && percent % 5 == 0 {
                    eprintln!("Installing macOS: {percent}%");
                }
                shown = Some(percent);
                true
            })?;
            let started = match &account {
                Some(account) => {
                    let mut session = manager.start_macos_setup(id, account, accept_license, false)?;
                    session.release_console();
                    eprintln!("Started the first boot with unattended setup. Watch it in the BoxCraft desktop.");
                    true
                }
                None => {
                    eprintln!("Start the machine and finish Setup Assistant in the BoxCraft desktop's console.");
                    false
                }
            };
            json!({"id": id, "installed": true, "version": image.version, "build": image.build, "ipsw": ipsw, "started": started, "unattended": account.is_some()})
        }
        Command::Download { id, directory } => {
            json!({"iso":boxcraft_engine::catalog::download(&id,&directory,&mut |_,_,_|true).map_err(|e|e.to_string())?})
        }
        Command::Disk { id, recover, encrypt_stdin, engine } => {
            let mut manager = open()?;
            let disk = if recover {
                manager.recover_disk(id)?
            } else if encrypt_stdin {
                manager.allocate_encrypted_disk(id, &passphrases(1)?[0])?
            } else {
                manager.allocate_disk_on(id, engine)?
            };
            let engine = manager.disk_engine(id).map(boxcraft_engine::DiskEngine::label);
            json!({"disk":disk,"directory":manager.disk_dir(id)?,"encrypted":manager.disk_encrypted(id)?,"engine":engine})
        }
        Command::DiskEncryption { id, encrypt, decrypt, change } => {
            let manager = open()?;
            if encrypt || decrypt || change {
                let lines = passphrases(if change { 2 } else { 1 })?;
                let (first, last) = (Some(lines[0].as_str()), lines.last().map(|line| line.as_str()));
                manager.set_disk_passphrase(id, first.filter(|_| !encrypt), last.filter(|_| !decrypt))?;
            }
            json!({"id":id,"encrypted":manager.disk_encrypted(id)?})
        }
        Command::Resize { id, gib } => json!({"id":id,"disk":open()?.resize_disk(id, gib)?}),
        Command::DataDisk { id, add, remove, confirm } => {
            let mut manager = open()?;
            match (add, remove) {
                (Some(gib), _) => {
                    manager.add_data_disk(id, gib)?;
                }
                (None, Some(disk)) if confirm => manager.remove_data_disk(id, disk)?,
                (None, Some(_)) => {
                    return Err("This deletes the disk and its contents. Add --confirm to continue.".into());
                }
                (None, None) => {}
            }
            json!({"id":id,"data_disks":manager.get(id)?.data_disks})
        }
        Command::Optical { id, iso, clear } => {
            let manager = open()?;
            if clear || iso.is_some() {
                manager.set_optical(id, iso.as_deref())?;
            }
            json!({"id":id,"optical":manager.optical(id)?})
        }
        Command::Floppy { id, image, writable, clear } => {
            let manager = open()?;
            let changed = match (&image, clear) {
                (None, false) => None,
                _ => Some(manager.set_floppy(id, image.as_deref().map(|image| (image, writable)))?),
            };
            json!({"id":id,"floppy":manager.floppy(id)?,"changed_in_running_guest":changed})
        }
        Command::Start { id, installer, usb, gpu, passphrase_stdin } => {
            let manager = open()?;
            let devices = boxcraft_engine::Passthrough { usb, gpu };
            let resumed = manager.is_suspended(id);
            let session = if passphrase_stdin {
                manager.start_encrypted(id, installer.as_deref(), &devices, &passphrases(1)?[0])?
            } else {
                manager.start_foreground(id, installer.as_deref(), &devices)?
            };
            let notice = session.notice();
            // A Hyper-V guest ends with its session, so stay until VMConnect closes or it powers off.
            // QEMU for Windows cannot detach either: its guest ends with this command.
            if cfg!(target_os = "windows") {
                if manager.disk_engine(id) == Some(boxcraft_engine::DiskEngine::Qemu) {
                    eprintln!(
                        "Guest running with no window of its own, for as long as this command runs. From another                          terminal, run `boxcraft-cli capture {id} FILE.png` and `boxcraft-cli send-key {id} KEY`,                          and stop it with `boxcraft-cli power {id} shutdown` or `boxcraft-cli power {id} off --confirm`.                          Ctrl+C here cuts its power."
                    );
                }
                session.wait()?;
            }
            if cfg!(target_os = "macos") {
                eprintln!(
                    "Guest running in the background with no window of its own. To see and use it, run \
                     `boxcraft-cli capture {id} FILE.png` and `boxcraft-cli send-key {id} KEY`. Stop it with \
                     `boxcraft-cli power {id} shutdown` or `boxcraft-cli power {id} off --confirm`."
                );
            }
            let boot = match (resumed, &installer) {
                (true, _) => "saved state",
                (false, Some(_)) => "installer",
                (false, None) => "disk",
            };
            let mut result = json!({"id":id,"state":manager.machine_state(id)?,"boot":boot});
            if let Some(notice) = notice {
                eprintln!("{notice}");
                result["notice"] = json!(notice);
            }
            result
        }
        Command::Install {
            id,
            iso,
            user,
            hostname,
            password_stdin,
            online,
            edition,
            product_key_stdin,
            accept_license,
            unverified_media,
            no_virtio_drivers,
        } => {
            use boxcraft_engine::guided::windows;
            let mut manager = open()?;
            if !password_stdin || std::io::stdin().is_terminal() {
                return Err("Supply one password line through a pipe with --password-stdin".into());
            }
            let mut password = Zeroizing::new(String::new());
            std::io::stdin().lock().take(if product_key_stdin { 163 } else { 131 }).read_to_string(&mut password)?;
            let mut lines = password.lines();
            let line = lines.next().unwrap_or_default();
            let key = lines.next();
            if key.is_some() != product_key_stdin || lines.next().is_some() || line.contains('\r') || line.len() > 128 {
                return Err(if product_key_stdin {
                    "Supply the password line and then the product key line"
                } else {
                    "Supply exactly one password line of at most 128 characters"
                }
                .into());
            }
            use boxcraft_engine::install::{Refusal, Report, Request};
            let request = Request {
                iso: &iso,
                account: boxcraft_engine::guided::Account { user: &user, hostname: &hostname, password: line },
                online,
                edition: edition.as_deref(),
                product_key: key,
                accept_license,
                unverified_media,
                no_virtio_drivers,
            };
            let started = manager
                .guided_install(id, &request, &mut |report| {
                    match report {
                        Report::Notice(notice) => eprintln!("{notice}"),
                        Report::DriversLeftOut => eprintln!(
                            "The VirtIO driver disc is left out, as asked. Windows will have no network until its VirtIO network driver is added: see `boxcraft-cli guest-tools {id}`."
                        ),
                        Report::PreparingDrivers => eprintln!("Pass --no-virtio-drivers to install without the disc."),
                        Report::DriverPhase(phase) => eprintln!("VirtIO driver disc: {phase}"),
                        Report::Phase(phase) => eprintln!("{phase}"),
                    }
                    true
                })
                .map_err(|refusal| match refusal {
                    Refusal::UnverifiedMedia { sha256 } => {
                        format!("{} SHA-256 of this file: {sha256}. Then pass --unverified-media.", windows::UNVERIFIED)
                    }
                    Refusal::Online { notice } => format!("{notice} Pass --online to agree."),
                    Refusal::WindowsOnly => "--edition, --product-key-stdin, --accept-license, --unverified-media and --no-virtio-drivers apply to Windows media only".into(),
                    Refusal::DriversNotNeeded => "--no-virtio-drivers applies to an Arm64 machine only. This machine's network adapter needs no added driver.".into(),
                    Refusal::Other(reason) => reason,
                })?;
            let _session = started.session;
            let mut done = json!({"id":id,"state":manager.machine_state(id)?,"install":manager.install_state(id),"recipe":started.recipe});
            if started.windows {
                done["virtio_drivers"] = json!(started.virtio_drivers);
            }
            if let Some(guest_agent) = started.guest_agent {
                done["guest_agent"] = json!(guest_agent);
            }
            done
        }
        Command::Log { id } => {
            let log = open()?.launch_log(id)?;
            json!({"id":id,"lines":log.lines().collect::<Vec<_>>()})
        }
        Command::SupportBundle { file, machine, dry_run } => {
            let bundle = open()?.support_bundle(machine)?;
            let files: Vec<_> = bundle
                .files()
                .iter()
                .map(|(name, text)| {
                    if dry_run {
                        json!({"name": name, "bytes": text.len(), "text": text})
                    } else {
                        json!({"name": name, "bytes": text.len()})
                    }
                })
                .collect();
            match file.filter(|_| !dry_run) {
                Some(file) => {
                    bundle.save(&file, false)?;
                    json!({"file": file, "files": files})
                }
                None => json!({"dry_run": true, "files": files}),
            }
        }
        Command::SerialLog { id } => {
            let log = open()?.serial_log(id)?;
            json!({"id":id,"lines":log.lines().collect::<Vec<_>>()})
        }
        Command::SerialSocket { id } => {
            let manager = open()?;
            let socket = manager.serial_socket(id)?;
            // QEMU leaves the socket file behind when it stops.
            serial_socket_response(id, &socket, manager.is_running(id) && socket.exists(), cfg!(target_os = "macos"))
        }
        Command::SerialSend { id, mut text, enter, wait_ms } => {
            if enter {
                text.push('\r');
            }
            let lines = open()?.serial_send(id, &text, std::time::Duration::from_millis(wait_ms))?;
            json!({"id":id,"sent":text.len(),"lines":lines})
        }
        Command::Autostart => {
            let (mut started, mut failed) = (Vec::new(), Vec::new());
            open()?.autostart(boxcraft_engine::AUTOSTART_DELAY, &mut |machine, result| match result {
                Ok(()) => started.push(json!({"id":machine.id,"name":machine.config.name})),
                Err(error) => failed.push(json!({"id":machine.id,"name":machine.config.name,"error":error})),
            })?;
            json!({"started":started,"failed":failed})
        }
        Command::SyncTime { id } => {
            open()?.sync_time(id)?;
            json!({"id":id,"time_sync":"set"})
        }
        Command::Activity { id } => json!({"id":id,"activity":open()?.activity(id)?}),
        Command::Memory { id, mib } => json!({"id":id,"target_mib":mib,"actual_mib":open()?.set_memory(id, mib)?}),
        Command::Status { id } => {
            let manager = open()?;
            json!({"id":id,"state":manager.machine_state(id)?,"install":manager.install_state(id),"disk":manager.get(id)?.disk,"disk_bytes_on_host":manager.disk_usage(id).ok().map(|usage| usage.1)})
        }
        Command::RemoteDisplay { id, port, address, expose_to_network, password_stdin, off } => {
            let mut manager = open()?;
            if off {
                manager.turn_off_remote_display(id)?;
            }
            if let Some(port) = port {
                manager.set_remote_display(id, Some(boxcraft_engine::RemoteDisplay { port, address }))?;
            }
            if password_stdin {
                if std::io::stdin().is_terminal() {
                    return Err("Supply the 8-character password as one line through a pipe".into());
                }
                let mut password = Zeroizing::new(String::new());
                std::io::stdin().lock().take(11).read_to_string(&mut password)?;
                let line = password.strip_suffix("\r\n").or_else(|| password.strip_suffix('\n')).unwrap_or(&password);
                manager.open_remote_display(id, line, expose_to_network)?;
            }
            // The saved setting, and where QEMU listens right now.
            json!({"id":id,"remote_display":manager.get(id)?.config.remote_display,"listening":manager.remote_display(id).ok().flatten()})
        }
        Command::Forward { id, rule, clear } => {
            let mut manager = open()?;
            if clear || !rule.is_empty() {
                // The engine refuses rules nothing here would apply. Clearing stays possible everywhere.
                manager.set_forwards(id, rule)?;
            }
            json!({"id":id,"forwards":manager.get(id)?.forwards})
        }
        Command::AutoSnapshot { id, keep } => {
            let mut manager = open()?;
            if let Some(keep) = keep {
                manager.set_auto_snapshots(id, keep)?;
            }
            json!({"id":id,"keep":manager.get(id)?.config.auto_snapshots})
        }
        Command::Share { id, folder, clear } => {
            let mut manager = open()?;
            if clear || !folder.is_empty() {
                // QEMU on Linux and Apple's framework serve folders. Hyper-V has no backend for them.
                if !folder.is_empty() {
                    boxcraft_engine::shares_host()?;
                }
                manager.set_shares(id, folder)?;
            }
            let virtiofs = manager.shares_over_virtiofs(id);
            let shares: Vec<_> = manager.get(id)?.shares.iter().map(|share| json!({"tag":share.tag,"path":share.path,"read_only":share.read_only,"guest_mount":share.mount_command(virtiofs)})).collect();
            json!({"id":id,"shares":shares})
        }
        Command::SendKey { id, key, confirm } => {
            open()?.send_key(id, &key, confirm)?;
            json!({"id":id,"sent":key.name()})
        }
        Command::TypeText { id, text } => json!({"id":id,"typed":open()?.type_text(id, &text)?}),
        Command::Click { id, x, y, button, count } => {
            open()?.click(id, x, y, button, count)?;
            json!({"id":id,"clicked":[x, y],"button":button.name(),"count":count})
        }
        Command::Drag { id, from_x, from_y, to_x, to_y } => {
            open()?.drag(id, (from_x, from_y), (to_x, to_y))?;
            json!({"id":id,"dragged":{"from":[from_x, from_y],"to":[to_x, to_y]}})
        }
        Command::Scroll { id, x, y, notches } => {
            open()?.scroll(id, x, y, notches)?;
            json!({"id":id,"scrolled":[x, y],"dy":notches})
        }
        Command::Device { id, action } => {
            let control = match action {
                DeviceAction::Connect => Control::Link(true),
                DeviceAction::Disconnect => Control::Link(false),
                DeviceAction::Eject => Control::Eject,
            };
            open()?.control(id, control.clone())?;
            json!({"id":id,"requested":format!("{control:?}")})
        }
        Command::NetworkDelay { id, ms } => {
            open()?.network_delay(id, ms)?;
            json!({"id":id,"network_delay_ms":ms})
        }
        Command::Power { id, action, confirm } => {
            let control = boxcraft_provider::power_control(action, confirm)?;
            let manager = open()?;
            manager.control(id, control.clone())?;
            let mut done = json!({"id":id,"requested":format!("{control:?}")});
            // A paused guest's clock stood still. Say whether it was corrected.
            if control == Control::Resume {
                done["time_sync"] = json!(manager.sync_time(id).map_or_else(|reason| reason, |()| "set".into()));
            }
            done
        }
        Command::Suspend { id, discard } => {
            let manager = open()?;
            if discard {
                manager.discard_suspend(id)?;
            } else {
                manager.suspend(id)?;
            }
            json!({"id":id,"state":manager.machine_state(id)?,"requested":if discard {"discard"} else {"suspend"}})
        }
        Command::ExportDisk { id, destination, without_tpm } => {
            let export = open()?.export_disk(id, &destination, boxcraft_engine::ExportOptions { without_tpm })?;
            json!({"image": export.path, "format": export.format, "carried": export.carried, "not_carried": export.not_carried})
        }
        Command::ExportAppliance { id, destination, loose_ovf, without_tpm } => {
            let mode = if loose_ovf {
                boxcraft_engine::ApplianceExport::LooseOvf
            } else {
                boxcraft_engine::ApplianceExport::Ova
            };
            let options = boxcraft_engine::ExportOptions { without_tpm };
            let export = open()?.export_appliance(id, &destination, mode, options)?;
            json!({"appliance": export.path, "format": export.format, "carried": export.carried, "not_carried": export.not_carried})
        }
        Command::Clone { id, name } => {
            let mut manager = open()?;
            let copy = manager.clone_machine(id, name)?;
            json!(manager.get(copy)?)
        }
        Command::Capture { id, file } => {
            let frame = open()?.capture(id)?;
            let dest = std::fs::File::create_new(&file)?;
            craft_png::write_8bit(
                dest,
                frame.width as u32,
                frame.height as u32,
                craft_png::Layout::Rgba,
                &frame.pixels,
            )?;
            json!({"file":file,"width":frame.width,"height":frame.height})
        }
        Command::WaitDisplay { id, until, timeout, quiet_ms, threshold } => {
            let (timeout, quiet) =
                (std::time::Duration::from_secs(timeout), std::time::Duration::from_millis(quiet_ms));
            let waited = open()?.wait_display(id, until, timeout, quiet, threshold)?;
            let mut value = json!(waited);
            value["id"] = json!(id);
            value
        }
        Command::CaptureTraffic { id, action, name } => {
            let manager = open()?;
            let captures = match (action, name) {
                (Traffic::Delete, Some(name)) => {
                    manager.delete_capture(id, &name)?;
                    manager.captures(id)?
                }
                (Traffic::Delete, None) => return Err("Enter the capture's file name".into()),
                (_, Some(_)) => return Err("Only delete takes a file name".into()),
                (Traffic::List, None) => manager.captures(id)?,
                (action, None) => manager.capture_traffic(id, matches!(action, Traffic::Start))?,
            };
            json!({"id":id,"folder":manager.captures_dir(id)?,"limit_bytes":boxcraft_engine::CAPTURE_LIMIT,"captures":captures})
        }
        Command::SendFile { id, file, guest_path } => {
            json!({"bytes": open()?.send_file(id, &file, &guest_path)?, "guest_path": guest_path})
        }
        Command::FetchFile { id, guest_path, file } => {
            json!({"bytes": open()?.fetch_file(id, &guest_path, &file)?, "file": file})
        }
        Command::GuestInfo { id } => json!(open()?.guest_info(id)?),
        Command::GuestExec { id, as_agent_user, command } => {
            if !as_agent_user {
                return Err(
                    "This runs the command as the guest agent's user, usually root. Add --as-agent-user to continue."
                        .into(),
                );
            }
            json!(open()?.guest_exec(id, &command)?)
        }
        Command::Snapshot { id, action, name, to, confirm } => {
            let manager = open()?;
            if matches!(action, Snapshot::Rename) {
                let name = name.as_deref().ok_or("Enter a snapshot name")?;
                manager.rename_snapshot(id, name, to.as_deref().ok_or("Add --to NEW_NAME")?)?;
            } else if to.is_some() {
                return Err("Only rename takes --to".into());
            } else if !matches!(action, Snapshot::List) {
                let op = match action {
                    Snapshot::Create => SnapshotAction::Create,
                    Snapshot::Restore if confirm => SnapshotAction::Restore,
                    Snapshot::Delete if confirm => SnapshotAction::Delete,
                    _ => return Err("This operation discards data. Add --confirm to continue.".into()),
                };
                manager.snapshot(id, name.as_deref().ok_or("Enter a snapshot name")?, op)?;
            } else if name.is_some() {
                return Err("List does not take a snapshot name".into());
            }
            boxcraft_engine::snapshot_listing(&manager.snapshot_tree(id)?)
        }
        Command::Bridges => json!(boxcraft_engine::bridging()),
        Command::Devices => json!(boxcraft_engine::devices()),
        Command::GpuReadiness { steps: false } => json!(boxcraft_engine::gpu_readiness()),
        Command::GpuReadiness { steps: true } => {
            print!("{}", passthrough_steps(&boxcraft_engine::gpu_readiness()));
            return Ok(None);
        }
        Command::Readiness3d => json!(boxcraft_engine::readiness_3d(true)),
        Command::GpuDrivers { id } => {
            let copied = open()?.copy_gpu_drivers(id)?;
            json!({"copied": copied, "next": "Restart the guest. Device Manager then lists the GPU under Display adapters."})
        }
        Command::Live { id, iso, usb, gpu, emulate_with } => {
            let manager = open()?;
            let session =
                manager.live(id, &iso, &boxcraft_engine::Passthrough { usb, gpu }, emulate_with.as_deref())?;
            if (session.emulated() || session.hypervisor_qemu()) && cfg!(target_os = "macos") {
                let how = if session.emulated() { "under software emulation" } else { "in QEMU on Apple's hypervisor" };
                eprintln!(
                    "Live guest running {how} with no window of its own. To see and use it, run \
                     `boxcraft-cli capture {id} FILE.png` and `boxcraft-cli send-key {id} KEY`. Stop it with \
                     `boxcraft-cli power {id} off --confirm` or Ctrl+C."
                );
            } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                eprintln!(
                    "Live guest running with no window of its own. To see and use it, open BoxCraft on this library, \
                     select the machine and choose Reconnect, or run `boxcraft-cli capture {id} FILE.png` and \
                     `boxcraft-cli send-key {id} KEY`. Stop it with `boxcraft-cli power {id} off --confirm` or Ctrl+C."
                );
            }
            let status = session.wait();
            manager.end_live(id);
            let status = status?;
            if !status.success() {
                return Err(format!("Console exited with {status}").into());
            }
            json!({"live_session": "ended"})
        }
        Command::List { sort } => {
            let manager = open()?;
            let starts = manager.last_starts();
            let machines = manager.listing(sort, &starts).into_iter().map(|machine| {
                let mut entry = json!(machine);
                if let Some(secs) = starts.get(&machine.id) {
                    entry["last_started"] = json!(secs);
                }
                entry
            });
            json!(machines.collect::<Vec<_>>())
        }
        Command::GuestTools { id } => {
            let manager = open()?;
            let config = &manager.get(id)?.config;
            let guest = &config.guest;
            json!({"id":id,"guest":guest,"packages":boxcraft_engine::GUEST_PACKAGES,"install":boxcraft_engine::guest_tools(guest),"network_driver":boxcraft_engine::network_driver(id, config),"scope":boxcraft_engine::GUEST_TOOLS_SCOPE})
        }
        Command::Create { name, iso, macos, options } => {
            let mut manager = open()?;
            // Without media or --guest nothing says what will run, so the label claims no system.
            // The preferences say what a new machine starts with. An installer's own suggestions and any option win.
            let new = preferred.new_machine();
            let plan = iso.as_deref().map(|iso| plan_install_with(iso, &new)).transpose()?;
            let defaults = if macos {
                boxcraft_engine::suggest_macos(&boxcraft_engine::macos_image(None)?, new)
            } else {
                plan.map_or_else(|| Definition { guest: "Other".into(), ..new }, |plan| plan.config)
            };
            let id = manager.create(options.apply(defaults, Some(name)))?;
            let machine = manager.get(id)?;
            // A definition allocates nothing, so it is saved. `disk` refuses until the capacity fits.
            if let Some(reason) = manager.disk_space_shortfall(machine.config.disk_gib) {
                eprintln!("boxcraft-cli: warning: {reason} The definition was saved without a disk.");
            }
            json!(machine)
        }
        Command::Edit { id, name, replace_variables, options } => {
            let mut manager = open()?;
            let current = manager.get(id)?.clone();
            // A disk's variables file belongs to its firmware build, so that change is its own step.
            let secure_boot = options.secure_boot.filter(|_| current.disk.is_some());
            let mut config = options.apply(current.config.clone(), name);
            if secure_boot.is_some() {
                config.secure_boot = current.config.secure_boot;
            }
            manager.update(id, config)?;
            if let Some(mode) = secure_boot {
                manager.set_secure_boot(id, mode, replace_variables)?;
            }
            json!(manager.get(id)?)
        }
        Command::Config { id, qemu: true, .. } => {
            json!({"id": id, "preview": true, "excludes": "installer media, passthrough devices and the per-start session token", "argv": open()?.qemu_preview(id)?})
        }
        Command::Config { id, explain: true, .. } => {
            let manager = open()?;
            // `here` is what this computer does with the setting for this machine, and `gets` what the guest has instead.
            let settings: Vec<_> = boxcraft_engine::describe_for(manager.get(id)?, manager.runner(id))
                .into_iter()
                .map(|s| {
                    let mut row = json!({"setting": s.key, "label": s.label, "value": s.value, "about": s.about, "change": s.place.label(), "linux_only": s.linux_only, "here": s.here.word()});
                    if let boxcraft_engine::Here::Instead(given) = s.here {
                        row["gets"] = json!(given);
                    }
                    if let Some(note) = s.here.note() {
                        row["note"] = json!(note);
                    }
                    row
                })
                .collect();
            json!({"id": id, "settings": settings})
        }
        Command::Config { id, set, .. } => {
            let mut manager = open()?;
            if let Some(file) = set {
                let mut text = String::new();
                std::fs::File::open(file)?.take(65_537).read_to_string(&mut text)?;
                manager.set_raw_config(id, &text)?;
            }
            emit(&format!("{}\n", manager.raw_config(id)?))?;
            return Ok(None);
        }
        Command::Remove { id, delete_files, trash_disk, confirm } if delete_files || trash_disk => {
            if trash_disk {
                eprintln!(
                    "--trash-disk is deprecated and now deletes the machine's files for good, as --delete-files does. \
                     Nothing moves to BoxCraft Trash any more."
                );
            }
            if !confirm {
                return Err("This deletes the machine's files for good. Add --confirm to continue.".into());
            }
            let outcome = open()?.remove_deleting_files(id)?;
            json!({"removed": id, "bytes_freed": outcome.bytes_freed(), "disk": outcome})
        }
        Command::Remove { id, .. } => match open()?.remove(id)? {
            Some(kept) => json!({
                "removed": id,
                "kept": kept,
                "note": "The definition is gone and the machine's folder was kept with its disk. `kept-disks` lists such folders, `kept-disks --restore UUID` makes one a machine again and `kept-disks --delete UUID --confirm` deletes one for good.",
            }),
            None => json!({"removed": id, "kept": null}),
        },
        Command::Media { action: None } => json!(open()?.media_inventory(&[])),
        Command::Media { action: Some(MediaAction::Remove { name, confirm }) } => {
            if !confirm {
                return Err("This deletes the file for good. Add --confirm to continue.".into());
            }
            json!({"removed": open()?.remove_media_file(&name, &[])?})
        }
        Command::Media { action: Some(MediaAction::EmptyTrash { id, confirm }) } => {
            let manager = open()?;
            if !confirm {
                let inventory = manager.media_inventory(&[]);
                let trashed = inventory
                    .items
                    .iter()
                    .filter(|item| item.trashed.as_ref().is_some_and(|from| id.is_none_or(|id| id == from.machine)));
                let (count, bytes) =
                    trashed.fold((0, 0), |(count, bytes), item| (count + 1, bytes + item.disk_bytes.unwrap_or(0)));
                return Err(format!(
                    "This deletes {count} disk folder(s) in BoxCraft Trash for good, {bytes} bytes on this computer. \
                     Run `media` to see them. Add --confirm to continue."
                )
                .into());
            }
            let outcomes = manager.empty_trash(id)?;
            // Folders that were kept are an error when nothing else was asked for.
            if !outcomes.is_empty() && outcomes.iter().all(|outcome| !outcome.deleted) {
                let reasons: Vec<_> = outcomes
                    .iter()
                    .map(|outcome| {
                        format!("{}: {}", outcome.path.display(), outcome.reason.clone().unwrap_or_default())
                    })
                    .collect();
                return Err(format!("Nothing was deleted. {}", reasons.join(" ")).into());
            }
            let freed: u64 = outcomes.iter().filter(|outcome| outcome.deleted).map(|outcome| outcome.bytes).sum();
            json!({"freed_bytes": freed, "folders": outcomes})
        }
        Command::KeptDisks { restore: Some(id), name, .. } => json!({"restored": open()?.restore_kept_disk(id, name)?}),
        Command::KeptDisks { delete, trash, confirm, .. } if delete.is_some() || trash.is_some() => {
            if trash.is_some() {
                eprintln!(
                    "--trash is deprecated and now deletes the folder for good, as --delete does. Nothing moves to \
                     BoxCraft Trash any more."
                );
            }
            let Some(id) = delete.or(trash) else { return Err("Name the folder to delete.".into()) };
            let manager = open()?;
            if !confirm {
                let bytes = manager.kept_disks()?.into_iter().find(|kept| kept.id == id).map(|kept| kept.bytes_on_host);
                let size = bytes.map_or_else(String::new, |bytes| format!(", {bytes} bytes on this computer,"));
                return Err(format!(
                    "This deletes the folder{size} and its disk for good. It cannot be undone. Add --confirm to continue."
                )
                .into());
            }
            let deleted = manager.delete_kept_disk(id)?;
            json!({"deleted": id, "path": deleted.path, "bytes_freed": deleted.bytes_freed})
        }
        Command::KeptDisks { .. } => json!({"kept_disks": open()?.kept_disks()?}),
        Command::Remote { destination, request, ssh_config, allow_power, diagnostics } => {
            if cli.library.is_some() {
                return Err("For remote access, the library is selected on the server.".into());
            }
            remote_request(&destination, ssh_config.as_deref(), allow_power, request).map_err(|error| {
                let reported = remote::diagnostics(&*error);
                match (reported.is_empty(), diagnostics) {
                    (true, _) => error,
                    (false, true) => format!("{error}\nSSH reported:\n{reported}").into(),
                    (false, false) => {
                        format!("{error} Add --diagnostics before the request to see what SSH reported.").into()
                    }
                }
            })?
        }
        Command::Rest { port, token_file, machine, allow_write } => {
            rest::serve(library, machine, allow_write, port, &token_file)?;
            return Ok(None);
        }
        Command::Rpc => {
            rpc::serve(open()?).map_err(StdoutClosed::or_error)?;
            return Ok(None);
        }
    };
    Ok(Some(value))
}

/// The reader of standard output went away, as in `boxcraft-cli catalog | head`. Nobody is left to
/// read the rest, so the CLI stops without a message instead of panicking in `println!`.
#[derive(Debug)]
struct StdoutClosed;

impl StdoutClosed {
    fn or_error(error: std::io::Error) -> Box<dyn std::error::Error> {
        match error.kind() {
            std::io::ErrorKind::BrokenPipe => Box::new(Self),
            _ => Box::new(error),
        }
    }
}

impl std::fmt::Display for StdoutClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("standard output is closed")
    }
}

impl std::error::Error for StdoutClosed {}

/// Writes `text` to standard output and flushes it, reporting a closed pipe as [`StdoutClosed`].
fn emit(text: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut output = std::io::stdout().lock();
    output.write_all(text.as_bytes()).and_then(|()| output.flush()).map_err(StdoutClosed::or_error)
}

/// A machine on a remote host: a UUID in a BoxCraft library, or a VM number on a pvesh node.
#[derive(Clone)]
enum RemoteId {
    Machine(MachineId),
    Vm(VmId),
}

impl std::str::FromStr for RemoteId {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .parse()
            .map(Self::Machine)
            .or_else(|_| value.parse().map(Self::Vm))
            .map_err(|_| "Supply a machine UUID, or for a pvesh node a VM number from 100 to 999999999.")
    }
}

#[derive(Subcommand)]
enum RemoteRequest {
    /// Inspect the host: its kind, platform and supported remote operations.
    Host {},
    /// List the machines stored on the host.
    List {},
    /// Read the state of one machine.
    Status { id: RemoteId },
    /// Start a machine. A provider needs its server's approval, a pvesh node needs --allow-power.
    Start { id: RemoteId },
    /// Send power control. Off and reset require --confirm.
    Power {
        id: RemoteId,
        action: Power,
        #[arg(long)]
        confirm: bool,
    },
}

/// A UUID can only name a BoxCraft machine and a VM number only a pvesh node's, so those go
/// straight to their kind. `host` and `list` name nothing: they ask the provider, then the node.
fn remote_request(
    destination: &remote::Destination,
    ssh_config: Option<&std::path::Path>,
    allow_power: bool,
    request: RemoteRequest,
) -> Result<Value, Box<dyn std::error::Error>> {
    use RemoteId::{Machine, Vm};
    let provider = |operation| {
        if allow_power {
            return Err("--allow-power is for a pvesh node. A BoxCraft provider is allowed on its server.".into());
        }
        remote::request(destination, ssh_config, operation)
    };
    let node = || remote::pve::Node::probe(destination, ssh_config);
    let ask = |operation| move || remote::request(destination, ssh_config, operation);
    Ok(match request {
        RemoteRequest::Host {} => {
            remote::provider_or_node(destination, ssh_config, ask(remote::Operation::Host {}), |node| {
                Ok(json!({
                    "kind": "pvesh",
                    "node": node.name.as_str(),
                    "version": node.version,
                    "verified_against_real_node": false,
                    "operations": {
                        "list": true, "status": true, "managed_state": true, "start": allow_power,
                        "power": allow_power, "interactive_console": false,
                    },
                    "not_offered": remote::pve::NOT_OFFERED,
                }))
            })?
        }
        RemoteRequest::List {} => {
            remote::provider_or_node(destination, ssh_config, ask(remote::Operation::List {}), |node| {
                Ok(json!(node.list()?))
            })?
        }
        RemoteRequest::Status { id: Machine(id) } => provider(remote::Operation::Status { id })?,
        RemoteRequest::Start { id: Machine(id) } => provider(remote::Operation::Start { id })?,
        RemoteRequest::Power { id: Machine(id), action, confirm } => {
            provider(remote::Operation::Power { id, action, confirm })?
        }
        RemoteRequest::Status { id: Vm(id) } => json!(node()?.status(id)?),
        RemoteRequest::Start { id: Vm(id) } => {
            node_power(destination, ssh_config, id, NodePower::Start, allow_power, false)?
        }
        RemoteRequest::Power { id: Vm(id), action, confirm } => {
            node_power(destination, ssh_config, id, action.into(), allow_power, confirm)?
        }
    })
}

fn node_power(
    destination: &remote::Destination,
    ssh_config: Option<&std::path::Path>,
    id: VmId,
    power: NodePower,
    allow: bool,
    confirm: bool,
) -> Result<Value, Box<dyn std::error::Error>> {
    // Refuse before the first connection: the same checks run again where the command is built.
    if !allow {
        return Err("Remote power is not allowed for this host. Add --allow-power before the subcommand.".into());
    }
    if matches!(power, NodePower::Stop | NodePower::Reset) && !confirm {
        return Err("Unsaved changes may be lost. Add --confirm to continue.".into());
    }
    remote::pve::Node::probe(destination, ssh_config)?.power(id, power, allow, confirm)?;
    Ok(json!({"id": id, "requested": format!("{power:?}")}))
}

fn main() -> std::process::ExitCode {
    // The command match in `run` is one large stack frame in a debug build. It overflows the
    // 1 MiB main-thread stack on Windows, so every command crashed there. Run on a roomier thread.
    match std::thread::Builder::new().stack_size(16 * 1024 * 1024).spawn(execute) {
        Ok(thread) => thread.join().unwrap_or(std::process::ExitCode::FAILURE),
        Err(error) => {
            eprintln!("boxcraft-cli: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn execute() -> std::process::ExitCode {
    let result = run(Cli::parse()).and_then(|value| match value {
        Some(value) => emit(&format!("{value}\n")),
        None => Ok(()),
    });
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) if error.is::<StdoutClosed>() => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("boxcraft-cli: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Download Apple's latest restore image for this Mac into `directory`, saying its size first. With a machine to
/// install it on, the engine first checks that the whole install fits, and downloads nothing when it does not.
fn macos_download(
    directory: &std::path::Path,
    install: Option<(&Manager, MachineId)>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let image = boxcraft_engine::macos_image(None)?;
    if !image.supported {
        return Err(format!("This Mac cannot run macOS {} ({}).", image.version, image.build).into());
    }
    let size = boxcraft_engine::macos_download_size(&image)?;
    if let Some((manager, id)) = install
        && let Some(why) = manager.macos_space_refusal(id, size.map(|bytes| (directory, bytes)))
    {
        return Err(why.into());
    }
    eprintln!(
        "Downloading macOS {} ({}) from Apple: {:.1} GB into {}",
        image.version,
        image.build,
        size.unwrap_or_default() as f64 / 1e9,
        directory.display()
    );
    let mut last = u64::MAX;
    let mut progress = |phase: &'static str, done: u64, total: u64| {
        let percent = done.saturating_mul(100).checked_div(total).unwrap_or(0);
        if percent != last && percent.is_multiple_of(5) {
            eprintln!("{phase}: {percent}%");
            last = percent;
        }
        true
    };
    Ok(match install {
        Some((manager, id)) => manager.download_macos_install(id, &image, directory, &mut progress)?,
        None => boxcraft_engine::download_macos(&image, directory, &mut progress)?,
    })
}
