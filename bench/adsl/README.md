# ADS-L corpus and sensitivity

ADS-L has no public off-air IQ recording, so its corpus is in two parts: a
generated one that runs in CI today, and a place and a procedure for real
recordings as they arrive.

## Generated corpus (in CI)

`crates/xng-mode-adsl/examples/gen_corpus.py` is an independent Python
implementation of the ADS-L transmit side, written from the EASA
specification. It writes `crates/xng-mode-adsl/tests/data/`:

| file | content |
|---|---|
| `corpus.json` | 12 packets with the field values that went in, and the capture manifest |
| `iq/m_band_1000k.cs8` | 868.2 MHz at 1 MS/s: Traffic, Status, a burst 9 kHz off frequency, an inverted-spectrum burst |
| `iq/m_band_both_2000k.cs8` | 868.2 + 868.4 MHz in one 2 MS/s capture at 1 dB SNR, bursts overlapping in time |
| `iq/o_band_2000k.cs8` | 869.525 MHz: one LDR burst, one HDR Traffic burst, one HDR Traffic Uplink with three targets |

`cargo test -p xng-mode-adsl` decodes all of it and compares every value.
Regenerate with `python3 crates/xng-mode-adsl/examples/gen_corpus.py` (needs
numpy; the output is deterministic).

The captures also run through the command line:

```bash
D=crates/xng-mode-adsl/tests/data/iq
xng decode -m ads-l -f cs8 -r 2000000 -c 868.3M --channels 868.2,868.4 $D/m_band_both_2000k.cs8
xng decode -m ads-l -f cs8 -r 2000000 -c 869.525M --channels 869.525 $D/o_band_2000k.cs8
```

## Sensitivity

```bash
cargo run --release -p xng-mode-adsl --example adsl_sensitivity 1000
```

Packet success rate for a 24-byte Traffic packet in white noise, with carrier
error up to 30 % of the deviation, 1000 bursts per point (2026-12-08):

| Eb/N0 | M-band | O-band LDR | O-band HDR |
|---|---|---|---|
| 8 dB | 6.6 % | 16.9 % | 4.6 % |
| 9 dB | 42.9 % | 53.8 % | 24.1 % |
| 10 dB | 87.6 % | 82.0 % | 56.6 % |
| 11 dB | 98.6 % | 96.0 % | 85.3 % |
| 12 dB | 99.8 % | 99.0 % | 97.4 % |
| 13 dB | 100 % | 99.9 % | 99.1 % |

For scale: ideal non-coherent detection of orthogonal 2-FSK with hard
decisions and no error repair loses one 200-bit packet in ten at about
11.4 dB. The M-band receiver reaches that at about 10.2 dB because it
repairs up to two bits per packet. Before this receiver, the same sweep with
a discriminator and chip-by-chip decisions needed 13.7 dB.

`tests/demod.rs` pins floors just under these numbers (M-band 93 % at 11 dB,
LDR 86 % at 11 dB, HDR 90 % at 12 dB), so a change that costs sensitivity
fails CI.

These figures use the crate's own modulator. They say how close the receiver
is to theory on an ideal signal, not how it compares on real transmitters.

## Real recordings and reference decoders

A recording from any ADS-L device belongs in `airframesio/xng-corpus` under
`iq/ads-l/`, with a `manifest.jsonl` line (format, rate, center, channels)
and a `SOURCES.md` entry, like the other modes. 2 MS/s centered on 868.3 MHz
holds both M-band channels; 869.525 MHz needs its own capture or 3 MS/s
centered near 868.86 MHz.

To compare on such a recording:

1. xng: `xng decode -m ads-l ... --jsonl xng.jsonl` and count distinct
   packets (`raw`) per channel.
2. ogn-rf / ogn-decode (closed binaries, M-band only, live RTL-SDR input):
   replay the recording through an RTL-SDR stand-in. `bench/navaid/rtlstub.c`
   is a `librtlsdr` replacement that serves a file to an unmodified decoder
   and can be reused here. Count the ADS-L lines `ogn-decode` prints.
3. An OGN tracker or SoftRF device on the bench prints every packet it
   receives over its serial console; transmit from one device, record the
   same air with the SDR, and compare the device's count with xng's.

None of these three has been run yet: there is no recording to run them on.
When one exists, add its count to `bench/baselines.json` and a row to
`docs/notes/BENCHMARKS.md`.
