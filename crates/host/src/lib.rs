//! Native host discovery, independent of the desktop and VM library.
use serde::Serialize;
pub mod bridge;
mod console;
mod devices;
mod emulation;
mod gl;
pub mod gpu_partition;
#[cfg(any(test, target_os = "windows"))]
mod hyperv;
#[cfg(any(test, target_os = "windows"))]
pub mod hyperv_security;
#[cfg(any(test, target_os = "windows"))]
pub mod hyperv_vm;
mod keys;
mod live;
mod macos;
pub mod pointer;
#[cfg(any(test, target_os = "windows"))]
pub(crate) use console::check_send_file;
pub use console::{Console, Control, Frame, Notice, Paste, clipboard_text_limit, clipboard_text_too_large};
pub use devices::{
    Device, Gpu, GpuReadiness, GroupMember, HostSetup, NOT_CHECKED_ON_HARDWARE, Passthrough, SetupStep, devices,
    gpu_readiness,
};
pub use emulation::{NO_QEMU, boot_emulated, emulates, find_qemu, find_qemu_for, hypervisor_qemu, live_compatibility};
pub use gl::{GlArgs, QemuGl, Readiness3d, RenderNode, readiness_3d, renderer};
pub use keys::{GuestKey, TYPE_LIMIT, typed_keys, typed_qcodes};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use live::boot_apple_disk;
pub use live::boot_desktop;
#[cfg(qemu_host)]
pub use live::boot_headless;
#[cfg(target_os = "windows")]
pub use live::{boot_hyperv_disk, reconnect_hyperv};
pub use live::{boot_with_devices, compatibility};
pub use macos::{AppleGuest, MacAccount, RestoreImage};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use macos::{install_macos, restore_image};
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[path = "native.rs"]
mod platform;
#[cfg(target_os = "windows")]
mod windows;
pub use live::LiveSession;
pub use pointer::{PointerButton, PointerStep};
/// The QEMU that runs guests with the Windows Hypervisor Platform, or why Hyper-V runs them instead.
#[cfg(target_os = "windows")]
pub use windows::{private_dir, ready as qemu_engine};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod vz;
#[cfg(all(not(all(target_os = "macos", target_arch = "aarch64")), any(target_os = "macos", all(test, unix))))]
mod vz;
use std::env::consts::{ARCH, OS};

/// A point-in-time, path-free sample of a running managed guest. Disk
/// counters cover the system disk since this QEMU process started.
#[derive(Clone, Debug, Serialize)]
pub struct Activity {
    pub state: String,
    pub cpus: usize,
    pub memory_bytes: u64,
    /// What the balloon currently leaves the guest of `memory_bytes`. Absent in a session without a balloon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balloon_bytes: Option<u64>,
    /// Memory the guest's balloon driver reports as available to programs. Absent until the driver reports.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guest_available_bytes: Option<u64>,
    pub nat: bool,
    pub optical_media: bool,
    pub read_bytes: u64,
    pub written_bytes: u64,
    /// The address and port where other VNC clients can reach this guest. Absent while the remote display is closed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_display: Option<String>,
}

/// What the QEMU guest agent or Hyper-V's key-value daemon in a running guest reports. The guest writes every field.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GuestInfo {
    pub os: String,
    pub hostname: String,
    /// Without loopback and link-local addresses.
    pub addresses: Vec<String>,
}

/// One finished guest command. Each output stream holds at most 1 MiB.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct GuestExec {
    pub exit_code: Option<i64>,
    pub signal: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

pub const NO_GUEST_AGENT: &str =
    "The guest agent did not answer. Install and start qemu-guest-agent in the running guest, then try again.";

#[derive(Debug, Serialize)]
pub struct Host {
    pub os: &'static str,
    pub arch: &'static str,
    pub backend: &'static str,
    pub parallelism: Option<usize>,
    pub status: Status,
    /// The QEMU system emulator for this host's architecture that BoxCraft would start. Absent when none is found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qemu: Option<Qemu>,
    /// Why guests use `backend` rather than QEMU, on a host where QEMU is the first choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
}

/// Which QEMU is in use and where it came from.
#[derive(Clone, Debug, Serialize)]
pub struct Qemu {
    pub path: std::path::PathBuf,
    /// The first line QEMU prints for `--version`, or why it printed none.
    pub version: String,
    pub origin: boxcraft_model::tools::Origin,
}

impl Qemu {
    pub fn probe() -> Option<Self> {
        #[cfg(target_os = "windows")]
        let found = windows::qemu().ok()?;
        #[cfg(not(target_os = "windows"))]
        let found = boxcraft_model::tools::find(boxcraft_model::tools::Tool::native_qemu())?;
        let mut command = std::process::Command::new(&found.path);
        #[cfg(target_os = "windows")]
        std::os::windows::process::CommandExt::creation_flags(&mut command, windows::CREATE_NO_WINDOW);
        let version = command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output()
            .map(|out| version_line(&String::from_utf8_lossy(&out.stdout)))
            .unwrap_or_else(|e| format!("could not run ({e})"));
        Some(Self { path: found.path, version, origin: found.origin })
    }

    /// "11.1.4, bundled" for display.
    pub fn summary(&self) -> String {
        let origin = match self.origin {
            boxcraft_model::tools::Origin::Bundled => "bundled with BoxCraft",
            boxcraft_model::tools::Origin::System => "installed on this computer",
        };
        format!("QEMU {}, {origin}", self.version)
    }

    /// The short line for the host panel: "QEMU 11.2.0 installed", or "bundled" for BoxCraft's own copy.
    pub fn status_line(&self) -> String {
        let origin = match self.origin {
            boxcraft_model::tools::Origin::Bundled => "bundled",
            boxcraft_model::tools::Origin::System => "installed",
        };
        format!("QEMU {} {origin}", self.version)
    }
}

fn version_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let line = line.strip_prefix("QEMU emulator version ").unwrap_or(line);
    if line.is_empty() { "no version printed".into() } else { line.chars().take(120).collect() }
}

#[test]
fn the_qemu_version_is_read_from_its_first_line() {
    assert_eq!(
        version_line("QEMU emulator version 11.1.4 (BoxCraft bundle r1)\nCopyright"),
        "11.1.4 (BoxCraft bundle r1)"
    );
    assert_eq!(version_line(""), "no version printed");
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Available { api_version: i32, max_vcpus: usize },
    Unavailable { reason: String },
    NativeReady,
    Planned,
    Unsupported,
}

impl Host {
    pub fn probe() -> Self {
        #[cfg(target_os = "windows")]
        let fallback = match windows::ready() {
            Ok(_) => return Self::with("QEMU with Windows Hypervisor Platform", Status::NativeReady, None),
            Err(reason) => Some(format!("Guests run in Hyper-V. {reason}")),
        };
        #[cfg(not(target_os = "windows"))]
        let fallback = None;
        let (backend, status) = platform::probe();
        Self::with(backend, status, fallback)
    }
    fn with(backend: &'static str, status: Status, fallback: Option<String>) -> Self {
        Self {
            os: OS,
            arch: ARCH,
            backend,
            parallelism: std::thread::available_parallelism().ok().map(usize::from),
            status,
            qemu: Qemu::probe(),
            fallback,
        }
    }
}

/// The CPUs this computer gives a guest: what the OS lets this process run on. `None` when the OS does not say.
pub fn cpu_count() -> Option<usize> {
    std::thread::available_parallelism().ok().map(usize::from)
}

/// Refuse more virtual CPUs than this computer has. A library can come from a bigger computer, so the model
/// accepts such a definition and this check runs where one is created, edited or started.
pub fn cpus_fit(config: &boxcraft_model::Definition) -> Result<(), String> {
    cpus_within(config.cpus, cpu_count())
        .map_err(|why| format!("{why} Lower Virtual CPUs in Settings → Hardware (edit --cpus)."))
}

/// Why `cpus` is more than this computer has, without saying where to change it, for a value that is not a
/// machine's own such as the new-machine preference. The bound [`cpus_fit`] applies.
pub fn cpus_here(cpus: u16) -> Result<(), String> {
    cpus_within(cpus, cpu_count())
}

/// An unknown host count refuses nothing.
fn cpus_within(cpus: u16, host: Option<usize>) -> Result<(), String> {
    match host {
        Some(host) if usize::from(cpus) > host => {
            let (has, range) = if host == 1 {
                ("1 CPU".to_owned(), "1 virtual CPU".to_owned())
            } else {
                (format!("{host} CPUs"), format!("1–{host} virtual CPUs"))
            };
            Err(format!("This computer has {has}, so a machine here can have {range}, not {cpus}."))
        }
        _ => Ok(()),
    }
}

/// This computer's memory in MiB: all of it, and what the OS says programs can still be given without
/// swapping. A figure the OS does not report is absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub total_mib: Option<u64>,
    pub available_mib: Option<u64>,
}

/// One reading, taken now.
pub fn memory() -> Memory {
    #[cfg(target_os = "linux")]
    return std::fs::read_to_string("/proc/meminfo").map(|text| meminfo(&text)).unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    {
        use sysinfo::{MemoryRefreshKind, RefreshKind, System};
        let system =
            System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()));
        let mib = |bytes: u64| Some(bytes / (1024 * 1024)).filter(|&mib| mib > 0);
        Memory { total_mib: mib(system.total_memory()), available_mib: mib(system.available_memory()) }
    }
}

#[cfg(any(target_os = "linux", all(test, qemu_host)))]
fn meminfo(text: &str) -> Memory {
    let mib = |name: &str| {
        let rest = text.lines().find_map(|line| line.strip_prefix(name))?;
        Some(rest.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? / 1024)
    };
    Memory { total_mib: mib("MemTotal:"), available_mib: mib("MemAvailable:") }
}

/// Refuse more memory than this computer has. A library can come from a bigger computer, so the model
/// accepts such a definition and this check runs where one is created, edited or started.
pub fn memory_exists(config: &boxcraft_model::Definition) -> Result<(), String> {
    memory_here(config.memory_mib)
        .map_err(|why| format!("{why} Lower Memory in Settings → System (edit --memory-mib)."))
}

/// Why `memory_mib` is more than this computer has, without saying where to change it, for a value that is
/// not a machine's own such as the new-machine preference. The bound [`memory_exists`] applies.
pub fn memory_here(memory_mib: u32) -> Result<(), String> {
    memory_within(memory_mib, memory().total_mib)
}

/// An unknown total refuses nothing.
fn memory_within(memory_mib: u32, total: Option<u64>) -> Result<(), String> {
    match total {
        Some(total) if u64::from(memory_mib) > total => Err(format!(
            "This computer has {total} MiB of memory, so a machine here can have at most {total} MiB, not {memory_mib}."
        )),
        _ => Ok(()),
    }
}

/// Refuse a guest larger than the memory the host says it can hand out without swapping, unless the
/// machine allows it. An unknown figure refuses nothing.
#[cfg(qemu_host)]
pub(crate) fn memory_free(config: &boxcraft_model::Definition, available: Option<u64>) -> Result<(), String> {
    match available {
        Some(available) if !config.overcommit && u64::from(config.memory_mib) > available => Err(format!(
            "This machine is set to {} MiB of memory and this computer has {available} MiB available. Starting it could push the computer into swap or make the kernel stop programs. Lower the memory in Settings → System, close other programs, or allow starting without enough free memory there (edit --overcommit true).",
            config.memory_mib
        )),
        _ => Ok(()),
    }
}

#[test]
fn virtual_cpus_are_bound_by_the_host_count_when_it_is_known() {
    assert_eq!((cpus_within(8, Some(8)), cpus_within(1, Some(1)), cpus_within(1024, None)), (Ok(()), Ok(()), Ok(())));
    let refused = cpus_within(9, Some(8)).unwrap_err();
    assert!(refused.contains("has 8 CPUs") && refused.contains("1–8") && refused.contains("not 9"), "{refused}");
    assert!(cpus_within(2, Some(1)).unwrap_err().contains("has 1 CPU,"));
    // The probe is the bound every start uses.
    let host = cpu_count().and_then(|n| u16::try_from(n).ok()).filter(|&n| n < 1024);
    if let Some(host) = host {
        let config = |cpus| boxcraft_model::Definition { cpus, ..Default::default() };
        assert_eq!(cpus_fit(&config(host)), Ok(()));
        assert!(cpus_fit(&config(host + 1)).unwrap_err().contains(&format!("not {}", host + 1)));
    }
}

#[test]
fn memory_is_bound_by_what_the_host_has_when_it_is_known() {
    assert_eq!((memory_within(8192, Some(8192)), memory_within(16_777_216, None)), (Ok(()), Ok(())));
    let refused = memory_within(8193, Some(8192)).unwrap_err();
    assert!(refused.contains("has 8192 MiB") && refused.contains("not 8193"), "{refused}");
    // The probe is the bound every start uses, and a host never has more available than it has.
    let host = memory();
    if let (Some(total), Some(available)) = (host.total_mib, host.available_mib) {
        assert!(available <= total, "{host:?}");
    }
    if let Some(total) = host.total_mib.and_then(|mib| u32::try_from(mib).ok()).filter(|&mib| mib < 16_777_216) {
        let config = |memory_mib| boxcraft_model::Definition { memory_mib, ..Default::default() };
        assert_eq!(memory_exists(&config(total)), Ok(()));
        assert!(memory_exists(&config(total + 1)).unwrap_err().contains(&format!("has {total} MiB")));
    }
}

/// One pcap file in a machine's captures folder. Its contents are whatever the guest sent and received.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrafficCapture {
    pub name: String,
    pub bytes: u64,
    pub recording: bool,
}
/// A traffic capture stops by itself at this size.
pub const CAPTURE_LIMIT: u64 = 256 * 1024 * 1024;

/// The CPU flag of the host's virtualization extension when the kernel lets KVM guests use it, or why they cannot.
pub fn nested_virtualization() -> Result<&'static str, String> {
    let read = |module: &str| std::fs::read_to_string(format!("/sys/module/{module}/parameters/nested")).ok();
    nested_flag(read("kvm_intel").as_deref(), read("kvm_amd").as_deref())
}

fn nested_flag(intel: Option<&str>, amd: Option<&str>) -> Result<&'static str, String> {
    let (module, flag, value) = match (intel, amd) {
        (Some(value), _) => ("kvm_intel", "vmx", value),
        (None, Some(value)) => ("kvm_amd", "svm", value),
        _ => {
            return Err(
                "Nested virtualization needs the kvm_intel or kvm_amd kernel module, and neither is loaded.".into()
            );
        }
    };
    if matches!(value.trim(), "Y" | "1") {
        Ok(flag)
    } else {
        Err(format!("The host kernel has nested virtualization turned off. Reload {module} with nested=1 to allow it."))
    }
}

#[test]
fn nested_virtualization_follows_the_kernel_module_parameter() {
    assert_eq!(nested_flag(Some("Y\n"), None), Ok("vmx"));
    assert_eq!(nested_flag(None, Some("1\n")), Ok("svm"));
    assert!(nested_flag(Some("N\n"), None).unwrap_err().contains("kvm_intel"));
    assert!(nested_flag(None, Some("0\n")).unwrap_err().contains("kvm_amd"));
    assert!(nested_flag(None, None).unwrap_err().contains("neither"));
}

/// Explicit diagnostic only. Never maps RAM, attaches media or starts a vCPU.
pub fn check_vm_creation() -> Result<(), String> {
    platform::check_vm_creation()
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod platform {
    use super::Status;
    use kvm_ioctls::Kvm;

    fn open() -> Result<Kvm, String> {
        let kvm = Kvm::new().map_err(|error| {
            format!("Cannot open /dev/kvm ({error}). Check KVM availability and device permissions.")
        })?;
        let version = kvm.get_api_version();
        if version != 12 {
            return Err(format!("KVM API 12 required, got {version}"));
        }
        Ok(kvm)
    }

    pub fn probe() -> (&'static str, Status) {
        let status = match open() {
            Ok(kvm) => Status::Available { api_version: kvm.get_api_version(), max_vcpus: kvm.get_max_vcpus() },
            Err(reason) => Status::Unavailable { reason },
        };
        ("KVM", status)
    }

    pub fn check_vm_creation() -> Result<(), String> {
        open()?.create_vm().map(drop).map_err(|error| format!("KVM_CREATE_VM failed ({error})"))
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))
)))]
mod platform {
    use super::{OS, Status};

    pub fn probe() -> (&'static str, Status) {
        match OS {
            "windows" => ("Windows Hypervisor Platform", Status::Planned),
            "macos" => ("Virtualization.framework", Status::Planned),
            "freebsd" => ("bhyve", Status::Planned),
            _ => ("None", Status::Unsupported),
        }
    }

    pub fn check_vm_creation() -> Result<(), String> {
        Err(format!("VM creation check is unavailable on {OS}"))
    }
}

#[cfg(qemu_host)]
pub mod managed;

/// Whether QEMU can run this machine from a disk on this host, with the firmware the disk gets. Linux
/// always can. A Mac needs QEMU's system emulator for the machine's architecture, and Windows QEMU
/// with the Windows Hypervisor Platform. Every host needs qemu-img, and UEFI its firmware pair.
#[cfg(qemu_host)]
pub fn qemu_disk(config: &boxcraft_model::Definition) -> Result<boxcraft_model::Firmware, String> {
    use boxcraft_model::{Architecture, Firmware, firmware, tools};
    if cfg!(target_os = "linux") {
        return compatibility(config);
    }
    #[cfg(target_os = "windows")]
    windows::ready()?;
    #[cfg(target_os = "macos")]
    find_qemu_for(config)?;
    tools::find(tools::Tool::QemuImg).ok_or("QEMU's qemu-img was not found beside its system emulator")?;
    let uefi = || {
        // A Secure Boot build is not what a machine without the setting starts.
        let plain = boxcraft_model::SecureBoot::Off;
        let pairs = firmware::pairs_for(config.architecture)?;
        let found = pairs.iter().find(|pair| pair.secure == plain).map(|_| Firmware::Uefi);
        // The paths in the usual message are Linux's.
        found.ok_or_else(|| match cfg!(target_os = "windows") {
            true => format!(
                "QEMU for Windows installs UEFI code without the variables template a disk needs. Set {} and {} to a matching code and variables file, or use BIOS.",
                firmware::CODE_ENV,
                firmware::VARS_ENV
            ),
            false => firmware::missing(plain),
        })
    };
    match (config.architecture.resolved(), config.firmware) {
        (Architecture::Aarch64, Firmware::Auto | Firmware::Uefi) if cfg!(target_os = "macos") => uefi(),
        (Architecture::Aarch64, _) => Err("Arm64 guests start with UEFI firmware, on an Apple silicon Mac".into()),
        (Architecture::X86, Firmware::Uefi) => Err("32-bit guests currently need BIOS".into()),
        // QEMU for Windows installs UEFI code without its variables template, so Automatic is UEFI only where a pair exists.
        (Architecture::X86_64, Firmware::Auto) if cfg!(target_os = "windows") => Ok(uefi().unwrap_or(Firmware::Bios)),
        (_, Firmware::Auto | Firmware::Bios) => Ok(Firmware::Bios),
        (_, Firmware::Uefi) => uefi(),
    }
}

/// A flash drive argument for a firmware file the host owner installed, in that file's own format.
#[cfg(qemu_host)]
fn pflash(unit: u8, file: &std::path::Path, mode: &str) -> Result<String, String> {
    let (format, _) = boxcraft_model::firmware::image(file)
        .map_err(|e| format!("Cannot read UEFI firmware {} ({e})", file.display()))?;
    Ok(format!(
        "if=pflash,unit={unit},format={},{mode},file={}",
        format.name(),
        file.to_str().ok_or("Use UTF-8 paths")?.replace(',', ",,")
    ))
}

/// The pointer the console places exactly: a USB tablet. A legacy PC carries it on a UHCI controller, which
/// systems from before xHCI can drive. A guest with no USB driver keeps using the PS/2 mouse.
pub(crate) fn tablet(legacy: bool) -> [&'static str; 4] {
    [
        "-device",
        if legacy { "piix3-usb-uhci,id=pointer" } else { "qemu-xhci,id=pointer" },
        "-device",
        "usb-tablet,bus=pointer.0",
    ]
}

fn no_swtpm() -> String {
    if boxcraft_model::tools::sandboxed() {
        return "The TPM needs swtpm, which this Flatpak does not include and the sandbox cannot take from the system. Turn the TPM off in Settings, or use BoxCraft outside Flatpak.".into();
    }
    "The TPM needs swtpm, which was not found with BoxCraft or on PATH. Install the swtpm package, or turn the TPM off in Settings.".into()
}

/// QEMU cannot lock a file on the Flatpak document portal and refuses to open it, so a picked ISO
/// or floppy image is opened without locks: nothing then stops a second guest writing to the same image.
fn portal_lock(path: &str) -> &'static str {
    if boxcraft_model::tools::on_document_portal(path) { ",file.locking=off" } else { "" }
}

/// Whether this host can give a disk guest a TPM 2.0 device, with the reason when it cannot.
pub fn tpm_available() -> Result<(), String> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err(
            "BoxCraft provides a TPM on Linux x86-64 hosts only. Turn the TPM off to start this machine here.".into()
        );
    }
    swtpm()
}

/// Whether QEMU here gives a guest of this architecture a TPM 2.0 device at all, before swtpm is looked
/// for: any disk guest on Linux x86-64, and an Arm64 guest on an Apple silicon Mac.
pub fn tpm_offered(architecture: boxcraft_model::Architecture) -> Result<(), String> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        if architecture.resolved() != boxcraft_model::Architecture::Aarch64 {
            return Err(
                "On a Mac, BoxCraft provides a TPM to Arm64 guests only. Turn the TPM off to start this machine here."
                    .into(),
            );
        }
        return Ok(());
    }
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err(
            "BoxCraft provides a TPM on Linux x86-64 hosts only. Turn the TPM off to start this machine here.".into()
        );
    }
    Ok(())
}

/// Whether swtpm, which serves the TPM, is installed where BoxCraft looks for it.
pub fn swtpm() -> Result<(), String> {
    use boxcraft_model::tools::{Tool, find};
    find(Tool::Swtpm).map(drop).ok_or_else(|| {
        if cfg!(target_os = "macos") {
            "The TPM needs swtpm, which was not found with BoxCraft or in Homebrew. Install it with `brew install swtpm`, or turn the TPM off (edit --tpm false).".into()
        } else {
            no_swtpm()
        }
    })
}

/// Whether QEMU can give this machine a TPM 2.0 device here: [`tpm_offered`] and swtpm installed.
pub fn tpm_for(config: &boxcraft_model::Definition) -> Result<(), String> {
    tpm_offered(config.architecture)?;
    swtpm()
}

/// Whether this host can start a disk guest of this architecture with this Secure Boot setting, with the
/// reason when it cannot. Linux x86-64 does it for x86-64 guests, an Apple silicon Mac for Arm64 guests.
pub fn secure_boot_available(
    mode: boxcraft_model::SecureBoot,
    architecture: boxcraft_model::Architecture,
) -> Result<(), String> {
    if mode.is_off() {
        return Ok(());
    }
    let arm = architecture.resolved() == boxcraft_model::Architecture::Aarch64;
    let mac = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    let linux = cfg!(all(target_os = "linux", target_arch = "x86_64"));
    let here = (arm && mac) || (!arm && linux);
    if !here {
        return Err(NO_SECURE_BOOT.into());
    }
    boxcraft_model::firmware::pick_for(architecture, mode).map(drop)
}

/// Whether the variables template this machine's Secure Boot setting starts from holds Microsoft's keys:
/// `None` when Secure Boot is not enforcing or no such template is found here.
pub fn secure_boot_microsoft(config: &boxcraft_model::Definition) -> Option<bool> {
    if config.secure_boot != boxcraft_model::SecureBoot::Enforcing {
        return None;
    }
    let pair = boxcraft_model::firmware::pick_for(config.architecture, config.secure_boot).ok()?;
    Some(boxcraft_model::firmware::microsoft_keys(&pair.vars))
}

const NO_SECURE_BOOT: &str = "BoxCraft provides Secure Boot for a start from disk of an x86-64 guest on a Linux x86-64 host, and of an Arm64 guest on an Apple silicon Mac, only. Turn Secure Boot off in Settings to start this machine this way.";

/// Only a QEMU disk boot on Linux configures Secure Boot. Every other start refuses a machine that asks for it.
fn no_secure_boot(config: &boxcraft_model::Definition) -> Result<(), String> {
    if config.secure_boot.is_off() { Ok(()) } else { Err(NO_SECURE_BOOT.into()) }
}

/// Open the system tool that fixes the given unavailable reason. Nothing changes without the user.
pub fn open_hypervisor_setup(reason: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    return platform::open_hypervisor_setup(reason);
    #[cfg(not(target_os = "windows"))]
    Err(format!("Only Windows has Hyper-V setup to open ({reason})"))
}
