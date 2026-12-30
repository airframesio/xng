## What's changed

First release of Airwaves OS Mini and xng-mini, firmware that turns a microcontroller
board into a receiver. Airwaves OS Mini has a settings page; xng-mini only decodes.

- **Drone Remote ID** on the ESP32-C5 (2.4 and 5 GHz Wi-Fi) and ESP32-S3 (2.4 GHz):
  Wi-Fi beacons, Wi-Fi Aware and the French beacon, and Bluetooth 4 and 5.
- **More with the same radios:** drones without Remote ID that a maker's network name
  or address gives away, and all Bluetooth LE devices.
- **FANET, ADS-L, AIS, Meshtastic (five presets), MeshCore, APRS over LoRa, POCSAG or
  ATCS** with an SX1262, on the Heltec WiFi LoRa 32
  V3 or on a module wired to a LilyGo T-Display S3 Long or an ESP32-P4.
- **An ESP32-P4 with an RTL-SDR** decodes ACARS, VDL2, HFDL, ADS-B, AIS and 13 more by
  itself, and can feed Airframes.
- **Settings** over USB, or on a page that the board serves on its own Wi-Fi network
  or yours. Every board has its own password for changes. Pick your Wi-Fi network
  from a list; the board says at once whether it could join.
- **Updates over Wi-Fi and Bluetooth**, from the settings page or an app. A version that
  does not work on a board makes way for the old one again.
- **A status screen** on the LilyGo T-Display S3 Long.
- **`xng extern --format mini`** reads what the boards send. It is on xng's master
  branch and will be in the first xng release after 0.47.0.

**This release is barely tested.** It has run on one board, a LilyGo T-Display S3
Long, which received Wi-Fi and Bluetooth but had no drone in range. The other boards,
the SX1262 and the RTL-SDR have not been tried. Reports are welcome.
