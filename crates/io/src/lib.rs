//! The on-disk inventory and read-only appliance previews.
mod appliance;
pub mod catalog;
pub mod drivers;
pub mod guided;
pub mod media;
pub mod osinfo;
pub mod storage;

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub use appliance::{Appliance, Declared, inspect};
use boxcraft_model::{Invalid, Library, MachineId};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

const VERSION: u32 = 2;
const MAX_LIBRARY: usize = 2 * 1024 * 1024;
// 1,024 machines need about 50 bytes each.
const MAX_STARTS: u64 = 256 * 1024;

#[derive(Debug, Error)]
pub enum Error {
    #[error("Cannot locate the application data directory. Supply --library PATH.")]
    NoDirectory,
    #[error("File operation failed ({0})")]
    File(#[from] io::Error),
    #[error("Invalid library JSON ({0})")]
    Json(#[from] serde_json::Error),
    #[error("Unsupported library version {0}")]
    Version(u32),
    #[error("Library exceeds 2 MiB")]
    Size,
    #[error("Library changed on disk. Reload before editing.")]
    Conflict,
    #[error("Another BoxCraft is using this library. Try again in a moment.")]
    Busy,
    #[error(transparent)]
    Invalid(#[from] Invalid),
    #[error("Invalid OVF XML ({0})")]
    Xml(#[from] craft_xml::Error),
    #[error("{0}")]
    Appliance(&'static str),
    #[error("{0}")]
    Disk(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u32,
    library: Library,
}

pub fn library_path(path: Option<PathBuf>) -> Result<PathBuf, Error> {
    if let Some(path) = path {
        return Ok(path);
    }
    let dirs = ProjectDirs::from("ai", "storyteller", "BoxCraft").ok_or(Error::NoDirectory)?;
    Ok(dirs.data_local_dir().join("library.boxcraft.json"))
}

pub fn load(path: &Path) -> Result<Library, Error> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Library::default()),
        Err(err) => return Err(err.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_LIBRARY as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_LIBRARY {
        return Err(Error::Size);
    }
    let doc: Document = serde_json::from_slice(&bytes)?;
    // Version 1 has no disk metadata. Upgrade only on a successful save.
    if doc.version != VERSION && !(doc.version == 1 && doc.library.machines.iter().all(|m| m.disk.is_none())) {
        return Err(Error::Version(doc.version));
    }
    doc.library.validate()?;
    // A file naming automatic sync with no direction reads as the next save
    // would write it, so comparing against it cannot invent a conflict.
    let mut library = doc.library;
    for machine in &mut library.machines {
        machine.config.clipboard = machine.config.clipboard.normalized();
    }
    Ok(library)
}

/// Release the advisory lock explicitly. A concurrent child process can briefly
/// inherit the descriptor between fork and exec even when close-on-exec is set.
#[derive(Debug)]
struct Locked(File);

impl Locked {
    fn try_new(file: File) -> io::Result<Self> {
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self(file))
    }

    #[cfg(qcow_store)]
    fn file(&self) -> &File {
        &self.0
    }
}

impl Locked {
    /// A save holds the lock for a moment, so a second writer waits up to two seconds for it.
    /// A disk operation holds it for minutes, and the writer is then told who has it.
    fn wait(file: File) -> Result<Self, Error> {
        for _ in 0..100 {
            match Self::try_new(file.try_clone()?) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(20))
                }
                locked => return Ok(locked?),
            }
        }
        Err(Error::Busy)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Serialize writers on a stable sibling file, since atomic replacement changes
/// the inventory's inode. Compare inside the lock so a stale window cannot
/// overwrite a newer CLI edit.
pub fn save(path: &Path, previous: &Library, next: &Library) -> Result<(), Error> {
    save_prepared(path, previous, next, || Ok(()))
}

/// The lock every save takes. A change beside the inventory holds it so that no save can register
/// or forget a machine meanwhile.
fn hold(path: &Path) -> Result<Locked, Error> {
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    Locked::wait(File::options().create(true).truncate(false).write(true).open(lock_name)?)
}

fn save_prepared(
    path: &Path,
    previous: &Library,
    next: &Library,
    prepare: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    next.validate()?;
    let bytes = serde_json::to_vec_pretty(&Document { version: VERSION, library: next.clone() })?;
    if bytes.len() > MAX_LIBRARY {
        return Err(Error::Size);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _guard = hold(path)?;
    if load(path)? != *previous {
        return Err(Error::Conflict);
    }
    prepare()?;
    craft_atomic::atomic_write(path, &bytes)?;
    Ok(())
}

fn starts_path(library: &Path) -> PathBuf {
    let mut name = library.as_os_str().to_owned();
    name.push(".starts.json");
    name.into()
}

/// When each machine last started, in seconds since the Unix epoch. This is host-local state in a sibling
/// of the inventory, so a boot never rewrites the portable library. A missing or unreadable file is empty.
pub fn starts(library: &Path) -> HashMap<MachineId, u64> {
    let mut bytes = Vec::new();
    let read = File::open(starts_path(library)).and_then(|file| file.take(MAX_STARTS).read_to_end(&mut bytes));
    read.ok().and_then(|_| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Record one start and drop machines for which `known` is false.
// shortcut: no lock, so two guests starting in the same instant can lose one timestamp. Take the inventory lock if that ever matters.
pub fn record_start(library: &Path, id: MachineId, secs: u64, known: impl Fn(MachineId) -> bool) -> Result<(), Error> {
    let mut all = starts(library);
    all.insert(id, secs);
    all.retain(|id, _| known(*id));
    Ok(craft_atomic::atomic_write(&starts_path(library), &serde_json::to_vec(&all)?)?)
}

/// A bounded ISO 9660 label hint (ECMA-119 section 8). No mounting, traversal
/// or execution. UDF-only and unrecognized images can still be set up manually.
pub fn volume_id(path: &Path) -> Result<Option<String>, Error> {
    use std::io::{Seek, SeekFrom};
    if !path.is_file() || !path.extension().is_some_and(|s| s.eq_ignore_ascii_case("iso")) {
        return Err(Error::Appliance("Choose a regular .iso file"));
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(ISO_DESCRIPTOR_OFFSET))?;
    let Some(block) = iso_primary_descriptor(file)? else { return Ok(None) };
    let label = String::from_utf8_lossy(&block[40..72]);
    let label = label.trim_matches([' ', '\0']);
    Ok((!label.is_empty() && label.bytes().all(|b| b.is_ascii_graphic() || b == b' ')).then(|| label.to_owned()))
}

const ISO_BLOCK_BYTES: usize = 2048;
const ISO_DESCRIPTOR_OFFSET: u64 = 16 * ISO_BLOCK_BYTES as u64;
const ISO_DESCRIPTOR_COUNT: usize = 16;

/// Scan no more than the existing descriptor limit; the reader starts at sector 16.
fn iso_primary_descriptor(mut source: impl Read) -> io::Result<Option<[u8; ISO_BLOCK_BYTES]>> {
    let mut block = [0; ISO_BLOCK_BYTES];
    for _ in 0..ISO_DESCRIPTOR_COUNT {
        match source.read_exact(&mut block) {
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            result => result?,
        }
        if &block[1..7] != b"CD001\x01" || block[0] == 255 {
            return Ok(None);
        }
        if block[0] == 1 {
            return Ok(Some(block));
        }
    }
    Ok(None)
}
