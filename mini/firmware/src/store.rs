//! What the board keeps in flash: the settings, and new firmware beside the
//! running one.

use alloc::{vec, vec::Vec};
use esp_hal::flash::{flash_mmu_drom_entries, flash_mmu_entry_offset, Flash};
use esp_println::println;
use xng_mini_core::record::{encode, newest, Next, FLASH_OFFSET, SECTOR};
use xng_mini_core::slots::{Slots, Writes, ENTRY, OTADATA, SLOTS, SLOT_SIZE};
use xng_mini_core::Settings;

pub struct Store {
    flash: Flash<'static, esp_hal::Blocking>,
    next: Next,
    slots: Slots,
    /// It is known which slot runs.
    updatable: bool,
}

impl Store {
    /// First of all, see that this is the firmware to run: when it is new and
    /// failed before, the one from before starts instead. Then the settings
    /// last saved; the usual ones if there are none.
    pub fn open(flash: Flash<'static, esp_hal::Blocking>) -> (Self, Settings) {
        let mut store = Self { flash, next: newest([&[], &[]]).1, slots: Slots::new(0, [&[0xFF; ENTRY]; 2]), updatable: false };
        let mut entry = |i: u32| -> [u8; ENTRY] {
            let bytes = store.read(OTADATA + i * SECTOR as u32, ENTRY);
            bytes.try_into().unwrap_or([0xFF; ENTRY])
        };
        let (a, b) = (entry(0), entry(1));
        if let Some(running) = running() {
            store.slots = Slots::new(running, [&a, &b]);
            store.updatable = true;
            let begin = store.slots.begin();
            let written = store.note(begin.writes);
            if begin.restart && written {
                println!("# the new firmware did not work; going back to the one before");
                esp_hal::system::software_reset();
            }
        }

        let (a, b) = (store.read(FLASH_OFFSET, SECTOR), store.read(FLASH_OFFSET + SECTOR as u32, SECTOR));
        let (data, next) = newest([&a, &b]);
        store.next = next;
        let settings = data.and_then(|d| {
            let settings = serde_json::from_slice(d);
            if settings.is_err() {
                println!("# stored settings are not understood; starting with the usual ones");
            }
            settings.ok()
        });
        (store, settings.unwrap_or_default())
    }

    pub fn save(&mut self, settings: &Settings) -> bool {
        let Some(record) = serde_json::to_vec(settings).ok().and_then(|d| encode(self.next.sequence, &d)) else {
            return false;
        };
        let written = self.write(FLASH_OFFSET + (self.next.sector * SECTOR) as u32, &record);
        if written {
            self.next = self.next.after_write();
        }
        written
    }

    /// New firmware, at most a sector at a time, into the slot that does not
    /// run.
    #[cfg_attr(not(feature = "wifi"), allow(dead_code))]
    pub fn write_firmware(&mut self, offset: u32, block: &[u8]) -> bool {
        self.updatable && offset % SECTOR as u32 == 0 && offset < SLOT_SIZE && self.write(SLOTS[self.slots.free()] + offset, block)
    }

    pub fn use_firmware(&mut self) -> bool {
        let writes = self.slots.switch();
        self.note(writes)
    }

    pub fn on_trial(&self) -> bool {
        self.slots.on_trial()
    }

    pub fn rolled_back(&self) -> bool {
        self.slots.rolled_back()
    }

    /// The running firmware works. Whether that is stored: until it is, the
    /// next start goes back.
    pub fn confirm(&mut self) -> bool {
        let before = self.slots.clone();
        let writes = self.slots.confirm();
        let stored = self.note(writes);
        if !stored {
            self.slots = before;
        }
        stored
    }

    fn note(&mut self, writes: Writes) -> bool {
        writes.into_iter().all(|(sector, entry)| self.write(OTADATA + (sector * SECTOR) as u32, &entry.encode()))
    }

    fn read(&mut self, at: u32, length: usize) -> Vec<u8> {
        let mut words = vec![0u32; length / 4];
        if let Err(e) = self.flash.read(at, &mut words) {
            println!("# flash cannot be read at {:#x}: {:?}", at, e);
        }
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// Erase the sector at `at` and write `data`, at most a sector, into it.
    /// Flash is written with the caches off, so receiving pauses for some
    /// tens of milliseconds.
    fn write(&mut self, at: u32, data: &[u8]) -> bool {
        if data.len() > SECTOR {
            return false;
        }
        let word = |c: &[u8]| {
            let mut bytes = [0xFF; 4];
            bytes[..c.len()].copy_from_slice(c);
            u32::from_le_bytes(bytes)
        };
        let words: Vec<u32> = data.chunks(4).map(word).collect();
        // SAFETY: callers stay in the `settings` and `otadata` partitions and
        // the slot that does not run; no code or constant in use lies there.
        let written = unsafe { self.flash.erase(at, at + SECTOR as u32).and_then(|()| self.flash.write(at, &words)) };
        let mut check = vec![0u32; words.len()];
        let good = written.is_ok() && self.flash.read(at, &mut check).is_ok() && check == words;
        if !good {
            println!("# flash cannot be written at {:#x}: {:?}", at, written);
        }
        good
    }
}

/// The slot this firmware runs from: the boot loader maps its first page as
/// the last one of the window for constants.
fn running() -> Option<usize> {
    let page = flash_mmu_entry_offset(flash_mmu_drom_entries().end - 1);
    SLOTS.iter().position(|at| Some(*at) == page)
}
