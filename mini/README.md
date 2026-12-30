# xng-mini and Airwaves OS Mini

Firmware that turns a small microcontroller board into a receiver. Most boards
receive with their own radio, or with an SX1262, and send each frame to xng, which
decodes it, shows it and feeds it on. An ESP32-P4 with an RTL-SDR decodes by
itself.

Images with a settings page, and perhaps a screen, are called **Airwaves OS Mini**.
Those that only receive and decode are **xng-mini**. They are built from the same
code and released together.

It lives in the xng repository to share xng's parsers and decoders, but it is a
separate product: its own Cargo workspace, version and [releases](#releasing), with
a different set of features and devices.

**Status: early.** On a LilyGo T-Display S3 Long the firmware runs, receives Wi-Fi
and Bluetooth, and keeps its settings; no drone has been in range yet. No other
board, SX1262 or RTL-SDR has been tried. The decoding, line format, settings and
drivers are tested on a computer.

## Boards

The first four are Airwaves OS Mini, the ESP32-P4 ones xng-mini.

| Image | Board | Receives |
|---|---|---|
| `esp32-c5-devkitc-1` | ESP32-C5-DevKitC-1 | Drones on 2.4 and 5 GHz Wi-Fi and on Bluetooth |
| `esp32-s3-devkitc-1` | ESP32-S3-DevKitC-1 | Drones on 2.4 GHz Wi-Fi and Bluetooth |
| `lilygo-t-display-s3-long` | LilyGo T-Display S3 Long | The same, and one SX1262 mode if a module is wired to it |
| `heltec-wifi-lora-32-v3` | Heltec WiFi LoRa 32 V3 (ESP32-S3 + SX1262) | The same, and one SX1262 mode |
| `esp32-p4-function-ev` | ESP32-P4-Function-EV-Board + SX1262 module | One SX1262 mode |
| `esp32-p4-rtl-sdr-rev1`, `-rev3` | ESP32-P4-Function-EV-Board + RTL-SDR on its USB port | See [below](#esp32-p4-with-an-rtl-sdr) |

Each radio does one of these at a time:

| Radio | Mode | |
|---|---|---|
| Wi-Fi | Drone Remote ID | Beacons, Wi-Fi Aware (NAN) and the French national beacon |
| | Drones by ID or maker | Also drones without Remote ID whose network has a drone maker's name or address, such as Parrot, DJI or Yuneec |
| Bluetooth | Drone Remote ID | Bluetooth 4, and Bluetooth 5 with long range |
| | All Bluetooth LE devices | Every advertisement, Remote ID included |
| SX1262 | FANET, ADS-L (M-band) | Paragliders, gliders and other light aircraft |
| | AIS | Ships, on channel A or B |
| | Meshtastic | Presets LongFast, MediumSlow, MediumFast, ShortSlow and ShortFast |
| | MeshCore, APRS over LoRa | |
| | POCSAG | Pagers at 512, 1200 or 2400 bit/s |
| | ATCS | North American railroads. Frames of up to 24 blocks; longer ones are lost |

- **An SX1262 module is made for one band.** Its filter and antenna are usually for
  868 or 915 MHz: good for FANET, ADS-L, Meshtastic, MeshCore and ATCS. AIS (162 MHz)
  and APRS and pagers (around 433 to 440 MHz, pagers also elsewhere) need a module
  and antenna for those bands.
- **The Wi-Fi radio goes round the channels drones use**, or stays on one you choose.
- **All radios work at once.** Wi-Fi and Bluetooth share one antenna and take turns:
  with both on, Bluetooth gets about a fifth of the time. Turn one off to give the
  other all of it.
- **The ESP32-P4 has no radio of its own.** `espflash board-info` shows its chip
  revision: `-rev1` is for chips before v3.0. `-rev3` and `esp32-p4-function-ev`
  need v3.0 or newer.
- **The T-Display S3 Long's screen** shows the number of drones heard in the last
  minute, the latest one's ID and signal, and what the radios hear. In setup it
  shows the network and password. The Airwaves OS logo comes first, for 5 seconds or
  as long as you set. Screens of other boards stay dark.
- **Another ESP32-S3 board** with at least 4 MB of flash should run the
  `esp32-s3-devkitc-1` image, which uses no pins but USB, UART0 and the BOOT button.
- **Nothing is transmitted** while the board listens. It does transmit when it opens
  its setup network, joins yours, or searches for networks because you asked. It also
  says over Bluetooth that it is there, for the Airframes apps; that can be turned off.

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
SX1262.

DIO1 is not used. The module's DIO2 must drive its RF switch. A crystal and a
1.8 V TCXO on DIO3 both work; the firmware finds out which is fitted.

## Use

Flash an image from a [release](https://github.com/airframesio/xng/releases?q=mini-v&expanded=true)
with [espflash](https://github.com/esp-rs/espflash):

```bash
espflash write-bin 0x0 airwaves-os-mini-0.1.0-esp32-c5-devkitc-1.bin
```

Then give xng the serial port (`/dev/ttyACM0` or `/dev/ttyUSB0` on Linux,
`/dev/cu.usbmodem…` or `/dev/cu.usbserial…` on macOS):

```bash
(stty 115200 raw -echo; xng extern --format mini --http 0.0.0.0:8080) < /dev/ttyACM0
```

`--format mini` is newer than xng 0.46.1.

### Settings

A board works without any: it listens for Remote ID on Wi-Fi and Bluetooth and for
FANET in Europe. To choose something else, name the board or connect it to your
network:

- **With a phone or computer over Wi-Fi.** Hold the BOOT button for 3 seconds. Join
  the network `airframes-xxxxxx`; the settings page opens by itself or is at
  `http://192.168.4.1/`. The network's password is the board's own **device
  password**, given over USB or shown on its screen, there also as a code for the
  phone's camera. Pick your Wi-Fi network from the list; the board says at once
  whether it could join.
- **Over USB**, with one line per request in the serial port:

  ```text
  GET /api/v1/key
  PUT /api/v1/config {"jobs":[{"mode":"rid-wifi"},{"mode":"rid-bt"},{"mode":"meshtastic","channels":[869525000],"options":{"preset":"long-fast"}}]}
  ```

- **On your own network**, once it has joined it, at `http://airframes-xxxxxx.local/`.
  Changes there need the device password.

On your network the board can also send its lines to xng:

```bash
nc airframes-xxxxxx.local 4164 | xng extern --format mini --http 0.0.0.0:8080
```

While it is joined, its Wi-Fi radio hears drones only on that network's channel, so
prefer USB where Wi-Fi drones matter. Flashing a newer image keeps the settings.

[`API.md`](API.md) describes the interface for apps.

### Updating

Flash the first version over USB. Later ones also go over Wi-Fi: open the settings
page, choose the release's `.bin` file for your board under *Update*, and install it.
Apps can do the same over Wi-Fi or Bluetooth. Settings stay. If the new version does
not start, or does not get back on your network, the board returns to the old one within
about 3 minutes.

Updates are accepted only with the device password. They are checked for damage and
for the right board, but not for who made them. The ESP32-P4 with an RTL-SDR is
updated over USB only.

### What the board sends

One line per frame, at 115200 baud, on the chip's own USB port if a host is
connected there and on UART0 otherwise:

```text
# Airwaves OS Mini 0.1.0 Heltec WiFi LoRa 32 V3
wifi_beacon 208 mac=84:cc:a8:60:43:24 rssi=-71 freq=2437000000 f0190500...
wifi_france mac=84:cc:a8:60:43:24 rssi=-70 freq=2437000000 0101...
bt_long_range 5 mac=84:cc:a8:60:43:24 rssi=-66 f0190500...
fanet rssi=-97 snr=7.5 freq=868200000 sf=7 bw=250000 4111ce03...
ads_l rssi=-97 freq=868200000 0057ee00...
ais rssi=-97 freq=161975000 04577fe2...
pocsag rssi=-97 freq=439987500 baud=1200 4b5a3cc9...
wifi_drone mac=84:cc:a8:60:43:24 rssi=-60 freq=2437000000 80000000...
bt_adv mac=84:cc:a8:60:43:24 addr=random adv=legacy rssi=-66 020106...
```

`meshtastic`, `meshcore` and `aprs_lora` lines look like `fanet` ones, `atcs` like
`ads_l`. A drone known only by its maker is sent every 5 seconds, an unchanged
Bluetooth advertisement every 10. Lines that start with `#`
are status, and those with `@` answer a request. An unchanged Remote ID frame is sent at most once a second, or a
little more often when more than 64 different ones are around. The
Remote ID lines are those of `xng extern --format odid`.
[`testdata/lines.txt`](testdata/lines.txt) is checked by the tests at both ends.

## ESP32-P4 with an RTL-SDR

The dongle goes on the board's high-speed USB port, the board on your network by
Ethernet. It decodes one of these at a time, or several in turns:

- **Aviation:** ACARS, VDL Mode 2, HFDL, Inmarsat Aero (600/1200 and 10.5k), ADS-B,
  UAT, RS41 radiosondes, 406 MHz beacons
- **Marine:** AIS, VDES ASM, DSC, NAVTEX, Inmarsat-C
- **Other:** APRS, POCSAG, FLEX, end-of-train, ATCS

HFDL and NAVTEX need an RTL-SDR Blog V3 or V4 and an HF antenna; Aero and Inmarsat-C
an L-band antenna with an amplifier. The board needs PSRAM, 8 MB of flash and a
supply that also carries the dongle's 300 mA. Other boards' Ethernet pins are set
under "Airframes decoder board" in `idf.py menuconfig`.

It starts with ACARS. Read the device password over the serial port, then manage it
from an Airframes app or with [`API.md`](API.md). It can feed Airframes directly.
**It has not run on a real board**: USB, Ethernet and speed are untested.

## Layout

| Path | What |
|---|---|
| `crates/xng-mini-core` | The modes, finding Remote ID, the serial lines, the settings and the management interface. No chip code |
| `crates/xng-mini-ble` | Bluetooth: receiving advertisements and serving apps at once. No chip code |
| `crates/xng-mini-screen` | What a board's own screen shows. Drawn with xng's `xng-display` |
| `crates/xng-mini-sx1262` | Receive-only SX1262 driver over `embedded-hal` |
| `firmware` | The program for boards that send lines, in Rust without an operating system; the boards are in `board.rs` |
| `web/index.html` | The settings page |
| `crates/xng-mini-sdr` | xng's decoders for one tuner and little memory, with settings, interface and outputs. Needs Rust's `std` |
| `crates/rtl2832` | RTL-SDR control without a USB library. A port of [rtl-sdr-rs](https://github.com/ccostes/rtl-sdr-rs), under MPL-2.0 |
| `firmware-p4` | The program for the ESP32-P4 with an RTL-SDR, on ESP-IDF: `main/` is C, `rust/` joins it to `xng-mini-sdr` |
| `partitions.csv` | How `firmware` divides the flash |
| `images.json` | Every image and how it is built. The build and the releases read it |

The Remote ID parsers are xng's own crates (`xng-odid`, `xng-wifi`,
`xng-mode-rid-wifi`, `xng-mode-rid-nan`, `xng-mode-rid-bt`) without their `std`
feature.

**To add a board** to `firmware`: a `board-*` feature in `firmware/Cargo.toml`, its
name and pins in `firmware/src/board.rs`, and an entry in `images.json`.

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
`espup install -t esp32s3`, then `. ~/export-esp.sh`. The `esp32-p4-rtl-sdr` images
need [ESP-IDF](https://docs.espressif.com/projects/esp-idf/) 5.5 and
`rustup component add rust-src`; run its `export.sh` first.

`tests/bluetooth.py` updates a simulated board over simulated Bluetooth; it says at the
top how to run it.

The decoders of `xng-mini-sdr` are also tested on recordings, which takes a minute:

```bash
../bench/fetch-fixtures.sh
cargo test --release -p xng-mini-sdr --test recordings --test memory -- --ignored
```

## Releasing

Both names share one version, and are released when there is something to release,
whatever xng is doing.

1. Set the version in `Cargo.toml` (`[workspace.package]`), run `cargo check`
   to update `Cargo.lock`, and write `releases/mini-vX.Y.Z.md`. Merge that.
2. On GitHub, run the **xng-mini** workflow on `master` with *publish* ticked,
   or push the tag `mini-vX.Y.Z`.

The workflow builds every image and publishes them with checksums and an
`images.json` for apps. It never
marks the release "latest": that stays with xng.
