#!/bin/bash
# Build the headless JAERO benchmark harness (JAERO's own MskDemodulator /
# OqpskDemodulator + AeroL, MIT) into $WORK/jaero-harness.
#   WORK=/tmp/aero-bench bench/aero-jaero/build-jaero.sh
# Needs: qtbase5-dev qtmultimedia5-dev libqcustomplot-dev cmake (Debian/Ubuntu).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-/tmp/aero-bench}
mkdir -p "$WORK" && cd "$WORK"
[ -d JAERO ] || git clone -q --depth 1 https://github.com/jontio/JAERO.git
[ -d JFFT ] || git clone -q --depth 1 https://github.com/jontio/JFFT.git
for r in quiet/libcorrect szpajder/libacars; do
  d=$(basename $r)
  if [ ! -d $d ]; then
    git clone -q --depth 1 https://github.com/$r.git
    (cd $d && mkdir -p build && cd build && cmake .. -DCMAKE_BUILD_TYPE=Release >/dev/null && make -j"$(nproc)" >/dev/null && sudo make install >/dev/null)
  fi
done
sudo ldconfig
mkdir -p harness && cd harness
cp "$HERE/jaero_harness.cpp" main.cpp
# One line per reassembled ISU user-data unit, so the count does not depend
# on JAERO's multi-block ACARS merging (xng emits each block).
python3 "$HERE/instrument_aerol.py" ../JAERO/JAERO/aerol.cpp aerol_instr.cpp
J=$WORK/JAERO/JAERO
QCP=$(ls /usr/lib/*/libQCustomPlot.so 2>/dev/null | head -1 | xargs -r basename | sed 's/^lib//; s/\.so$//')
cat > harness.pro <<PRO
QT += core sql network widgets multimedia printsupport
CONFIG += console c++14 release
TARGET = jaero-harness
DEFINES += _USE_MATH_DEFINES QCUSTOMPLOT_USE_LIBRARY JAERO_VERSION=\\\\\\"bench\\\\\\"
INCLUDEPATH += $J $WORK/JFFT /usr/local/include /usr/local/include/libacars-2
SOURCES += main.cpp $J/mskdemodulator.cpp $J/oqpskdemodulator.cpp $J/burstmskdemodulator.cpp $J/burstoqpskdemodulator.cpp $J/coarsefreqestimate.cpp $J/DSP.cpp $J/fftwrapper.cpp $J/fftrwrapper.cpp aerol_instr.cpp $J/jconvolutionalcodec.cpp $J/databasetext.cpp $J/arincparse.cpp $J/gui_classes/qspectrumdisplay.cpp $WORK/JFFT/jfft.cpp
HEADERS += $J/jconvolutionalcodec.h $J/fftwrapper.h $J/fftrwrapper.h $J/mskdemodulator.h $J/oqpskdemodulator.h $J/burstmskdemodulator.h $J/burstoqpskdemodulator.h $J/coarsefreqestimate.h $J/aerol.h $J/databasetext.h $J/arincparse.h $J/gui_classes/qspectrumdisplay.h $J/DSP.h
LIBS += -L/usr/local/lib -lcorrect -l${QCP:-qcustomplot} -lacars-2
PRO
qmake harness.pro >/dev/null
make -j"$(nproc)" >/dev/null 2>&1
echo "built $WORK/harness/jaero-harness"
