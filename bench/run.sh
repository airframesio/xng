#!/usr/bin/env bash
# Off-air decode-count regression gate. Runs the vendored / released
# benchmark fixtures through `xng decode` and fails when a count drops
# below its committed baseline (see baselines.json; thresholds already
# include a small noise margin — decode counts are deterministic for a
# fixed binary, the margin only absorbs intentional-tradeoff slack).
#
# Usage: bench/run.sh [path-to-xng-binary]
set -euo pipefail
cd "$(dirname "$0")/.."

XNG="${1:-target/release/xng}"
BASE="bench/baselines.json"

fail=0

count() { # file fmt mode rate center channels
  "$XNG" decode "$1" -f "$2" -m "$3" -r "$4" -c "$5" --channels "$6" 2>&1 |
    grep "session complete" | grep -o '[0-9]* frame' | grep -o '[0-9]*'
}

count_tx() { # file fmt rate center channels — airband transmissions (squelch opens)
  "$XNG" decode "$1" -f "$2" -m airband -r "$3" -c "$4" --channels "$5" 2>&1 |
    grep "session complete" | grep -o '[0-9]* transmission' | grep -o '[0-9]*'
}

count_crc() { # file fmt mode rate center channels — sums CRC-OK frames across channels
  # ACARS emits bad-CRC frames too (noise-dependent), so its gate counts only
  # frames with valid CRC, summed over the per-channel "N with valid CRC" lines.
  "$XNG" decode "$1" -f "$2" -m "$3" -r "$4" -c "$5" --channels "$6" 2>&1 |
    grep -oE '[0-9]+ with valid CRC' | grep -oE '^[0-9]+' | awk '{s+=$1} END{print s+0}'
}

count_audio() { # mode dial_mhz wav... — sideband audio, one period per file, each decoded alone
  local mode="$1" dial="$2" n=0 c f
  shift 2
  for f in "$@"; do
    c=$("$XNG" decode "$f" -m "$mode" -c "$dial" 2>&1 |
      grep "session complete" | grep -o '[0-9]* frame' | grep -o '[0-9]*')
    n=$((n + ${c:-0}))
  done
  echo "$n"
}

check() { # name actual
  local min
  min=$(python3 -c "import json;print(json.load(open('$BASE'))['$1'])")
  if [ "$2" -lt "$min" ]; then
    echo "REGRESSION: $1 decoded $2 frames (baseline >= $min)"
    fail=1
  else
    echo "ok: $1 = $2 frames (baseline >= $min)"
  fi
}

check_max() { # name actual — ceiling gate for false-positive fixtures
  local max
  max=$(python3 -c "import json;print(json.load(open('$BASE'))['$1'])")
  if [ "$2" -gt "$max" ]; then
    echo "REGRESSION: $1 decoded $2 frames (ceiling <= $max — false positives)"
    fail=1
  else
    echo "ok: $1 = $2 frames (ceiling <= $max)"
  fi
}

# ADS-B: the canonical dump1090 test capture (vendored).
adsb=$(count bench/data/modes1.cu8 cu8 adsb 2000000 1090000000 1090)
check adsb_modes1 "$adsb"

# ADS-B false-positive gate: 20 s of quiet live 1090 RF (release
# asset). Near-floor candidate gates + CRC trials produce ~70 phantom
# frames/min on noise unless the two-sighting ICAO confirmation holds
# them back; this asserts the phantom rate stays ~zero.
if [ -f bench/data/adsb_quiet_24m.cu8 ]; then
  quiet=$(count bench/data/adsb_quiet_24m.cu8 cu8 adsb 2400000 1090000000 1090)
  check_max adsb_quiet_max "$quiet"
else
  echo "skip: bench/data/adsb_quiet_24m.cu8 not present (release asset)"
fi

# AIS: 5-minute off-air capture (release asset; fetched by CI or
# manually: gh release download bench-fixtures-v1 -p ais_96k.cs16 -D bench/data/).
if [ -f bench/data/ais_96k.cs16 ]; then
  ais=$(count bench/data/ais_96k.cs16 cs16 ais 96000 162000000 161.975,162.025)
  check ais_offair "$ais"
else
  echo "skip: bench/data/ais_96k.cs16 not present (release asset)"
fi

# HFDL: the 21931 kHz off-air capture (release asset), 48 kS/s s16.
if [ -f bench/data/hfdl_48k.cs16 ]; then
  hfdl=$(count bench/data/hfdl_48k.cs16 cs16 hfdl 48000 21931000 21931k)
  check hfdl_offair "$hfdl"
else
  echo "skip: bench/data/hfdl_48k.cs16 not present (release asset)"
fi

# HFDL (second path): KuupaOrk's 6661 kHz off-air capture, 24 kS/s cs16,
# 15 min of weak 300 bps downlinks. Head-to-head in LPDUs: xng 19 vs
# dumphfdl 1.7.0 18. `xng decode` prints 26 frames (a logon resume and its
# frequency data count as two). Release asset, published with KuupaOrk's OK.
if [ -f bench/data/hfdl_6661khz_24k.cs16 ]; then
  hfdl2=$(count bench/data/hfdl_6661khz_24k.cs16 cs16 hfdl 24000 6661000 6661k)
  check hfdl_offair_6661 "$hfdl2"
else
  echo "skip: bench/data/hfdl_6661khz_24k.cs16 not present (release asset)"
fi

# VDL2: the sigidwiki off-air capture (release asset), 105 kS/s s16.
if [ -f bench/data/vdl2_105k_conj.s16 ]; then
  vdl2=$(count bench/data/vdl2_105k_conj.s16 cs16 vdl2 105000 136975000 136.975)
  check vdl2_offair "$vdl2"
else
  echo "skip: bench/data/vdl2_105k_conj.s16 not present (release asset)"
fi

# VDL2 (second path): Opflasher off-air capture (release asset), 2.5 MS/s
# downconverted to 105 kS/s single channel. Head-to-head: xng 13 vs dumpvdl2
# 2.6.0 12 on the same fixture (real Air NZ ZK-NNB ADS-C-over-VDL2). Proves the
# ~98%+ parity generalizes across a second antenna/RF path.
if [ -f bench/data/vdl2_opflasher_105k.cs16 ]; then
  vdl2b=$(count bench/data/vdl2_opflasher_105k.cs16 cs16 vdl2 105000 136800000 136.800)
  check vdl2_offair2 "$vdl2b"
else
  echo "skip: bench/data/vdl2_opflasher_105k.cs16 not present (release asset)"
fi

# Radiosonde: the projecthorus/radiosonde_auto_rx RS41 performance sample
# (release asset), 96 kS/s cf32 complex float. Oracle-anchored 119/119 vs rs41mod.
if [ -f bench/data/sonde_96k.cf32 ]; then
  sonde=$(count bench/data/sonde_96k.cf32 cf32 sonde 96000 404000000 404M)
  check sonde_offair "$sonde"
  # Weak-signal gate: the same capture with noise added to 7.0 dB Eb/N0
  # (radiosonde_auto_rx's method, fixed seed). auto_rx decodes none at this
  # level (its 50% point is 9.1 dB); see docs/notes/BENCHMARKS.md.
  sonde_weak=$(cargo run --release -q -p xng-mode-sonde --example ebno_sweep -- \
    --input bench/data/sonde_96k.cf32 --from 7 --to 7 --seeds 1 --ref 119 --json |
    python3 -c "import json,sys;print(round(json.loads(sys.stdin.read())['frames']))")
  check sonde_weak_7db "$sonde_weak"
else
  echo "skip: bench/data/sonde_96k.cf32 not present (release asset)"
fi

# Radiosonde DFM-09: the radiosonde_auto_rx DFM09 test sample (release asset),
# 96 kS/s cf32, serial 637797. One report per second with a full GPS set.
if [ -f bench/data/sonde_dfm09_96k.cf32 ]; then
  dfm=$(count bench/data/sonde_dfm09_96k.cf32 cf32 sonde 96000 403000000 403M)
  check sonde_dfm_offair "$dfm"
else
  echo "skip: bench/data/sonde_dfm09_96k.cf32 not present (release asset)"
fi

# Radiosonde M10 / M20 / iMet-4 / iMet-54 / LMS6: the radiosonde_auto_rx
# samples (release assets): 120 checksummed frames each for M10 (no GPS fix
# yet) and M20, 119 GPS packets for iMet-4, 242 CRC-checked frames for
# iMet-54, 120 CRC-checked frames for LMS6, 28 of 30 frames for MRZ-H1 (the
# signal fades for the other two), 54 CRC-checked frames for MTS01, 119
# Reed-Solomon-checked frames for RS92 (auto_rx: 120).
for t in m10 m20 imet4 imet54 lms6 mrz mts01 rs92; do
  if [ -f bench/data/sonde_${t}_96k.cf32 ]; then
    n=$(count bench/data/sonde_${t}_96k.cf32 cf32 sonde 96000 403000000 403M)
    check sonde_${t}_offair "$n"
  else
    echo "skip: bench/data/sonde_${t}_96k.cf32 not present (release asset)"
  fi
done

# COSPAS-SARSAT 406 (vendored): the real first-generation EPIRB burst
# (sigidwiki Epirbsignal.zip, 37.5 kS/s) and two real second-generation
# (T.018 DSSS) bursts recorded by F4MLV (normal and self-test, cut to
# 153.6 kS/s). dec406 publishes the same two SGB messages; xng matches them
# bit for bit.
epirb=$(count bench/data/sarsat_37500.cs16 cs16 sarsat 37500 406026600 406028000)
check sarsat_epirb "$epirb"
sgb=0
for t in normal selftest; do
  n=$(count bench/data/sgb/sgb_${t}_153600.cs8 cs8 sarsat 153600 406050000 406050000)
  sgb=$((sgb + n))
done
check sarsat_sgb "$sgb"

# VHF DSC channel 70 (vendored): five real off-air calls (UK south coast,
# MIT vhf-dsc samples) FM-modulated onto 24 kS/s IQ, then 6.5 s of empty
# channel that must decode nothing. vhf-dsc publishes 5/5 on the same calls.
dsc_vhf=$(count bench/data/dsc_vhf_24000.cs8 cs8 dsc 24000 156525000 156525000)
check dsc_vhf "$dsc_vhf"
check_max dsc_vhf_max "$dsc_vhf"

# ATCS real recordings (Signal Identification Wiki FM audio; redistribution
# unconfirmed, so they live only in the private corpus). Runs when XNG_CORPUS
# points at a clone with its LFS files and ffmpeg + numpy are present. Counts
# S-5800 frames whose packet CRC passes after RS(16,12) correction:
# ATCSspec200 = four inbound locomotive frames, Atcssample1 = two inbound
# wayside indications. ATCS Monitor site samples (SCRRA Metrolink, 2004-2007,
# atcsmon/): atcsmcp = six inbound wayside frames, atcsbcp = fifteen
# outbound base station frames (the only outbound traffic in the corpus),
# atcs = acknowledgements from a base (3 on the audio path, 2 on this one).
ATCS_DIR="${XNG_CORPUS:-}/iq/atcs"
if [ -n "${XNG_CORPUS:-}" ] && [ -f "$ATCS_DIR/ATCSspec200.mp3" ] && command -v ffmpeg >/dev/null \
  && python3 -c "import numpy" 2>/dev/null; then
  tmp=$(mktemp -d)
  for rec in ATCSspec200:atcs_real_spec200 Atcssample1:atcs_real_sample1; do
    [ -f "$ATCS_DIR/${rec%%:*}.mp3" ] || continue
    python3 bench/tools/fm_audio_to_cs8.py "$ATCS_DIR/${rec%%:*}.mp3" "$tmp/atcs.cs8"
    check "${rec##*:}" "$(count_crc "$tmp/atcs.cs8" cs8 atcs 24000 896887500 896887500)"
  done
  rm -rf "$tmp"
fi
# ATCS Monitor site samples: checked on their own, each when present.
if [ -n "${XNG_CORPUS:-}" ] && [ -d "$ATCS_DIR/atcsmon" ] && command -v ffmpeg >/dev/null \
  && python3 -c "import numpy" 2>/dev/null; then
  tmp=$(mktemp -d)
  for rec in atcsmcp:atcs_real_atcsmon_mcp atcsbcp:atcs_real_atcsmon_bcp atcs:atcs_real_atcsmon_ack; do
    if [ -f "$ATCS_DIR/atcsmon/${rec%%:*}.wav" ]; then
      python3 bench/tools/fm_audio_to_cs8.py "$ATCS_DIR/atcsmon/${rec%%:*}.wav" "$tmp/atcs.cs8"
      check "${rec##*:}" "$(count_crc "$tmp/atcs.cs8" cs8 atcs 24000 896887500 896887500)"
    fi
  done
  rm -rf "$tmp"
fi

# ITC 220 MHz real recording (Signal Identification Wiki I-ETMS sample,
# converted to 96 kS/s baseband; private corpus only). Counts bursts whose
# CRC passes: 13 wayside status messages and 2 slot requests. The center frequency is a
# placeholder, the recording does not say its channel.
ITC_REC="${XNG_CORPUS:-}/iq/itc/ietms_sigidwiki_usb_96k.cs16"
if [ -n "${XNG_CORPUS:-}" ] && [ -f "$ITC_REC" ]; then
  check itc_real_sigidwiki "$(count_crc "$ITC_REC" cs16 itc 96000 220137500 220137500)"
fi
# Second ITC recording (Signal Identification Wiki PTC IQ sample, 21.9 s of
# a base on channel 114, resampled to 96 kS/s; private corpus only): 102
# full rate bursts, 101 base control and one time packet.
ITC_BASE="${XNG_CORPUS:-}/iq/itc/ptc_sigidwiki_ch114_96k.cs16"
if [ -n "${XNG_CORPUS:-}" ] && [ -f "$ITC_BASE" ]; then
  check itc_real_sigidwiki_base "$(count_crc "$ITC_BASE" cs16 itc 96000 220438000 220437500)"
fi

# Airband voice: 45 s of real London ATC (SDRangel's public airband.zip IQ
# sample, 2021-12-16), cut from 3 MS/s at 119.5 MHz to 1 MS/s cu8 at
# 118.75 MHz (release asset). Four active channels hold 15 calls by a
# carrier-level reference: strong and weak ones, calls already on the air
# when the file starts and still on it when it ends, an offset carrier
# (118.955) and a reply inside the hang time. RTLSDR-Airband 7.0.1 caught 6
# of them on the full-rate file, xng without the carrier squelch 6; xng now
# opens on all 15 (16 transmissions: one weak call is heard in two parts).
# Four empty channels of the same capture must open nothing.
if [ -f bench/data/airband_1m_118750.cu8 ]; then
  ab=$(count_tx bench/data/airband_1m_118750.cu8 cu8 1000000 118750000 118.5,118.7,118.825,118.955)
  check airband_offair "$ab"
  check_max airband_offair_max "$ab"
  abq=$(count_tx bench/data/airband_1m_118750.cu8 cu8 1000000 118750000 118.4,118.6,119.05,119.15)
  check_max airband_quiet_max "$abq"
else
  echo "skip: bench/data/airband_1m_118750.cu8 not present (release asset)"
fi

# NAVTEX: SDRplay official navtex.zip IQ demo (release asset), 62.5 kS/s cs16,
# center 516 kHz, NAVTEX channel at 518 kHz — exercises the narrow-passband DDC.
if [ -f bench/data/navtex_62500.cs16 ]; then
  navtex=$(count bench/data/navtex_62500.cs16 cs16 navtex 62500 516000 518000)
  check navtex_offair "$navtex"
  check_max navtex_offair_max "$navtex"
  navtex_text=$("$XNG" decode bench/data/navtex_62500.cs16 -f cs16 -m navtex -r 62500 \
    -c 516000 --channels 518000 --json 2>/dev/null |
    grep -c 'SHOAL LT H LLNR 6894) TRLB MISSING\.\\n2\. CANCEL AT TIME//100400Z SEP 20//"' || true)
  check navtex_offair_text "$navtex_text"
else
  echo "skip: bench/data/navtex_62500.cs16 not present (release asset)"
fi

# ACARS (POA): Opflasher off-air capture (release asset), the single active POA
# channel downconverted 3.0 MS/s -> 100 kS/s cs16. CRC-OK gate. Fair head-to-head
# on the same capture (acarsdec fed a channel-limited 12.5 kHz AM WAV): xng 15
# CRC-OK vs acarsdec 3.7 17 clean — comparable (real Korean Air HL8537 traffic).
if [ -f bench/data/acars_100k.cs16 ]; then
  acars=$(count_crc bench/data/acars_100k.cs16 cs16 acars 100000 131500000 131.500)
  check acars_offair "$acars"
else
  echo "skip: bench/data/acars_100k.cs16 not present (release asset)"
fi

# Drone Remote ID over Wi-Fi: the Open Drone ID project's two sample
# captures (vendored), one message per Remote ID beacon. Exact agreement
# with Wireshark on these is checked by bench/rid-wifi/compare.py.
rid=0
for cap in crates/xng-wifi/tests/data/odid_wifi_bcn_sample.pcap crates/xng-wifi/tests/data/odid_wifi_sample.pcap; do
  n=$("$XNG" wifi --pcap "$cap" --json --all-frames 2>/dev/null | grep -c '"protocol":"open_drone_id"' || true)
  rid=$((rid + n))
done
check rid_wifi_pcap "$rid"

# The same beacons through the SDR path: modulated as 802.11b DSSS at
# 20 MS/s with 60 kHz carrier offset and noise at -2 dB SNR per sample
# (about 11 dB per symbol after despreading; all 21 decode, 16 do at -4 dB),
# then decoded from IQ. The noise is seeded, so the count is repeatable.
rid_iq=$(mktemp --suffix=.cf32)
cargo run --release -q -p xng-wifi --example pcap_to_iq -- \
  crates/xng-wifi/tests/data/odid_wifi_bcn_sample.pcap "$rid_iq" --snr-db -2 --cfo-hz 60000 2>/dev/null
rid_sdr=$(count_crc "$rid_iq" cf32 rid-wifi 20000000 2437000000 2437)
rm -f "$rid_iq"
check rid_wifi_sdr_m2db "${rid_sdr:-0}"

# Paging and rail telemetry (release assets): receiver-audio WAVs, read as
# audio (`-f audio` FM-modulates them onto IQ). POCSAG: multimon-ng's three
# test samples (512 / 1200 / 2400 bps, originally sigidwiki), one message each,
# matching multimon-ng's expected output. FLEX: multimon-ng's P2000 1600 bps
# 2-level sample: 34 pages, split pages joined, the two group calls with
# their member pagers. EOT: PyEOT's demo recording, three BCH-clean
# end-of-train packets.
paging_present=1
for f in pocsag_512_22050.wav pocsag_1200_22050.wav pocsag_2400_22050.wav \
  flex_p2000_22050.wav eot_pyeot_48000.wav; do
  [ -f "bench/data/$f" ] || paging_present=0
done
if [ "$paging_present" = 1 ]; then
  pocsag=0
  for b in 512 1200 2400; do
    n=$(count bench/data/pocsag_${b}_22050.wav audio pocsag 48000 929000000 929M)
    pocsag=$((pocsag + n))
  done
  check pocsag_offair "$pocsag"
  check_max pocsag_offair_max "$pocsag"
  flex=$(count bench/data/flex_p2000_22050.wav audio flex 64000 169650000 169.65M)
  check flex_p2000 "$flex"
  eot=$(count bench/data/eot_pyeot_48000.wav audio eot 48000 457937500 457.9375M)
  check eot_offair "$eot"
  check_max eot_offair_max "$eot"
else
  echo "skip: paging / EOT WAVs not present (release assets)"
fi

# Drone Remote ID over Wi-Fi: the Open Drone ID project's two sample
# captures (vendored), one message per Remote ID beacon. Exact agreement
# with Wireshark on these is checked by bench/rid-wifi/compare.py.
rid=0
for cap in crates/xng-wifi/tests/data/odid_wifi_bcn_sample.pcap crates/xng-wifi/tests/data/odid_wifi_sample.pcap; do
  n=$("$XNG" wifi --pcap "$cap" --json --all-frames 2>/dev/null | grep -c '"protocol":"open_drone_id"' || true)
  rid=$((rid + n))
done
check rid_wifi_pcap "$rid"

# The same beacons through the SDR path: modulated as 802.11b DSSS at
# 20 MS/s with 60 kHz carrier offset and noise at -2 dB SNR per sample
# (about 11 dB per symbol after despreading; all 21 decode, 16 do at -4 dB),
# then decoded from IQ. The noise is seeded, so the count is repeatable.
rid_iq=$(mktemp --suffix=.cf32)
cargo run --release -q -p xng-wifi --example pcap_to_iq -- \
  crates/xng-wifi/tests/data/odid_wifi_bcn_sample.pcap "$rid_iq" --snr-db -2 --cfo-hz 60000 2>/dev/null
rid_sdr=$(count_crc "$rid_iq" cf32 rid-wifi 20000000 2437000000 2437)
rm -f "$rid_iq"
check rid_wifi_sdr_m2db "${rid_sdr:-0}"

# BLE advertising: three off-air packets on channel 37 (BTLE project sample,
# vendored with the crate's tests). More in bench/bluetooth/run.sh.
ble=$(count_crc crates/xng-mode-bluetooth/tests/data/btle_offair_ch37_4msps.cs8 cs8 ble 4000000 2402000000 2402)
check ble_offair "$ble"

# FT8: one real 15 s period of a busy 20 m band (ft8_lib's test recording,
# MIT, vendored). WSJT-X 2.7.0-rc3 jt9 -d 3 decodes 27 messages in it.
check ft8_real_20m "$(count_audio ft8 14.074 crates/xng-mode-ft8/tests/data/ft8_20m_busy_01.wav)"
# FT8, FT4 and WSPR sets of the corpus. Each file is decoded alone here (no
# memory of earlier periods), so the counts are below those of
# bench/ft8-compare.sh and bench/wspr-compare.sh, which run a set in order.
if [ -n "${XNG_CORPUS:-}" ] && [ -d "$XNG_CORPUS/iq/ft8/ft8lib-20m-busy" ]; then
  check ft8_corpus_20m_busy "$(count_audio ft8 14.074 "$XNG_CORPUS"/iq/ft8/ft8lib-20m-busy/*.wav)"
fi
if [ -n "${XNG_CORPUS:-}" ] && [ -d "$XNG_CORPUS/iq/ft4/ic8tem-40m-2026-11-26" ]; then
  check ft4_corpus_40m "$(count_audio ft4 7.0475 "$XNG_CORPUS"/iq/ft4/ic8tem-40m-2026-11-26/*.wav)"
fi
if [ -n "${XNG_CORPUS:-}" ] && [ -d "$XNG_CORPUS/iq/wspr/n6ol-20m-2017-08-21" ]; then
  check wspr_corpus_20m "$(count_audio wspr 14.0956 "$XNG_CORPUS"/iq/wspr/n6ol-20m-2017-08-21/170821_16*.wav)"
fi

# UAT 978: no antenna recording of UAT is public, so this gate is a
# generated signal. The 51 real frames in crates/xng-mode-uat/tests/data
# (dump978's sample data) are re-modulated eight times over by
# examples/uat_synth.rs (random modulation index, carrier offset and timing
# per burst, 8-bit samples) at 5 dB burst-to-noise in the 2.083 MHz sample
# band, 408 bursts. dump978-fa decodes 1 of them at this level
# (bench/uat-compare.sh). The second file is the same run with the bursts
# 40 dB under the noise: nothing may decode.
uat_tmp=$(mktemp -d)
uat_frames=crates/xng-mode-uat/tests/data/uat_frames.txt
cargo run --release -q -p xng-mode-uat --example uat_synth -- \
  "$uat_frames" "$uat_tmp/uat_5db.cu8" --snr 5 --seed 1 --repeat 8 2>/dev/null
uat=$(count "$uat_tmp/uat_5db.cu8" cu8 uat 2083334 978000000 978)
check uat_synth_5db "$uat"
cargo run --release -q -p xng-mode-uat --example uat_synth -- \
  "$uat_frames" "$uat_tmp/uat_noise.cu8" --snr -40 --seed 2 --repeat 8 2>/dev/null
uat_noise=$(count "$uat_tmp/uat_noise.cu8" cu8 uat 2083334 978000000 978)
check_max uat_noise_max "$uat_noise"
rm -rf "$uat_tmp"

# Navaids (release assets): real VOR, localizer and DME recordings. VOR KLO
# and ARL and the 110.70 localizer are voracious' off-air AM fixtures (MIT)
# rebuilt as IQ; the DME is 12 s of the Colmenar CNR reply channel (Daniel
# Estevez, CC BY 4.0). Radial within 2 degrees of voracious' readings, DDM
# within 0.010 of the envelope's own tones, the idents, and a DME pair rate
# that multipath echoes no longer inflate (it read 2900/s before the gate).
# Sources and checks: bench/navaid/offair_check.py, docs/notes/NAVAID.md.
while read -r name value; do
  case "$name" in
    skip) echo "skip: navaid fixture $value not present (release asset)" ;;
    *_max) check_max "$name" "$value" ;;
    *) check "$name" "$value" ;;
  esac
done < <(python3 bench/navaid/offair_check.py "$XNG" bench/data)

exit $fail
