# Provenance: xng-mode-atv

Clean-room analog video receiver. No decoder code was copied or ported.
The signal facts come from the television standards: ITU-R BT.470-6 and
BT.1700 (625-line PAL B/G/I: 64 µs lines, 4.7 µs line sync, 5 + 5 + 5
equalizing / broad / equalizing pulses at half-line spacing, 27.3 µs broad
pulses, 4.43361875 MHz subcarrier, swinging burst and the V switch) and
SMPTE 170M (525-line NTSC-M: 63.556 µs lines, 6 + 6 + 6 pulses, 3.579545 MHz
subcarrier, burst on the -(B-Y) axis). Facts are not copyrightable; the
receiver, the synthetic transmitter and the tests are original.

The design (fold the demodulated signal at the line period to find the sync
pulse and its polarity, measure each sync edge by integrating across it,
class half lines as broad pulses for field sync, take the chroma out of the
luma with the same box filters that demodulate it) is xng's own.

## References read (facts and behaviour only)

| Project | License | What it is | How it was used |
|---|---|---|---|
| [PySDR, "Analog FPV Video Signals"](https://pysdr.org/content/fpv_video.html) (Marc Lichtman) | text CC BY-NC-SA 4.0 | Walk-through: FM discriminator, 3 MHz low-pass, fixed-rate reshape into lines, min/max stretch, gray, hand-set start offset | Read for what an FPV signal looks like on a HackRF-class capture. Its off-air recording is the benchmark's off-air sample (fetched at bench time, not vendored). `bench/atv/reshape_ref.py` is an independent implementation of the method it describes, used as the reference point |
| [SigDigger](https://github.com/BatchDrake/SigDigger) / suscan / sigutils and the ["NTSC I"](https://batchdrake.github.io/ntsc-i) write-up (Gonzalo Carracedo) | GPL-3.0 | Signal analyzer whose symbol view and analog TV viewer show FM analog video; the write-up decodes a 5.74 GHz NTSC FPV camera by treating levels as symbols | Articles read for behaviour (no sync in the symbol view, slant from the non-integer line length, chroma showing as diagonal patterns). No source read |
| [SDRangel ATV demodulator](https://github.com/f4exb/sdrangel/blob/master/plugins/channelrx/demodatv/readme.md) (F4EXB) | GPL-3.0 | Amateur TV demodulator: AM/FM/SSB, black and white, configurable line count and frame rate | Documentation read for the feature set to match (FM and AM, sync level controls, line/field standards). No source read |
| [hacktv](https://github.com/fsphil/hacktv) (Philip Heron) | GPL-3.0 | Analog TV transmitter for the HackRF (PAL/NTSC/SECAM, FM and AM) | Named as the independent signal source for future corpus captures. Not run here (not reachable from the build environment) and no source read |
| [uAVD](https://sourceforge.net/projects/u-avd/) | closed, free download | Windows analog video decoder on top of uSDR: AM (broadcast), FM (FPV), raw composite, color with wideband receivers | Feature comparison only (the announcement on rtl-sdr.com) |
| [PortaPack Mayhem "Analog TV"](https://github.com/eried/portapack-mayhem/wiki/Analog-TV-Receiver) | GPL-3.0 | AM PAL viewer at 2 MS/s, no sync detection, gray | Wiki read for behaviour. No source read |
| [C5VRX](https://github.com/Twotoz/C5VRX) | GPL-3.0 | ESP32-C5 firmware that receives analog FPV video with the Wi-Fi radio at 40 MS/s and a tracking FM demodulator | News coverage read for behaviour (tracking of deviation drift and off-centre carriers). No source read |
| [layer400](https://layer400.com/features/) | service | "SENSE" receiver feature: local analog video previews on a HackRF One | Product page read for the feature to match (local preview next to the drone list) |

## Dependencies

`jpeg-encoder` (MIT OR Apache-2.0) is used by the xng binary, not this
crate, to make the JPEGs of the live view.

## Verification posture

* **Off-air:** one public recording, PySDR's
  `ntsc_remy_10MHz_5925Hz_500ksamples_cf32.iq` (NTSC FPV camera on
  5925 MHz, 10 MS/s, 50 ms). xng locks, reports NTSC, interlaced, color,
  15 734.5 Hz lines, and shows the picture in color. `bench/atv/run.sh`
  gates on it when the file can be fetched. It is the only off-air capture
  so far, it is strong (about 43 dB S/N), and there is no off-air PAL
  capture.
* **Synthetic:** `modulate.rs` builds PAL and NTSC composite video with
  full field sync, interlace or one repeated field, burst and chroma, and
  frequency-modulates it at a multiple of the capture rate (so a narrow
  capture loses sidebands as a real one does). `tests/loopback.rs` runs it
  through the receiver: system, line and field rate, interlace, color,
  deviation, carrier offset, inverted carriers, AM, noise down to 8 dB
  carrier-to-noise, dropped samples, loss and re-lock, and no lock on noise
  or a bare carrier.

The first captures worth adding to `xng-corpus` under `iq/analog-video/`:
a PAL FPV camera, a weak signal near the FM threshold, a transmitter with
an OSD, and one with sound subcarriers.
