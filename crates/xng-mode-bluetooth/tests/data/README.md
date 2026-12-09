# Test data

| file | what | origin |
|---|---|---|
| `btle_offair_ch37_4msps.cs8` | Three BLE advertising packets on channel 37 (2402 MHz), 4 MS/s interleaved signed 8-bit IQ, 10 000 samples around each packet joined end to end (7.5 ms in all). The advertisers are `01:23:45:67:89:00`, `:02` and `:03`, named `hackrf-solo-btle-tx N`. | Cropped from `matlab/sample_iq_4msps.txt` of the BTLE project by Xianjun Jiao (https://github.com/JiaoXianjun/BTLE, Apache-2.0). Only the capture is used; no code. |
| `classic_vectors_libbtbb.txt` | 17 Bluetooth Classic packets as air bits, one per line: `name lap uap clk6 type bits`. Printed by `examples/bt_classic_vectors.rs` (xng's own encoder). | Each line was read back identically by libbtbb 2020.12.R1 through `bench/bluetooth/check_libbtbb.py`, so the file pins the encoding to one an independent implementation agrees with. |
