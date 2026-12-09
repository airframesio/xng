# Real-signal fixtures

Each file is one stretch of an [RFUAV](https://huggingface.co/datasets/BEBO0o/RFUAV)
recording (Apache-2.0; Shi et al., "RFUAV: A Benchmark Dataset for Unmanned
Aerial Vehicle Detection and Identification", arXiv 2503.09033; USRP X310,
100 MS/s), moved to the burst's own centre, low-pass filtered, decimated
and stored as signed 8-bit I/Q by `dronerf_bench slice`. They are changed
from the originals: shorter, narrower and requantised.

| file | from | cut | rate |
|---|---|---|---|
| `flysky_fs_i6x_5m.cs8` | `FLYSKY FS I6X/pack1_0-1s.iq` | 8.5 ms + 3.6 ms, −28.055205 MHz | 5 MS/s |
| `jumper_t14_elrs_2m.cs8` | `JUMPER T14/pack1_0-1s.iq` | 0 + 25 ms, +10.400390 MHz | 2 MS/s |
| `dji_mini3_20m.cs8` | `DJI MINI3/VTSBW=10/pack2_0-1s.iq` | 2.5 ms + 2.6 ms, −0.439453 MHz | 20 MS/s |

The full excerpts the benchmark uses are listed in the corpus manifest
(`iq/dronerf/` in airframesio/xng-corpus, see `bench/dronerf/README.md`).
