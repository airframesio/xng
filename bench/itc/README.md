# ITC comparison tools

Used for the head-to-head in `docs/notes/ITC.md`. Neither reference is
vendored; fetch them yourself.

- `openitc_harness.cpp`: runs OpenITC's native decoder (its `src/itc.cpp`,
  unchanged, GPL-2.0) over a 96 kS/s cf32 baseband file the way its
  `demod -f` command does and prints each distinct CRC-good packet.
  `g++ -O2 -std=c++20 -I OpenITC/src openitc_harness.cpp OpenITC/src/itc.cpp -o openitc_harness`
- `feed_s2p.py`: feeds the same file to itcmon's `s2p` receiver over UDP
  the way its `mcr` front end does, and collects the packets `s2p`
  publishes on ZeroMQ (needs `pyzmq`, `numpy`). `s2p` is distributed as a
  binary only (Windows, and aarch64 Linux under `rpi/`); on x86 Linux the
  aarch64 build runs under `qemu-aarch64` with arm64 `libzmq5`.
  `s2p -r <port> -m HR &` then
  `feed_s2p.py file.cf32 <port> window 0.003 8000` (or `gate 0.003`).

The baseband file is the corpus `.cs16` converted to cf32.

Full rate: `openitc_harness file.cf32 8 6` (third argument is samples per
symbol, 6 at 96 kS/s). `s2p -m FR` wants 12 samples per symbol, so feed it
the recording resampled to 192 kS/s (the corpus `SOURCES.md` says how the
96 kS/s file was made from the IQ WAV; do the same at 192000).
