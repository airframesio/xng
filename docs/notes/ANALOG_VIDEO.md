# Analog video (`analog-video`)

Analog FPV drones send their camera picture as plain PAL or NTSC composite
video, frequency-modulated on a carrier in the 5.8 GHz band (also 1.2, 1.3,
2.4 and 3.3 GHz). There is no encryption and no identity: anyone tuned to
the carrier can see what the drone sees. This mode locks to such a carrier,
says what it is, and shows the picture live on the dashboard.

Finding which channel a transmitter is on (band scanning, occupancy) is the
job of the analog FPV detection mode. This mode takes one tuned carrier.

```bash
# HackRF on FPV channel F4, picture at http://localhost:8080/video
xng listen --mode analog-video -c 5800M --channels 5800M --rate 20000000 --http 0.0.0.0:8080

# From a recording
xng decode capture.cf32 -m analog-video -r 10000000 -c 5925M --channels 5925M
```

The channel must equal the capture center: the signal is as wide as the
capture, so there is no channelizer in front of it (like ADS-B).

## What the capture needs

| capture rate | result |
|---|---|
| 2 to 6 MS/s | locks and reports; soft gray picture |
| 8 to 12 MS/s | full gray picture; color with reduced and uneven saturation (the FM sidebands that carry the chroma are partly outside the capture) |
| 16 to 20 MS/s | full color picture |

A typical transmitter swings about 4 to 5.5 MHz from sync tip to peak white
and carries video up to 5 MHz, so it is 15 to 20 MHz wide. A HackRF One at
20 MS/s is the natural receiver. An RTL-SDR cannot tune 5.8 GHz and is too
narrow for more than a soft gray picture on 1.2 GHz.

## Receiver

`crates/xng-mode-atv`. Stages:

1. **Demodulation.** FM discriminator on every capture sample (or the AM
   envelope), decimated to a working rate of 10 to 20 MS/s.
2. **Acquisition.** The demodulated signal is folded at the PAL line period
   (64 µs) and at the NTSC one (63.556 µs), 64 lines at a time. The sync
   pulse is the only part of a line that repeats on every line, so it
   stands out of the folded line as a 4.7 µs notch while picture and noise
   average away. The system whose folding gives the deeper notch is the
   one being sent (the two line rates differ by 0.7 %, which smears the
   notch away at the wrong one). The notch must be the extreme level of the
   line with the back porch beside it, which also settles the polarity
   (some transmitters and all spectrum-inverting converters flip it), and
   it must appear at the same place in both halves of the block.
3. **Line tracking.** A second-order loop follows each sync pulse's leading
   edge. The edge is measured by integrating the signal over ±1.3 µs around
   where it is expected: every sample of the transition contributes, where
   a threshold crossing uses one. Sync tip and blanking levels are tracked
   line by line and define black and white, so brightness does not depend
   on picture content. Discriminator clicks are clipped to just outside the
   legal video range before filtering.
4. **Timing jumps.** When six lines in a row have no sync pulse where it is
   expected (a receiver dropped samples, a camera restarted), the last 16
   lines are folded and the loop moves to where the pulse now is. The lock
   and the picture carry on; `resyncs` counts these.
5. **Field sync.** The middle of each half line is averaged: at sync level
   it is a broad pulse. A run of 4 to 8 broad half lines is the field sync.
   A run starting at a line start is the first field, mid-line the second;
   the distance between runs gives lines per field (312.5 or 262.5
   interlaced, 312 or 262 for the single repeated field many small cameras
   send). A flywheel carries the field timing over missed field syncs.
6. **Picture.** Active lines are low-pass filtered, resampled to square
   pixels (768 x 576 PAL, 640 x 480 NTSC) and written to their rows.
7. **Color.** With a burst present and a capture wide enough for the
   subcarrier, each line is mixed down by the subcarrier and filtered by
   two box filters of three subcarrier cycles. That baseband chroma is
   re-modulated and subtracted from the line before the luma filter (so
   luma keeps its detail up to 5 MHz with no subcarrier pattern), and it is
   rotated by the burst phase to give U and V. The burst reference follows
   the line-to-line rotation caused by subcarrier and sample clock error.
   PAL uses the swinging burst for the V switch and averages each line's
   chroma with the previous line's. The burst amplitude sets the
   saturation.

## Messages and the live view

Reports go out as drone messages (`MessageBody::Drone`, protocol
`analog-video`, see [DRONES.md](DRONES.md)), one entity per tuned carrier
(`id` is the frequency in Hz, no position):

| kind | when |
|---|---|
| `video_lock` | line sync held and the field rate measured |
| `status` | every 5 s while locked |
| `video_lost` | the signal went away |

`details` carries `standard` (`pal` / `ntsc`), `line_hz`, `field_hz`,
`field_lines`, `interlaced`, `color`, `inverted`, `demod`, `lock` (share of
recent lines with their sync pulse in place), `v_lock`, `snr_db`
(blanking-to-white over RMS noise in the video band), `sync_snr_db`,
`deviation_hz` (sync tip to peak white), `carrier_offset_hz` (blanking
level against the tuned frequency), `level_dbfs`, `width`, `height`,
`frames`, `resyncs`, `band` / `channel` / `channel_label` (e.g. `F4`),
`description`, `confidence` and `video_url`.

Pictures do not go on the message bus. They go to a process-wide hub
(`src/video.rs`), and the dashboard serves them:

| path | what |
|---|---|
| `/video` | the live view: one card per carrier with the picture and the signal details; `?f=<Hz>` shows one carrier |
| `/video/stream?f=<Hz>&fps=<n>` | MJPEG stream (default 25 pictures a second at most); works in an `<img>` and in VLC or ffmpeg |
| `/video/frame.jpg?f=<Hz>` | the latest picture |
| `/api/video` | carriers, lock state, reports as JSON |

A picture is turned into a JPEG once, and only when someone is watching.

## Performance

One core of the build machine (x86-64, no special CPU flags), 20 MS/s
capture: about 3.4 times real time in gray, 1.6 to 2 times in color; a
10 MS/s capture in color runs about 2.5 times real time. A Raspberry Pi 5
is roughly three times slower per core, so a 20 MS/s color decode will not
keep up there yet; 10 MS/s should.

## Benchmark

`bench/atv/run.sh` (see [bench/atv/README.md](../../bench/atv/README.md)).
Luma PSNR of the decoded test card against the transmitted one, 20 MS/s,
4 MHz deviation; CNR is carrier over noise in the 20 MHz capture:

| CNR | PAL xng | PAL reference | NTSC xng | NTSC reference |
|---|---|---|---|---|
| no noise | 24.5 dB | 22.5 dB | 26.1 dB | 22.8 dB |
| 20 dB | 24.0 | 22.2 | 25.5 | 22.2 |
| 12 dB | 21.9 | 20.5 | 23.3 | 21.0 |
| 10 dB | 20.8 | 19.5 | 22.2 | 20.1 |
| 8 dB | 19.1 | 18.3 | 20.7 | 18.8 |
| 6 dB | 16.5 | 12.6 | 18.1 | 13.2 |
| 4 dB | 13.1 | 10.6 | 14.7 | 10.8 |

The reference is the method the public walk-throughs use (discriminator,
3 MHz low-pass, cut into lines, stretch between darkest and brightest,
gray), and it is handed the true line rate and picture start, which xng has
to find for itself. xng holds line lock down to 3 dB CNR on both systems
and does not lock on noise or on a bare carrier.

## Limits

* One off-air capture so far (NTSC, strong). No off-air PAL, no weak
  off-air signal. SigDigger, SDRangel and uAVD were not run on the same
  samples: none of them could be installed in the build environment, so
  the comparison above is against the method they share for gray pictures,
  not against the programs.
* No sound subcarriers (6.0 / 6.5 MHz) and no SECAM.
* No de-emphasis. Transmitters that pre-emphasize the video (CCIR 405)
  show slightly over-sharp edges.
* Color at 8 to 12 MS/s is approximate (see the table above).
* Picture decoding costs the same whether or not anyone is watching.
