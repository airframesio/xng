## What's changed

First release of xng-mini, firmware that turns a microcontroller board into a
receiver for xng.

- **Drone Remote ID over Wi-Fi** on the ESP32-C5 (2.4 and 5 GHz) and ESP32-S3
  (2.4 GHz): beacon and NAN frames, found with the same parsers as xng.
- **FANET** with an SX1262, on the Heltec WiFi LoRa 32 V3 or on a module wired
  to a LilyGo T-Display S3 Long or an ESP32-P4, for Europe (868.2 MHz) or the Americas and Oceania
  (920.8 MHz).
- **A status screen** on the LilyGo T-Display S3 Long: drones heard, the latest
  ID, and Wi-Fi activity.
- **`xng extern --format mini`** reads the board's serial output. It is on
  xng's master branch and will be in the first xng release after 0.46.1.

**This release is barely tested.** It has run on one board, a LilyGo T-Display
S3 Long, which received Wi-Fi but had no drone in range. The other boards and
the SX1262 have not been tried. Reports are welcome.
