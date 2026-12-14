#!/bin/sh
# xng container entrypoint.
#
# SDRplay RSPs need SDRplay's own API library and its service, which are
# proprietary and not part of this image. With XNG_SDRPLAY_LICENSE=accept
# (you have read and accept SDRplay's licence, shown by Airwaves OS or at
# https://www.sdrplay.com/api/), the API is downloaded from sdrplay.com once
# into the state volume, its service is started, and xng's SoapySDR module
# for RSPs is switched on. Without it, every other radio works as before.
set -e

state="${XNG_STATE_DIR:-/var/cache/xng}"
api_dir="$state/sdrplay-api/${XNG_SDRPLAY_API_VERSION:-3.15.2}"

case "$(printf %s "${XNG_SDRPLAY_LICENSE:-}" | tr '[:upper:]' '[:lower:]')" in
    accept|accepted|yes|true|1)
        if [ ! -x "$api_dir/sdrplay_apiService" ]; then
            xng-sdrplay-api "$api_dir" || echo "xng: SDRplay API not installed; RSP radios will not open" >&2
        fi
        if [ -x "$api_dir/sdrplay_apiService" ]; then
            export LD_LIBRARY_PATH="$api_dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            export SOAPY_SDR_PLUGIN_PATH="/usr/local/lib/xng/soapy-sdrplay${SOAPY_SDR_PLUGIN_PATH:+:$SOAPY_SDR_PLUGIN_PATH}"
            # The service owns the RSPs; the API library talks to it.
            "$api_dir/sdrplay_apiService" &
            sleep 1
        fi
        ;;
esac

exec xng "$@"
