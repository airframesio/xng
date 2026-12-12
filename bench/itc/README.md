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

Weak-signal comparison: `add_noise.py` makes noisy copies of the base
channel IQ WAV at 96 and 192 kS/s. xng and OpenITC read the 96 kS/s
files. For `s2p`: `feed_s2p.py n13_192k.cf32 <port> gate -38 clean_192k.cf32`
(bursts are cut where the clean file has them; the negative scale is
used as it is, which puts the bursts at the level `s2p` decoded the
clean file at).

Full rate: `openitc_harness file.cf32 8 6` (third argument is samples per
symbol, 6 at 96 kS/s). `s2p -m FR` wants 12 samples per symbol, so feed it
the recording resampled to 192 kS/s (the corpus `SOURCES.md` says how the
96 kS/s file was made from the IQ WAV; do the same at 192000).

Unicast fragments: neither recording has a readable unicast packet, so
the joining was compared on generated ones. `cargo run --release -p
xng-mode-itc --example itc_gen -- out.cf32 HR 0.2 < packets.txt` writes
a baseband file from lines of `TT HEX` (packet type and data). Add a
little noise, then feed the file to `s2p` with `feed_s2p.py ... gate
0.003 out.cf32` (burst gates from the noise-free file) and to
`--example itc_file`. `s2p` gives out a joined fragment as one type 70
packet (run it with `-D` to see each burst it decodes); xng reports it
in `fragment_body` on the packet that completes it. On six messages of
107 to 2,597 bytes in 1 to 15 packets both gave the same bytes.
