# Bluetooth corpus

```sh
bench/bluetooth/run.sh                # everything below, about a minute
bench/bluetooth/run.sh --sweep-packets 1000
```

| Step | Input | Checked against |
|---|---|---|
| Off-air BLE | `crates/xng-mode-bluetooth/tests/data/btle_offair_ch37_4msps.cs8` (BTLE project sample, Apache-2.0) | Known content: 3 packets |
| Generated corpus | `bt_corpus synth`: 16 kinds of BLE PDU (beacons, a drone controller, ASTM Remote ID service data, trackers, scan and connect requests) and 25 Classic packets (ID, NULL, POLL, DM1, DH1, FHS, inquiry FHS with EIR), with carrier offsets and noise from a fixed seed | The transmitted packets (`*_truth.jsonl`) |
| `compare_tshark.py` | The pcap xng writes for each BLE decode | Wireshark's dissector, packet by packet |
| `check_libbtbb.py` | Bit strings from xng's Classic encoder | libbtbb reading them back (`apt install libbtbb1`) |
| Sweep | 200 fresh packets per noise level | Counts of CRC-good, repaired, wrong and false detections |

`tshark` and `libbtbb` steps are skipped when the tool is not installed.
Both are GPL programs used from outside; nothing of them is in xng.

The generator writes 4 MS/s signed 8-bit IQ, so the same files can be
given to any other receiver:

```sh
target/release/examples/bt_corpus synth /tmp/bt --snr 12 --repeat 50
# /tmp/bt_ble37.cs8  /tmp/bt_classic.cs8  /tmp/bt_truth.jsonl
xng decode /tmp/bt_ble37.cs8 -m ble -r 4000000 -c 2402M --channels 2402
```

## Where the corpus lives

Only two small files are in this repository (the crate's `tests/data`, 65 KB),
so CI still checks a real signal. The full set belongs in
**airframesio/xng-corpus** under `iq/bluetooth/` with its `manifest.jsonl`
and `SOURCES.md`: the whole off-air recording and the generated corpora at
30 dB and 12 dB with their truth files. With a clone at `$XNG_CORPUS`,
`run.sh` checks every file against the floor in the manifest
(`corpus_gate.py`); without one the step is skipped.

`bench/run.sh` gates the off-air capture (`ble_offair` in
`baselines.json`). Results and open gaps are in
`docs/notes/BLUETOOTH.md`.
