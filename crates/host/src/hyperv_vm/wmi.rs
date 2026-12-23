//! The Hyper-V WMI provider for a guest left running, through the `wmi` crate's safe API. No script host is
//! started. Each request gets its own thread and connection, as GPU partitioning's do.
use super::{Done, Ended, Link, State};
use crate::gpu_partition::wmi::{connect, on_thread};
use crate::{Console, Control};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

const V2: &str = r"root\virtualization\v2";
const NOT_RUNNING: &str = "This machine is not running in Hyper-V.";

fn text(disk: &Path) -> Result<String, String> {
    let disk = disk.to_str().ok_or("Expected a Unicode disk path")?;
    Ok(disk.strip_prefix(r"\\?\").unwrap_or(disk).to_owned())
}

/// What Hyper-V says about BoxCraft's VM for `disk`.
pub fn query(disk: &Path) -> Result<State, String> {
    let disk = text(disk)?;
    on_thread(move || super::state(&connect(V2)?, &disk))
}

/// Before a start from `disk`: remove a VM left powered off, and refuse while one still runs.
pub fn prepare(disk: &Path) -> Result<(), String> {
    let disk = text(disk)?;
    on_thread(move || super::before_start(&connect(V2)?, &disk))
}

/// Cut the power of BoxCraft's VM for `disk` if it still runs, remove the VM and then the marker. The disk stays.
pub fn remove(disk: &Path) -> Result<(), String> {
    let path = text(disk)?;
    on_thread(move || super::reclaim(&connect(V2)?, &path))?;
    match std::fs::remove_file(super::marker(disk)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    }
}

/// One picture of the screen of the guest left running on `disk`.
pub fn screenshot(disk: &Path) -> Result<crate::Frame, String> {
    let path = text(disk)?;
    on_thread(move || {
        let v2 = connect(V2)?;
        let vm = super::owned(&v2, &path)?.filter(|vm| vm.state.holds_disk()).ok_or(NOT_RUNNING)?;
        super::capture(&v2, &vm)
    })
}

/// A power request for the guest left running on `disk`, with no console.
pub fn control(disk: &Path, action: Control) -> Result<(), String> {
    let path = text(disk)?;
    let done = on_thread(move || {
        let v2 = connect(V2)?;
        let vm = super::owned(&v2, &path)?.filter(|vm| vm.state.holds_disk()).ok_or(NOT_RUNNING)?;
        super::power(&v2, &vm, action)
    })?;
    if done == Done::Off {
        remove(disk)?;
    }
    Ok(())
}

/// A console for the guest left running on `disk`, drawn and driven through WMI. Dropping it leaves the guest
/// running. `ended` is set once the guest is off and its VM removed.
pub fn attach(disk: &Path, ended: Arc<AtomicBool>) -> Result<Console, String> {
    let path = text(disk)?;
    let vm =
        on_thread(move || super::owned(&connect(V2)?, &path))?.filter(|vm| vm.state.holds_disk()).ok_or(NOT_RUNNING)?;
    let (tx, rx) = mpsc::sync_channel::<Control>(256);
    let (notices, events) = mpsc::channel();
    let frame = Arc::new(Mutex::new(None));
    let paste: Arc<Mutex<std::collections::VecDeque<String>>> = Default::default();
    let link = Link { frame: Arc::clone(&frame), notices, paste: Arc::clone(&paste) };
    let disk = disk.to_owned();
    std::thread::spawn(move || {
        let end = match connect(V2) {
            Ok(v2) => super::serve(&v2, &vm, &rx, &link, &|| std::thread::sleep(std::time::Duration::from_millis(50))),
            Err(error) => {
                let _ = link.notices.send(crate::Notice::Error(error));
                Ended::Detached
            }
        };
        if end == Ended::Off {
            if let Err(error) = remove(&disk) {
                let _ = link.notices.send(crate::Notice::Error(error));
            }
            ended.store(true, Ordering::SeqCst);
        }
    });
    Ok(Console { tx, events, frame, paste })
}
