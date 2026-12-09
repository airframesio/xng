# UAT test data

- `uat_frames.txt`: 51 real UAT frames (30 ADS-B downlinks, 21 FIS-B
  uplinks), corrected payloads without parity, in dump978's raw line format.
  They are a selection from `sample-data.txt.gz` in
  [flightaware/dump978](https://github.com/flightaware/dump978) (BSD
  2-Clause, Copyright (c) 2019 FlightAware LLC; the data were received off
  air near Palo Alto, California in January 2015 by Oliver Jowett). The
  selection covers each downlink payload type and address qualifier in the
  file and each FIS-B product in it: NEXRAD regional (63), NOTAM (8, text,
  graphic and segmented), AIRMET (11), SIGMET (12), SUA (13), generic text
  (413) and a Service Status frame.
- `nexrad_extract_nexrad.txt`: the output of dump978's legacy
  `extract_nexrad` (built from the last commit that carried `legacy/`) on
  `uat_frames.txt`. `tests/fisb.rs` requires every line of it in xng's
  NEXRAD decode, in order. xng prints 217 blocks for these frames against
  the extractor's 65, because the extractor reads the empty-block bitmap
  one octet short. Every block in the sample is in the empty-block form
  (clear weather); the run-length form has no reference line here.

These are frames, not IQ. `examples/uat_synth.rs` re-modulates them into a
CU8 capture for the sensitivity bench; that signal is generated, not
recorded.
