//! Process-wide HFDL decode options, set once from the command line or a
//! station config before decoding starts. A [`crate::pdu::PduParser`] reads
//! them when it is made.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::systable::SystemTable;

/// Records a parser emits beyond the decoded LPDUs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParseOptions {
    /// A record for each MPDU, ahead of its LPDUs (kind `mpdu`).
    pub mpdus: bool,
    /// A record for each PDU or LPDU that fails its checksum or is cut short
    /// (kinds `pdu-error`, `lpdu-error`).
    pub corrupted: bool,
    /// The octets of each PDU as `raw_hex` in the record's details.
    pub raw_frames: bool,
}

static MPDUS: AtomicBool = AtomicBool::new(false);
static CORRUPTED: AtomicBool = AtomicBool::new(false);
static RAW_FRAMES: AtomicBool = AtomicBool::new(false);
static TABLE: RwLock<Option<Arc<SystemTable>>> = RwLock::new(None);
/// Where to write a newer table heard on the air, and the version last written.
static SAVE: Mutex<Option<(PathBuf, Option<u16>)>> = Mutex::new(None);

pub fn set_parse_options(o: ParseOptions) {
    MPDUS.store(o.mpdus, Ordering::Relaxed);
    CORRUPTED.store(o.corrupted, Ordering::Relaxed);
    RAW_FRAMES.store(o.raw_frames, Ordering::Relaxed);
}

pub fn parse_options() -> ParseOptions {
    ParseOptions {
        mpdus: MPDUS.load(Ordering::Relaxed),
        corrupted: CORRUPTED.load(Ordering::Relaxed),
        raw_frames: RAW_FRAMES.load(Ordering::Relaxed),
    }
}

/// Use `table` in place of the built-in system table.
pub fn set_system_table(table: SystemTable) {
    *TABLE.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(table));
}

pub fn system_table() -> Option<Arc<SystemTable>> {
    TABLE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Write each newer system table heard on the air to `path`.
pub fn set_system_table_save(path: PathBuf) {
    *SAVE.lock().unwrap_or_else(|e| e.into_inner()) = Some((path, None));
}

/// Called by a parser that has put together a table newer than the one it
/// had. Several channels can hear the same table; it is written once.
pub(crate) fn save_learned(table: &SystemTable) {
    let mut save = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((path, written)) = save.as_mut() else {
        return;
    };
    if written.is_some_and(|w| !crate::systable::version_is_newer(table.version, w)) {
        return;
    }
    match table.save(&*path) {
        Ok(()) => {
            eprintln!(
                "HFDL system table version {} saved to {}",
                table.version,
                path.display()
            );
            *written = Some(table.version);
        }
        Err(e) => eprintln!("HFDL system table: could not write {}: {e}", path.display()),
    }
}
