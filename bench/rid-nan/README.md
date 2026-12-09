# Wi-Fi NAN Remote ID corpus comparison

Compares xng's NAN decoder (`crates/xng-mode-rid-nan`) with reference
decoders on the same captures.

| File | Purpose |
|---|---|
| `tshark-ref.sh` | A capture's NAN frames as tshark reads them, in the columns `nan_pcap --tsv` prints. |
| `gen_corpus.py` | Independent Python encoder: writes `synthetic.pcap` (well formed) and `synthetic-malformed.pcap`. |
| `odid_ref.c` | Harness around the opendroneid-core-c receiver: frames in, accept/reject out. |
| `compare.sh` | Runs both references over every capture and prints a table. |

```sh
bench/rid-nan/compare.sh [more.pcap ...]   # also picks up bench/rid-nan/corpus/*.pcap
```

Columns: NAN frames xng read, lines that differ from tshark, frames with
a Remote ID payload per xng and per the reference receiver, and the
frames only one of them accepts. The script fails when a well-formed
capture differs from tshark or the reference accepts a frame xng drops.

## Status

* **tshark comparison: run, passes.** `tshark-ref.sh` output for the
  public sample (42 NAN frames) and `synthetic.pcap` (15) is stored next
  to the captures in `crates/xng-mode-rid-nan/tests/data/`, and
  `cargo test -p xng-mode-rid-nan` checks xng against it line for line.
  Regenerate with:

  ```sh
  python3 bench/rid-nan/gen_corpus.py crates/xng-mode-rid-nan/tests/data
  cd crates/xng-mode-rid-nan/tests/data
  for c in odid_wifi_sample synthetic; do ../../../../bench/rid-nan/tshark-ref.sh $c.pcap > $c.tshark.tsv; done
  ```

* **opendroneid-core-c comparison: run on 2026-12-08** (reference
  `master` of that day, `ODID_REF_DIR` unset or pointing at its
  `libopendroneid` sources). `compare.sh` compiles the reference receiver
  with `odid_ref.c` and feeds it the same frames:

  | capture | Remote ID frames xng hands on | reference accepts | accepted by the reference, dropped by xng |
  |---|---|---|---|
  | `odid_wifi_sample.pcap` (real, ESP32) | 21 | 21 | 0 |
  | `synthetic.pcap` | 12 | 5 | 0 |
  | `synthetic-malformed.pcap` | 4 | 0 | 0 |

  The reference accepts nothing that xng drops. On the real capture the
  two agree frame for frame. The synthetic frames only xng reads are 4
  (Action No Ack), 5 and 6 (another attribute or service ahead of Remote
  ID), 8 (optional Service Descriptor fields), 9 (no extension
  attribute), 10 (HT Control header) and 15 (unicast address, instance
  2, range limit): all valid NAN that tshark reads the same way as xng,
  outside the one fixed layout the reference receiver checks for. The
  four broken frames xng still reports (1, 4, 5, 9) are ones where
  complete messages survive; xng publishes those with `truncated`,
  `malformed_pack` or `trailing_bytes` set, where the reference drops
  the frame. That is a deliberate difference, not a measured advantage:
  whether to trust a salvaged message is left to the consumer.

  The first run also caught two mistakes in the generator: synthetic
  frame 2 carried authentication pages without a valid header and two
  Operator ID messages, both of which the reference refuses in a pack.
  The generator now writes a legal pack. xng (through `xng-odid`) had
  accepted the illegal one without comment, so its pack content checks
  are looser than the reference's.

## Adding captures

Put pcap files (radiotap, link type 127, or bare 802.11, link type 105)
in `airframesio/xng-corpus` under `iq/rid-nan/` (with a line in its
`manifest.jsonl` and `SOURCES.md`) and run with `XNG_CORPUS=/path/to/xng-corpus`,
or pass them on the command line. That repository is the home of the
corpus; the three small captures in the crate's `tests/data` (20 KB) are
the slice CI checks, and copies of them belong there too. For a quick
local try, `bench/rid-nan/corpus/` (git-ignored use only) is read as well. Captures of
real aircraft on channel 6, 44 or 149 are what this corpus lacks most:
the one public NAN sample is an ESP32 test transmitter.
