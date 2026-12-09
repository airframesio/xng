# Provenance: xng-mode-dronerf

Clean-room RF fingerprinting of drones and their controllers. No code was
copied or ported from any project. The detector is a classical one (burst
finding on a spectrogram, per-burst measurements, emitter tracking, a
profile table), designed here; none of the published work it is compared
with uses that design, and no model weights or trained networks are in this
repository.

## What the facts come from

- **Protocol parameters** used by the link-family rules (`profiles.rs`,
  `link_family`) are public facts: SX1280 LoRa bandwidth 812.5 kHz and the
  ExpressLRS packet rates (ExpressLRS documentation), SX127x 500 kHz LoRa
  below 1 GHz, 802.11 OFDM 312.5 kHz subcarriers (IEEE 802.11), LTE-like
  15 kHz subcarriers in DJI OcuSync (published reverse-engineering papers,
  see `docs/notes/DRONERF.md`), FlySky AFHDS 2A 500 kBd / 3.85 ms and FrSky
  9 ms / 7 ms frame periods (measured here, consistent with public protocol
  write-ups), Spektrum DSM 11/22 ms frames.
- **Device profiles** (`data/rfuav_profiles.json`) are measurements made by
  this crate on the RFUAV recordings. They are numbers this code produced
  (bandwidths, symbol rates, burst timings), not RFUAV files.

## RFUAV (dataset, Apache-2.0)

[RFUAV](https://github.com/kitoweeknd/RFUAV) (Shi et al., arXiv 2503.09033;
data at `huggingface.co/datasets/BEBO0o/RFUAV`) is the measurement source
and the benchmark corpus. Its README, paper and the XML sidecars of the
recordings were read. Its Python code (spectrogram generation, YOLO and
ResNet/ViT training) was **not** used, ported or run. Three short stretches
of its recordings, converted (shifted, filtered, decimated, requantised),
are vendored as test fixtures under `tests/data/` with attribution
(`tests/data/README.md`).

## Other references (read, not used as code)

Papers and dataset descriptions only: DroneRF (Al-Sa'd et al. 2019),
DroneDetect (Swinney & Woods 2021), CardRF (Medaiyese et al. 2022), the
Noisy Drone RF Signal Classification datasets (Glüge et al. 2024),
CageDroneRF (2026). Their repositories were not read for implementation;
`docs/notes/DRONERF.md` lists what each one is and what it reports.

## Shared with `xng-mode-dronelink`

The burst field names (`t_start_s`, `duration_s`, `center_offset_hz`,
`bandwidth_hz`, `power_db`, `snr_db`) and the link-family slugs were agreed
with the encrypted-link mode so the two crates describe a burst the same
way. The segmenter here is this crate's own; a follow-up can swap it for
`xng_mode_dronelink::features::BurstExtractor` once both are merged.

## Verification posture

- `tests/loopback.rs`: generated FSK hoppers, LoRa chirps and OFDM bursts
  (`modulate.rs`) through the real decoder.
- `tests/real_iq.rs`: three real off-air bursts (FlySky, ExpressLRS, DJI).
- `bench/dronerf`: identification of 37 real devices on held-out seconds of
  the RFUAV recordings, with and without added noise.
