# drone-rf benchmark

Identification of real drones and controllers from RF alone, on the
[RFUAV](https://huggingface.co/datasets/BEBO0o/RFUAV) recordings
(Apache-2.0; 37 devices, USRP X310, 100 MS/s). Method, results and caveats:
[docs/notes/DRONERF.md](../../docs/notes/DRONERF.md).

| file | what |
|---|---|
| `fetch_rfuav.py` | fetches half-second excerpts (first, last and middle second of every recording folder) with HTTP range requests; the 1.3 TB dataset is never downloaded |
| `devices.json` | make and model for each RFUAV device name |
| `run.py` | enrols the first-second excerpts, identifies the others, with optional added noise; writes `results.json` |
| `corpus.py` | writes the xng-corpus manifest and sources file for the excerpts |
| `rfuav_ref.py` | reference run: RFUAV's own published models (five DJI classes) on the same files and the same noise, using a clone of their repository as a black box |
| `results.json` | the last recorded run |

```bash
sudo apt-get install -y libarchive-tools unar curl   # bsdtar and unar read RAR5
cargo build --release -p xng-mode-dronerf --example dronerf_bench
bench/dronerf/fetch_rfuav.py /data/rfuav             # about 50 GB, resumable
bench/dronerf/run.py /data/rfuav --write-profiles crates/xng-mode-dronerf/data/rfuav_profiles.json
```

`run.py` with no folder reads `$XNG_CORPUS/iq/dronerf` and is skipped when
there is nothing there. The excerpts are 0.4 GB each (about 50 GB in all),
so the corpus repo holds their manifest (`iq/dronerf/manifest.jsonl`, with
SHA-256 and the RFUAV member each came from), the sidecars and the fixture
slices, not the excerpts; `fetch_rfuav.py` rebuilds them. CI runs the three
real-burst fixtures in `crates/xng-mode-dronerf/tests/data` on every push.

Scoring: a file is right when the best-scoring device is its own. `--noise
X` adds white noise X dB above the excerpt's own mean power before
identifying (0 means noise as strong as the whole recording, signal
included).

Other datasets (DroneRF, DroneDetect, CardRF) need a browser or a login to
download. Convert a recording to interleaved float32 and use
`dronerf_bench run` or `classify` on it directly.

Known gap: 12 of the 45 XML sidecars do not extract with the free RAR5
readers (the recordings themselves do). For those the centre frequency is
taken from another setting of the same device, or assumed to be 2.44 GHz;
the manifest marks them `center_from_sidecar: false`. The centre only
affects the reported frequency and the band test of the link-family rules,
not the identification scores.
