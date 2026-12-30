# xng-mini

Firmware that turns a small microcontroller board into a receiver for xng. The
board receives with its own radio, or with an SX1262, and sends each frame over
USB serial; xng decodes it, shows it and feeds it on.

It lives in the xng repository to share xng's parsers, but it is a separate
product: its own Cargo workspace, version and [releases](#releasing), with a
different set of features and devices.

**Status: early.** On a LilyGo T-Display S3 Long the firmware runs and its
Wi-Fi receives, but no drone has been in range yet. No other board and no
SX1262 has been tried. The decoding, serial format and SX1262 driver are tested
on the host.

## Boards

| Image | Board | Receives |
|---|---|---|
| `esp32-c5-devkitc-1` | ESP32-C5-DevKitC-1 | Remote ID on 2.4 and 5 GHz Wi-Fi |
| `esp32-s3-devkitc-1` | ESP32-S3-DevKitC-1 | Remote ID on 2.4 GHz Wi-Fi |
| `lilygo-t-display-s3-long-fanet-eu`, `-fanet-us` | LilyGo T-Display S3 Long | Remote ID on 2.4 GHz Wi-Fi, and FANET if an SX1262 module is wired to it |
| `heltec-wifi-lora-32-v3-fanet-eu`, `-fanet-us` | Heltec WiFi LoRa 32 V3 (ESP32-S3 + SX1262) | Remote ID on 2.4 GHz Wi-Fi, and FANET |
| `esp32-p4-function-ev-fanet-eu`, `-fanet-us` | ESP32-P4-Function-EV-Board + SX1262 module | FANET |

- **FANET** is on 868.2 MHz in Europe (`-fanet-eu`) and 920.8 MHz in the
  Americas and Oceania (`-fanet-us`).
- **The ESP32-P4 has no radio**, so it needs the SX1262. The firmware needs
  chip revision v3.0 or newer; `espflash board-info` shows yours.
- **Not received yet:** Remote ID over Bluetooth, which the C5 and S3 could do;
  the French national Remote ID beacon; ADS-L, which the SX1262 could do.
- **The T-Display S3 Long's screen** shows the number of drones heard in the
  last minute, the latest one's ID and signal, and how much Wi-Fi is received.
  Screens of other boards stay dark.
- **Another ESP32-S3 board** with at least 8 MB of flash should run the
  `esp32-s3-devkitc-1` image, which uses no pins but USB and UART0.
- Nothing is ever transmitted.

### Wiring an SX1262 module

| SX1262 | T-Display S3 Long, 30-pin header | ESP32-P4-Function-EV-Board, header J1 |
|---|---|---|
| SCK | GPIO9 | GPIO20 |
| MOSI | GPIO8 | GPIO21 |
| MISO | GPIO7 | GPIO22 |
| NSS | GPIO6 | GPIO23 |
| RESET | GPIO5 | GPIO32 |
| BUSY | GPIO4 | GPIO33 |
| 3V3, GND | 3V3, GND | 3V3, GND |

To use other pins, change them in `firmware/src/board.rs` and build. Without a
module, the T-Display S3 Long still receives Remote ID and reports the missing
SX1262 on a `#` line every 10 seconds.

DIO1 is not used. The module's DIO2 must drive its RF switch. A crystal and a
1.8 V TCXO on DIO3 both work; the firmware finds out which is fitted.

## Use

Flash an image from an [xng-mini release](https://github.com/airframesio/xng/releases?q=mini-v&expanded=true)
with [espflash](https://github.com/esp-rs/espflash):

```bash
espflash write-bin 0x0 xng-mini-0.1.0-esp32-c5-devkitc-1.bin
```

Then give xng the serial port (`/dev/ttyACM0` or `/dev/ttyUSB0` on Linux,
`/dev/cu.usbmodem…` or `/dev/cu.usbserial…` on macOS):

```bash
(stty 115200 raw -echo; xng extern --format mini --http 0.0.0.0:8080) < /dev/ttyACM0
```

`--format mini` is newer than xng 0.46.1.

### What the board sends

One line per frame, at 115200 baud, on the chip's own USB port if a host is
connected there and on UART0 otherwise:

```text
# xng-mini 0.1.0 Heltec WiFi LoRa 32 V3
wifi_beacon 208 mac=84:cc:a8:60:43:24 rssi=-71 freq=2437000000 f0190500...
fanet rssi=-97 snr=7.5 freq=868200000 4111ce03...
```

Lines that start with `#` are status: once at start, once a minute, and when a
radio fails. An unchanged Remote ID frame is sent at most once a second, or a
little more often when more than 64 different ones are around. The
Remote ID lines are those of `xng extern --format odid`.
[`testdata/lines.txt`](testdata/lines.txt) is checked by the tests at both ends.

## Layout

| Path | What |
|---|---|
| `crates/xng-mini-core` | Finding Remote ID, channel hopping, the serial lines. No chip code |
| `crates/xng-mini-screen` | What a board's own screen shows. Drawn with xng's `xng-display` |
| `crates/xng-mini-sx1262` | Receive-only SX1262 driver over `embedded-hal` |
| `firmware` | The program: `wifi.rs`, `lora.rs`, `screen.rs`, and the boards in `board.rs` |
| `images.json` | Every image: chip, target and features. The build and the releases read it |

The Remote ID parsers are xng's own crates (`xng-odid`, `xng-wifi`,
`xng-mode-rid-wifi`, `xng-mode-rid-nan`) without their `std` feature.

**To add a board:** a `board-*` feature in `firmware/Cargo.toml`, its name and
pins in `firmware/src/board.rs`, and an entry in `images.json`.

## Build

```bash
cd mini
cargo test                            # on the host
./build.sh                            # list the images
./build.sh esp32-c5-devkitc-1         # build one into dist/
```

This needs Rust 1.100 or newer, `jq` and `espflash`. For the C5 and P4 add the
targets: `rustup target add riscv32imac-unknown-none-elf riscv32imafc-unknown-none-elf`.
The S3 is an Xtensa chip and needs Espressif's toolchain:
`espup install -t esp32s3`, then `. ~/export-esp.sh`.

## Releasing

xng-mini is released when it has something to release, whatever xng is doing.

1. Set the version in `Cargo.toml` (`[workspace.package]`), run `cargo check`
   to update `Cargo.lock`, and write `releases/mini-vX.Y.Z.md`. Merge that.
2. On GitHub, run the **xng-mini** workflow on `master` with *publish* ticked,
   or push the tag `mini-vX.Y.Z`.

The workflow builds every image and publishes them with checksums. It never
marks the release "latest": that stays with xng.
