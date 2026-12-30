//! The settings in flash.

use alloc::{vec, vec::Vec};
use esp_hal::flash::Flash;
use esp_println::println;
use xng_mini_core::record::{encode, newest, Next, FLASH_OFFSET, SECTOR};
use xng_mini_core::Settings;

pub struct Store {
    flash: Flash<'static, esp_hal::Blocking>,
    next: Next,
}

impl Store {
    /// The settings last saved; the usual ones if there are none.
    pub fn open(mut flash: Flash<'static, esp_hal::Blocking>) -> (Self, Settings) {
        let mut read = |sector: usize| {
            let mut words = vec![0u32; SECTOR / 4];
            if let Err(e) = flash.read(FLASH_OFFSET + (sector * SECTOR) as u32, &mut words) {
                println!("# settings cannot be read: {:?}", e);
            }
            words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()
        };
        let (a, b) = (read(0), read(1));
        let (data, next) = newest([&a, &b]);
        let settings = data.and_then(|d| {
            let settings = serde_json::from_slice(d);
            if settings.is_err() {
                println!("# stored settings are not understood; starting with the usual ones");
            }
            settings.ok()
        });
        (Self { flash, next }, settings.unwrap_or_default())
    }

    /// Flash is written with the caches off, so receiving pauses for some
    /// tens of milliseconds.
    pub fn save(&mut self, settings: &Settings) -> bool {
        let Some(record) = serde_json::to_vec(settings).ok().and_then(|d| encode(self.next.sequence, &d)) else {
            return false;
        };
        let words: Vec<u32> = record.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let at = FLASH_OFFSET + (self.next.sector * SECTOR) as u32;
        // SAFETY: the `settings` partition holds nothing else; no code or
        // constant lies there.
        let written = unsafe { self.flash.erase(at, at + SECTOR as u32).and_then(|()| self.flash.write(at, &words)) };
        let mut check = vec![0u32; words.len()];
        if written.is_err() || self.flash.read(at, &mut check).is_err() || check != words {
            println!("# settings cannot be written: {:?}", written);
            return false;
        }
        self.next = self.next.after_write();
        true
    }
}
