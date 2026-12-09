# Off-air test fixtures

`600bps_offair_12s.i16` — the first 12 seconds of `samples/600bps_sample.ogg`
from the JAERO repository (https://github.com/jontio/JAERO, MIT license,
Copyright (c) Jonathan Olds), decoded to mono 48 kHz signed 16-bit
little-endian PCM. A real off-air Inmarsat Classic Aero recording; the
P-channel carrier of interest sits at ~1066 Hz in the audio band and the
window contains ACARS traffic from HL8217 (Asiana).

Regenerate with:

```
ffmpeg -i 600bps_sample.ogg -f s16le -ac 1 -ar 48000 -t 12 600bps_offair_12s.i16
```

`1200bps_burst1.i16`, `1200bps_burst2.i16` — seconds 3.0 to 9.8 of
`samples/1200bps_burst_sample1.wav` and `samples/1200bps_burst_sample2.wav`
from the same JAERO repository (MIT, Copyright (c) Jonathan Olds), mono
48 kHz signed 16-bit little-endian PCM. Real off-air C-band recordings of
1200 bps T-channel bursts (aircraft to ground station, seen on the C-band
feeder downlink through a spectrum-inverting LNB). Each holds two bursts
that carry one ISU of 20 SUs: an ADS-C report from C-GGTS (AES C078BD,
burst carrier at ~1850 Hz) and one from AES AE04D9 (~2086 Hz).

Regenerate with:

```
ffmpeg -i 1200bps_burst_sample1.wav -f s16le -ac 1 -ar 48000 -ss 3.0 -t 6.8 1200bps_burst1.i16
ffmpeg -i 1200bps_burst_sample2.wav -f s16le -ac 1 -ar 48000 -ss 3.0 -t 6.8 1200bps_burst2.i16
```
