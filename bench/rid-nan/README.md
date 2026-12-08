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

* **opendroneid-core-c comparison: written, not yet run.** `compare.sh`
  downloads the reference library, compiles it with `odid_ref.c` and
  runs it. The environment this was developed in did not allow that
  step, so `compare.sh` and `odid_ref.c` are untested as a whole and
  there are no reference-receiver numbers yet. Run it on a machine with
  tshark and a C compiler before relying on it.

## Adding captures

Put pcap files (radiotap, link type 127, or bare 802.11, link type 105)
in `bench/rid-nan/corpus/` or pass them on the command line. Captures of
real aircraft on channel 6, 44 or 149 are what this corpus lacks most:
the one public NAN sample is an ESP32 test transmitter.
