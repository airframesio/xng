# rid-bt: Remote ID over Bluetooth captures

Packet captures, not IQ. `manifest.jsonl` lists format, link type, checksum
and the expected result of `xng decode --mode rid-bt <file>`.

| File | Origin | License |
|---|---|---|
| `odid_bt5_lr_sample.pcapng` | opendroneid/wireshark-dissector sample: a real F3411-19 transmitter on Bluetooth 5 long range, nRF Sniffer | Apache-2.0 (`LICENSE-APACHE-opendroneid`) |
| `odid_bt5_lr_sample.expected.jsonl` | Written for xng by an independent Python parser, joined with the `opendroneid-core-c` results published in Mattbusel/remoteid `tests/data/c_reference_packs.jsonl` | derived; MIT for the joined part |
| `cdc_ble_legacy_random2.pcap` | Mattbusel/remoteid @2179b2f `tests/data/spoof/`: Bluetooth 4 legacy frames built by cyber-defence-campus/droneRemoteIDSpoofer @61fa634. Not a real aircraft | MIT (`LICENSE-MIT-remoteid`) |
| `cdc_ble_legacy_random2.expected.jsonl` | Output of that project's `remoteid-replay frames` on the capture | MIT |
| `bt4_legacy_*.pcap`, `bt4_legacy_*.btsnoop`, `bt5_lr_hci.pcap`, `synthetic.expected.json` | Synthetic, written by `crates/xng-mode-rid-bt/tests/data/gen_fixtures.py` in airframesio/xng from the messages in the real capture | xng's license |

Still wanted: an off-air Bluetooth 4 legacy capture of a real Remote ID
module, and an IQ recording of an advertising channel near one.
