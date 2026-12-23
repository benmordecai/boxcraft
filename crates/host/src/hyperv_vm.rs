//! A Hyper-V disk guest that runs on without BoxCraft's window.
//!
//! A Hyper-V VM lives in the Hyper-V service, not in BoxCraft. When its console closes and the machine
//! is set to keep running, BoxCraft leaves the temporary VM the management script made and marks the
//! disk's folder. From then on everything goes through the Hyper-V WMI provider (`root\virtualization\v2`),
//! never a script host: the VM's state, power requests, and a console that draws the guest and sends it
//! keys and pointer moves. When the guest is off, BoxCraft removes the VM and keeps the disk.
//!
//! Only a VM the script named `BoxCraft-…` with this machine's disk attached is ever touched. The logic
//! runs on every host against a fake [`Cim`]; the Windows wiring is in `hyperv_vm/wmi.rs`.
//!
//! Public sources: Microsoft's pages on `Msvm_ComputerSystem.RequestStateChange`,
//! `Msvm_VirtualSystemManagementService` (`DestroySystem`, `GetVirtualSystemThumbnailImage`),
//! `Msvm_Keyboard`, `Msvm_SyntheticMouse`, `Msvm_ShutdownComponent`, `Msvm_KvpExchangeComponent` and
//! `Msvm_GuestFileService`.
use crate::gpu_partition::{Cim, Object, Value, literal, run, service};
use crate::{Control, Frame, Notice};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};

/// The file beside a disk whose guest was left running. BoxCraft asks Hyper-V about the disk only while
/// it is there, so listing machines stays quick.
pub const MARKER: &str = "hyperv-background";
/// The name the management script gives each VM it makes.
const PREFIX: &str = "BoxCraft-";
const OFF: u16 = 3;
const RUN: u16 = 2;
const PAUSE: u16 = 9;
const RESET: u16 = 11;
pub const NO_SHUTDOWN: &str = "This guest has no shutdown service. Use Power off.";

/// Where the marker of this disk goes.
pub fn marker(disk: &Path) -> PathBuf {
    disk.with_file_name(MARKER)
}

/// What Hyper-V says about a VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Paused,
    Off,
    /// Starting, saving, stopping or another passing state. The disk is still in use.
    Changing,
    /// There is no BoxCraft VM with this disk.
    Gone,
}

impl State {
    /// From `Msvm_ComputerSystem.EnabledState`.
    fn of(enabled: Option<u64>) -> Self {
        match enabled {
            Some(2) => Self::Running,
            Some(3) => Self::Off,
            Some(32768) => Self::Paused,
            _ => Self::Changing,
        }
    }
    /// The guest still holds its disk.
    pub fn holds_disk(self) -> bool {
        !matches!(self, Self::Off | Self::Gone)
    }
    /// As `machine_state` reports it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running | Self::Changing => "running",
            Self::Paused => "paused",
            Self::Off | Self::Gone => "off",
        }
    }
}

/// BoxCraft's VM for one disk.
#[derive(Clone, Debug, PartialEq)]
pub struct Vm {
    pub id: String,
    /// The `Msvm_ComputerSystem` object, for power requests.
    pub path: String,
    pub state: State,
}

fn plain(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// `Microsoft:<VM GUID>\...` is a setting of that VM.
fn vm_of(instance: &str) -> Option<String> {
    let rest = instance.strip_prefix("Microsoft:")?;
    let id = &rest[..rest.find('\\')?];
    (id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| id.to_owned())
}

/// BoxCraft's temporary VM with `disk` attached. A VM the owner made, under any other name, is never one.
pub fn owned(v2: &dyn Cim, disk: &str) -> Result<Option<Vm>, String> {
    let disk = plain(disk);
    let attached = v2.query("SELECT InstanceID, HostResource FROM Msvm_StorageAllocationSettingData")?;
    let mut ids: Vec<String> = attached
        .iter()
        .filter(|item| item.texts("HostResource").iter().any(|path| plain(path).eq_ignore_ascii_case(disk)))
        .filter_map(|item| vm_of(item.text("InstanceID")?))
        .collect();
    ids.sort();
    ids.dedup();
    for id in ids {
        let name = literal(&id)?;
        for system in v2.query(&format!("SELECT * FROM Msvm_ComputerSystem WHERE Name = {name}"))? {
            if system.text("ElementName").is_some_and(|name| name.starts_with(PREFIX)) {
                return Ok(Some(Vm { id, path: system.path.clone(), state: State::of(system.number("EnabledState")) }));
            }
        }
    }
    Ok(None)
}

/// The state of BoxCraft's VM for `disk`.
pub fn state(v2: &dyn Cim, disk: &str) -> Result<State, String> {
    Ok(owned(v2, disk)?.map_or(State::Gone, |vm| vm.state))
}

/// Cut the power of BoxCraft's VM for `disk` if it runs, then remove the VM. Hyper-V keeps the disk: only
/// the VM's own configuration goes. Nothing to do when there is no such VM.
pub fn reclaim(v2: &dyn Cim, disk: &str) -> Result<(), String> {
    let Some(vm) = owned(v2, disk)? else { return Ok(()) };
    if vm.state != State::Off {
        request(v2, &vm, OFF)?;
    }
    run(v2, &service(v2)?.path, "DestroySystem", &[("AffectedSystem", Value::Text(vm.path))]).map(drop)
}

/// Before a start: a VM left powered off is removed, and one that still runs is refused, so the disk is
/// never attached twice.
pub fn before_start(v2: &dyn Cim, disk: &str) -> Result<(), String> {
    match owned(v2, disk)? {
        Some(vm) if vm.state.holds_disk() => Err(RUNNING.into()),
        Some(_) => reclaim(v2, disk),
        None => Ok(()),
    }
}

pub const RUNNING: &str = "This machine is running in the background. Reconnect to it, or power it off, first.";

fn request(v2: &dyn Cim, vm: &Vm, state: u16) -> Result<(), String> {
    run(v2, &vm.path, "RequestStateChange", &[("RequestedState", Value::U16(state))]).map(drop)
}

/// The one object of `class` that belongs to the VM, such as its keyboard.
fn device(v2: &dyn Cim, class: &str, vm: &Vm) -> Result<Option<Object>, String> {
    Ok(v2.query(&format!("SELECT * FROM {class} WHERE SystemName = {}", literal(&vm.id)?))?.into_iter().next())
}

/// Ask the guest's shutdown service to shut it down. A guest without one keeps running.
fn shutdown(v2: &dyn Cim, vm: &Vm) -> Result<(), String> {
    let guest = device(v2, "Msvm_ShutdownComponent", vm)?;
    let ok = |guest: &Object| match guest.props.get("OperationalStatus") {
        Some(Value::List(status)) => status.first().and_then(Value::number) == Some(2),
        _ => false,
    };
    let guest = guest.filter(ok).ok_or(NO_SHUTDOWN)?;
    let args = [("Force", Value::Bool(true)), ("Reason", Value::Text("BoxCraft".into()))];
    run(v2, &guest.path, "InitiateShutdown", &args).map(drop).map_err(|_| NO_SHUTDOWN.to_owned())
}

/// What a power request did.
#[derive(Debug, PartialEq, Eq)]
pub enum Done {
    /// The guest goes on, with this notice for the console when there is one.
    On(Option<Said>),
    /// The power is cut. The caller removes the VM.
    Off,
}

/// What a request has the console say.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    Running,
    Paused,
    Message(String),
}

impl From<Said> for Notice {
    fn from(notice: Said) -> Self {
        match notice {
            Said::Running => Notice::Running,
            Said::Paused => Notice::Paused,
            Said::Message(text) => Notice::Message(text),
        }
    }
}

/// A power request for a guest with or without its console: pause, resume, shut down, reset, power off and
/// Ctrl+Alt+Delete. Other controls belong to a console.
pub fn power(v2: &dyn Cim, vm: &Vm, control: Control) -> Result<Done, String> {
    match control {
        Control::PowerOff => request(v2, vm, OFF).map(|()| Done::Off),
        Control::Shutdown => shutdown(v2, vm).map(|()| Done::On(None)),
        Control::Reset => request(v2, vm, RESET).map(|()| Done::On(None)),
        Control::Pause => request(v2, vm, PAUSE).map(|()| Done::On(Some(Said::Paused))),
        Control::Resume => request(v2, vm, RUN).map(|()| Done::On(Some(Said::Running))),
        Control::CtrlAltDel => {
            let keyboard = device(v2, "Msvm_Keyboard", vm)?.ok_or("The guest has no Hyper-V keyboard")?;
            run(v2, &keyboard.path, "TypeCtrlAltDel", &[]).map(|_| Done::On(None))
        }
        _ => Err("Open the guest's console for this.".into()),
    }
}

/// The parts of a console that outlive a single request.
pub(crate) struct Link {
    pub frame: Arc<Mutex<Option<Frame>>>,
    pub notices: Sender<Notice>,
    pub paste: Arc<Mutex<std::collections::VecDeque<String>>>,
}

/// How a console ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// The console was closed. The guest runs on.
    Detached,
    /// The guest is off, or its VM is gone. The caller removes the VM.
    Off,
}

/// The console's own state between polls.
struct Seen {
    width: u16,
    height: u16,
    paused: bool,
    /// The guest's synthetic mouse driver runs. Firmware and some systems never start one.
    mouse: bool,
    warned: bool,
    held: u8,
    told: String,
}

/// Draw and drive the guest of `vm` until its console is dropped or the guest is off. `wait` sleeps between
/// frames; tests pass a function that does not.
pub(crate) fn serve(v2: &dyn Cim, vm: &Vm, controls: &Receiver<Control>, link: &Link, wait: &dyn Fn()) -> Ended {
    let id = match literal(&vm.id) {
        Ok(id) => id,
        Err(error) => return fail(link, error),
    };
    let (settings, manager) = match (settings(v2, &id), service(v2)) {
        (Ok(settings), Ok(manager)) => (settings, manager.path),
        (Err(error), _) | (_, Err(error)) => return fail(link, error),
    };
    let mut seen = Seen {
        width: 0,
        height: 0,
        paused: vm.state == State::Paused,
        mouse: false,
        warned: false,
        held: 0,
        told: String::new(),
    };
    let _ = link.notices.send(if seen.paused { Notice::Paused } else { Notice::Running });
    let mut tick = 0u64;
    loop {
        let mut point = None;
        for _ in 0..40 {
            let control = match controls.try_recv() {
                Ok(control) => control,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ended::Detached,
            };
            // Moves arrive faster than WMI takes them. Only the last one before another request is sent.
            if let Control::Pointer(x, y, buttons) = control {
                if !seen.mouse {
                    if buttons != 0 && !seen.warned {
                        seen.warned = true;
                        let _ = link.notices.send(Notice::Message(NO_POINTER.into()));
                    }
                    continue;
                }
                if buttons == seen.held {
                    point = Some((x, y));
                    continue;
                }
                point = Some((x, y));
            }
            if let Some((x, y)) = point.take() {
                report(link, move_to(v2, vm, x, y));
            }
            match control {
                Control::Pointer(_, _, buttons) => {
                    report(link, press(v2, vm, seen.held, buttons));
                    seen.held = buttons;
                }
                control => match act(v2, vm, control, link) {
                    Ok(Done::Off) => return Ended::Off,
                    Ok(Done::On(notice)) => {
                        match notice {
                            Some(Said::Paused) => seen.paused = true,
                            Some(Said::Running) => seen.paused = false,
                            _ => {}
                        }
                        if let Some(notice) = notice {
                            let _ = link.notices.send(notice.into());
                        }
                    }
                    Err(error) => {
                        let _ = link.notices.send(Notice::Error(error));
                    }
                },
            }
        }
        if let Some((x, y)) = point {
            report(link, move_to(v2, vm, x, y));
        }
        if tick.is_multiple_of(10) && !poll(v2, vm, &id, &mut seen, tick, link) {
            return Ended::Off;
        }
        // Requests fail some seconds before Hyper-V reports that a guest powered itself off. The next poll
        // finds out, so a failed picture is skipped.
        if seen.width > 0
            && !seen.paused
            && let Ok(Some(frame)) = thumbnail(v2, &settings, &manager, (seen.width, seen.height))
            && let Ok(mut slot) = link.frame.lock()
        {
            *slot = Some(frame);
        }
        tick += 1;
        wait();
    }
}

pub const NO_POINTER: &str = "No pointer: this guest has not started a Hyper-V mouse driver. Use the keyboard.";

fn fail(link: &Link, error: String) -> Ended {
    let _ = link.notices.send(Notice::Error(error));
    Ended::Detached
}

fn report(link: &Link, result: Result<(), String>) {
    if let Err(error) = result {
        let _ = link.notices.send(Notice::Error(error));
    }
}

fn bytes(value: Option<&Value>) -> Vec<u8> {
    match value {
        Some(Value::List(items)) => items.iter().filter_map(|item| u8::try_from(item.number()?).ok()).collect(),
        _ => Vec::new(),
    }
}

/// Every tenth frame: whether the guest still runs, its pointer driver, the display size and, now and then,
/// what its key-value daemon reports. False when the guest is off.
fn poll(v2: &dyn Cim, vm: &Vm, id: &str, seen: &mut Seen, tick: u64, link: &Link) -> bool {
    let system = match v2.get(&vm.path) {
        Ok(system) => system,
        // The VM is gone.
        Err(_) => return false,
    };
    match State::of(system.number("EnabledState")) {
        State::Off | State::Gone => return false,
        State::Paused if !seen.paused => {
            seen.paused = true;
            let _ = link.notices.send(Notice::Paused);
        }
        State::Running if seen.paused => {
            seen.paused = false;
            let _ = link.notices.send(Notice::Running);
        }
        _ => {}
    }
    // Enabled (2) once a guest driver opens the synthetic mouse.
    let mouse = device(v2, "Msvm_SyntheticMouse", vm).ok().flatten().and_then(|m| m.number("EnabledState")) == Some(2);
    if mouse && seen.warned {
        seen.warned = false;
    }
    seen.mouse = mouse;
    if let Ok(Some(size)) = display(v2, id) {
        (seen.width, seen.height) = size;
    }
    if tick.is_multiple_of(30)
        && let Ok(Some(kvp)) = device(v2, "Msvm_KvpExchangeComponent", vm)
    {
        let items = kvp.texts("GuestIntrinsicExchangeItems");
        let line = guest_line(&items);
        if !line.is_empty() && line != seen.told {
            seen.told.clone_from(&line);
            let _ = link.notices.send(Notice::Guest(crate::hyperv::guest(&line)));
        }
    }
    true
}

/// The size of the guest's display. A Generation 1 VM has two heads, and the emulated one keeps its last
/// size after the guest leaves it, so the one in use comes first.
fn display(v2: &dyn Cim, id: &str) -> Result<Option<(u16, u16)>, String> {
    let heads = v2.query(&format!("SELECT * FROM Msvm_VideoHead WHERE SystemName = {id}"))?;
    let mut heads: Vec<_> =
        heads.into_iter().filter(|head| head.number("CurrentHorizontalResolution").unwrap_or(0) > 0).collect();
    heads.sort_by_key(|head| head.number("EnabledState") != Some(2));
    Ok(heads.first().map(|head| {
        let size = |name| head.number(name).and_then(|n| u16::try_from(n).ok()).unwrap_or(0);
        (size("CurrentHorizontalResolution"), size("CurrentVerticalResolution"))
    }))
}

/// The guest's screen at its own size, as Hyper-V's thumbnail of it.
fn thumbnail(
    v2: &dyn Cim,
    settings: &str,
    manager: &str,
    (width, height): (u16, u16),
) -> Result<Option<Frame>, String> {
    let out = v2.call(
        manager,
        "GetVirtualSystemThumbnailImage",
        &[
            ("TargetSystem", Value::Text(settings.into())),
            ("WidthPixels", Value::U16(width)),
            ("HeightPixels", Value::U16(height)),
        ],
    )?;
    Ok(crate::hyperv::decode(width.into(), height.into(), &bytes(out.get("ImageData"))))
}

/// The settings object the thumbnail is taken of.
fn settings(v2: &dyn Cim, id: &str) -> Result<String, String> {
    let found = v2.query(&format!(
        "SELECT * FROM Msvm_VirtualSystemSettingData WHERE VirtualSystemIdentifier = {id} AND VirtualSystemType = 'Microsoft:Hyper-V:System:Realized'"
    ))?;
    found
        .into_iter()
        .next()
        .map(|settings| settings.path)
        .ok_or_else(|| "Hyper-V did not list the guest's settings".into())
}

/// One picture of the guest's screen, without a console.
pub fn capture(v2: &dyn Cim, vm: &Vm) -> Result<Frame, String> {
    let id = literal(&vm.id)?;
    let size = display(v2, &id)?.ok_or("The guest shows nothing yet.")?;
    thumbnail(v2, &settings(v2, &id)?, &service(v2)?.path, size)?.ok_or_else(|| "Hyper-V returned no picture.".into())
}

/// The guest's report as the console reads it: OS name, release, host name, IPv4 and IPv6 lists, by tabs.
/// Empty until the daemon names its OS. Each item is an embedded `Msvm_KvpExchangeDataItem` in CIM-XML.
pub fn guest_line(items: &[&str]) -> String {
    let pairs: Vec<(String, String)> =
        items.iter().filter_map(|item| Some((property(item, "Name")?, property(item, "Data")?))).collect();
    let field = |name: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>())
            .unwrap_or_default()
    };
    if field("OSName").is_empty() {
        return String::new();
    }
    ["OSName", "OSMajorVersion", "FullyQualifiedDomainName", "NetworkAddressIPv4", "NetworkAddressIPv6"]
        .map(field)
        .join("\t")
}

/// The value of one property in a CIM-XML instance, unescaped. The guest wrote it, so nothing else is read.
fn property(xml: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!(r#"<PROPERTY NAME="{name}""#))?;
    let rest = &xml[start..];
    let end = rest.find("</PROPERTY>")?;
    let body = &rest[..end];
    let value = body.find("<VALUE>").map_or("", |at| {
        let text = &body[at + 7..];
        &text[..text.find("</VALUE>").unwrap_or(text.len())]
    });
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

fn move_to(v2: &dyn Cim, vm: &Vm, x: u16, y: u16) -> Result<(), String> {
    let mouse = device(v2, "Msvm_SyntheticMouse", vm)?.ok_or("The guest has no Hyper-V mouse")?;
    let args = [("HorizontalPosition", Value::I32(x.into())), ("VerticalPosition", Value::I32(y.into()))];
    run(v2, &mouse.path, "SetAbsolutePosition", &args).map(drop)
}

/// The console's mask is left 1, middle 2, right 4, wheel up 8 and wheel down 16. Hyper-V numbers the
/// buttons left 1, right 2 and middle 3, and counts one wheel notch as 120. Only changes are sent.
pub(crate) fn button_changes(held: u8, buttons: u8) -> Vec<(&'static str, Value, Option<bool>)> {
    let mut changes = Vec::new();
    for (bit, index) in [(1, 1), (2, 3), (4, 2)] {
        if (buttons ^ held) & bit != 0 {
            changes.push(("SetButtonState", Value::U32(index), Some(buttons & bit != 0)));
        }
    }
    for (bit, delta) in [(8, 120), (16, -120)] {
        if buttons & !held & bit != 0 {
            changes.push(("SetScrollPosition", Value::I32(delta), None));
        }
    }
    changes
}

fn press(v2: &dyn Cim, vm: &Vm, held: u8, buttons: u8) -> Result<(), String> {
    let changes = button_changes(held, buttons);
    if changes.is_empty() {
        return Ok(());
    }
    let mouse = device(v2, "Msvm_SyntheticMouse", vm)?.ok_or("The guest has no Hyper-V mouse")?;
    for (method, value, down) in changes {
        match down {
            Some(down) => run(v2, &mouse.path, method, &[("ButtonIndex", value), ("IsDown", Value::Bool(down))])?,
            None => run(v2, &mouse.path, method, &[("ScrollPositionDelta", value)])?,
        };
    }
    Ok(())
}

/// One console request other than the pointer.
fn act(v2: &dyn Cim, vm: &Vm, control: Control, link: &Link) -> Result<Done, String> {
    match control {
        Control::Key(sym, down) => {
            let Some(key) = crate::keys::virtual_key(sym) else { return Ok(Done::On(None)) };
            let keyboard = device(v2, "Msvm_Keyboard", vm)?.ok_or("The guest has no Hyper-V keyboard")?;
            let method = if down { "PressKey" } else { "ReleaseKey" };
            run(v2, &keyboard.path, method, &[("keyCode", Value::U32(key.into()))]).map(|_| Done::On(None))
        }
        Control::Link(up) => cable(v2, vm, up),
        Control::SendFile => {
            let line = link.paste.lock().ok().and_then(|mut queue| queue.pop_front());
            match line.as_deref().and_then(|line| line.strip_prefix("copy\t")?.split_once('\t')) {
                Some((source, folder)) => copy(v2, vm, source, folder),
                None => Ok(Done::On(None)),
            }
        }
        // No clipboard channel here. The payload is taken so a later file
        // send cannot pick it up in place of its own.
        Control::Paste => {
            let _ = link.paste.lock().map(|mut queue| queue.pop_front());
            Ok(Done::On(None))
        }
        Control::Motion(..) | Control::Eject | Control::Resize(..) | Control::Monitor(_) | Control::Pointer(..) => {
            Ok(Done::On(None))
        }
        control => power(v2, vm, control),
    }
}

/// Connect or pull the cable of the guest's network adapter. A guest without one is left alone.
fn cable(v2: &dyn Cim, vm: &Vm, up: bool) -> Result<Done, String> {
    let prefix = literal(&format!("Microsoft:{}%", vm.id))?;
    let ports =
        v2.query(&format!("SELECT * FROM Msvm_EthernetPortAllocationSettingData WHERE InstanceID LIKE {prefix}"))?;
    if ports.is_empty() {
        return Ok(Done::On(None));
    }
    let changes = ports
        .into_iter()
        .map(|mut port| {
            port.props.insert("EnabledState".into(), Value::U16(if up { 2 } else { 3 }));
            Value::Text(crate::gpu_partition::embedded(&port))
        })
        .collect();
    run(v2, &service(v2)?.path, "ModifyResourceSettings", &[("ResourceSettings", Value::List(changes))])?;
    let text = if up { "Network connected" } else { "Network disconnected" };
    Ok(Done::On(Some(Said::Message(text.into()))))
}

/// Copy one host file into a guest folder through the Guest Service Interface, which stays off until a file
/// is first sent. An existing file is never replaced, and the folder must exist.
fn copy(v2: &dyn Cim, vm: &Vm, source: &str, folder: &str) -> Result<Done, String> {
    let size = std::fs::metadata(source).map_err(|e| format!("Cannot read {source} ({e})"))?.len();
    let prefix = literal(&format!("Microsoft:{}%", vm.id))?;
    let services =
        format!("SELECT * FROM Msvm_GuestServiceInterfaceComponentSettingData WHERE InstanceID LIKE {prefix}");
    let changes: Vec<_> = v2
        .query(&services)?
        .into_iter()
        .filter(|channel| channel.number("EnabledState") != Some(2))
        .map(|mut channel| {
            channel.props.insert("EnabledState".into(), Value::U16(2));
            Value::Text(crate::gpu_partition::embedded(&channel))
        })
        .collect();
    if !changes.is_empty() {
        run(v2, &service(v2)?.path, "ModifyResourceSettings", &[("ResourceSettings", Value::List(changes))])?;
    }
    let mut copier = None;
    for _ in 0..20 {
        copier = device(v2, "Msvm_GuestFileService", vm)?;
        if copier.is_some() {
            break;
        }
        v2.pause();
    }
    let copier = copier.ok_or(
        "The guest is not running Hyper-V's file copy daemon. Nothing was sent. Start the daemon and send again.",
    )?;
    let mut setting = Object { class: "Msvm_CopyFileToGuestSettingData".into(), ..Default::default() };
    setting.props.insert("SourcePath".into(), Value::Text(source.into()));
    setting.props.insert("DestinationPath".into(), Value::Text(folder.into()));
    setting.props.insert("CreateFullPath".into(), Value::Bool(false));
    setting.props.insert("OverwriteExisting".into(), Value::Bool(false));
    let items = Value::List(vec![Value::Text(crate::gpu_partition::embedded(&setting))]);
    run(v2, &copier.path, "CopyFilesToGuest", &[("CopyFileToGuestSettings", items)]).map_err(|error| {
        format!(
            "The guest did not take the file: {error} An existing file is never replaced, and the folder must exist."
        )
    })?;
    Ok(Done::On(Some(Said::Message(format!("Sent {size} bytes to {folder} in the guest")))))
}

#[cfg(target_os = "windows")]
#[path = "hyperv_vm/wmi.rs"]
mod wmi;
#[cfg(target_os = "windows")]
pub use wmi::{attach, control, prepare, query, remove, screenshot};

#[cfg(test)]
#[path = "hyperv_vm/tests.rs"]
mod tests;
