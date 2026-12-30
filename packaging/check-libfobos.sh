#!/bin/sh
# Check that a packaged xng loads the libfobos it came with, without a radio:
# opening a Fobos SDR has to get as far as libfobos finding none.
#
#   sh packaging/check-libfobos.sh XNG LIBRARY
#
# LIBRARY is the file it should load (or how its path ends).
out=$(RUST_LOG=debug "$1" listen --sdr driver=fobos --mode acars -r 8000000 -c 131.55M --channels 131.550 2>&1)
echo "$out" | grep -i fobos
case "$out" in
  *"fobos: loaded "*"$2"*"no Fobos SDR could be opened"*) echo "ok: $1 loads $2" ;;
  *)
    echo "$out"
    echo "error: $1 did not load $2" >&2
    exit 1
    ;;
esac
