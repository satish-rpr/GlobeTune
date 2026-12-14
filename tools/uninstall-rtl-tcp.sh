#!/usr/bin/env bash
# Uninstall the rtl_tcp server package from this Raspberry Pi.
#
# Run ONLY after SpyServer is verified working (probe shows IQ arriving on
# port 5555 and GlobeTune plays audio from a SpyServer tuner). SpyServer
# keeps running; this script checks that at the end.
#
#   sudo bash tools/uninstall-rtl-tcp.sh
#
# Note: the librtlsdr *runtime library* is deliberately kept (marked manual)
# when the SpyServer binary links against it — purging the rtl-sdr tools
# package removes the rtl_tcp binary without breaking SpyServer.

set -euo pipefail

if [[ $EUID -ne 0 ]]; then
    echo "re-running with sudo..." >&2
    exec sudo -E bash "$0" "$@"
fi

echo "==> Disabling the rtl_tcp service"
for unit in rtl_tcp rtl-tcp; do
    if systemctl cat "$unit" >/dev/null 2>&1; then
        systemctl disable --now "$unit" || true
        echo "    disabled $unit"
    fi
done
pkill -f rtl_tcp 2>/dev/null || true

echo "==> Protecting the librtlsdr runtime SpyServer may need"
if [[ -x /opt/spyserver/spyserver ]] && ldd /opt/spyserver/spyserver 2>/dev/null | grep -q librtlsdr; then
    apt-mark manual librtlsdr0 2>/dev/null || true
    apt-mark manual librtlsdr2 2>/dev/null || true
    echo "    spyserver links librtlsdr; keeping the runtime library"
fi

echo "==> Purging the rtl-sdr package if installed via apt (contains rtl_tcp)"
apt-get purge -y rtl-sdr || true
apt-get autoremove -y || true

echo "==> Removing a source-built rtl_tcp (/usr/local), if present"
# This Pi has rtl_tcp built from source: /usr/local/bin/rtl_tcp plus the
# /etc/systemd/system/rtl_tcp.service unit above. Remove the unit and the
# rtl_tcp binary. The librtlsdr library is left in place either way: the
# other rtl_* tools use it, and the SpyServer binary may link against it
# (check with: ldd /opt/spyserver/spyserver | grep librtlsdr).
SPY_RTL_LIB="$(ldd /opt/spyserver/spyserver 2>/dev/null | grep librtlsdr || true)"
echo "    spyserver links: ${SPY_RTL_LIB:-no librtlsdr}"
for unit_file in /etc/systemd/system/rtl_tcp.service /etc/systemd/system/rtl-tcp.service; do
    if [[ -e "$unit_file" ]]; then
        rm -f "$unit_file"
        echo "    removed $unit_file"
    fi
done
if [[ -e /usr/local/bin/rtl_tcp ]]; then
    rm -f /usr/local/bin/rtl_tcp
    echo "    removed /usr/local/bin/rtl_tcp (librtlsdr and other rtl_* tools kept)"
fi
systemctl daemon-reload

if command -v rtl_tcp >/dev/null 2>&1; then
    echo "WARNING: rtl_tcp is still on PATH: $(command -v rtl_tcp)" >&2
    echo "It may be a leftover binary outside apt; check with: dpkg -S \"$(command -v rtl_tcp)\"" >&2
else
    echo "==> rtl_tcp binary gone"
fi

echo "==> SpyServer must still be running"
if systemctl cat spyserver >/dev/null 2>&1; then
    systemctl --no-pager status spyserver || true
    ss -tlnp 2>/dev/null | grep ":5555 " || true
else
    echo "WARNING: no spyserver service found; reinstall with tools/install-spyserver.sh" >&2
fi

echo "Done. GlobeTune tuners should use protocol SpyServer on port 5555."
