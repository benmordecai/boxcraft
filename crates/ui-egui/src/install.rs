//! Review the exact machine and target before giving an installer write access.
use super::*;
use crate::drives::{Request, Response};
use boxcraft_engine::{
    Architecture, DiskEngine, EngineChoice, EngineOffer, Firmware, Machine, Network, compatibility, guided,
    guided::windows,
};
use craft_ui::choice::{Checkbox, Segmented};
use craft_ui::contract::Entry;
use std::path::Path;
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub(super) struct Account {
    pub user: String,
    pub host: String,
    pub password: Zeroizing<String>,
}

#[derive(Eq, PartialEq, Clone, Copy, Debug)]
enum Mode {
    Guided,
    Manual,
    Blank,
}

/// Where Microsoft publishes the SHA-256 of its Windows 11 x64 images.
const MICROSOFT: &str = "https://www.microsoft.com/en-us/software-download/windows11";
/// The same for its Arm64 images.
const MICROSOFT_ARM64: &str = "https://www.microsoft.com/en-us/software-download/windows11arm64";

/// Answers only Windows Setup takes, and the confirmation of a file BoxCraft cannot verify.
#[derive(Default)]
pub(super) struct Windows {
    pub edition: String,
    pub key: Zeroizing<String>,
    pub license: bool,
    trusted: bool,
    /// The file's SHA-256, read off the frame loop. None until it arrives.
    digest: Option<Result<String, String>>,
    pending: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
}

pub(super) struct Review {
    iso: Option<PathBuf>,
    recipe: Option<&'static guided::Recipe>,
    /// Stock Windows media with no pinned recipe. Guided setup then asks for these as well.
    windows: Option<Windows>,
    mode: Mode,
    account: Account,
    repeat: Zeroizing<String>,
    /// The user agreed to an online recipe downloading packages. Unused by offline recipes.
    online: bool,
    error: String,
    /// What each engine of this host said about a new disk for this machine, asked once as the page
    /// opens. Empty in a test that does not care.
    engines: Vec<EngineOffer>,
    /// The engine the new disk will get: the first that can run the machine until the user picks.
    /// None when none can, or none was asked.
    engine: Option<DiskEngine>,
    /// Why this computer cannot run the recipe, such as an x86-64 image on a Mac, with the image to use.
    host: Option<String>,
}

/// What the answer file is rendered for: x86-64 with BIOS, or with UEFI, Secure Boot firmware and a
/// TPM, or an Arm64 machine, which only an Apple silicon Mac installs.
/// Whether guided Windows setup attaches the VirtIO driver disc: the machine's network adapter is
/// VirtIO, which Windows brings no driver for. That is the Arm64 machine, as the engine decides.
fn wants_drivers(config: &Definition) -> bool {
    matches!(windows_target(config), windows::Target::Arm { .. })
}

fn windows_target(config: &Definition) -> windows::Target {
    if config.architecture.resolved() == Architecture::Aarch64 {
        windows::Target::Arm { tpm: config.tpm, secure_boot: !config.secure_boot.is_off() }
    } else if config.firmware == Firmware::Uefi {
        windows::Target::Uefi
    } else {
        windows::Target::Bios
    }
}

/// How this host runs a QEMU disk of this machine: emulated, or on the host's hypervisor.
pub(super) fn qemu_label(config: &Definition) -> &'static str {
    if boxcraft_engine::emulates(config) {
        "QEMU software emulation (slow)"
    } else if cfg!(target_os = "macos") {
        "QEMU on Apple's hypervisor"
    } else {
        "QEMU"
    }
}

/// One line on what a disk of this engine gives this machine on this host and what it lacks.
fn engine_line(engine: DiskEngine, config: &Definition) -> String {
    match engine {
        DiskEngine::Qemu => {
            // An offline snapshot of a UEFI disk keeps its variables file too.
            format!(
                "{}   ·   A QCOW2 disk. Gives snapshots, clone, resize, export, Trash, suspend, shared folders over 9p, clipboard text in the directions you allow, from the console's Devices menu or kept in step automatically when that box is ticked, and a guest that keeps running in the background and can be reconnected.",
                qemu_label(config)
            )
        }
        DiskEngine::Apple => "Apple Virtualization   ·   A raw disk image. Gives shared folders and an optional shared clipboard. Lacks snapshots, clone, resize, export, Trash, suspend and x86 guests, and the guest stops when its console closes.".into(),
        DiskEngine::HyperV => "Hyper-V   ·   A VHDX disk. Gives snapshots and clones as full copies. When its console closes the guest can keep running in Hyper-V, as Settings or the close question say.".into(),
    }
}

fn guided_eligibility(config: &Definition, recipe: Option<&guided::Recipe>, windows: bool) -> Result<(), String> {
    let (cpus, memory_mib, disk_gib, requirements) = match recipe {
        Some(recipe) => (recipe.cpus, recipe.memory_mib, recipe.disk_gib, recipe.requirements()),
        None if windows => (windows::CPUS, windows::MEMORY_MIB, windows::DISK_GIB, windows::requirements()),
        None => return Err(guided::media_error()),
    };
    // Windows on Arm: the engine gives a machine labelled Windows the devices Windows has drivers for.
    if windows && recipe.is_none() && config.architecture.resolved() == Architecture::Aarch64 {
        if !super::APPLE_MANAGED_HOST {
            return Err("Guided Windows setup on Arm64 needs an Apple silicon Mac.".into());
        }
        if !config.guest.starts_with("Windows") {
            return Err("Guided Windows setup on Arm64 needs a machine whose guest OS is set to Windows. Change it in Settings.".into());
        }
        if config.firmware == Firmware::Bios {
            return Err("Guided Windows setup on Arm64 needs UEFI firmware.".into());
        }
        if config.memory_mib < memory_mib || config.cpus < cpus || config.disk_gib < disk_gib {
            return Err(format!("{requirements} Change them in Settings."));
        }
        return Ok(());
    }
    // An Arm64 recipe runs on the Arm board, which starts with UEFI. A machine labelled Windows gets
    // the devices Windows has drivers for, which are not the ones the answer file names.
    if recipe.is_some_and(|recipe| recipe.arch == Architecture::Aarch64) {
        if config.architecture.resolved() != Architecture::Aarch64
            || config.firmware == Firmware::Bios
            || config.guest.starts_with("Windows")
        {
            return Err(format!("{requirements} Its guest OS must not be set to Windows."));
        }
        if config.memory_mib < memory_mib || config.cpus < cpus || config.disk_gib < disk_gib {
            return Err(format!("{requirements} Change them in Settings."));
        }
        return Ok(());
    }
    // Windows Setup runs its own checks on UEFI, so that machine needs Secure Boot firmware and a TPM.
    let checked = windows && recipe.is_none() && !config.secure_boot.is_off() && config.tpm;
    if config.architecture.resolved() != Architecture::X86_64 || (config.firmware == Firmware::Uefi && !checked) {
        return Err(if windows && recipe.is_none() {
            "Guided Windows setup requires x86-64 with BIOS firmware, or with UEFI, Secure Boot and a TPM 2.0 device."
        } else {
            "Guided setup requires x86-64 with BIOS firmware."
        }
        .into());
    }
    if config.memory_mib < memory_mib || config.cpus < cpus || config.disk_gib < disk_gib {
        return Err(format!("{requirements} Change them in Settings."));
    }
    Ok(())
}

impl Windows {
    /// What the engine renders. Empty fields stay unanswered, and only a ticked review reaches here.
    pub fn answers<'a>(&'a self, account: &'a Account) -> windows::Answers<'a> {
        windows::Answers {
            account: guided::Account { user: &account.user, hostname: &account.host, password: &account.password },
            edition: Some(self.edition.trim()).filter(|edition| !edition.is_empty()),
            product_key: Some(self.key.trim()).filter(|key| !key.is_empty()),
            accept_license: self.license,
            unverified_media: self.trusted,
        }
    }
}

impl Review {
    pub fn new(machine: &Machine, iso: Option<PathBuf>) -> Self {
        // Size alone names the candidate recipe. The engine verifies the digest before any disk exists.
        let recipe = iso.as_deref().and_then(guided::recipe_for);
        // A label and boot record that fit the Windows answer file. The file itself is never verified.
        // Linux installs Microsoft's x64 media and an Apple silicon Mac its Arm64 media.
        let wanted = if super::PERSISTENT_HOST {
            Some(windows::Media::X64)
        } else if super::APPLE_MANAGED_HOST {
            Some(windows::Media::Arm64)
        } else {
            None
        };
        let windows = iso
            .as_ref()
            .filter(|iso| wanted.is_some() && recipe.is_none() && windows::media(iso) == wanted)
            .map(|iso| {
                let (sender, pending) = std::sync::mpsc::channel();
                let iso = iso.clone();
                std::thread::spawn(move || sender.send(windows::sha256(&iso).map_err(|e| e.to_string())));
                Windows { pending: Some(pending), ..Default::default() }
            });
        // A disk that exists keeps its engine, so only a new one asks.
        let engines = if machine.disk.is_none() { boxcraft_engine::disk_engines(&machine.config) } else { Vec::new() };
        let host = recipe.and_then(guided::Recipe::host_refusal);
        let mut review = Self { host, ..Self::with_media(machine, iso, recipe, windows, engines) };
        // Guided setup is only suggested where it can run, and the page then says why not.
        if review.host.is_some() && review.mode == Mode::Guided {
            review.mode = Mode::Manual;
        }
        review
    }

    #[cfg(test)]
    fn with_recipe(machine: &Machine, iso: Option<PathBuf>, recipe: Option<&'static guided::Recipe>) -> Self {
        Self::with_media(machine, iso, recipe, None, Vec::new())
    }

    fn with_media(
        machine: &Machine,
        iso: Option<PathBuf>,
        recipe: Option<&'static guided::Recipe>,
        windows: Option<Windows>,
        engines: Vec<EngineOffer>,
    ) -> Self {
        let engine = engines.iter().find(|offer| offer.firmware.is_ok()).map(|offer| offer.engine);
        let mut review = Self {
            iso,
            recipe,
            windows,
            mode: Mode::Manual,
            account: Account { host: "boxcraft".into(), ..Default::default() },
            repeat: Default::default(),
            online: false,
            error: String::new(),
            engines,
            engine,
            host: None,
        };
        let suggest = machine.disk.is_none() && review.eligibility(&machine.config).is_ok();
        review.mode = match (&review.iso, suggest) {
            (None, _) => Mode::Blank,
            (Some(_), true) => Mode::Guided,
            _ => Mode::Manual,
        };
        review
    }

    /// Whether guided setup can run for this machine with the engine now chosen. Only QEMU starts it.
    fn eligibility(&self, config: &Definition) -> Result<(), String> {
        if let Some(refusal) = &self.host {
            return Err(refusal.clone());
        }
        guided_eligibility(config, self.recipe, self.windows.is_some())?;
        match self.engine {
            Some(engine) if engine != DiskEngine::Qemu => {
                let why = self.engines.iter().find(|offer| offer.engine == DiskEngine::Qemu);
                let why = why.and_then(|offer| offer.firmware.clone().err());
                Err(format!(
                    "Guided setup needs a QEMU disk. {}",
                    why.unwrap_or_else(|| "Choose QEMU as the disk engine below.".into())
                ))
            }
            _ => Ok(()),
        }
    }

    /// What the engine is asked for: the engine picked on this page by name, so a host that changed
    /// since the page opened refuses instead of quietly taking the other one.
    fn choice(&self) -> EngineChoice {
        match self.engine {
            Some(DiskEngine::Qemu) => EngineChoice::Qemu,
            Some(_) => EngineChoice::Native,
            None => EngineChoice::Automatic,
        }
    }

    /// Take another engine. One that cannot run this machine is never taken.
    fn pick_engine(&mut self, engine: DiskEngine) {
        let offered = self.engines.iter().any(|offer| offer.engine == engine && offer.firmware.is_ok());
        if offered && self.engine != Some(engine) {
            self.engine = Some(engine);
            // Guided setup runs on QEMU only.
            if engine != DiskEngine::Qemu && self.mode == Mode::Guided {
                self.choose(Mode::Manual);
            }
            self.error.clear();
        }
    }

    /// The firmware the new disk gets from the chosen engine.
    fn planned_firmware(&self) -> Option<Firmware> {
        let offer = self.engines.iter().find(|offer| Some(offer.engine) == self.engine)?;
        offer.firmware.clone().ok()
    }

    /// The engine picker of a new disk, where this host has two engines: both are listed, one that
    /// cannot run this machine is off with its reason, and each says what it gives and lacks.
    fn engine_picker(&mut self, ui: &mut Ui, machine: &Machine) {
        // shortcut: the Windows desktop still creates only Hyper-V disks, so it has nothing to pick.
        if self.engines.len() < 2 || !super::APPLE_MANAGED_HOST {
            return;
        }
        let config = &machine.config;
        section(ui, "Disk engine");
        let entries: Vec<Entry<DiskEngine>> = self
            .engines
            .iter()
            .map(|offer| {
                let entry = Entry::new(offer.engine, offer.engine.label());
                match &offer.firmware {
                    Ok(_) => entry,
                    Err(why) => entry.enabled(false).disabled_reason(why.clone()),
                }
            })
            .collect();
        match self.engine {
            Some(mut picked) => {
                Segmented::new("Disk engine", Bind::bound(&mut picked), &entries).show(ui);
                self.pick_engine(picked);
            }
            None => caption(ui, "No engine on this computer can run this machine from a disk."),
        }
        for offer in &self.engines {
            match &offer.firmware {
                Ok(_) => caption(ui, &engine_line(offer.engine, config)),
                Err(why) => caption(ui, &format!("{}   ·   Not available: {why}", offer.engine.label())),
            }
        }
        caption(ui, "The engine is fixed once the disk exists. BoxCraft never converts a disk to the other engine.");
        // Apple's framework has no TPM, and its start refuses a machine that asks for one.
        if self.engine == Some(DiskEngine::Apple) && config.tpm {
            Text::new(
                "This machine has a TPM, which Apple Virtualization does not provide. With this disk it will not start until the TPM is turned off (boxcraft-cli edit --tpm false).",
            )
            .show(ui);
        }
    }

    fn choose(&mut self, mode: Mode) {
        if self.mode != mode {
            self.account.password.zeroize();
            self.repeat.zeroize();
            self.online = false;
            // Leaving guided setup withdraws the licence acceptance and the trust in the file.
            if let Some(windows) = &mut self.windows {
                windows.key.zeroize();
                windows.license = false;
                windows.trusted = false;
            }
            self.error.clear();
            self.mode = mode;
        }
    }

    fn submit(&mut self, machine: &Machine) -> Result<Request, String> {
        if self.mode == Mode::Blank {
            if machine.disk.is_some() {
                return Err("This machine already has a disk.".into());
            }
            return Ok(Request::Allocate(self.choice()));
        }
        let iso = self.iso.clone().ok_or("Choose a trusted installer image.")?;
        if self.mode == Mode::Guided {
            if machine.disk.is_some() {
                return Err("Guided setup can only use a new virtual disk.".into());
            }
            self.eligibility(&machine.config)?;
            let account = &self.account;
            if account.user.is_empty() {
                return Err("Enter a username.".into());
            }
            guided::validate(&account.user, &account.host, &account.password)?;
            if account.password != self.repeat {
                return Err("Passwords do not match. Enter the same password twice.".into());
            }
            if self.recipe.is_some_and(|recipe| recipe.online.is_some()) && !self.online {
                return Err("Agree to the network download above, or choose Manual install.".into());
            }
            if let Some(answers) = self.windows.as_mut().filter(|_| self.recipe.is_none()) {
                if !answers.trusted {
                    return Err("Compare the SHA-256 above with Microsoft's value and confirm that you trust this file, or choose Manual install.".into());
                }
                // Rendering the answer file is the check of every Windows rule. The text is discarded.
                Zeroizing::new(windows::autounattend(
                    &answers.answers(account),
                    windows_target(&machine.config),
                    wants_drivers(&machine.config),
                )?);
                self.repeat.zeroize();
                return Ok(Request::InstallWindows {
                    iso,
                    account: std::mem::take(&mut self.account),
                    answers: std::mem::take(answers),
                });
            }
            self.repeat.zeroize();
            return Ok(Request::Install { iso, account: std::mem::take(&mut self.account), online: self.online });
        }
        if !super::editor::network_offered(machine.config.network) {
            return Err("For a disk boot, select another network mode in Settings.".into());
        }
        Ok(Request::Start { installer: Some(iso), devices: Passthrough::default(), engine: self.choice() })
    }

    /// `disk_engine` is the engine of the disk this machine already has.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        machine: &Machine,
        library: &Path,
        disk_engine: Option<DiskEngine>,
    ) -> Response {
        let cfg = &machine.config;
        let existing = machine.disk.is_some();
        let operation = if existing {
            "Boot installer"
        } else if self.iso.is_none() {
            "Create disk"
        } else {
            "Install OS"
        };
        heading(ui, &format!("{operation}   ·   {}", cfg.name));
        if let Some(path) = self.iso.as_ref() {
            caption(ui, &format!("Installer   ·   {}", path.file_name().unwrap_or_default().to_string_lossy()));
        }
        ui.add_space(5.);
        if !existing && self.iso.is_some() {
            let eligibility = self.eligibility(cfg);
            // Linux runs the x86-64 recipes. A Mac runs the Arm64 ones and Windows on Arm, through QEMU;
            // an x86-64 recipe there is refused by `eligibility`, which names the image to use.
            let guided_host = super::PERSISTENT_HOST
                || (super::APPLE_MANAGED_HOST && (self.windows.is_some() || self.recipe.is_some()));
            ui.horizontal_wrapped(|ui| {
                for (mode, name) in
                    [(Mode::Guided, "Guided setup"), (Mode::Manual, "Manual install"), (Mode::Blank, "Blank disk")]
                {
                    let selected = mode == self.mode;
                    if Button::new(name)
                        .variant(if selected { Variant::PRIMARY } else { Variant::SECONDARY })
                        .selected(selected)
                        .enabled(mode != Mode::Guided || (guided_host && eligibility.is_ok()))
                        .show(ui)
                        .clicked()
                    {
                        self.choose(mode);
                    }
                }
            });
            if !guided_host && super::APPLE_MANAGED_HOST {
                caption(
                    ui,
                    "On a Mac, guided setup installs Windows 11 on Arm from Microsoft's English (United States) Arm64 image and the Arm64 images of Debian, Ubuntu Server and Fedora Server from Download ISO.",
                );
            } else if !guided_host {
                caption(ui, "Guided setup is available on Linux x86-64 hosts.");
            } else if let Err(why) = &eligibility {
                caption(ui, why);
            }
        }
        let recipe = self.recipe.filter(|_| self.mode == Mode::Guided);
        if let Some(recipe) = recipe {
            caption(ui, &format!("Recipe   ·   {}. The full image is verified before creating a disk.", recipe.name()));
            section(ui, "Guest account");
            field(ui, "Username", &mut self.account.user, "Lowercase username", false);
            field(ui, "Hostname", &mut self.account.host, "Computer name", false);
            field(ui, "Password", &mut self.account.password, "Up to 128 printable ASCII characters", true);
            field(ui, "Confirm", &mut self.repeat, "Repeat password", true);
            if let (Some(notice), Some(server)) = (recipe.online_notice(), recipe.online) {
                section(ui, "Network install");
                Text::new(notice).show(ui);
                Checkbox::new(Bind::bound(&mut self.online))
                    .label(format!("Download packages from {server} during setup"))
                    .show(ui);
            }
            section(ui, "Guest agent");
            Text::new(recipe.agent_notice()).show(ui);
        } else if let Some(answers) = self.windows.as_mut().filter(|_| self.mode == Mode::Guided) {
            caption(
                ui,
                "Windows from a file BoxCraft cannot verify. English (United States), one local administrator, the whole new disk.",
            );
            section(ui, "Guest account");
            field(ui, "Username", &mut self.account.user, "Lowercase username", false);
            field(ui, "Computer name", &mut self.account.host, "At most 15 characters", false);
            field(ui, "Password", &mut self.account.password, "Up to 127 printable ASCII characters", true);
            field(ui, "Confirm", &mut self.repeat, "Repeat password", true);
            section(ui, "Windows");
            field(ui, "Edition", &mut answers.edition, "Such as Windows 11 Pro. Empty lets Setup ask", false);
            field(ui, "Product key", &mut answers.key, "Optional. Empty installs without activation", false);
            Checkbox::new(Bind::bound(&mut answers.license))
                .label("I accept the Microsoft Software License Terms")
                .show(ui);
            caption(ui, "Left unticked, Setup shows the terms in the console and waits for you.");
            // The driver disc is attached by itself to a machine whose adapter Windows has no driver for,
            // and the review says where it comes from: this package, or a download.
            let drivers = wants_drivers(cfg).then(|| boxcraft_engine::bundled_drivers().is_some());
            Text::new(windows::notice(windows_target(cfg), drivers)).show(ui);
            section(ui, "Installer file");
            if answers.digest.is_none() {
                match answers.pending.as_ref().map(std::sync::mpsc::Receiver::try_recv) {
                    Some(Ok(digest)) => answers.digest = Some(digest),
                    Some(Err(std::sync::mpsc::TryRecvError::Empty)) => {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    _ => answers.digest = Some(Err("The file could not be read.".into())),
                }
            }
            Text::new(windows::UNVERIFIED).show(ui);
            match &answers.digest {
                None => caption(ui, "SHA-256   ·   Reading the file…"),
                Some(Ok(digest)) => {
                    Text::new(format!("SHA-256   ·   {digest}")).show(ui);
                }
                Some(Err(why)) => caption(ui, &format!("SHA-256   ·   {why}")),
            }
            if Button::new("Open Microsoft's download page").show(ui).clicked() {
                let arm = cfg.architecture.resolved() == Architecture::Aarch64;
                ui.ctx().open_url(egui::OpenUrl::new_tab(if arm { MICROSOFT_ARM64 } else { MICROSOFT }));
            }
            // Nothing to compare until the digest is on screen.
            if matches!(answers.digest, Some(Ok(_))) {
                Checkbox::new(Bind::bound(&mut answers.trusted))
                    .label("I compared this SHA-256 with the value Microsoft publishes and I trust this file")
                    .show(ui);
            }
        } else if existing {
            Text::new("The installer can overwrite this machine’s existing disk. Back up important files first.")
                .show(ui);
        } else if self.mode == Mode::Manual {
            caption(ui, "Follow the installer in the console. It can write to the virtual disk.");
        } else {
            caption(ui, "Create an empty disk now and attach an installer later. The machine will stay powered off.");
        }
        if super::APPLE_MANAGED_HOST
            && self.iso.is_some()
            && self.mode != Mode::Blank
            && cfg.network == Network::Disconnected
        {
            caption(ui, "Network is disconnected. For a network installer, select NAT in machine settings.");
        }
        Divider::horizontal().show(ui);
        if !existing {
            self.engine_picker(ui, machine);
        }
        section(ui, if existing { "Existing disk" } else { "New virtual disk" });
        let engine = if existing { disk_engine } else { self.engine };
        let firmware = match machine.disk.as_ref() {
            Some(disk) => disk.firmware,
            None => self.planned_firmware().or_else(|| compatibility(cfg).ok()).unwrap_or(cfg.firmware),
        };
        let network = match recipe {
            Some(recipe) if recipe.online.is_some() => "NAT during install",
            _ if self.mode == Mode::Guided => "Offline install",
            _ => cfg.network.label(),
        };
        Text::new(format!(
            "{} GiB {}   ·   {}   ·   {}   ·   {}",
            cfg.disk_gib,
            super::disk_format(engine),
            cfg.architecture.resolved().label(),
            firmware.label(),
            network
        ))
        .show(ui);
        caption(
            ui,
            &format!(
                "{} {}   ·   {} MiB memory   ·   No physical devices attached",
                cfg.cpus,
                super::virtual_cpus(cfg.cpus),
                cfg.memory_mib
            ),
        );
        if !existing {
            let mut directory = library.as_os_str().to_os_string();
            directory.push(".machines");
            caption(
                ui,
                &format!(
                    "The disk grows as you use it. Firmware, architecture and capacity are fixed at creation.\nStorage   ·   {}",
                    Path::new(&directory).display()
                ),
            );
        }
        if self.mode == Mode::Guided {
            caption(
                ui,
                match cfg.network {
                    Network::Disconnected if recipe.is_some_and(|recipe| recipe.online.is_some()) => {
                        "The installer powers off when finished. The next boot will be offline."
                    }
                    Network::Disconnected => {
                        "The installer powers off when finished. The next boot will also be offline."
                    }
                    Network::Nat => "The installer powers off when finished. The next boot will use NAT networking.",
                    mode if !super::editor::network_offered(mode) => {
                        "Before the next boot, choose another network mode in Settings."
                    }
                    _ => "The installer powers off when finished. The next boot will use the saved network mode.",
                },
            );
        }
        if !self.error.is_empty() {
            Text::new(self.error.clone()).show(ui);
        }
        let mut result = Response::None;
        let verb = match (self.mode, recipe) {
            (Mode::Blank, _) => "Create disk".into(),
            (Mode::Guided, Some(recipe)) => format!("Install {}", recipe.os),
            (Mode::Guided, None) if self.windows.is_some() => "Install Windows".into(),
            (Mode::Guided, None) => "Install".into(),
            (Mode::Manual, _) if existing => "Boot ISO with disk".into(),
            (Mode::Manual, _) => "Create disk and boot ISO".into(),
        };
        ui.horizontal_wrapped(|ui| {
            let variant = if existing { Variant::DANGER } else { Variant::PRIMARY };
            if Button::new(verb).icon(IconId::new("drive")).variant(variant).show(ui).clicked() {
                match self.submit(machine) {
                    Err(message) => self.error = message,
                    Ok(request) => result = Response::Run(request),
                }
            }
            if super::cancel(ui) {
                result = Response::Back;
            }
        });
        result
    }
}

pub(super) fn field(ui: &mut Ui, label: &'static str, value: &mut String, hint: &'static str, secret: bool) {
    entry(ui, label, value, hint, secret, false);
}

/// A field of a short form that Enter submits: true when Enter was pressed in it. With `focus` it takes the
/// keyboard, which a page asks for once as it opens.
pub(super) fn entry(
    ui: &mut Ui,
    label: &'static str,
    value: &mut String,
    hint: &'static str,
    secret: bool,
    focus: bool,
) -> bool {
    use craft_ui::runtime::focus::FocusRequest;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width(106.);
            Text::new(label).show(ui);
        });
        ui.allocate_ui(egui::vec2(ui.available_width(), 30.), |ui| {
            let field = TextField::new(label, Bind::bound(value)).id_salt(label).placeholder(hint).sizing(Sizing::Fill);
            let field = if secret { field.masked() } else { field };
            let field = if focus { field.submits().request_focus(FocusRequest::Take) } else { field.submits() };
            field.show(ui).submitted
        })
        .inner
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ubuntu() -> Machine {
        Machine {
            id: MachineId::new_v4(),
            config: Definition {
                name: "Lab".into(),
                guest: "Ubuntu Server".into(),
                architecture: Architecture::X86_64,
                cpus: 2,
                memory_mib: 4096, // enough for every recipe
                ..Default::default()
            },
            disk: None,
            forwards: vec![],
            shares: vec![],
            data_disks: vec![],
            created: None,
        }
    }

    #[test]
    fn changing_setup_method_discards_guest_passwords() {
        let machine = ubuntu();
        let mut review = Review::with_recipe(&machine, Some("linux.iso".into()), guided::RECIPES.first().copied());
        assert_eq!(review.mode, Mode::Guided);
        review.account.user = "learner".into();
        review.account.password.push_str("only-a-fixture");
        review.repeat.push_str("not-the-same");
        assert!(review.submit(&machine).is_err());
        review.choose(Mode::Manual);
        assert!(review.account.password.is_empty() && review.repeat.is_empty());
        assert!(matches!(review.submit(&machine), Ok(Request::Start { installer: Some(_), .. })));
        review.choose(Mode::Guided);
        assert!(review.submit(&machine).is_err());
    }

    #[test]
    fn disk_ownership_blocks_guided_and_blank_requests_even_after_review() {
        let mut machine = ubuntu();
        let mut review = Review::with_recipe(&machine, Some("ubuntu.iso".into()), guided::RECIPES.first().copied());
        machine.disk = Some(boxcraft_engine::Disk {
            id: MachineId::new_v4(),
            gib: machine.config.disk_gib,
            firmware: Firmware::Bios,
            architecture: Architecture::X86_64,
        });
        assert!(review.submit(&machine).is_err());
        review.choose(Mode::Blank);
        assert!(review.submit(&machine).is_err());
        let mut manual = Review::with_recipe(&machine, Some("ubuntu.iso".into()), guided::RECIPES.first().copied());
        assert_eq!(manual.mode, Mode::Manual);
        assert!(matches!(manual.submit(&machine), Ok(Request::Start { installer: Some(_), .. })));
    }

    #[test]
    fn guided_request_moves_the_password_out_of_the_desktop() {
        let machine = ubuntu();
        let mut review = Review::with_recipe(&machine, Some("ubuntu.iso".into()), guided::RECIPES.first().copied());
        review.account.user = "student".into();
        review.account.password.push_str("only-a-fixture");
        review.repeat.push_str("only-a-fixture");
        let Ok(Request::Install { account, online, .. }) = review.submit(&machine) else {
            panic!("expected a guided install");
        };
        assert!(!online, "an offline recipe never asks for the network");
        assert_eq!(account.user, "student");
        assert!(!account.password.is_empty());
        assert!(review.account.password.is_empty() && review.repeat.is_empty());
    }

    #[test]
    fn an_online_recipe_is_not_requested_until_the_download_is_accepted() {
        for recipe in guided::RECIPES.iter().filter(|recipe| recipe.online.is_some()) {
            // A machine each recipe takes: an Arm64 recipe needs the Arm board with UEFI.
            let mut machine = ubuntu();
            if recipe.arch == Architecture::Aarch64 {
                machine.config.architecture = Architecture::Aarch64;
                machine.config.firmware = Firmware::Uefi;
            }
            let mut review = Review::with_recipe(&machine, Some("any.iso".into()), Some(recipe));
            let fill = |review: &mut Review| {
                review.account.user = "student".into();
                review.account.password.push_str("only-a-fixture");
                review.repeat.push_str("only-a-fixture");
            };
            fill(&mut review);
            assert!(review.submit(&machine).err().unwrap().contains("network download"));
            review.online = true;
            // Leaving guided setup withdraws the agreement along with the passwords.
            review.choose(Mode::Manual);
            review.choose(Mode::Guided);
            fill(&mut review);
            assert!(review.submit(&machine).is_err());
            review.online = true;
            assert!(matches!(review.submit(&machine), Ok(Request::Install { online: true, .. })));
        }
    }

    #[test]
    fn windows_media_is_not_requested_until_the_file_is_trusted_and_asks_for_nothing_unanswered() {
        let mut machine = ubuntu();
        machine.config.disk_gib = windows::DISK_GIB - 1;
        let digest = || Windows { digest: Some(Ok("00".into())), ..Default::default() };
        // Smaller than Microsoft's minimum: guided setup is not suggested.
        assert_eq!(
            Review::with_media(&machine, Some("win.iso".into()), None, Some(digest()), Vec::new()).mode,
            Mode::Manual
        );
        machine.config.disk_gib = windows::DISK_GIB;
        let mut review = Review::with_media(&machine, Some("win.iso".into()), None, Some(digest()), Vec::new());
        assert_eq!(review.mode, Mode::Guided);
        let fill = |review: &mut Review| {
            review.account.user = "student".into();
            review.account.password.push_str("only-a-fixture");
            review.repeat.push_str("only-a-fixture");
        };
        fill(&mut review);
        assert!(review.submit(&machine).err().unwrap().contains("SHA-256"));
        let answers = review.windows.as_mut().unwrap();
        (answers.trusted, answers.license) = (true, true);
        // Leaving guided setup withdraws both confirmations along with the passwords.
        review.choose(Mode::Manual);
        review.choose(Mode::Guided);
        fill(&mut review);
        assert!(review.submit(&machine).is_err());
        review.windows.as_mut().unwrap().trusted = true;
        // The Windows rules are checked before a disk exists: a host name of 17 characters is refused.
        review.account.host = "sixteen-letters-x".into();
        assert!(review.submit(&machine).err().unwrap().contains("15 characters"));
        review.account.host = "lab".into();
        let Ok(Request::InstallWindows { account, answers, .. }) = review.submit(&machine) else {
            panic!("expected a guided Windows install");
        };
        let rendered = answers.answers(&account);
        // No edition, key or licence acceptance is ever supplied for the user.
        assert!(rendered.unverified_media && !rendered.accept_license);
        assert!(rendered.edition.is_none() && rendered.product_key.is_none());
        assert!(review.account.password.is_empty() && review.repeat.is_empty());
    }

    fn offer(engine: DiskEngine, firmware: Result<Firmware, &str>) -> EngineOffer {
        EngineOffer { engine, firmware: firmware.map_err(String::from) }
    }

    fn arm() -> Machine {
        let mut machine = ubuntu();
        machine.config.architecture = Architecture::Aarch64;
        machine
    }

    #[test]
    fn the_new_disk_takes_qemu_first_and_only_an_engine_that_can_run_the_machine() {
        let machine = arm();
        let both = vec![offer(DiskEngine::Qemu, Ok(Firmware::Uefi)), offer(DiskEngine::Apple, Ok(Firmware::Uefi))];
        let mut review = Review::with_media(&machine, None, None, None, both);
        assert_eq!((review.engine, review.choice()), (Some(DiskEngine::Qemu), EngineChoice::Qemu));
        review.pick_engine(DiskEngine::Apple);
        // The engine is asked for by name, so it refuses instead of taking the other one.
        assert!(matches!(review.submit(&machine), Ok(Request::Allocate(EngineChoice::Native))));

        // QEMU not found: the host's own engine is taken, and QEMU cannot be picked.
        let missing =
            vec![offer(DiskEngine::Qemu, Err("QEMU was not found")), offer(DiskEngine::Apple, Ok(Firmware::Uefi))];
        let mut review = Review::with_media(&machine, Some("linux.iso".into()), None, None, missing);
        assert_eq!(review.engine, Some(DiskEngine::Apple));
        review.pick_engine(DiskEngine::Qemu);
        assert_eq!(review.engine, Some(DiskEngine::Apple));
        assert!(matches!(review.submit(&machine), Ok(Request::Start { engine: EngineChoice::Native, .. })));

        // An x86 machine on a Mac: QEMU alone, with the firmware QEMU gives it.
        let emulated = vec![offer(DiskEngine::Qemu, Ok(Firmware::Bios)), offer(DiskEngine::Apple, Err("native only"))];
        let mut review = Review::with_media(&ubuntu(), None, None, None, emulated);
        review.pick_engine(DiskEngine::Apple);
        assert_eq!((review.engine, review.planned_firmware()), (Some(DiskEngine::Qemu), Some(Firmware::Bios)));

        // Nothing can run it: nothing is picked and the engine decides, which then refuses with its reasons.
        let none = vec![offer(DiskEngine::Qemu, Err("no QEMU")), offer(DiskEngine::Apple, Err("native only"))];
        assert_eq!(Review::with_media(&machine, None, None, None, none).choice(), EngineChoice::Automatic);
    }

    #[test]
    fn guided_setup_needs_the_qemu_engine_and_leaving_it_withdraws_the_confirmations() {
        let machine = ubuntu();
        let engines = vec![offer(DiskEngine::Qemu, Ok(Firmware::Bios)), offer(DiskEngine::Apple, Ok(Firmware::Uefi))];
        let recipe = guided::RECIPES.first().copied();
        let mut review = Review::with_media(&machine, Some("linux.iso".into()), recipe, None, engines.clone());
        assert_eq!(review.mode, Mode::Guided);
        review.account.password.push_str("only-a-fixture");
        review.pick_engine(DiskEngine::Apple);
        assert_eq!(review.mode, Mode::Manual);
        assert!(review.account.password.is_empty());
        assert!(review.eligibility(&machine.config).unwrap_err().contains("QEMU disk"));
        review.choose(Mode::Guided);
        assert!(review.submit(&machine).err().unwrap().contains("QEMU disk"));
        review.pick_engine(DiskEngine::Qemu);
        assert_eq!(review.eligibility(&machine.config), Ok(()));
        // Without QEMU the refusal carries the reason QEMU is missing.
        let missing = vec![offer(DiskEngine::Qemu, Err("QEMU was not found")), engines[1].clone()];
        let review = Review::with_media(&machine, Some("linux.iso".into()), recipe, None, missing);
        assert_eq!(review.mode, Mode::Manual);
        assert!(review.eligibility(&machine.config).unwrap_err().contains("QEMU was not found"));
    }

    #[test]
    fn windows_on_arm_is_guided_only_on_an_apple_silicon_mac_for_a_machine_labelled_windows() {
        let mut config = arm().config;
        (config.cpus, config.memory_mib, config.disk_gib) = (windows::CPUS, windows::MEMORY_MIB, windows::DISK_GIB);
        config.guest = "Windows 11".into();
        assert_eq!(guided_eligibility(&config, None, true).is_ok(), crate::APPLE_MANAGED_HOST);
        assert_eq!(windows_target(&config), windows::Target::Arm { tpm: false, secure_boot: false });
        if crate::APPLE_MANAGED_HOST {
            config.guest = "Fedora".into();
            assert!(guided_eligibility(&config, None, true).unwrap_err().contains("set to Windows"));
            config.guest = "Windows 11".into();
            config.disk_gib -= 1;
            assert!(guided_eligibility(&config, None, true).is_err());
        }
    }

    /// The picker as a screen reader and the keyboard meet it: one named group, the engine that cannot
    /// run the machine off with its reason beside it, and the other one picked.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn the_engine_picker_names_both_engines_and_turns_off_the_one_that_cannot_run_the_machine() {
        use craft_ui::testing::Fixture;
        let labels = |engines: Vec<EngineOffer>| {
            let machine = arm();
            let mut review = Review::with_media(&machine, None, None, None, engines);
            let mut fixture = Fixture::new(move |ui| {
                review.show(ui, &machine, Path::new("/library.json"), None);
            });
            fixture.room(egui::vec2(900., 700.)).settle();
            let tree = fixture.tree();
            let named: Vec<(String, bool)> = tree
                .keys()
                .into_iter()
                .filter_map(|key| Some((tree.name_of(key)?.to_owned(), tree.is_disabled_key(key))))
                .collect();
            named
        };
        let has = |named: &[(String, bool)], name: &str, disabled: bool| {
            named.iter().any(|(label, off)| label == name && *off == disabled)
        };
        let both =
            labels(vec![offer(DiskEngine::Qemu, Ok(Firmware::Uefi)), offer(DiskEngine::Apple, Ok(Firmware::Uefi))]);
        assert!(has(&both, "QEMU", false) && has(&both, "Apple Virtualization", false), "{both:?}");
        assert!(has(&both, "Disk engine", false) && both.iter().any(|(label, _)| label.contains("GiB QCOW2")));
        assert!(both.iter().any(|(label, _)| label.contains("fixed once the disk exists")));

        let hidden = labels(vec![
            offer(DiskEngine::Qemu, Err("QEMU was not found")),
            offer(DiskEngine::Apple, Ok(Firmware::Uefi)),
        ]);
        assert!(has(&hidden, "QEMU", true) && has(&hidden, "Apple Virtualization", false), "{hidden:?}");
        assert!(hidden.iter().any(|(label, _)| label.contains("Not available: QEMU was not found")));
        assert!(hidden.iter().any(|(label, _)| label.contains("GiB raw image")));
    }

    /// The picker is one Tab stop, and the arrow keys with Space pick the other engine.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn the_engine_picker_is_reached_and_changed_by_keyboard() {
        use craft_ui::testing::Fixture;
        use std::{cell::RefCell, rc::Rc};
        let machine = arm();
        let engines = vec![offer(DiskEngine::Qemu, Ok(Firmware::Uefi)), offer(DiskEngine::Apple, Ok(Firmware::Uefi))];
        let review = Rc::new(RefCell::new(Review::with_media(&machine, None, None, None, engines)));
        let shown = Rc::clone(&review);
        let mut fixture = Fixture::new(move |ui| {
            shown.borrow_mut().show(ui, &machine, Path::new("/library.json"), None);
        });
        fixture.room(egui::vec2(900., 700.)).settle();
        let on_picker = |fixture: &Fixture| {
            let tree = fixture.tree();
            matches!(tree.name_of(tree.focused_key()), Some("QEMU" | "Apple Virtualization"))
        };
        for _ in 0..40 {
            if on_picker(&fixture) {
                break;
            }
            fixture.key(egui::Key::Tab, egui::Modifiers::NONE);
            fixture.settle();
        }
        assert!(on_picker(&fixture), "Tab reaches the engine picker");
        fixture.key(egui::Key::ArrowRight, egui::Modifiers::NONE);
        fixture.key(egui::Key::Space, egui::Modifiers::NONE);
        fixture.settle();
        assert_eq!(review.borrow().engine, Some(DiskEngine::Apple));
        assert!(on_picker(&fixture), "the keyboard stays on the picker after a pick");
    }

    #[test]
    fn no_media_and_incompatible_guests_have_safe_defaults() {
        let mut machine = ubuntu();
        let mut review = Review::new(&machine, None);
        assert!(matches!(review.submit(&machine), Ok(Request::Allocate(_))));
        // Guided setup stays off without a recipe for the media, whatever the guest is called.
        assert_eq!(Review::new(&machine, Some("ubuntu.iso".into())).mode, Mode::Manual);
        for recipe in guided::RECIPES {
            let mut machine = machine.clone();
            machine.config.memory_mib = recipe.memory_mib;
            machine.config.architecture = recipe.arch;
            assert_eq!(Review::with_recipe(&machine, Some("any.iso".into()), Some(recipe)).mode, Mode::Guided);
        }
        machine.config.firmware = Firmware::Uefi;
        let review = Review::with_recipe(&machine, Some("linux.iso".into()), guided::RECIPES.first().copied());
        assert_eq!(review.mode, Mode::Manual);
        machine.config.firmware = Firmware::Bios;
        machine.config.memory_mib = 256;
        assert!(guided_eligibility(&machine.config, guided::RECIPES.first().copied(), false).is_err());
        // Windows media alone may use UEFI, and only with both Secure Boot firmware and the TPM.
        let mut config = machine.config.clone();
        (config.firmware, config.cpus) = (Firmware::Uefi, windows::CPUS);
        (config.memory_mib, config.disk_gib) = (windows::MEMORY_MIB, windows::DISK_GIB);
        config.secure_boot = boxcraft_engine::SecureBoot::Capable;
        assert!(guided_eligibility(&config, None, true).unwrap_err().contains("Secure Boot and a TPM"));
        config.tpm = true;
        assert_eq!(guided_eligibility(&config, None, true), Ok(()));
        assert!(guided_eligibility(&config, guided::RECIPES.first().copied(), false).is_err());
        config.secure_boot = boxcraft_engine::SecureBoot::Off;
        assert!(guided_eligibility(&config, None, true).is_err());
    }

    #[test]
    fn an_arm64_recipe_needs_an_arm64_uefi_machine_not_labelled_windows() {
        let arm = guided::RECIPES.iter().copied().find(|recipe| recipe.arch == Architecture::Aarch64);
        let mut config = ubuntu().config;
        assert!(guided_eligibility(&config, arm, false).unwrap_err().contains("Arm64 QEMU disk machine"));
        config.architecture = Architecture::Aarch64;
        assert_eq!(guided_eligibility(&config, arm, false), Ok(()));
        config.firmware = Firmware::Bios;
        assert!(guided_eligibility(&config, arm, false).is_err());
        config.firmware = Firmware::Uefi;
        config.guest = "Windows 11".into();
        assert!(guided_eligibility(&config, arm, false).is_err());
        // The x86-64 recipes still need a PC.
        config.guest = "Debian".into();
        assert!(guided_eligibility(&config, guided::RECIPES.first().copied(), false).is_err());
    }

    #[test]
    fn a_recipe_this_computer_cannot_run_is_not_suggested_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let machine = ubuntu();
        for recipe in guided::RECIPES.iter().filter(|recipe| recipe.arch == machine.config.architecture) {
            let iso = dir.path().join("installer.iso");
            std::fs::File::create(&iso).unwrap().set_len(recipe.media().unwrap().iso_size).unwrap();
            let review = Review::new(&machine, Some(iso));
            match recipe.host_refusal() {
                Some(refusal) => {
                    assert_eq!(review.mode, Mode::Manual);
                    assert_eq!(review.eligibility(&machine.config), Err(refusal));
                }
                None => assert!(review.host.is_none()),
            }
        }
    }
}
