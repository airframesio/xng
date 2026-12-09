#!/usr/bin/env bash
# Compare xng's Bluetooth 5 extended advertising parse with Wireshark's on
# the same packets.
#
#   bench/ble5/compare.sh CAPTURE.pcap            diff xng against tshark
#   bench/ble5/compare.sh --expected CAPTURE.pcap  print tshark's rows only
#
# CAPTURE.pcap is any link type 256 (BLUETOOTH_LE_LL_WITH_PHDR) capture:
# from Sniffle, the nRF Sniffer, an SDR sniffer, or `ble5_corpus gen`.
# pcapng captures: convert first with `editcap -F pcap in.pcapng out.pcap`.
#
# The vendored reference in crates/xng-mode-ble5/tests/fixtures was made
# with `--expected` (tshark 4.2.2) and is checked by `cargo test`.
set -euo pipefail

expected_only=0
if [ "${1:-}" = "--expected" ]; then
  expected_only=1
  shift
fi
pcap="${1:?usage: compare.sh [--expected] CAPTURE.pcap}"
root="$(cd "$(dirname "$0")/../.." && pwd)"

tshark_rows() {
  tshark -r "$pcap" -T fields -E separator=/t -E occurrence=a -E aggregator=, \
    -e frame.number \
    -e btle.advertising_header.pdu_type \
    -e btle.advertising_header.randomized_tx \
    -e btle.advertising_header.randomized_rx \
    -e btle.advertising_header.length \
    -e btle.extended_advertising_header.length \
    -e btle.extended_advertising_header.mode \
    -e btle.advertising_address \
    -e btle.target_address \
    -e btle.extended_advertising.advertising_data_info.sid \
    -e btle.extended_advertising.advertising_data_info.did \
    -e btle.extended_advertising_header.aux_pointer.channel \
    -e btle.extended_advertising_header.aux_pointer.ca \
    -e btle.extended_advertising_header.aux_pointer.offset_units \
    -e btle.extended_advertising_header.aux_pointer.aux_offset \
    -e btle.extended_advertising_header.aux_pointer.aux_phy \
    -e btle.extended_advertising_header.sync_info.access_address \
    -e btle.extended_advertising_header.sync_info.crc_init \
    -e btle.extended_advertising_header.sync_info.event_counter \
    -e btle.extended_advertising_header.sync_info.interval \
    -e btle.extended_advertising_header.tx_power \
    -e btcommon.eir_ad.entry.type \
    -e btle.crc.incorrect 2>/dev/null |
    python3 -I "$root/bench/ble5/canon.py"
}

if [ "$expected_only" = 1 ]; then
  tshark_rows
  exit 0
fi

theirs="$(mktemp)"
ours="$(mktemp)"
trap 'rm -f "$theirs" "$ours"' EXIT
tshark_rows >"$theirs"
cargo run -q --release -p xng-mode-ble5 --example ble5_corpus -- dump "$pcap" >"$ours"
total="$(wc -l <"$theirs")"
if diff "$theirs" "$ours" >/dev/null; then
  echo "xng agrees with tshark on all $total packets"
else
  differing="$(diff "$theirs" "$ours" | grep -c '^<' || true)"
  echo "xng differs from tshark on $differing of $total packets (tshark '<', xng '>'):"
  diff "$theirs" "$ours" | head -40
  exit 1
fi
