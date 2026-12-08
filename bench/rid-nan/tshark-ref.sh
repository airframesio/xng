#!/usr/bin/env bash
# The NAN frames of a capture as tshark (Wireshark's wifi_nan dissector)
# reads them, in the column layout of
#   cargo run -p xng-mode-rid-nan --example nan_pcap -- --tsv
# so the two can be compared with diff.
#
#   tshark-ref.sh capture.pcap > capture.tshark.tsv
set -euo pipefail
tshark -r "$1" -Y wifi_nan -T fields -E separator=/t -E occurrence=a -E aggregator=, \
  -e frame.number -e wlan.fc.type_subtype -e wlan.sa -e wlan.da -e wlan.bssid \
  -e wifi_nan.service_id -e wifi_nan.instance_id -e wifi_nan.sda.sc \
  -e wifi_nan.sda.service_info -e wifi_nan.sdea.ctr \
  -e wifi_nan.sdea.service_update_indicator -e wifi_nan.master_indication.preference |
python3 -c '
import sys
def num(v):
    # the last of several values: xng reports the Remote ID (last) descriptor
    return ",".join(str(int(x, 0)) for x in v.split(",")) if v else ""
for line in sys.stdin:
    c = line.rstrip("\n").split("\t")
    c += [""] * (12 - len(c))
    c[1] = num(c[1])
    c[5] = c[5].replace(":", "")
    c[6] = num(c[6])
    c[7] = num(c[7]).split(",")[-1]
    c[8] = c[8].split(",")[-1].replace("-", "").replace(":", "")
    c[9] = num(c[9]).split(",")[-1]
    c[10] = num(c[10]).split(",")[-1]
    c[11] = num(c[11])
    print("\t".join(c))
'
