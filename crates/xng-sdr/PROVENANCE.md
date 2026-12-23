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

## Native SDRplay backend (`sdrplay` feature)

Calls **SDRplay's API** (version 3.x, proprietary, SDRplay Limited) through
a library loaded at run time. Nothing of SDRplay's is in this repository or
in any xng build: no header, no library, no service. The declarations in
`src/sdrplay.rs` (`mod ffi`: constants, structure layouts, function
signatures) are written in Rust from the interface SDRplay publishes with
its API (`sdrplay_api*.h`, API 3.15) so that xng can interoperate with it;
the layout test pins their sizes and offsets to what a C compiler produces
from those headers.

How the API is driven follows **SoapySDRPlay3** (MIT, pothosware; Charles
J. Cliffe, Franco Venturi), read as a reference, no code copied:

- the call order (Open, LockDeviceApi, GetDevices, SelectDevice,
  GetDeviceParams, Init; Uninit, ReleaseDevice), and one tuner of an RSPduo
  chosen by antenna in Single Tuner mode;
- low-IF (1620 kHz, ADC at 6 MS/s) for 2 MS/s and its halves, zero-IF with
  power-of-two decimation and `wideBandSignal` otherwise; the IF filter as
  the widest no wider than the rate;
- AGC set point -30 dBFS, DC offset tracking `dcCal=4, trackTime=63`;
- the gain names (`IFGR`, `RFGR`), the antenna names, the setting names
  (`rfnotch_ctrl`, `dabnotch_ctrl`, `biasT_ctrl`, `hdr_ctrl`, `iqcorr_ctrl`,
  `agc_setpoint`, `rfgain_sel`), the LNA state counts per model, and which
  structure holds each model's bias tee, notch and antenna settings;
- acknowledging every power-overload event.

Original here: any output rate the ADC and decimation reach (not a fixed
list), loss counting from the API's sample numbering, overload counting,
and retunes that drop everything up to the packet the API flags.

`tests/sdrplay_stub/sdrplay_stub.c` is an original stand-in for the API
library for tests; it includes SDRplay's headers when built and so is not
built by cargo or CI.

## IQ file sources

Original code.
