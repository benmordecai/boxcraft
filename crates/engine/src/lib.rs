//! Shared operations for interactive and headless clients.
mod existing;
mod export;
mod guest_tools;
pub mod install;
pub use existing::{Existing, ExistingKind, import_check, import_notes, inspect_existing};
pub use export::{ApplianceExport, ExportOptions, Exported, TPM_LOSS, export_notes, uefi_variables_note};
pub use guest_tools::{
    GuestTools, NetworkDriver, PACKAGES as GUEST_PACKAGES, SCOPE as GUEST_TOOLS_SCOPE, guest_tools, network_driver,
};
mod autosnap;
pub mod credits;
mod describe;
pub use describe::{Here, Place, Runner, Setting, describe, describe_for};
mod macos;
pub use macos::{
    MACOS, MACOS_DISK_GIB, MACOS_HOST, MACOS_LICENSE, MACOS_MIN_DISK_GIB, MACOS_SETUP_NOTE, MacAccount, RestoreImage,
    download_macos, is_macos, macos_download_size, macos_image, macos_refusal, suggest_macos, validate_mac_account,
};
mod media_library;
pub use media_library::{
    CatalogMatch, MediaInventory, MediaItem, MediaKind, MediaPlace, MediaRemoved, MediaTotals, MediaUse, TrashOutcome,
    TrashedFrom,
};
mod network;
mod organize;
pub(crate) use organize::now;
mod persistent;
mod preferences;
pub use preferences::{
    Closing, Confirmations, ConsoleInput, LibraryChoice, NewMachines, OnClose, PREFERENCES_DIR_ENV, PreferenceStore,
    Preferences, Updates as UpdatePreferences, default_library, library_choice,
};
mod raw;
pub use raw::{Refusal, rule_setting};
mod remote_display;
pub use boxcraft_model::RemoteDisplay;
mod setup;
mod shares;
pub use shares::shares_host;
mod snaptree;
pub use snaptree::{CurrentState, SnapshotNode, SnapshotRow, SnapshotTree, snapshot_listing};
mod startable;
mod storage;
mod support;
pub mod terminal;
pub use terminal::SerialTerminal;
mod wait;
pub use wait::{DisplayWait, DisplayWaited, MAX_DISPLAY_QUIET, MAX_DISPLAY_WAIT, default_display_threshold};
pub mod third_party;
pub use boxcraft_io::storage::{
    DeletedFolder, DiskLease, Engine as DiskEngine, SnapshotAction, is_automatic as is_automatic_snapshot,
};
pub use boxcraft_model::tools::bundled_drivers;
pub use boxcraft_model::{DataDisk, Disk, Forward, Share, Transport};
pub use persistent::AUTOSTART_DELAY;

/// Where guided Windows setup takes the VirtIO drivers from, as [`Manager::driver_disc`] found them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverDisc {
    /// The Windows 10 and 11 drivers this package carries, in this folder. A disc of them is made
    /// for each installation after every file is checked.
    Bundled(std::path::PathBuf),
    /// The whole pinned driver disc, downloaded into the library's Media folder.
    Pinned(std::path::PathBuf),
}

impl DriverDisc {
    /// What the CLI and MCP report: the folder or the disc, and which it is.
    pub fn describe(&self) -> String {
        match self {
            Self::Bundled(dir) => format!("bundled with BoxCraft: {}", dir.display()),
            Self::Pinned(disc) => disc.display().to_string(),
        }
    }
}
pub use setup::{SetupPlan, plan_install, plan_install_with};
use std::path::{Path, PathBuf};
pub use storage::{
    DiskRemoval, EngineChoice, EngineOffer, KeptDisk, RestoredDisk, disk_engines, keep_hyperv_disks, name_taken,
};
pub use support::SupportBundle;
use thiserror::Error;

pub use boxcraft_host::bridge::{Bridging, Uplink, UplinkKind, bridging};
pub use boxcraft_host::gpu_partition;
pub use boxcraft_host::{
    Activity, Console, Control, Device, Frame, GpuReadiness, GuestExec, GuestInfo, GuestKey, Host, LiveSession,
    NO_GUEST_AGENT, NOT_CHECKED_ON_HARDWARE, Notice, Passthrough, Paste, Readiness3d, RenderNode, SetupStep, Status,
    boot_desktop, boot_emulated, boot_with_devices, check_vm_creation, clipboard_text_limit, clipboard_text_too_large,
    compatibility, devices, emulates, find_qemu, gpu_readiness, hypervisor_qemu, live_compatibility,
    nested_virtualization, open_hypervisor_setup, readiness_3d, renderer, secure_boot_available, secure_boot_microsoft,
    swtpm, tpm_available, tpm_for, tpm_offered, typed_keys,
};
pub use boxcraft_host::{CAPTURE_LIMIT, TrafficCapture};
pub use boxcraft_host::{Memory as HostMemory, cpu_count as host_cpu_count, memory as host_memory};
pub use boxcraft_host::{PointerButton, PointerStep};
pub use boxcraft_io::catalog;
pub use boxcraft_io::guided;
pub use boxcraft_io::osinfo;
pub use boxcraft_io::{Appliance, Declared, inspect};
use boxcraft_model::Library;
pub use boxcraft_model::{
    Architecture, Clipboard, Clock, CpuModel, Definition, DiskController, DisplayAdapter, Firmware, GuestReset,
    Machine, MachineId, Network, NetworkCard, Processor, SecureBoot, Serial, Sort, agent_by_default, balloon_floor_mib,
    time_label, utc_label,
};

/// A Unix time in this computer's time zone with its offset, for the desktop. Stored times, names
/// and CLI output stay in UTC so they read the same on every host.
pub fn local_label(secs: u64) -> String {
    time_label(secs, &chrono::Local)
}
pub use storage::SECURE_BOOT_CHANGE;

const SECURE_BOOT_OWN_STEP: &str = "Changing Secure Boot on a machine with a disk replaces its UEFI variables file. Use the Secure Boot setting in Settings → Security, or edit --secure-boot with --replace-variables.";

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Storage(#[from] boxcraft_io::Error),
    #[error("No machine with ID {0}. Reload to see current definitions.")]
    Missing(MachineId),
    #[error("{0}")]
    ManagedDisk(String),
    /// A setting this computer cannot give a guest, which the definition's own limits allow.
    #[error("{0}")]
    Host(String),
}

impl Error {
    /// The member of the machine the refusal is about, such as `config.name` for a name another machine has. None
    /// when it is about no one setting.
    pub fn setting(&self) -> Option<&'static str> {
        match self {
            Self::Storage(boxcraft_io::Error::Invalid(invalid)) => rule_setting(invalid),
            _ => None,
        }
    }
}

pub struct Manager {
    path: PathBuf,
    library: Library,
}

/// The saved definition with only what a running guest lets change taken from `edited`: notes, group, favorite,
/// autostart and the close choice, which never reach a hypervisor. Saving those needs no disk lease, so the
/// desktop, the CLI and MCP change them while the guest runs and refuse the rest until it is powered off.
pub fn running_changes(saved: &Definition, edited: &Definition) -> Definition {
    Definition {
        notes: edited.notes.clone(),
        group: edited.group.clone(),
        favorite: edited.favorite,
        autostart: edited.autostart,
        keep_running_on_close: edited.keep_running_on_close,
        ..saved.clone()
    }
}

/// `edited` differs from `saved` only in what [`running_changes`] takes. The
/// clipboard is compared as saving keeps it, so ticking automatic sync with
/// no direction allowed, which saving drops, is not a change by itself.
pub fn only_running_changes(saved: &Definition, edited: &Definition) -> bool {
    let mut edited = edited.clone();
    edited.clipboard = edited.clipboard.normalized();
    running_changes(saved, &edited) == edited
}

impl Manager {
    pub fn open(path: Option<PathBuf>) -> Result<Self, Error> {
        let path = boxcraft_io::library_path(path)?;
        let library = boxcraft_io::load(&path)?;
        Ok(Self { path, library })
    }

    pub fn reload(&mut self) -> Result<(), Error> {
        self.library = boxcraft_io::load(&self.path)?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn machines(&self) -> &[Machine] {
        &self.library.machines
    }

    /// `wanted` when no machine has that name, else a free name made from it, such as "Lab 2".
    pub fn free_name(&self, wanted: &str) -> String {
        self.library.free_name(wanted)
    }

    /// Whether a machine already has this name, as the library compares names.
    pub fn has_name(&self, name: &str) -> bool {
        self.library.has_name(name)
    }

    pub fn get(&self, id: MachineId) -> Result<&Machine, Error> {
        self.machines().iter().find(|m| m.id == id).ok_or(Error::Missing(id))
    }

    pub fn create(&mut self, config: Definition) -> Result<MachineId, Error> {
        boxcraft_host::cpus_fit(&config).map_err(Error::Host)?;
        boxcraft_host::memory_exists(&config).map_err(Error::Host)?;
        firmware_change(None, &config).map_err(boxcraft_io::Error::from)?;
        if let Some((_, why)) = self.unstartable(None, None, &config) {
            return Err(Error::Host(why));
        }
        let id = MachineId::new_v4();
        let mut next = self.library.clone();
        next.machines.push(Machine {
            id,
            config,
            disk: None,
            forwards: Vec::new(),
            shares: Vec::new(),
            data_disks: Vec::new(),
            created: now(),
        });
        self.commit(next)?;
        Ok(id)
    }

    pub fn update(&mut self, id: MachineId, config: Definition) -> Result<(), Error> {
        let mut next = self.library.clone();
        let current = self.get(id)?;
        firmware_change(Some(&current.config), &config).map_err(boxcraft_io::Error::from)?;
        if current.disk.is_some() && current.config.secure_boot != config.secure_boot {
            return Err(Error::ManagedDisk(SECURE_BOOT_OWN_STEP.into()));
        }
        if let Some((_, why)) = self.unstartable(Some(id), Some(&current.config), &config) {
            return Err(Error::Host(why));
        }
        // A machine saved on a bigger computer keeps its count through other edits and is refused at start.
        if current.config.cpus != config.cpus {
            boxcraft_host::cpus_fit(&config).map_err(Error::Host)?;
        }
        // A machine saved on a bigger computer keeps its memory through other edits and is refused at start.
        if current.config.memory_mib != config.memory_mib {
            boxcraft_host::memory_exists(&config).map_err(Error::Host)?;
        }
        let _lease = if only_running_changes(&current.config, &config) { None } else { self.edit_guard(id)? };
        let machine = next.machines.iter_mut().find(|m| m.id == id).ok_or(Error::Missing(id))?;
        machine.config = config;
        self.commit(next)
    }

    /// Forget a definition. Its files are never touched: the result is the machine folder that
    /// stays beside the library, with its size, for the client to tell the user. None when the
    /// machine had no folder.
    pub fn remove(&mut self, id: MachineId) -> Result<Option<KeptDisk>, Error> {
        // Not a lease: removing needs neither the firmware nor the image, only that nothing uses the disk.
        let _held = self.removal_guard(id)?;
        // An interrupted CLI can leave the files of a stopped live session behind.
        self.end_live(id);
        // Before the definition goes, so the folder that stays says what it was and can become it again.
        self.keep_definition(id);
        let mut next = self.library.clone();
        next.machines.retain(|m| m.id != id);
        self.commit(next)?;
        Ok(self.kept(id))
    }

    fn commit(&mut self, mut next: Library) -> Result<(), Error> {
        // Retain only what saving writes: automatic sync with no direction is
        // omitted from the file, so keeping it here would make the next save
        // through this manager conflict with its own previous one.
        for machine in &mut next.machines {
            machine.config.clipboard = machine.config.clipboard.normalized();
        }
        // Another BoxCraft may have saved since this one read the library. Its change and this one are kept
        // when they touch different machines. Disk operations do not come through here and still refuse.
        for _ in 0..3 {
            match boxcraft_io::save(&self.path, &self.library, &next) {
                Err(boxcraft_io::Error::Conflict) => {
                    let fresh = boxcraft_io::load(&self.path)?;
                    next = rebase(&self.library, &next, &fresh).ok_or(boxcraft_io::Error::Conflict)?;
                    self.library = fresh;
                }
                result => {
                    result?;
                    self.library = next;
                    return Ok(());
                }
            }
        }
        Err(boxcraft_io::Error::Conflict.into())
    }
}

/// Refuse a new or edited definition whose architecture has no such firmware here. A machine saved that way
/// before this rule keeps its other settings editable until its architecture or firmware is changed.
fn firmware_change(saved: Option<&Definition>, next: &Definition) -> Result<(), boxcraft_model::Invalid> {
    if saved.is_some_and(|saved| (saved.architecture, saved.firmware) == (next.architecture, next.firmware)) {
        return Ok(());
    }
    next.check_firmware()
}

/// The change from `previous` to `next` applied to `fresh`, the library another writer saved meanwhile.
/// None when both changed the same machine, or when the change set a machine to what the stale copy already
/// had: nothing then says which machine it was for.
fn rebase(previous: &Library, next: &Library, fresh: &Library) -> Option<Library> {
    if previous == next {
        return None;
    }
    let find = |library: &Library, id| library.machines.iter().position(|m: &Machine| m.id == id);
    let mut merged = fresh.clone();
    for old in &previous.machines {
        let new = find(next, old.id).map(|at| &next.machines[at]);
        if new == Some(old) {
            continue;
        }
        let at = find(&merged, old.id).filter(|&at| merged.machines[at] == *old)?;
        match new {
            Some(new) => merged.machines[at] = new.clone(),
            None => drop(merged.machines.remove(at)),
        }
    }
    merged.machines.extend(next.machines.iter().filter(|m| find(previous, m.id).is_none()).cloned());
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_writer_keeps_both_changes_unless_they_touch_the_same_machine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let named = |name: &str| Definition { name: name.into(), ..Default::default() };
        let mut first = Manager::open(Some(path.clone())).unwrap();
        let a = first.create(named("A")).unwrap();
        // Both read the same library, then each saves its own change.
        let mut second = Manager::open(Some(path.clone())).unwrap();
        let b = first.create(named("B")).unwrap();
        let c = second.create(named("C")).unwrap();
        second.update(a, named("A2")).unwrap();
        first.remove(b).unwrap();
        let saved = Manager::open(Some(path)).unwrap();
        let names: Vec<_> = saved.machines().iter().map(|m| m.config.name.as_str()).collect();
        assert_eq!(names, ["A2", "C"]);
        assert_eq!(first.machines(), saved.machines());
        // The first writer still holds the old A, so its edit of A is refused and nothing is lost.
        second.update(a, named("A3")).unwrap();
        assert!(matches!(first.update(a, named("mine")), Err(Error::Storage(boxcraft_io::Error::Conflict))));
        assert_eq!(Manager::open(Some(first.path.clone())).unwrap().get(a).unwrap().config.name, "A3");
        let _ = c;
    }

    #[test]
    fn automatic_sync_with_no_direction_saves_twice_through_one_manager() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.json");
        let mut manager = Manager::open(Some(path.clone())).unwrap();
        let config = Definition {
            name: "A".into(),
            clipboard: Clipboard { automatic: true, ..Default::default() },
            ..Default::default()
        };
        let id = manager.create(config.clone()).unwrap();
        // The retained library matches the file, so editing again is no conflict.
        assert_eq!(manager.get(id).unwrap().config.clipboard, Clipboard::default());
        manager.update(id, Definition { name: "A2".into(), ..config.clone() }).unwrap();
        manager.update(id, Definition { name: "A3".into(), ..config }).unwrap();
        assert_eq!(Manager::open(Some(path)).unwrap().get(id).unwrap().config.name, "A3");
    }
}
