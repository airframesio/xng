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
  forwarded to the firmware in kHz (doubled first for IQ sample types), so
  the backend attempts the requested rate and only reports the advertised
  list when the device refuses.
- airspyone_firmware (`usb_vendor_request_set_samplerate`,
  `common/airspy_mini_conf.c`): a forwarded rate is accepted only if it is in
  the advertised table or in an alternative one the device doesn't report,
  which on the Mini holds 10 and 4.096 MS/s. Read for these facts; no code is
  taken from it.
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

## Native RX-888 mkII backend (`rx888` feature)

Original Rust code over the `nusb` crate (Apache-2.0/MIT, pure Rust USB). No
vendor library is linked and no source code is ported. Facts taken from
other projects and documents:

- **ExtIO_sddc** (github.com/ik1xpv/ExtIO_sddc, MIT; the reference host
  software and the firmware's source). `Interface.h`: the firmware's vendor
  requests (`STARTFX3` 0xAA, `STOPFX3` 0xAB, `TESTFX3` 0xAC, `GPIOFX3` 0xAD,
  `STARTADC` 0xB2, `SETARGFX3` 0xB6, `TUNERSTDBY` 0xB8), the GPIO bits, the
  `SETARGFX3` argument numbers and the radio model numbers.
  `Core/radio/RX888R2Radio.cpp`: the attenuator code (half-dB steps) and the
  amplifier's two ranges (0.059 and 0.409 per code step, low range up to
  code 19, high range from code 4). `Core/config.h`: 131072-byte transfers,
  32 queued. `Core/arch/linux/FX3handler.cpp`: request payload sizes.
  `SDDC_FX3/radio/rx888r2.c`: what each GPIO bit and argument does on the
  mkII board.
- **Cypress AN76405** ("EZ-USB FX3 Boot Options"): the firmware image format
  and the boot loader's vendor request 0xA0 (`src/rx888/fx3.rs`).
- **LTC2208 data sheet**: the output randomiser (every bit but the least
  significant is XORed with it), 130 MS/s rating.
- rx888_stream and ka9q-radio (both GPL-3.0) were read only to confirm the
  order of the start-up requests against a second and third implementation;
  no code or structure was taken from them.

The firmware image (`firmware/SDDC_FX3.img`) is ExtIO_sddc's, unmodified,
bundled at Kevin's decision (2026-12-23). It is built from that project's
MIT-licensed `SDDC_FX3` source with Cypress's FX3 SDK and is under their
licences, not xng's; `firmware/README.md` has the commit, checksum and
licence texts.

The real-to-complex converter (`src/rx888/ddc.rs`: oscillator folded into
the first half-band's taps, Kaiser-windowed half-band chain, exact second
oscillator) is original.

**Not validated on hardware**: no RX-888 was available when this was
written. Unit tests cover the converter (level, frequency, alias and image
rejection against synthetic tones), the firmware image reader (synthetic
images and the bundled one),
gain codes, the ADC rate plan and the device-string keys.

## Native LimeSDR backend (`limesdr` feature)

Direct FFI against **LimeSuite** (Myriad-RF / Lime Microsystems, Apache-2.0).
The `extern "C"` declarations and struct layouts in `src/limesdr.rs` are
transcribed from the public header `lime/LimeSuite.h` (checked against
23.11.0, the version Ubuntu 24.04 and Homebrew package); no C++ source is
ported. Facts taken from reading LimeSuite 23.11.0:

- `LMS_GetDeviceList(NULL)` returns the count without writing (lms7_api.cpp);
  the list call has no length argument, so the count is asked for first.
- Receive port names and defaults (lms7_device.cpp, LimeSDR_mini.cpp): a
  LimeSDR-USB lists `NONE, LNAH, LNAL, LNAW, LB1, LB2` and `LMS_Init` leaves
  it on LNAL; a LimeSDR Mini lists `NONE, LNAH, LNAL_NC, LNAW, Auto`, and
  `Auto` makes the library switch LNAW/LNAH at 1.7 GHz on every tune.
- The stream FIFO (protocols/fifo.h, Streamer.cpp): when it is full the
  oldest packet is dropped, so a loss shows as a jump in the sample counter
  `LMS_RecvStream` returns in its metadata; `LMS_GetStreamStatus` counters
  are cleared by each call; a zero timeout returns what is queued.
- The combined RX gain range 0..73 dB (`LMS_SetGaindB`, header).
- The default log handler prints every message to stderr (Logger.cpp), so a
  handler is registered that keeps warnings and errors only.

The `limesdr-ng` feature links **LimeSuiteNG**'s `limesuiteng-legacyapi`
(Apache-2.0) in place of LimeSuite: the same C API over the newer library,
which also opens the LimeSDR XTRX. Differences taken from reading its source
(`src/legacyapi`, `src/boards`, `develop` of December 2026):

- `lms_name_t` is 64 characters, not 16 (the one layout difference).
- A LimeSDR Mini lists `NONE, LNAH, LNAL_NC, LNAW` with no `Auto`, so the
  backend applies LimeSuite's Mini rule itself (LNAW below 1.7 GHz, LNAH
  above) and again on a retune. An XTRX lists `None, LNAH, LNAL, LNAW, LB1,
  LB2`.
- `LMS_RecvStream` ignores the caller's timeout and waits up to 1 s of its
  own (`TRXLooper::Receive`), returning 0 samples on a stall. So a stalled
  stream still ends a read, and a retune does not try to drain the FIFO: it
  drops blocks by sample counter instead (on both libraries).

The loss accounting from the sample counter and the retune handling are
original. **Not yet run against hardware**: everything above is from the
header, the library source and tests without a radio attached.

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
