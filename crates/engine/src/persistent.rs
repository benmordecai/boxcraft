//! Persistent guests share a lifecycle between the desktop and CLI.
use super::{Control, Frame, LiveSession, MachineId, Manager, Passthrough};
use std::path::Path;

impl Manager {
    /// Start from disk with the console the desktop draws. Other callers keep `start`, which on a Mac
    /// leaves the guest running detached with no window, or `start_foreground` on Windows.
    pub fn start_desktop(
        &self,
        id: MachineId,
        iso: Option<&Path>,
        devices: &Passthrough,
    ) -> Result<LiveSession, String> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if self.native_disk(id) {
            return self.apple_start(id, iso, devices, true);
        }
        #[cfg(target_os = "windows")]
        if self.native_disk(id) {
            return self.start_hyperv(id, iso, devices, true);
        }
        self.start(id, iso, devices)
    }

    /// The disk belongs to the host's own engine, Apple's framework or Hyper-V, and not to QEMU.
    // Hosts without a QEMU or native engine (Linux aarch64, FreeBSD) never ask.
    #[cfg(any(qemu_host, target_os = "windows"))]
    pub(crate) fn native_disk(&self, id: MachineId) -> bool {
        self.disk_engine(id).is_some_and(|engine| engine != crate::DiskEngine::Qemu)
    }

    /// Whether a start from this machine's disk gives the guest its serial port here, and if not, why. Only QEMU
    /// has one, for the disks it runs on Linux x86-64 and on an Apple silicon Mac.
    pub fn serial_port(&self, id: MachineId) -> Result<(), String> {
        self.qemu_disk_feature(id, "A serial port is")
    }

    /// Whether this machine can have data disks here, and if not, why. Only QEMU attaches them, for the disks it
    /// runs on Linux x86-64 and on an Apple silicon Mac.
    pub fn data_disks(&self, id: MachineId) -> Result<(), String> {
        self.qemu_disk_feature(id, "Data disks are")
    }

    /// Whether this machine has a floppy drive here, and if not, why. QEMU gives one to the PC board of an x86
    /// machine whose disk it runs on Linux x86-64 or on an Apple silicon Mac. The Arm board has no floppy controller.
    pub fn floppy_drive(&self, id: MachineId) -> Result<(), String> {
        self.qemu_disk_feature(id, "A floppy drive is")?;
        let arm =
            self.get(id).map_err(|e| e.to_string())?.config.architecture.resolved() == crate::Architecture::Aarch64;
        if arm {
            return Err("A floppy drive needs an x86 or x86-64 machine. The Arm board has no floppy controller.".into());
        }
        Ok(())
    }

    /// Whether this computer keeps a disc in this machine's optical drive between starts, and if not, why. Only a
    /// start from a disk QEMU runs inserts it.
    pub fn kept_disc(&self, id: MachineId) -> Result<(), String> {
        self.qemu_disk_feature(id, "Keeping a disc in the optical drive is")
    }

    /// A feature QEMU gives the disk guests it runs on Linux x86-64 and on an Apple silicon Mac, and the host's own
    /// engines do not. `subject` starts the reason, as "Data disks are".
    pub(crate) fn qemu_disk_feature(&self, id: MachineId, subject: &str) -> Result<(), String> {
        const HOST: bool = cfg!(any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "macos", target_arch = "aarch64")
        ));
        if HOST && self.runs_on_qemu(id) {
            return Ok(());
        }
        Err(match self.disk_engine(id) {
            Some(crate::DiskEngine::Apple) => format!(
                "{subject} offered only for a disk QEMU runs, such as one made with boxcraft-cli. Apple's Virtualization framework runs this machine's disk."
            ),
            Some(crate::DiskEngine::HyperV) => {
                format!("{subject} offered only for a disk QEMU runs. Hyper-V runs this machine's disk.")
            }
            _ if HOST => format!(
                "{subject} offered only for a disk QEMU runs. This machine has no disk yet, and a disk made here belongs to Apple's Virtualization framework. Create its disk with boxcraft-cli instead."
            ),
            _ => format!("{subject} offered for QEMU disk guests on Linux x86-64 and on an Apple silicon Mac."),
        })
    }
}

/// Live ISO sessions that QEMU runs headless, for the CLI and for Reconnect in the desktop.
#[cfg(qemu_host)]
mod headless {
    use super::{LiveSession, MachineId, Manager, Passthrough, Path};
    use boxcraft_host::managed::Instance;

    impl Manager {
        // A CLI live boot keeps its session beside the machine folder, which only a disk creates.
        pub(super) fn live_dir(&self, id: MachineId) -> Result<std::path::PathBuf, String> {
            Ok(self.disk_dir(id)?.with_file_name(format!("{id}.live")))
        }
        pub(super) fn live_instance(&self, id: MachineId) -> Option<Instance> {
            Instance::load(&self.live_dir(id).ok()?, id).ok().filter(Instance::running)
        }
        /// Boot a disposable ISO with no window, for the CLI. Capture, named keys, power requests and the
        /// desktop console reach it by machine ID until it stops. `emulator` selects software emulation.
        pub fn live(
            &self,
            id: MachineId,
            iso: &Path,
            devices: &Passthrough,
            emulator: Option<&Path>,
        ) -> Result<LiveSession, String> {
            if self.is_running(id) {
                return Err("This machine is running. Reconnect to it instead.".into());
            }
            let config = &self.get(id).map_err(|e| e.to_string())?.config;
            // Apple guests run in their own helper. Only QEMU runs headless on a Mac: an x86 machine under
            // emulation, or an Arm64 machine on the hypervisor once QEMU is installed in a standard place.
            #[cfg(target_os = "macos")]
            let found = match emulator {
                None if boxcraft_host::emulates(config) || boxcraft_host::hypervisor_qemu(config) => {
                    Some(boxcraft_host::find_qemu_for(config)?)
                }
                None => return boxcraft_host::boot_with_devices(config, iso, devices),
                Some(_) => None,
            };
            #[cfg(target_os = "macos")]
            let emulator = emulator.or(found.as_deref());
            // Hyper-V runs the guest, in its own window, when QEMU cannot.
            #[cfg(target_os = "windows")]
            if emulator.is_none() && boxcraft_host::qemu_engine().is_err() {
                return boxcraft_host::boot_with_devices(config, iso, devices);
            }
            let dir = self.live_dir(id)?;
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700)
                .create(&dir)
                .map_err(|e| e.to_string())?;
            #[cfg(windows)]
            std::fs::create_dir_all(dir.parent().unwrap_or(&dir))
                .and_then(|()| boxcraft_host::private_dir(&dir))
                .map_err(|e| e.to_string())?;
            // The parent may be new. Check again that it is private before QEMU listens there.
            self.live_dir(id)?;
            let session = boxcraft_host::boot_headless(config, iso, devices, emulator, id, &dir);
            if session.is_err() {
                self.end_live(id);
            }
            session
        }
        /// Remove the files of a finished live session. A running one is left alone.
        pub fn end_live(&self, id: MachineId) {
            if let Ok(dir) = self.live_dir(id)
                && !Instance::load(&dir, id).is_ok_and(|run| run.running())
            {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

/// QEMU guests: disk machines, and live sessions another client can reach. On a Mac and on Windows
/// a disk of the host's own engine is started by that engine and has no QEMU session.
#[cfg(qemu_host)]
mod qemu {
    use super::{Control, LiveSession, MachineId, Manager, Passthrough, Path};
    use crate::{Architecture, Firmware, guided};
    use boxcraft_host::managed::{self, Boot, Instance, Setup};
    use boxcraft_io::storage;

    #[cfg(not(target_os = "linux"))]
    const NO_CAPTURE: &str = "Capturing guest traffic requires a Linux x86-64 host.";
    const LINUX_ONLY: &str = "BoxCraft offers this on Linux x86-64 hosts only. On Windows and macOS, use the console of a running guest in the desktop.";
    const SUSPENDED: &str = "suspended";
    const SUSPENDED_FIRST: &str =
        "This machine is suspended. Start it to resume it, or discard its saved state, before changing it.";
    const NATIVE_SUSPEND: &str = "Suspend to disk is available for QEMU disk guests only so far. A guest of Apple's Virtualization framework or of Hyper-V can be paused or shut down.";

    fn check_guided_disk(recipe: &guided::Recipe, disk_gib: u32) -> Result<(), String> {
        if disk_gib < recipe.disk_gib { Err(recipe.requirements()) } else { Ok(()) }
    }

    #[cfg(test)]
    #[test]
    fn debian_arm64_refuses_eight_gib_before_guided_setup() {
        let recipe = guided::RECIPES.iter().find(|r| r.image == "debian-arm").unwrap();
        let refusal = check_guided_disk(recipe, 8).expect_err("8 GiB cannot fit the ARM64 partition layout");
        assert!(refusal.contains("9 GiB disk or larger"), "{refusal}");
        assert!(check_guided_disk(recipe, 9).is_ok());
    }

    impl Manager {
        pub(crate) fn instance(&self, id: MachineId) -> Result<Instance, String> {
            if let Some(live) = self.live_instance(id) {
                return Ok(live);
            }
            if self.native_disk(id) {
                return Err("No live QEMU session is running for this machine. Start one with boxcraft-cli live, or use the guest's console in the desktop.".into());
            }
            if self.get(id).map_err(|err| err.to_string())?.disk.is_none() {
                return Err("No disk attached".into());
            }
            Instance::load(&self.disk_dir(id)?, id)
        }
        /// An Apple or Hyper-V disk is in use while its guest holds the lock on its identity file. A Hyper-V
        /// disk is also in use while the guest BoxCraft left running in Hyper-V has it.
        fn native_running(&self, id: MachineId) -> Result<bool, String> {
            #[cfg(target_os = "macos")]
            return storage::apple_disk_busy(&self.path, id).map_err(|e| e.to_string());
            #[cfg(target_os = "windows")]
            return Ok(
                storage::disk_busy(&self.path, id).map_err(|e| e.to_string())? || self.hyperv_background(id).is_some()
            );
            #[cfg(target_os = "linux")]
            Err(format!("Machine {id} has no native disk"))
        }
        /// The disk of a Hyper-V guest BoxCraft left running, and what Hyper-V says about it. Only a machine whose
        /// disk folder has the marker is asked about, and none while a session holds the disk's lock. A guest
        /// found off has its VM removed here; its disk stays.
        #[cfg(target_os = "windows")]
        pub(crate) fn hyperv_background(
            &self,
            id: MachineId,
        ) -> Option<(std::path::PathBuf, boxcraft_host::hyperv_vm::State)> {
            use boxcraft_host::hyperv_vm;
            if !self.native_disk(id) || storage::disk_busy(&self.path, id).unwrap_or(true) {
                return None;
            }
            let image = self.disk_dir(id).ok()?.join(storage::HYPERV_IMAGE);
            if !hyperv_vm::marker(&image).exists() {
                return None;
            }
            match hyperv_vm::query(&image) {
                Ok(state) if state.holds_disk() => Some((image, state)),
                Ok(_) => {
                    let _ = hyperv_vm::remove(&image);
                    None
                }
                // Hyper-V did not answer. The disk counts as in use rather than be risked.
                Err(_) => Some((image, hyperv_vm::State::Changing)),
            }
        }
        /// The machine folder of a running Apple disk guest, where a detached one keeps its control socket.
        #[cfg(target_os = "macos")]
        fn apple_guest(&self, id: MachineId) -> Option<std::path::PathBuf> {
            let busy = self.native_disk(id) && self.live_instance(id).is_none() && self.native_running(id).ok()?;
            self.disk_dir(id).ok().filter(|_| busy)
        }
        pub fn activity(&self, id: MachineId) -> Result<crate::Activity, String> {
            self.instance(id)?.activity()
        }
        /// Set a running guest's memory target through its balloon. Returns the MiB the guest holds right after.
        pub fn set_memory(&self, id: MachineId, mib: u32) -> Result<u64, String> {
            self.instance(id)?.set_memory(mib)
        }
        /// A read-only display connection leaves the interactive console in place.
        pub fn capture(&self, id: MachineId) -> Result<super::Frame, String> {
            #[cfg(target_os = "macos")]
            if let Some(dir) = self.apple_guest(id) {
                return boxcraft_host::vz::capture(&dir);
            }
            #[cfg(target_os = "windows")]
            if let Some((image, _)) = self.hyperv_background(id) {
                return boxcraft_host::hyperv_vm::screenshot(&image);
            }
            self.instance(id)?.capture()
        }
        /// Recent start, stop and failure lines with QEMU's startup messages. No host paths outside the machine folder.
        pub fn launch_log(&self, id: MachineId) -> Result<String, String> {
            if self.get(id).map_err(|err| err.to_string())?.disk.is_none() {
                return Err("No disk attached".into());
            }
            managed::log::read(&self.disk_dir(id)?, id)
        }
        /// The end of what the guest wrote to its serial port, without terminal control characters.
        /// It can hold anything the guest printed, including secrets.
        pub fn serial_log(&self, id: MachineId) -> Result<String, String> {
            let machine = self.get(id).map_err(|err| err.to_string())?;
            if machine.disk.is_none() {
                return Err("No disk attached".into());
            }
            self.serial_port(id)?;
            let text = managed::serial::read(&self.disk_dir(id)?)?;
            if text.is_empty() && machine.config.serial == crate::Serial::Off {
                return Err(
                    "No serial log. Set this machine's serial port to Log file or Socket, then start it from disk."
                        .into(),
                );
            }
            Ok(text)
        }
        /// Connect to a running guest's serial socket, as the only client until the connection is dropped.
        /// Refused while another program holds it. `wake` runs whenever the guest writes.
        pub fn serial_terminal(
            &self,
            id: MachineId,
            wake: impl Fn() + Send + 'static,
        ) -> Result<crate::SerialTerminal, String> {
            let instance = self.serial_instance(id)?;
            let mut port = instance.serial_terminal(wake)?;
            // Connected first, so nothing the guest writes falls between the log and the socket. The log's
            // helper copies in blocks, so give it a moment, then drop what both delivered.
            std::thread::sleep(std::time::Duration::from_millis(150));
            let earlier = managed::serial::read_raw(&self.disk_dir(id)?).unwrap_or_default();
            let (live, _) = port.take();
            Ok(crate::SerialTerminal { port, earlier: crate::terminal::join_history(earlier, &live) })
        }
        /// Type `text` on a running guest's serial port and return the lines it writes back within `wait`.
        /// Refused while another program holds the socket.
        pub fn serial_send(&self, id: MachineId, text: &str, wait: std::time::Duration) -> Result<Vec<String>, String> {
            let instance = self.serial_instance(id)?;
            Ok(crate::terminal::plain_lines(&instance.serial_send(text.as_bytes(), wait)?))
        }
        fn serial_instance(&self, id: MachineId) -> Result<Instance, String> {
            self.serial_socket(id)?;
            let instance = self.instance(id)?;
            if !instance.running() {
                return Err("Start this machine from disk first. Its serial port exists only while it runs.".into());
            }
            Ok(instance)
        }
        /// The private socket a local tool connects to while a guest with a socket serial port runs.
        pub fn serial_socket(&self, id: MachineId) -> Result<std::path::PathBuf, String> {
            let machine = self.get(id).map_err(|err| err.to_string())?;
            if machine.disk.is_none() || machine.config.serial != crate::Serial::Socket {
                return Err("Set this machine's serial port to Socket and start it from disk.".into());
            }
            self.serial_port(id)?;
            Ok(managed::serial::socket(&self.disk_dir(id)?))
        }
        /// The machine folder of a disk guest and its session, which may have ended.
        #[cfg(target_os = "linux")]
        fn capture_home(&self, id: MachineId) -> Result<(std::path::PathBuf, Option<Instance>), String> {
            if self.get(id).map_err(|err| err.to_string())?.disk.is_none() {
                return Err("No disk attached".into());
            }
            let dir = self.disk_dir(id)?;
            let run = Instance::load(&dir, id).ok().filter(Instance::running);
            Ok((dir, run))
        }
        #[cfg(not(target_os = "linux"))]
        pub fn captures_dir(&self, _: MachineId) -> Result<std::path::PathBuf, String> {
            Err(NO_CAPTURE.into())
        }
        #[cfg(not(target_os = "linux"))]
        pub fn captures(&self, _: MachineId) -> Result<Vec<crate::TrafficCapture>, String> {
            Err(NO_CAPTURE.into())
        }
        #[cfg(not(target_os = "linux"))]
        pub fn capture_traffic(&self, _: MachineId, _: bool) -> Result<Vec<crate::TrafficCapture>, String> {
            Err(NO_CAPTURE.into())
        }
        #[cfg(not(target_os = "linux"))]
        pub fn delete_capture(&self, _: MachineId, _: &str) -> Result<(), String> {
            Err(NO_CAPTURE.into())
        }
        /// Where this machine's captures are kept. The folder exists once a capture has started.
        #[cfg(target_os = "linux")]
        pub fn captures_dir(&self, id: MachineId) -> Result<std::path::PathBuf, String> {
            Ok(self.capture_home(id)?.0.join(managed::capture::DIR))
        }
        /// Recorded network traffic of this machine, oldest first. The files can hold passwords,
        /// cookies and personal data the guest sent or received without encryption.
        #[cfg(target_os = "linux")]
        pub fn captures(&self, id: MachineId) -> Result<Vec<crate::TrafficCapture>, String> {
            let (dir, run) = self.capture_home(id)?;
            managed::capture::list(&dir, run.is_some())
        }
        /// Start or stop recording a running disk guest's network traffic into a new pcap file in
        /// its private folder. A capture ends by itself at `CAPTURE_LIMIT` or when the guest stops.
        #[cfg(target_os = "linux")]
        pub fn capture_traffic(&self, id: MachineId, start: bool) -> Result<Vec<crate::TrafficCapture>, String> {
            let (dir, run) = self.capture_home(id)?;
            let run = run.ok_or("Start this machine from disk before capturing its traffic")?;
            if start {
                storage::free_space(&dir, crate::CAPTURE_LIMIT + (1 << 30)).map_err(|e| e.to_string())?;
                run.capture_start()?;
            } else {
                run.capture_stop()?;
            }
            self.captures(id)
        }
        #[cfg(target_os = "linux")]
        pub fn delete_capture(&self, id: MachineId, name: &str) -> Result<(), String> {
            let (dir, run) = self.capture_home(id)?;
            managed::capture::delete(&dir, name, run.is_some())
        }
        pub fn is_running(&self, id: MachineId) -> bool {
            self.instance(id).is_ok_and(|r| r.running())
                || (self.native_disk(id) && self.native_running(id) == Ok(true))
        }
        pub fn machine_state(&self, id: MachineId) -> Result<String, String> {
            if let Some(live) = self.live_instance(id) {
                return live.state();
            }
            if self.native_disk(id) {
                #[cfg(target_os = "windows")]
                if let Some((_, state)) = self.hyperv_background(id) {
                    return Ok(state.label().into());
                }
                let running = self.native_running(id)?;
                // Only a detached Apple guest says whether it is paused. One in the desktop's console counts as running.
                #[cfg(target_os = "macos")]
                if running && self.disk_dir(id).is_ok_and(|dir| boxcraft_host::vz::paused(&dir) == Ok(true)) {
                    return Ok("paused".into());
                }
                return Ok(if running { "running" } else { "off" }.into());
            }
            if !self.disk_dir(id)?.join("runtime.json").try_exists().map_err(|e| e.to_string())? {
                return Ok("off".into());
            }
            let state = self.instance(id)?.state()?;
            // A saved state exists only while its QEMU is gone, however that QEMU ended.
            let stopped = matches!(state.as_str(), "off" | "interrupted");
            Ok(if stopped && self.is_suspended(id) { SUSPENDED.into() } else { state })
        }
        /// A QEMU disk guest whose memory and devices wait in its folder. The next start resumes it.
        pub fn is_suspended(&self, id: MachineId) -> bool {
            !self.native_disk(id)
                && self.get(id).is_ok_and(|machine| machine.disk.is_some())
                && self.disk_dir(id).is_ok_and(|dir| managed::suspend::saved(&dir))
        }
        /// Save a running QEMU disk guest's memory and devices to its folder and stop it. The next start
        /// from disk resumes it there. A failure before the state is complete leaves the guest running.
        pub fn suspend(&self, id: MachineId) -> Result<(), String> {
            if self.live_instance(id).is_some() {
                return Err("A live session has no disk to resume from, so it cannot be suspended to disk.".into());
            }
            if self.native_disk(id) {
                return Err(NATIVE_SUSPEND.into());
            }
            let machine = self.get(id).map_err(|e| e.to_string())?;
            let run = self.instance(id)?;
            if !run.running() {
                return Err("This machine is not running, so there is nothing to suspend.".into());
            }
            // The state holds the guest's memory and a little more for its devices.
            let needed = (u64::from(machine.config.memory_mib) << 20).saturating_add(1 << 30);
            storage::free_space(&self.disk_dir(id)?, needed).map_err(|e| e.to_string())?;
            run.suspend()?;
            // QEMU has closed the disk. Remember what it left, so a resume refuses a disk changed since.
            // Without this the state still resumes, guarded by the checks of each disk operation.
            if let Ok(lease) = self.lease(id) {
                let files = managed::suspend::written(&lease.image, &lease.data, lease.efi.as_ref());
                if let Err(error) = managed::suspend::seal(&lease.dir, &files) {
                    managed::log::record(&lease.dir, &[], &format!("The suspended disk was not recorded. {error}"));
                }
            }
            Ok(())
        }
        /// Delete a suspended guest's saved state. Its disk stays as it was when the guest was suspended,
        /// so the next start boots as after a power cut and unsaved guest work is lost.
        pub fn discard_suspend(&self, id: MachineId) -> Result<(), String> {
            if !self.is_suspended(id) || self.is_running(id) {
                return Err(managed::suspend::NOT_SUSPENDED.into());
            }
            // The lease keeps a start from resuming the state while it is deleted.
            let lease = self.lease(id)?;
            managed::suspend::discard(&lease.dir)?;
            managed::log::record(&lease.dir, &[], "Saved state discarded.");
            Ok(())
        }
        /// Refuse to change a suspended guest's disk or hardware under its saved memory.
        pub(crate) fn not_suspended(&self, id: MachineId) -> Result<(), String> {
            if self.is_suspended(id) { Err(SUSPENDED_FIRST.into()) } else { Ok(()) }
        }
        /// A running QEMU session whose console a client can open, or a Hyper-V disk guest BoxCraft left
        /// running. An Apple guest that runs detached has a control channel and no console to open.
        pub fn can_reconnect(&self, id: MachineId) -> bool {
            #[cfg(target_os = "windows")]
            if self.hyperv_background(id).is_some() {
                return true;
            }
            self.instance(id).is_ok_and(|run| run.running())
        }
        pub fn reconnect(&self, id: MachineId) -> Result<LiveSession, String> {
            #[cfg(target_os = "windows")]
            if let Some((image, _)) = self.hyperv_background(id) {
                let nat = self.get(id).map_err(|e| e.to_string())?.config.network == crate::Network::Nat;
                return boxcraft_host::reconnect_hyperv(&image, nat);
            }
            self.instance(id)?.attach()
        }
        /// Press one key, alone or with modifiers held. Ctrl+Alt+Delete needs `confirm`.
        pub fn send_key(&self, id: MachineId, key: &crate::GuestKey, confirm: bool) -> Result<(), String> {
            if key.needs_confirmation() && !confirm {
                return Err("Ctrl+Alt+Del can restart a guest. Get approval and confirm before sending.".into());
            }
            #[cfg(target_os = "macos")]
            if let Some(dir) = self.apple_guest(id) {
                return boxcraft_host::vz::send_key(&dir, key);
            }
            self.instance(id)?.send_key(key)
        }
        /// Type text into a running background guest as key presses on a US keyboard. Nothing is typed
        /// when the text holds a character that keyboard lacks. Returns how many characters went out.
        pub fn type_text(&self, id: MachineId, text: &str) -> Result<usize, String> {
            #[cfg(target_os = "macos")]
            if let Some(dir) = self.apple_guest(id) {
                // The same refusals and wording as for a QEMU guest, before the first key.
                let count = boxcraft_host::typed_qcodes(text)?.len();
                if boxcraft_host::vz::paused(&dir)? {
                    return Err("Guest input requires a running VM".into());
                }
                for (key, down) in boxcraft_host::typed_keys(text)? {
                    boxcraft_host::vz::control(&dir, Control::Key(key, down))?;
                }
                return Ok(count);
            }
            self.instance(id)?.type_text(text)
        }
        /// Press a pointer button one to three times at a pixel of the guest display, as a full-size
        /// screenshot shows it.
        pub fn click(
            &self,
            id: MachineId,
            x: u16,
            y: u16,
            button: crate::PointerButton,
            count: u8,
        ) -> Result<(), String> {
            self.pointer(id, &boxcraft_host::pointer::click(x, y, button, count)?)
        }
        /// Press the primary button at one pixel, move to another and release there.
        pub fn drag(&self, id: MachineId, from: (u16, u16), to: (u16, u16)) -> Result<(), String> {
            self.pointer(id, &boxcraft_host::pointer::drag(from, to)?)
        }
        /// Turn the wheel over a pixel: `notches` down when positive, up when negative.
        pub fn scroll(&self, id: MachineId, x: u16, y: u16, notches: i32) -> Result<(), String> {
            self.pointer(id, &boxcraft_host::pointer::scroll(x, y, notches)?)
        }
        fn pointer(&self, id: MachineId, steps: &[crate::PointerStep]) -> Result<(), String> {
            #[cfg(target_os = "macos")]
            if let Some(dir) = self.apple_guest(id) {
                return boxcraft_host::vz::pointer(&dir, steps);
            }
            // QEMU takes a position as a share of the display, so the display's size is read first.
            let frame = self.capture(id)?;
            self.instance(id)?.pointer(steps, frame.width, frame.height)
        }
        pub fn control(&self, id: MachineId, action: Control) -> Result<(), String> {
            #[cfg(target_os = "macos")]
            if let Some(dir) = self.apple_guest(id) {
                return boxcraft_host::vz::control(&dir, action);
            }
            #[cfg(target_os = "windows")]
            if let Some((image, _)) = self.hyperv_background(id) {
                return boxcraft_host::hyperv_vm::control(&image, action);
            }
            // Cutting the power of a suspended guest is dropping its saved memory.
            if action == Control::PowerOff && self.is_suspended(id) && !self.is_running(id) {
                return self.discard_suspend(id);
            }
            self.instance(id)?.control(action)
        }
        /// Change the packet delay of a running disk guest for this session. 0 removes it.
        /// The saved setting is untouched and applies again at the next start.
        pub fn network_delay(&self, id: MachineId, ms: u16) -> Result<(), String> {
            if ms > crate::Definition::MAX_NETWORK_DELAY_MS {
                return Err(boxcraft_model::Invalid::NetworkDelay.to_string());
            }
            self.instance(id)?.network_delay(ms)
        }
        /// Whether the running guest has a floppy drive whose disk can be changed.
        pub fn has_floppy_drive(&self, id: MachineId) -> bool {
            self.instance(id).is_ok_and(|run| run.floppy && run.running())
        }
        /// Put the saved change into the drive of a guest that is running with one. False when nothing runs with a drive.
        pub(crate) fn swap_floppy(&self, id: MachineId, floppy: Option<(&Path, bool)>) -> Result<bool, String> {
            match self.instance(id) {
                Ok(run) if run.floppy && run.running() => {
                    run.change_floppy(floppy)?;
                    // A later start would put the saved floppy in the drive, not the one this session began with.
                    if let Ok(dir) = self.disk_dir(id) {
                        managed::suspend::block(&dir, "its floppy disk was changed while it ran");
                    }
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        #[cfg(target_os = "linux")]
        pub(crate) fn live_snapshots(&self, id: MachineId) -> Result<Vec<(String, bool)>, String> {
            let run = self.instance(id)?;
            // Only the system disk is captured, so an unfinished install is not.
            if run.guided {
                return Err("Snapshots are unavailable during guided setup. Wait for it to finish.".into());
            }
            run.snapshots()
        }
        #[cfg(target_os = "linux")]
        pub(crate) fn live_snapshot(
            &self,
            id: MachineId,
            name: &str,
            action: crate::SnapshotAction,
        ) -> Result<(), String> {
            use crate::SnapshotAction::{Create, Delete, Restore};
            storage::validate_name(name).map_err(|e| e.to_string())?;
            // QEMU saves the system disk with memory, not the UEFI variables file a powered-off
            // snapshot keeps beside it.
            if self.get(id).map_err(|e| e.to_string())?.disk.as_ref().is_none_or(|d| d.firmware != Firmware::Bios) {
                return Err("Power off this UEFI guest to take, restore or delete a snapshot. A running UEFI guest's snapshots cannot keep its UEFI variables yet.".into());
            }
            let existing = self.live_snapshots(id)?;
            let command = match (action, existing.iter().find(|(n, _)| n == name)) {
                (Create, Some(_)) => return Err("A snapshot with this name already exists".into()),
                (Create, None) if existing.len() >= storage::MAX_SNAPSHOTS => {
                    return Err("Snapshot limit reached".into());
                }
                (Create, None) => "snapshot-save",
                (_, None) => return Err("Snapshot not found".into()),
                (Restore, Some((_, false))) => {
                    return Err("This snapshot holds the disk only. Power off the guest to restore it.".into());
                }
                (Restore, _) => "snapshot-load",
                (Delete, _) => "snapshot-delete",
            };
            let run = self.instance(id)?;
            let names = existing.into_iter().map(|(name, _)| name).collect();
            let result =
                crate::snaptree::recorded(&self.disk_dir(id)?, names, name, action, || run.snapshot_job(command, name));
            if let (Restore, Err(error)) = (action, &result) {
                // A failed load can leave old memory on a rolled-back disk. Never let that guest write.
                let stopped = if run.quit().is_ok() { "was powered off" } else { "must be powered off" };
                return Err(format!(
                    "Restore failed and the guest {stopped} to protect its disk. Restore the snapshot again while it is off to get the saved disk without memory. {error}"
                ));
            }
            result
        }
        /// Copies one host file of up to 64 MiB to a new path in a running guest.
        /// The guest must run qemu-guest-agent. Returns the bytes sent.
        pub fn send_file(&self, id: MachineId, source: &Path, guest_path: &str) -> Result<u64, String> {
            self.instance(id)?.send_file(source, guest_path)
        }
        /// What the guest agent reports. An answer means qemu-guest-agent runs in the guest.
        pub fn guest_info(&self, id: MachineId) -> Result<crate::GuestInfo, String> {
            self.instance(id)?.guest_info()
        }
        /// Copies one guest file of up to 64 MiB to a new host path. Returns the bytes copied.
        pub fn fetch_file(&self, id: MachineId, guest_path: &str, dest: &Path) -> Result<u64, String> {
            self.instance(id)?.fetch_file(guest_path, dest)
        }
        /// Runs one command as the guest agent's user, usually root. Local callers only.
        pub fn guest_exec(&self, id: MachineId, command: &[String]) -> Result<crate::GuestExec, String> {
            self.instance(id)?.guest_exec(command)
        }
        /// Sets a running guest's clock from this computer's through qemu-guest-agent. BoxCraft cannot see the
        /// host sleep, so call it after a resume from pause or after the host wakes.
        pub fn sync_time(&self, id: MachineId) -> Result<(), String> {
            self.instance(id)?.sync_time()
        }
        pub fn install_finished(&self, id: MachineId) -> bool {
            self.instance(id).is_ok_and(|r| r.guided && !r.running() && r.installed())
        }
        pub fn install_state(&self, id: MachineId) -> Option<String> {
            let run = self.instance(id).ok()?;
            if !run.guided {
                return None;
            }
            // Windows has no driver for the Arm board's serial port, so its completion line never arrives.
            let unconfirmable = self.get(id).is_ok_and(|machine| {
                machine.config.architecture.resolved() == Architecture::Aarch64
                    && machine.config.guest.starts_with("Windows")
            });
            Some(
                match (run.running(), run.installed()) {
                    (true, false) if run.network => "Installing with packages downloaded from the network",
                    (true, false) => "Installing offline",
                    (true, true) => "Finishing setup and shutting down",
                    (false, true) => "Setup finished. Start from disk to check your login.",
                    (false, false) if unconfirmable => {
                        "The guest powered off. Windows on Arm cannot report that setup completed, so this is unconfirmed: start from disk and check that your login works. The disk was kept."
                    }
                    (false, false) => "Setup stopped before completion was confirmed. The disk was kept.",
                }
                .into(),
            )
        }
        pub fn start(&self, id: MachineId, iso: Option<&Path>, devices: &Passthrough) -> Result<LiveSession, String> {
            #[cfg(target_os = "macos")]
            if self.native_disk(id) {
                return self.apple_start(id, iso, devices, false);
            }
            // A Hyper-V disk guest starts in BoxCraft's console, which then lets go of it. Its VM runs on in the
            // Hyper-V service.
            #[cfg(target_os = "windows")]
            if self.native_disk(id) {
                let mut session = self.start_hyperv(id, iso, devices, true)?;
                session.release_console();
                if !session.persistent() {
                    return Err(
                        "The guest stopped before it could run in the background. Start it with Start VM to see why."
                            .into(),
                    );
                }
                return Ok(session);
            }
            self.launch_manual(id, iso, devices, None)
        }
        /// Start an encrypted disk. The passphrase reaches QEMU on its standard input only, and
        /// a wrong one starts nothing.
        pub fn start_encrypted(
            &self,
            id: MachineId,
            iso: Option<&Path>,
            devices: &Passthrough,
            passphrase: &str,
        ) -> Result<LiveSession, String> {
            self.launch_manual(id, iso, devices, Some(passphrase))
        }
        /// Whether a manual start from this installer has to answer the disc's key prompt: Microsoft's
        /// UEFI disc loader waits about five seconds for a key and then gives up. The firmware's
        /// serial output says when, so a machine whose serial port is a socket, which one client
        /// reads, is left alone, as is every other disc.
        fn disc_prompt(&self, id: MachineId, iso: &Path) -> bool {
            cfg!(unix)
                && self.get(id).is_ok_and(|machine| {
                    let cfg = &machine.config;
                    cfg.serial != crate::Serial::Socket
                        && crate::compatibility(cfg).is_ok_and(|firmware| firmware == Firmware::Uefi)
                })
                && guided::windows::waits_for_key(iso)
        }
        /// A start without guided setup. With an installer disc that waits for a key, the key is
        /// pressed once the firmware starts the disc, as guided Windows setup does.
        fn launch_manual(
            &self,
            id: MachineId,
            iso: Option<&Path>,
            devices: &Passthrough,
            passphrase: Option<&str>,
        ) -> Result<LiveSession, String> {
            let disc_prompt = !self.is_suspended(id) && iso.is_some_and(|iso| self.disc_prompt(id, iso));
            let session = self.launch(id, iso, devices, None, passphrase, disc_prompt)?;
            if disc_prompt && let Err(error) = self.instance(id)?.press_key_for_manual_disc() {
                // The guest runs and its disk is untouched, so it is left for the user to answer.
                return Err(format!(
                    "Guest launched. Reconnect to the console. {error} Restart the guest and press a key while the prompt shows."
                ));
            }
            Ok(session)
        }
        fn launch(
            &self,
            id: MachineId,
            optical: Option<&Path>,
            devices: &Passthrough,
            setup: Option<Setup<'_>>,
            passphrase: Option<&str>,
            disc_prompt: bool,
        ) -> Result<LiveSession, String> {
            if self.is_running(id) {
                return Err("This machine is running. Reconnect to it instead.".into());
            }
            let resume = self.is_suspended(id);
            if resume && (optical.is_some() || !devices.is_empty() || setup.is_some() || passphrase.is_some()) {
                return Err("This machine is suspended. Start it from its disk with nothing added to resume it, or discard its saved state first.".into());
            }
            // A snapshot taken now would change the disk under the saved memory.
            if setup.is_none() && !resume {
                self.auto_snapshot(id);
            }
            let lease = self.lease(id)?;
            if lease.encrypted != passphrase.is_some() {
                return Err(if lease.encrypted {
                    "This disk is encrypted. Enter its passphrase to start the machine."
                } else {
                    "This disk is not encrypted. Start it without a passphrase."
                }
                .into());
            }
            let machine = self.get(id).map_err(|e| e.to_string())?;
            let config = &machine.config;
            if lease.secure_boot != config.secure_boot {
                return Err("A Secure Boot change on this machine was interrupted, so its setting and its UEFI variables file disagree. Choose the Secure Boot setting again to finish the change.".into());
            }
            // An installer boots its disc once. Otherwise the saved disc is inserted and the disk boots.
            let installer = optical.is_some();
            let saved = if installer { None } else { self.optical(id)? };
            let floppy = if setup.is_some() { None } else { self.floppy(id)? };
            if let Some(floppy) =
                floppy.as_ref().filter(|floppy| boxcraft_io::media::check_floppy(&floppy.image).is_err())
            {
                return Err(format!(
                    "The saved floppy image {} is missing or is not a raw floppy image of a standard size. Choose another or remove it in Settings, Storage.",
                    floppy.image.display()
                ));
            }
            if let Some(disc) = saved.as_ref().filter(|disc| boxcraft_io::media::check_iso(disc).is_err()) {
                return Err(format!(
                    "The saved disc {} is missing or is not a regular .iso file. Choose another disc or remove it in Settings, Storage.",
                    disc.display()
                ));
            }
            let begin = if resume { managed::resume } else { managed::start };
            let result = begin(Boot {
                id,
                config,
                dir: &lease.dir,
                image: &lease.image,
                key: passphrase,
                data: &lease.data,
                forwards: &machine.forwards,
                shares: &machine.shares,
                efi: lease.efi.as_ref(),
                devices,
                optical: optical.or(saved.as_deref()),
                installer,
                disc_prompt,
                floppy: floppy.as_ref().map(|floppy| (floppy.image.as_path(), floppy.writable)),
                setup,
            });
            if result.is_ok() {
                // The guest started with its new variables file. The one a Secure Boot change set aside can go.
                lease.forget_replaced_variables();
            }
            // QEMU has opened all files and acquired its own exclusive image locks. QEMU for Windows has no
            // such locks, so there this process keeps the lease until that QEMU, its child, has stopped.
            #[cfg(windows)]
            if result.is_ok() {
                super::HELD.lock().unwrap_or_else(|e| e.into_inner()).push((id, lease));
            }
            if result.is_ok() {
                self.note_start(id);
            }
            if resume && result.is_ok() {
                // The guest's clock stood still while it was suspended. Only a guest with the agent can be told.
                let _ = self.sync_time(id);
            }
            result
        }
        pub fn install(
            &mut self,
            id: MachineId,
            iso: &Path,
            account: &guided::Account<'_>,
            online: bool,
            progress: &mut dyn FnMut(&str) -> bool,
        ) -> Result<LiveSession, String> {
            if !cfg!(any(target_os = "linux", all(target_os = "macos", target_arch = "aarch64"))) {
                return Err(LINUX_ONLY.into());
            }
            let machine = self.get(id).map_err(|e| e.to_string())?;
            if machine.disk.is_some() {
                return Err("Guided installation requires a new disk. Existing disks cannot be selected.".into());
            }
            let recipe = guided::recipe_for(iso).ok_or_else(guided::media_error)?;
            // An x86-64 image on a Mac, or an Arm64 one on a PC, is refused with the image to use.
            if let Some(refusal) = recipe.host_refusal() {
                return Err(refusal);
            }
            // `online` is the user's consent, never a request. An offline recipe stays offline.
            if let Some(notice) = recipe.online_notice().filter(|_| !online) {
                return Err(format!("{notice} Confirm the network install to continue, or choose manual install."));
            }
            let cfg = &machine.config;
            // The Arm board starts with UEFI. A machine labelled Windows gets the devices Windows has
            // drivers for, which are not the ones the answer file names.
            let (firmware, windows_board) = match recipe.arch {
                Architecture::Aarch64 => (Firmware::Uefi, cfg.guest.starts_with("Windows")),
                _ => (Firmware::Bios, false),
            };
            if cfg.architecture.resolved() != recipe.arch
                || crate::compatibility(cfg)? != firmware
                || windows_board
                || cfg.cpus < recipe.cpus
                || cfg.memory_mib < recipe.memory_mib
            {
                return Err(recipe.requirements());
            }
            check_guided_disk(recipe, cfg.disk_gib)?;
            managed::preflight(cfg, true)?;
            // Only QEMU starts setup this way. Ask before anything is staged, so a refusal leaves nothing behind.
            crate::storage::new_disk(cfg, crate::EngineChoice::Qemu)
                .map_err(|why| format!("Guided setup needs a QEMU disk. {why}"))?;
            let prepared = guided::prepare(recipe, iso, account, progress)?;
            if !progress("Creating a new private disk…") {
                return Err("Cancelled before disk allocation".into());
            }
            self.allocate_disk_on(id, crate::EngineChoice::Qemu)?;
            if !progress(&format!("Starting {} setup…", recipe.os)) {
                return Err("Setup cancelled. The new empty disk was kept.".into());
            }
            let setup = Setup {
                kernel: prepared.kernel.as_deref(),
                initrd: prepared.kernel.as_ref().map(|_| prepared.initrd.as_path()),
                restarts: false,
                append: prepared.append,
                seed: prepared.seed.as_deref(),
                drivers: None,
                online: recipe.online.is_some(),
                tpm: false,
            };
            self.launch(id, Some(&prepared.iso), &Passthrough::default(), Some(setup), None, false)
        }
        /// The machine guided Windows setup would run on, which says which of Setup's checks the
        /// answer file skips, or why this machine cannot take it. Nothing is created or started.
        pub fn windows_target(&self, id: MachineId) -> Result<guided::windows::Target, String> {
            use guided::windows::{CPUS, DISK_GIB, MEMORY_MIB, Target, requirements};
            let machine = self.get(id).map_err(|e| e.to_string())?;
            let cfg = &machine.config;
            if cfg.cpus < CPUS || cfg.memory_mib < MEMORY_MIB || cfg.disk_gib < DISK_GIB {
                return Err(requirements());
            }
            if cfg.architecture.resolved() == Architecture::Aarch64 {
                // The Arm board gives a guest labelled Windows the devices Windows has drivers for.
                if !cfg!(all(target_os = "macos", target_arch = "aarch64")) || !cfg.guest.starts_with("Windows") {
                    return Err(requirements());
                }
                return Ok(Target::Arm { tpm: cfg.tpm, secure_boot: !cfg.secure_boot.is_off() });
            }
            if !cfg!(target_os = "linux") {
                return Err(LINUX_ONLY.into());
            }
            let uefi = crate::compatibility(cfg)? == Firmware::Uefi;
            if cfg.architecture.resolved() != Architecture::X86_64 || (uefi && (cfg.secure_boot.is_off() || !cfg.tpm)) {
                return Err(requirements());
            }
            Ok(if uefi { Target::Uefi } else { Target::Bios })
        }
        /// Whether guided Windows setup on this machine should add the VirtIO network driver: its
        /// adapter is VirtIO, which Windows brings no driver for. That is every Arm64 machine, whatever
        /// its network setting is today. A PC's adapters are ones Windows knows.
        pub fn windows_wants_drivers(&self, id: MachineId) -> bool {
            matches!(self.windows_target(id), Ok(guided::windows::Target::Arm { .. }))
        }
        /// Where guided Windows setup takes the VirtIO drivers from: the ones this package carries,
        /// or else the pinned driver disc in the library's Media folder, downloaded there first when
        /// it is missing. The disc's size and SHA-256 are checked either way, and a file that does not
        /// match is left alone and reported. Call this only when the user asked for the drivers or was told.
        pub fn driver_disc(
            &self,
            progress: &mut dyn FnMut(&'static str, u64, u64) -> bool,
        ) -> Result<crate::DriverDisc, String> {
            if let Some(dir) = boxcraft_model::tools::bundled_drivers() {
                return Ok(crate::DriverDisc::Bundled(dir));
            }
            let media = self.path().with_file_name("Media");
            crate::catalog::download(crate::catalog::VIRTIO_WIN, &media, progress)
                .map(crate::DriverDisc::Pinned)
                .map_err(|e| format!("The VirtIO driver disc could not be prepared in {}: {e}", media.display()))
        }
        /// Boots the installer disc with an answer disc and lets Setup restart the guest. With
        /// `drivers`, the pinned VirtIO driver disc at that path is attached too and the answer file
        /// adds its drivers; the file is checked against the pin again here. Its graphics driver is
        /// then in Windows, so an Automatic display becomes VirtIO graphics for every start from disk. On BIOS the
        /// answer file skips Setup's TPM and Secure Boot checks. On x86-64 UEFI the machine must have
        /// Secure Boot firmware and a TPM, both stay attached, and Setup checks them itself. On an Arm64
        /// machine on a Mac, Setup checks Secure Boot when the machine has it on and the TPM when it
        /// has one, which stays attached, and the answer file skips the check it cannot pass.
        pub fn install_windows(
            &mut self,
            id: MachineId,
            iso: &Path,
            answers: &guided::windows::Answers,
            drivers: Option<&crate::DriverDisc>,
        ) -> Result<LiveSession, String> {
            use guided::windows::Target;
            let target = self.windows_target(id)?;
            let machine = self.get(id).map_err(|e| e.to_string())?;
            if machine.disk.is_some() {
                return Err("Guided installation requires a new disk. Existing disks cannot be selected.".into());
            }
            // Checked before anything is created: only the pinned disc, or a disc of the bundled
            // drivers made from files that match the manifest built into BoxCraft, is ever attached.
            if drivers.is_some() && !matches!(target, Target::Arm { .. }) {
                return Err("The VirtIO driver disc is for an Arm64 machine, whose network adapter is VirtIO. This machine's adapter needs no added driver.".into());
            }
            // The disc made from the bundle lives until QEMU has opened it, which keeps it open for
            // the whole installation through every restart.
            let mut _bundle_disc = None;
            let drivers = match drivers {
                None => None,
                Some(crate::DriverDisc::Pinned(disc)) => {
                    match crate::catalog::verify_pinned(crate::catalog::VIRTIO_WIN, disc, &mut |_, _, _| true) {
                        Ok(true) => {}
                        Ok(false) => return Err(format!("The VirtIO driver disc {} is missing.", disc.display())),
                        Err(e) => {
                            return Err(format!("{} is not the pinned VirtIO driver disc: {e}", disc.display()));
                        }
                    }
                    Some(disc.clone())
                }
                Some(crate::DriverDisc::Bundled(dir)) => {
                    let disc = boxcraft_io::drivers::disc(dir)?;
                    let path = disc.path.clone();
                    _bundle_disc = Some(disc);
                    Some(path)
                }
            };
            let drivers = drivers.as_deref();
            let cfg = &machine.config;
            managed::preflight(cfg, true)?;
            let tpm = match target {
                Target::Bios => false,
                Target::Uefi => true,
                Target::Arm { tpm, .. } => tpm,
            };
            if tpm {
                boxcraft_host::tpm_for(cfg)?;
            }
            // Only QEMU starts Setup this way. Ask before the answer disc is written, so a refusal leaves nothing behind.
            crate::storage::new_disk(cfg, crate::EngineChoice::Qemu)
                .map_err(|why| format!("Guided Windows setup needs a QEMU disk. {why}"))?;
            let prepared = guided::windows::prepare(iso, answers, target, drivers.is_some())?;
            self.allocate_disk_on(id, crate::EngineChoice::Qemu)?;
            // Setup itself keeps the plain framebuffer, which Windows drives with no added driver.
            // A display chosen by name is the user's and is kept.
            let current = self.get(id).map_err(|e| e.to_string())?.config.clone();
            if drivers.is_some() && current.display == boxcraft_model::DisplayAdapter::Auto {
                let config = crate::Definition { display: boxcraft_model::DisplayAdapter::Virtio, ..current };
                self.update(id, config).map_err(|e| e.to_string())?;
            }
            let setup = Setup {
                kernel: None,
                initrd: None,
                restarts: true,
                append: "",
                seed: Some(&prepared.seed),
                drivers,
                online: false,
                tpm,
            };
            let session = self.launch(id, Some(iso), &Passthrough::default(), Some(setup), None, false)?;
            if target != Target::Bios
                && let Err(error) = self.instance(id)?.press_key_for_disc()
            {
                let _ = self.control(id, Control::PowerOff);
                return Err(format!("{error} Setup was stopped and the new empty disk was kept."));
            }
            Ok(session)
        }
    }
}

#[cfg(not(qemu_host))]
mod unsupported {
    use super::{LiveSession, MachineId, Manager, Passthrough, Path};
    const NO_CAPTURE: &str = "Capturing guest traffic requires a Linux x86-64 host.";
    fn unavailable<T>() -> Result<T, String> {
        Err("BoxCraft offers this on Linux x86-64 hosts only. On Windows and macOS, use the console of a running guest in the desktop.".into())
    }
    impl Manager {
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn activity(&self, _: MachineId) -> Result<crate::Activity, String> {
            unavailable()
        }
        pub fn set_memory(&self, _: MachineId, _: u32) -> Result<u64, String> {
            Err("The memory balloon requires a Linux x86-64 host.".into())
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn capture(&self, _: MachineId) -> Result<super::Frame, String> {
            unavailable()
        }
        pub fn launch_log(&self, _: MachineId) -> Result<String, String> {
            unavailable()
        }
        pub fn serial_log(&self, _: MachineId) -> Result<String, String> {
            Err("A guest serial port requires a Linux x86-64 host or an Apple silicon Mac.".into())
        }
        pub fn captures_dir(&self, _: MachineId) -> Result<std::path::PathBuf, String> {
            Err(NO_CAPTURE.into())
        }
        pub fn captures(&self, _: MachineId) -> Result<Vec<crate::TrafficCapture>, String> {
            Err(NO_CAPTURE.into())
        }
        pub fn capture_traffic(&self, _: MachineId, _: bool) -> Result<Vec<crate::TrafficCapture>, String> {
            Err(NO_CAPTURE.into())
        }
        pub fn delete_capture(&self, _: MachineId, _: &str) -> Result<(), String> {
            Err(NO_CAPTURE.into())
        }
        pub fn serial_socket(&self, _: MachineId) -> Result<std::path::PathBuf, String> {
            Err("A guest serial port requires a Linux x86-64 host or an Apple silicon Mac.".into())
        }
        pub fn serial_terminal(
            &self,
            _: MachineId,
            _: impl Fn() + Send + 'static,
        ) -> Result<crate::SerialTerminal, String> {
            Err("A guest serial port requires a Linux x86-64 host or an Apple silicon Mac.".into())
        }
        pub fn serial_send(&self, _: MachineId, _: &str, _: std::time::Duration) -> Result<Vec<String>, String> {
            Err("A guest serial port requires a Linux x86-64 host or an Apple silicon Mac.".into())
        }
        #[cfg(not(any(target_os = "windows", all(target_os = "macos", target_arch = "aarch64"))))]
        pub fn is_running(&self, _: MachineId) -> bool {
            false
        }
        #[cfg(not(any(target_os = "windows", all(target_os = "macos", target_arch = "aarch64"))))]
        pub fn machine_state(&self, id: MachineId) -> Result<String, String> {
            self.get(id).map_err(|e| e.to_string())?;
            Ok("off".into())
        }
        #[cfg(any(target_os = "windows", all(target_os = "macos", target_arch = "aarch64")))]
        pub fn is_running(&self, id: MachineId) -> bool {
            // A session whose process runs counts even when it gives no status, as while another client
            // holds its command channel.
            #[cfg(any(
                all(target_os = "macos", target_arch = "aarch64"),
                all(target_os = "windows", target_arch = "x86_64")
            ))]
            if self.live_instance(id).is_some() {
                return true;
            }
            // A paused guest still holds its disk and its session.
            self.machine_state(id).is_ok_and(|state| state != "off")
        }
        #[cfg(any(target_os = "windows", all(target_os = "macos", target_arch = "aarch64")))]
        pub fn machine_state(&self, id: MachineId) -> Result<String, String> {
            #[cfg(target_os = "macos")]
            use boxcraft_io::storage::apple_disk_busy as disk_busy;
            #[cfg(target_os = "windows")]
            use boxcraft_io::storage::disk_busy;
            #[cfg(any(
                all(target_os = "macos", target_arch = "aarch64"),
                all(target_os = "windows", target_arch = "x86_64")
            ))]
            if let Some(live) = self.live_instance(id) {
                return live.state();
            }
            let machine = self.get(id).map_err(|e| e.to_string())?;
            let running = machine.disk.is_some() && disk_busy(&self.path, id).map_err(|e| e.to_string())?;
            // Only a detached guest says whether it is paused. One in the desktop's console counts as running.
            #[cfg(target_os = "macos")]
            if running && self.disk_dir(id).is_ok_and(|dir| boxcraft_host::vz::paused(&dir) == Ok(true)) {
                return Ok("paused".into());
            }
            Ok(if running { "running" } else { "off" }.into())
        }
        pub fn can_reconnect(&self, _: MachineId) -> bool {
            false
        }
        pub fn install_finished(&self, _: MachineId) -> bool {
            false
        }
        pub fn is_suspended(&self, _: MachineId) -> bool {
            false
        }
        pub fn suspend(&self, _: MachineId) -> Result<(), String> {
            Err("Suspend to disk needs a QEMU disk guest, which this host does not run.".into())
        }
        pub fn discard_suspend(&self, _: MachineId) -> Result<(), String> {
            Err("This machine has no saved state.".into())
        }
        pub(crate) fn not_suspended(&self, _: MachineId) -> Result<(), String> {
            Ok(())
        }
        pub fn install_state(&self, _: MachineId) -> Option<String> {
            None
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn send_key(&self, _: MachineId, _: &crate::GuestKey, _: bool) -> Result<(), String> {
            unavailable()
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn control(&self, _: MachineId, _: super::Control) -> Result<(), String> {
            unavailable()
        }
        pub fn type_text(&self, _: MachineId, _: &str) -> Result<usize, String> {
            unavailable()
        }
        pub fn click(
            &self,
            _: MachineId,
            x: u16,
            y: u16,
            button: crate::PointerButton,
            count: u8,
        ) -> Result<(), String> {
            boxcraft_host::pointer::click(x, y, button, count)?;
            unavailable()
        }
        pub fn drag(&self, _: MachineId, from: (u16, u16), to: (u16, u16)) -> Result<(), String> {
            boxcraft_host::pointer::drag(from, to)?;
            unavailable()
        }
        pub fn scroll(&self, _: MachineId, x: u16, y: u16, notches: i32) -> Result<(), String> {
            boxcraft_host::pointer::scroll(x, y, notches)?;
            unavailable()
        }
        pub fn network_delay(&self, _: MachineId, _: u16) -> Result<(), String> {
            unavailable()
        }
        pub fn has_floppy_drive(&self, _: MachineId) -> bool {
            false
        }
        pub(crate) fn swap_floppy(&self, _: MachineId, _: Option<(&Path, bool)>) -> Result<bool, String> {
            Ok(false)
        }
        pub fn send_file(&self, _: MachineId, _: &Path, _: &str) -> Result<u64, String> {
            Err("Sending a file to a guest requires a Linux x86-64 host.".into())
        }
        pub fn guest_info(&self, _: MachineId) -> Result<crate::GuestInfo, String> {
            Err("Guest agent operations require a Linux x86-64 host.".into())
        }
        pub fn fetch_file(&self, _: MachineId, _: &str, _: &Path) -> Result<u64, String> {
            Err("Guest agent operations require a Linux x86-64 host.".into())
        }
        pub fn guest_exec(&self, _: MachineId, _: &[String]) -> Result<crate::GuestExec, String> {
            Err("Guest agent operations require a Linux x86-64 host.".into())
        }
        pub fn sync_time(&self, _: MachineId) -> Result<(), String> {
            Err("Setting a guest's clock requires a Linux x86-64 or Apple silicon host.".into())
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn reconnect(&self, _: MachineId) -> Result<LiveSession, String> {
            unavailable()
        }
        /// Boot a disposable ISO for the CLI. These hosts still open the provider's own console.
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn live(
            &self,
            id: MachineId,
            iso: &Path,
            devices: &Passthrough,
            emulator: Option<&Path>,
        ) -> Result<LiveSession, String> {
            let config = &self.get(id).map_err(|e| e.to_string())?.config;
            match emulator {
                Some(qemu) => boxcraft_host::boot_emulated(config, iso, qemu),
                None => boxcraft_host::boot_with_devices(config, iso, devices),
            }
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )))]
        pub fn end_live(&self, _: MachineId) {}
        pub fn start_encrypted(
            &self,
            _: MachineId,
            _: Option<&Path>,
            _: &Passthrough,
            _: &str,
        ) -> Result<LiveSession, String> {
            Err("Disk encryption requires a Linux x86-64 host".into())
        }
        #[cfg(not(target_os = "windows"))]
        pub fn start(&self, _: MachineId, _: Option<&Path>, _: &Passthrough) -> Result<LiveSession, String> {
            unavailable()
        }

        /// A Hyper-V guest lives inside its session, so nothing can start one and walk away.
        #[cfg(target_os = "windows")]
        pub fn start(&self, _: MachineId, _: Option<&Path>, _: &Passthrough) -> Result<LiveSession, String> {
            Err("On Windows a disk guest runs only while its console is open. Start it from the desktop, or with boxcraft-cli start, which waits for it.".into())
        }

        pub fn install(
            &mut self,
            _: MachineId,
            _: &Path,
            _: &crate::guided::Account<'_>,
            _: bool,
            _: &mut dyn FnMut(&str) -> bool,
        ) -> Result<LiveSession, String> {
            unavailable()
        }
        pub fn install_windows(
            &mut self,
            _: MachineId,
            _: &Path,
            _: &crate::guided::windows::Answers,
            _: Option<&crate::DriverDisc>,
        ) -> Result<LiveSession, String> {
            unavailable()
        }
        pub fn windows_wants_drivers(&self, _: MachineId) -> bool {
            false
        }
        pub fn driver_disc(
            &self,
            _: &mut dyn FnMut(&'static str, u64, u64) -> bool,
        ) -> Result<crate::DriverDisc, String> {
            unavailable()
        }
        pub fn windows_target(&self, _: MachineId) -> Result<crate::guided::windows::Target, String> {
            unavailable()
        }
    }
}

/// The host's own engines start a disk inside a session that ends with its console.
#[cfg(any(target_os = "windows", all(target_os = "macos", target_arch = "aarch64")))]
impl Manager {
    #[cfg(target_os = "windows")]
    pub(crate) fn start_hyperv(
        &self,
        id: MachineId,
        iso: Option<&Path>,
        devices: &Passthrough,
        console: bool,
    ) -> Result<LiveSession, String> {
        if !devices.is_empty() {
            return Err("Device passthrough is unavailable for Hyper-V disks".into());
        }
        let lease = self.lease(id)?;
        let lock = lease.hyperv_lock().map_err(|e| e.to_string())?;
        let machine = self.get(id).map_err(|e| e.to_string())?;
        // Hyper-V gives a UEFI disk guest its own TPM, so swtpm is not asked for. The start refuses what it cannot do.
        boxcraft_host::boot_hyperv_disk(id, &machine.config, iso, &lease.image, lock, console)
            .inspect(|_| self.note_start(id))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn apple_start(
        &self,
        id: MachineId,
        iso: Option<&Path>,
        devices: &Passthrough,
        embedded: bool,
    ) -> Result<LiveSession, String> {
        self.apple_start_as(id, iso, devices, embedded, None)
    }

    /// A start of an Apple disk. A disk with macOS on it boots macOS, the first time after its install
    /// with unattended setup when `setup` names an account.
    #[cfg(target_os = "macos")]
    pub(crate) fn apple_start_as(
        &self,
        id: MachineId,
        iso: Option<&Path>,
        devices: &Passthrough,
        embedded: bool,
        setup: Option<&boxcraft_host::MacAccount<'_>>,
    ) -> Result<LiveSession, String> {
        use boxcraft_host::AppleGuest;
        if !devices.is_empty() {
            return Err("Device passthrough is unavailable for Apple VM disks".into());
        }
        let lease = self.lease(id)?;
        let (efi, lock) = lease.apple_boot_files().map_err(|e| e.to_string())?;
        let macos = lease.apple_macos().map_err(|e| e.to_string())?;
        let machine = self.get(id).map_err(|e| e.to_string())?;
        if machine.config.tpm {
            boxcraft_host::tpm_available()?;
        }
        let guest = match setup {
            Some(account) if macos => AppleGuest::Setup(account),
            None if macos => AppleGuest::Mac,
            _ if crate::is_macos(&machine.config) => {
                return Err(format!(
                    "macOS is not installed on this machine yet. Install it first: boxcraft-cli install-macos {id} --download, or Install OS in the desktop."
                ));
            }
            Some(_) => return Err("Unattended setup is for macOS guests only.".into()),
            None => AppleGuest::Generic,
        };
        boxcraft_host::boot_apple_disk(&machine.config, &machine.shares, iso, &efi, lock, embedded, &guest)
            .inspect(|_| self.note_start(id))
    }
}

/// The leases of the QCOW2 disks whose QEMU this process started. QEMU for Windows does not lock its
/// images and ends with this process, so the lease stays here until that QEMU has stopped.
#[cfg(all(windows, qemu_host))]
static HELD: std::sync::Mutex<Vec<(MachineId, crate::DiskLease)>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(windows, qemu_host))]
impl Manager {
    /// Give back the leases of guests that have stopped.
    pub(crate) fn release_stopped(&self) {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, lease)| {
            boxcraft_host::managed::Instance::load(&lease.dir, *id).is_ok_and(|run| run.running())
        });
    }
}

/// Pause between two automatic starts, so the guests do not all boot at once.
pub const AUTOSTART_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

#[test]
fn only_marked_machines_are_pending_and_the_flag_changes_without_a_disk_lease() {
    use crate::Definition;
    let dir = tempfile::tempdir().unwrap();
    let mut manager = Manager::open(Some(dir.path().join("lab.json"))).unwrap();
    let mut add = |name: &str, autostart| {
        manager.create(Definition { name: name.into(), autostart, ..Default::default() }).unwrap()
    };
    let (_plain, marked, later) = (add("Plain", false), add("Marked", true), add("Later", false));
    assert_eq!(manager.autostart_pending(), [marked]);
    let config =
        Definition { autostart: true, keep_running_on_close: true, ..manager.get(later).unwrap().config.clone() };
    manager.update(later, config).unwrap();
    assert_eq!(manager.autostart_pending(), [marked, later]);
}

impl Manager {
    /// Powered-off machines marked autostart, in saved order.
    pub fn autostart_pending(&self) -> Vec<MachineId> {
        self.machines().iter().filter(|m| m.config.autostart && !self.is_running(m.id)).map(|m| m.id).collect()
    }

    /// Start each of them from disk in the background, one after another with `pause` in between. Every result
    /// is reported and a failure does not stop the rest. Only a Linux QEMU guest outlives its caller, so other
    /// hosts start nothing. Nothing calls this before the user runs a client: there is no system service.
    pub fn autostart(
        &self,
        pause: std::time::Duration,
        report: &mut dyn FnMut(&crate::Machine, Result<(), String>),
    ) -> Result<(), String> {
        if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            return Err("Autostart is available for disk guests on a Linux x86-64 host.".into());
        }
        for (n, id) in self.autostart_pending().into_iter().enumerate() {
            if n > 0 {
                std::thread::sleep(pause);
            }
            if let Ok(machine) = self.get(id) {
                report(machine, self.start_foreground(id, None, &Passthrough::default()).map(drop));
            }
        }
        Ok(())
    }

    /// Start a disk guest for a caller that waits for it. Only Hyper-V differs: its guest is
    /// shown in VMConnect and is powered off and removed when the session ends.
    pub fn start_foreground(
        &self,
        id: MachineId,
        iso: Option<&Path>,
        devices: &Passthrough,
    ) -> Result<LiveSession, String> {
        #[cfg(target_os = "windows")]
        if self.native_disk(id) {
            return self.start_hyperv(id, iso, devices, false);
        }
        // The caller only waits. The desktop or the CLI's other commands take the console.
        self.start(id, iso, devices).map(|mut session| {
            session.release_console();
            session
        })
    }
}
