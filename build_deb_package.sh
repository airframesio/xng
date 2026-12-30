#!/bin/bash

# DEB_ARCH and XNG_BIN override the architecture and binary (cross builds).
DEB_ARCH=${DEB_ARCH:-$(dpkg --print-architecture)}
XNG_BIN=${XNG_BIN:-target/release/xng}
DEB_BUILD_ROOT=$(pwd)/build

DEB_PKG_VERSION=$(grep '^version' $(pwd)/Cargo.toml | head -1 | cut -d'"' -f2)
DEB_PKG_NAME=xng-${DEB_PKG_VERSION}-${DEB_ARCH}

mkdir -p ${DEB_BUILD_ROOT}/${DEB_PKG_NAME}/DEBIAN
mkdir -p ${DEB_BUILD_ROOT}/${DEB_PKG_NAME}/usr/bin

cp -- "${XNG_BIN}" "${DEB_BUILD_ROOT}/${DEB_PKG_NAME}/usr/bin/xng"
# LIBFOBOS_DIR: what packaging/build-libfobos.sh made, for the Fobos SDR.
if [ -n "${LIBFOBOS_DIR:-}" ]; then
  DEB_TREE=${DEB_BUILD_ROOT}/${DEB_PKG_NAME}
  install -D -m 644 "$LIBFOBOS_DIR/libfobos.so.0" "$DEB_TREE/usr/lib/xng/libfobos.so.0" && \
  install -D -m 644 "$LIBFOBOS_DIR/LICENSE-libfobos.txt" "$DEB_TREE/usr/share/doc/xng/LICENSE-libfobos.txt" && \
  install -D -m 644 packaging/libfobos/70-xng-fobos-sdr.rules "$DEB_TREE/usr/lib/udev/rules.d/70-xng-fobos-sdr.rules" && \
  install -D -m 755 packaging/libfobos/postinst "$DEB_TREE/DEBIAN/postinst" || exit 1
fi
sed -e s/CURRENT_ARCH/${DEB_ARCH}/ -e s/CURRENT_VERSION/${DEB_PKG_VERSION}/ $(pwd)/packaging/control > ${DEB_BUILD_ROOT}/${DEB_PKG_NAME}/DEBIAN/control

echo ${DEB_PKG_VERSION} > ${DEB_BUILD_ROOT}/version

pushd ${DEB_BUILD_ROOT} && \
  dpkg-deb --build ${DEB_PKG_NAME} && \
  popd

