# xng-sdr provenance

## SoapySDR backend (`soapy` feature)

Uses the `soapysdr` Rust crate (Apache-2.0/MIT bindings to libSoapySDR).
Original glue code.

## Native Airspy backends (`airspy`, `airspyhf` features)

Direct FFI against **libairspy** (airspyone_host) and **libairspyhf**, both
BSD 3-clause. The `extern "C"` declarations in `src/airspy.rs` and
`src/airspyhf.rs` are transcribed from the projects' public headers
(`airspy.h`, `airspyhf.h`); no C source code is ported. Specific facts taken
from those projects:

- airspy.h: error/sample-type enums, transfer struct layout, gain ranges
  (LNA/mixer/VGA 0..15, linearity/sensitivity 0..21), tuner range
  24 MHz..1.75 GHz, the `get_samplerates(buffer, 0) -> count` convention.
- airspy.c (`airspy_set_samplerate`): values not in the advertised list are
  forwarded to the firmware in kHz — arbitrary rates work on firmware
  >= 1.0.7, so the backend attempts the requested rate and only reports the
  advertised list when the device refuses.
- airspyhf.h: transfer struct layout (samples are calibrated float32 IQ),
  AGC/attenuator (0..48 dB, 6 dB steps)/preamp (+6 dB) controls.
  `airspyhf_set_bias_tee` is deliberately not bound: it appeared in 1.8 and
  the widely-packaged 1.6.x lacks the symbol (and HF+ hardware has no bias
  tee).

Streaming design (callback thread -> bounded channel -> `IqSource::read`,
dropping transfers when the consumer lags) is original; the drop-don't-block
choice follows from USB callback semantics, not from any reference
implementation.

## Native bladeRF, Pluto and USRP backends (`bladerf`, `pluto`, `usrp` features)

Direct FFI against **libbladeRF** (LGPL-2.1-or-later), **libiio** 0.x
(LGPL-2.1-or-later) and **UHD**'s C interface (GPL-3.0-or-later), all linked
dynamically and only when their feature is on. The `extern "C"` declarations
in `src/bladerf.rs`, `src/pluto.rs` and `src/usrp.rs` are transcribed from
the projects' public headers (`libbladeRF.h`, `bladeRF2.h`, `iio.h`,
`uhd/usrp/usrp.h`, `uhd/types/*.h`); no C or C++ source is ported. Specific
facts taken from those projects:

- libbladeRF.h: the metadata stream format (`BLADERF_FORMAT_SC16_Q11_META`)
  whose per-block timestamp is the FPGA's sample counter, `RX_NOW`, the
  overrun status flag, the "buffer size is a multiple of 1024" rule, SC16 Q11
  scaling (2048 = full scale).
- SoapyPlutoSDR (`PlutoSDR_Settings.cpp`, read for the device's attribute
  names, not copied): devices `ad9361-phy` and `cf-ad9361-lpc`, the
  `sampling_frequency` / `rf_bandwidth` / `gain_control_mode` /
  `hardwaregain` / `rf_port_select` attributes, RX LO on `altvoltage0`, and
  the divide-by-8 path for rates below 25 MHz / 12 (the receive core's own
  `sampling_frequency`).
- libiio `iio_adi_xflow_check`: the receive core's status register
  `0x80000088`, bit 2 = overflow, write-back to clear.
- UHD headers: the stream and tune request structs, the stream modes and the
  receive error codes (`OVERFLOW` = 0x8).

The reader thread (`src/reader.rs`: blocking call -> bounded channel ->
`IqSource::read`, loss counting, dropping blocks read before a retune) is
original.

Verification so far: unit tests, linking and "no radio" paths against the
real libraries, and the Pluto backend end to end against Analog Devices'
`iio-emu` (attribute writes, the divide-by-8 plan, sample conversion, retune
and shutdown). None of the three has been run on real hardware yet.

## IQ file sources

Original code.
