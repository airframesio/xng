//! Which of the two copies of the firmware in flash runs, and the way back
//! when a new one does not work.
//!
//! The boot loader reads two entries in the `otadata` partition and starts
//! the slot the newer one names. Its own way back is switched off in the
//! boot loaders espflash ships, so the firmware does it: a new version marks
//! itself as on trial when it starts, and as good once it works. If it starts
//! and finds itself still on trial, the last start failed, and the old
//! version gets its place back.

use alloc::{vec, vec::Vec};

/// Where the two entries are, one sector each: `otadata` in
/// `mini/partitions.csv`.
pub const OTADATA: u32 = 0x9000;
/// Where the two slots are.
pub const SLOTS: [u32; 2] = [0x1_0000, 0x1F_0000];
pub const SLOT_SIZE: u32 = 0x1E_0000;
/// Length of an entry.
pub const ENTRY: usize = 32;

/// The numbers are the boot loader's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum State {
    New = 0,
    Trial = 1,
    Good = 2,
    /// The boot loader skips it.
    Failed = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    sequence: u32,
    state: State,
}

impl Entry {
    fn decode(bytes: &[u8; ENTRY]) -> Option<Self> {
        let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let state = match word(24) {
            0 => State::New,
            1 => State::Trial,
            // The last is "says nothing", which the boot loader starts.
            2 | u32::MAX => State::Good,
            _ => State::Failed,
        };
        let sequence = word(0);
        (sequence != 0 && sequence != u32::MAX && word(28) == crc(sequence)).then_some(Self { sequence, state })
    }

    pub fn encode(self) -> [u8; ENTRY] {
        let mut out = [0xFF; ENTRY];
        out[..4].copy_from_slice(&self.sequence.to_le_bytes());
        out[24..28].copy_from_slice(&(self.state as u32).to_le_bytes());
        out[28..].copy_from_slice(&crc(self.sequence).to_le_bytes());
        out
    }

    fn slot(self) -> usize {
        (self.sequence - 1) as usize % 2
    }
}

/// CRC-32 that starts from zero.
fn crc(sequence: u32) -> u32 {
    !sequence.to_le_bytes().iter().fold(0, |crc, b| {
        (0..8).fold(crc ^ *b as u32, |c: u32, _| c >> 1 ^ if c & 1 == 1 { 0xEDB8_8320 } else { 0 })
    })
}

/// Entries to write, in this order, each into its sector.
pub type Writes = Vec<(usize, Entry)>;

#[derive(Clone)]
pub struct Slots {
    running: usize,
    entries: [Option<Entry>; 2],
}

/// What a start has to do about the slots.
#[derive(Debug, PartialEq, Eq)]
pub struct Begin {
    pub writes: Writes,
    /// Start again, with the old version.
    pub restart: bool,
}

impl Slots {
    /// `running`: the slot this firmware runs from.
    pub fn new(running: usize, entries: [&[u8; ENTRY]; 2]) -> Self {
        Self { running, entries: entries.map(Entry::decode) }
    }

    /// The entry the boot loader goes by.
    fn chosen(&self) -> Option<(usize, Entry)> {
        let usable = self.entries.iter().enumerate().filter_map(|(i, e)| Some((i, (*e)?)));
        usable.filter(|(_, e)| e.state != State::Failed).max_by_key(|(_, e)| e.sequence)
    }

    /// Once, at every start.
    pub fn begin(&mut self) -> Begin {
        let nothing = Begin { writes: Vec::new(), restart: false };
        let Some((i, entry)) = self.chosen() else { return nothing };
        let mine = entry.slot() == self.running;
        match entry.state {
            State::New if mine => Begin { writes: self.put(vec![(i, Entry { state: State::Trial, ..entry })]), restart: false },
            // It began before and never got as far as `confirm`; or the boot
            // loader would not even start it.
            State::New | State::Trial => {
                let old = if mine { 1 - self.running } else { self.running };
                let back = self.entry_for(old, State::Good);
                Begin { writes: self.put(vec![(1 - i, back), (i, Entry { state: State::Failed, ..entry })]), restart: mine }
            }
            _ => nothing,
        }
    }

    /// This firmware has yet to show that it works.
    pub fn on_trial(&self) -> bool {
        self.chosen().is_some_and(|(_, e)| e.state == State::Trial && e.slot() == self.running)
    }

    /// The last update did not work, and this is the version from before.
    pub fn rolled_back(&self) -> bool {
        self.entries.iter().flatten().any(|e| e.state == State::Failed)
    }

    /// It works.
    pub fn confirm(&mut self) -> Writes {
        match self.chosen() {
            Some((i, entry)) if self.on_trial() => self.put(vec![(i, Entry { state: State::Good, ..entry })]),
            _ => Vec::new(),
        }
    }

    /// Where a new version goes.
    pub fn free(&self) -> usize {
        1 - self.running
    }

    /// Start the new version from now on.
    pub fn switch(&mut self) -> Writes {
        // Not over the entry in force: power may fail while it is written.
        let sector = self.chosen().map_or(0, |(i, _)| 1 - i);
        let entry = self.entry_for(self.free(), State::New);
        self.put(vec![(sector, entry)])
    }

    /// The next entry that names this slot.
    fn entry_for(&self, slot: usize, state: State) -> Entry {
        let last = self.entries.iter().flatten().map(|e| e.sequence).max().unwrap_or(0);
        let next = Entry { sequence: last + 1, state };
        if next.slot() == slot { next } else { Entry { sequence: last + 2, state } }
    }

    fn put(&mut self, writes: Writes) -> Writes {
        for (i, entry) in &writes {
            self.entries[*i] = Some(*entry);
        }
        writes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLANK: [u8; ENTRY] = [0xFF; ENTRY];

    /// Flash and the boot loader. `bad`: slots with an image it refuses.
    struct Chip {
        flash: [[u8; ENTRY]; 2],
        bad: Option<usize>,
    }

    impl Chip {
        fn boot(&self) -> Slots {
            let named = Slots::new(0, [&self.flash[0], &self.flash[1]]).chosen().map_or(0, |(_, e)| e.slot());
            let slot = if self.bad == Some(named) { 1 - named } else { named };
            Slots::new(slot, [&self.flash[0], &self.flash[1]])
        }

        fn write(&mut self, writes: Writes) {
            for (i, e) in writes {
                self.flash[i] = e.encode();
            }
        }

        /// Start, and once more if the firmware asks for it.
        fn start(&mut self) -> Slots {
            for _ in 0..3 {
                let mut slots = self.boot();
                let begin = slots.begin();
                self.write(begin.writes);
                if !begin.restart {
                    return slots;
                }
            }
            panic!("it starts over and over");
        }
    }

    #[test]
    fn the_layout_is_the_boot_loaders() {
        // From the tests of esp-bootloader-esp-idf.
        assert_eq!(Entry { sequence: 1, state: State::Good }.encode()[24..], [2, 0, 0, 0, 154, 152, 67, 71]);
        assert_eq!(Entry { sequence: 2, state: State::New }.encode()[24..], [0, 0, 0, 0, 116, 55, 246, 85]);
        assert_eq!(Entry::decode(&BLANK), None);
        let table = include_str!("../../../partitions.csv");
        let row = |name: &str| table.lines().find(|l| l.starts_with(name)).unwrap().replace(' ', "").to_uppercase();
        assert!(row("otadata,").ends_with(&format!(",0X{OTADATA:X},0X2000")));
        for (i, at) in SLOTS.iter().enumerate() {
            assert!(row(&format!("ota_{i},")).ends_with(&format!(",0X{at:X},0X{SLOT_SIZE:X}")));
        }
    }

    #[test]
    fn updates_take_turns() {
        let mut chip = Chip { flash: [BLANK; 2], bad: None };
        for round in 0..6 {
            let mut slots = chip.start();
            assert_eq!((slots.running, slots.on_trial(), slots.rolled_back()), (round % 2, false, false));
            chip.write(slots.switch());
            let mut slots = chip.start();
            assert_eq!((slots.running, slots.on_trial()), (1 - round % 2, true));
            chip.write(slots.confirm());
            assert!(!slots.on_trial() && slots.confirm().is_empty());
        }
    }

    #[test]
    fn a_version_that_does_not_work_goes_back() {
        for before in 0..3 {
            let mut chip = Chip { flash: [BLANK; 2], bad: None };
            for _ in 0..before {
                let writes = chip.start().switch();
                chip.write(writes);
                let writes = chip.start().confirm();
                chip.write(writes);
            }
            let old = chip.start().running;
            let writes = chip.start().switch();
            chip.write(writes);
            assert_eq!(chip.start().running, 1 - old);
            // It crashes, or the power fails, before `confirm`.
            let slots = chip.start();
            assert_eq!((slots.running, slots.on_trial(), slots.rolled_back()), (old, false, true));
            assert_eq!(chip.start().running, old);
            // The next update works.
            let writes = chip.start().switch();
            chip.write(writes);
            let mut slots = chip.start();
            assert_eq!((slots.running, slots.on_trial()), (1 - old, true));
            chip.write(slots.confirm());
            assert_eq!(chip.start().running, 1 - old);
        }
    }

    #[test]
    fn a_version_the_boot_loader_refuses_goes_back() {
        let mut chip = Chip { flash: [BLANK; 2], bad: None };
        let writes = chip.start().switch();
        chip.write(writes);
        chip.bad = Some(1);
        let slots = chip.start();
        assert_eq!((slots.running, slots.on_trial(), slots.rolled_back()), (0, false, true));
    }

    /// Erased and not yet written: the other entry must do.
    #[test]
    fn power_lost_during_any_write_leaves_a_version_that_starts() {
        let mut chip = Chip { flash: [BLANK; 2], bad: None };
        let writes = chip.start().switch();
        chip.write(writes);
        let writes = chip.start().confirm();
        chip.write(writes);
        // Slot 1 is good. Now the switch to slot 0 loses its write.
        let (sector, _) = chip.start().switch()[0];
        let mut lost = Chip { flash: chip.flash, bad: None };
        lost.flash[sector] = BLANK;
        assert_eq!(lost.start().running, 1);
        // The new version's first note about itself.
        let writes = chip.start().switch();
        chip.write(writes);
        let (sector, _) = chip.boot().begin().writes[0];
        chip.flash[sector] = BLANK;
        assert_eq!(chip.start().running, 1);
    }
}
