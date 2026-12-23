# RX-888 firmware

`SDDC_FX3.img` is the firmware the RX-888 family's Cypress FX3 USB controller
runs. The radio stores none, so xng uploads this image when it finds one
still in its boot loader (`rx888` feature, `src/rx888.rs`).

- Source: https://github.com/ik1xpv/ExtIO_sddc, file `SDDC_FX3.img` at commit
  `83e5973` (2022-05-11, "Improve compatibility with intel hubs"), unmodified.
- SHA-256: `d5cefa943bc425dc0d46e32be666b9a2e966411c94cae7e1738bcb591febc6ce`
- The firmware's own source (`SDDC_FX3/` in that repository) is MIT
  licensed: `LICENSE-ExtIO_sddc.txt`.
- It is built with and contains parts of Cypress's EZ-USB FX3 SDK, which is
  under Cypress's licence, not xng's: `LICENSE-Cypress-FX3-SDK.txt` (copied
  from `SDK/license/license.txt` in the same repository).

xng's own MIT / Apache-2.0 licence does not cover this file. To run another
build, pass `set.firmware=PATH` or set `XNG_RX888_FIRMWARE`.
