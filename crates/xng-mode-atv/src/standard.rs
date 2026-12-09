//! Line and field timing of the two composite video systems analog FPV
//! links carry. Values are from ITU-R BT.470-6 / BT.1700 (625-line PAL
//! B/G/I) and SMPTE 170M (525-line NTSC-M).

use serde::Serialize;

/// Composite video system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standard {
    /// 625 lines, 50 fields/s, 15 625 Hz lines, 4.43361875 MHz subcarrier.
    Pal,
    /// 525 lines, 59.94 fields/s, 15 734.266 Hz lines, 3.579545 MHz subcarrier.
    Ntsc,
}

impl Standard {
    pub const ALL: [Standard; 2] = [Standard::Pal, Standard::Ntsc];

    pub fn as_str(&self) -> &'static str {
        match self {
            Standard::Pal => "pal",
            Standard::Ntsc => "ntsc",
        }
    }

    /// Line frequency, Hz.
    pub fn line_hz(&self) -> f64 {
        match self {
            Standard::Pal => 15_625.0,
            Standard::Ntsc => 4_500_000.0 / 286.0,
        }
    }

    /// Line period, s.
    pub fn line_s(&self) -> f64 {
        1.0 / self.line_hz()
    }

    /// Lines per frame (two interlaced fields).
    pub fn frame_lines(&self) -> u32 {
        match self {
            Standard::Pal => 625,
            Standard::Ntsc => 525,
        }
    }

    /// Color subcarrier, Hz.
    pub fn subcarrier_hz(&self) -> f64 {
        match self {
            Standard::Pal => 4_433_618.75,
            Standard::Ntsc => 315.0e6 / 88.0,
        }
    }

    /// Sync tip depth below blanking, in units where blanking is 0 and peak
    /// white is 1 (PAL 300 mV / 700 mV, NTSC 40 IRE / 100 IRE).
    pub fn sync_depth(&self) -> f64 {
        match self {
            Standard::Pal => 3.0 / 7.0,
            Standard::Ntsc => 0.4,
        }
    }

    /// Peak burst amplitude in the same units (half the sync depth).
    pub fn burst_amplitude(&self) -> f64 {
        self.sync_depth() / 2.0
    }

    /// Line sync pulse width, s.
    pub fn hsync_s(&self) -> f64 {
        4.7e-6
    }

    /// Front porch (end of active picture to the sync leading edge), s.
    pub fn front_porch_s(&self) -> f64 {
        match self {
            Standard::Pal => 1.65e-6,
            Standard::Ntsc => 1.5e-6,
        }
    }

    /// Sync leading edge to the start of the burst, s.
    pub fn burst_start_s(&self) -> f64 {
        match self {
            Standard::Pal => 5.6e-6,
            Standard::Ntsc => 5.3e-6,
        }
    }

    /// Burst length, s (PAL 10 cycles, NTSC 9 cycles).
    pub fn burst_len_s(&self) -> f64 {
        match self {
            Standard::Pal => 10.0 / 4_433_618.75,
            Standard::Ntsc => 9.0 / (315.0e6 / 88.0),
        }
    }

    /// Sync leading edge to the start of active picture, s.
    pub fn active_start_s(&self) -> f64 {
        match self {
            Standard::Pal => 10.5e-6,
            Standard::Ntsc => 9.4e-6,
        }
    }

    /// Active picture duration, s.
    pub fn active_len_s(&self) -> f64 {
        match self {
            Standard::Pal => 52.0e-6,
            Standard::Ntsc => 52.6e-6,
        }
    }

    /// Equalizing pulse width, s.
    pub fn eq_pulse_s(&self) -> f64 {
        match self {
            Standard::Pal => 2.35e-6,
            Standard::Ntsc => 2.3e-6,
        }
    }

    /// Broad (field sync) pulse width, s.
    pub fn broad_pulse_s(&self) -> f64 {
        match self {
            Standard::Pal => 27.3e-6,
            Standard::Ntsc => 27.1e-6,
        }
    }

    /// Broad pulses per field sync, which is also the number of equalizing
    /// pulses before and after it (all at half-line spacing).
    pub fn broad_pulses(&self) -> u32 {
        match self {
            Standard::Pal => 5,
            Standard::Ntsc => 6,
        }
    }

    /// Half-line index, within a frame that starts at line 1, of the first
    /// broad pulse of the first field.
    pub fn first_broad_half_line(&self) -> u32 {
        match self {
            Standard::Pal => 0,
            Standard::Ntsc => 6,
        }
    }

    /// Picture size delivered by the decoder (square pixels, 4:3).
    pub fn picture_size(&self) -> (usize, usize) {
        match self {
            Standard::Pal => (768, 576),
            Standard::Ntsc => (640, 480),
        }
    }

    /// Lines from the line that holds the first broad pulse of a field to
    /// that field's first picture line. `mid_line` is true for the field
    /// whose field sync starts in the middle of a line (the second field).
    ///
    /// PAL: field 1 sync starts at line 1 and its picture at line 23; field
    /// 2 sync starts mid-line 313 and its picture at line 336. NTSC: field 1
    /// sync starts at line 4 and the 480-line picture at line 23; field 2
    /// sync starts mid-line 266 and its picture at line 286.
    pub fn picture_offset_lines(&self, mid_line: bool) -> i64 {
        match (self, mid_line) {
            (Standard::Pal, false) => 22,
            (Standard::Pal, true) => 23,
            (Standard::Ntsc, false) => 19,
            (Standard::Ntsc, true) => 20,
        }
    }
}

impl std::fmt::Display for Standard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_rates() {
        assert!((Standard::Ntsc.line_hz() - 15_734.265_7).abs() < 1e-3);
        assert!((Standard::Pal.line_s() - 64e-6).abs() < 1e-12);
        // Subcarrier relations: NTSC 227.5 cycles per line, PAL 283.75 + 25 Hz.
        assert!((Standard::Ntsc.subcarrier_hz() / Standard::Ntsc.line_hz() - 227.5).abs() < 1e-9);
        assert!((Standard::Pal.subcarrier_hz() - (283.75 * 15_625.0 + 25.0)).abs() < 1e-6);
    }

    #[test]
    fn blanking_fits_the_line() {
        for s in Standard::ALL {
            let total = s.active_start_s() + s.active_len_s() + s.front_porch_s();
            assert!((total - s.line_s()).abs() < 0.3e-6, "{s}: {total}");
            assert!(s.burst_start_s() + s.burst_len_s() < s.active_start_s());
        }
    }
}
