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

## Native RTL-SDR backend (`rtlsdr` feature)

Direct FFI against **librtlsdr** (osmocom rtl-sdr, GPL-2.0-or-later, linked
dynamically). The `extern "C"` declarations in `src/rtlsdr.rs` are
transcribed from the public header (`rtl-sdr.h`); no C source code is
ported. Facts taken from that project:

- rtl-sdr.h: function signatures, the tuner enum order, the 256-byte USB
  string buffers, `rtlsdr_get_tuner_gains(dev, NULL) -> count` (gains in
  tenths of a dB), the default of 15 transfers and the 16384-byte URB.
- librtlsdr.c: the sample rates `rtlsdr_set_sample_rate` accepts
  (225001-300000 and 900001-3200000 S/s), `rtlsdr_set_freq_correction`
  returning -2 when the value is unchanged, whole-ppm correction applying to
  the tuning and the sample rate, and `rtlsdr_read_async` returning once a
  transfer fails (device lost).
- SoapyRTLSDR (MIT): the setting names kept for device strings
  (`direct_samp`, `offset_tune`, `digital_agc`, `iq_swap`, `biastee`) and the
  `rtl=N` index key.

The split of a fractional ppm (whole part to the device, the rest to the
tuned frequency), the rate-scaled transfer size and the retune skip are
original. `rtlsdr_set_bias_tee` needs librtlsdr 0.6.0 or later.

## IQ file sources

Original code.
