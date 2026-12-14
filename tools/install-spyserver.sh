#!/usr/bin/env bash
# Install the official Airspy SpyServer on this Raspberry Pi for an RTL-SDR
# dongle, replacing the rtl_tcp server as GlobeTune's SDR backend.
#
#   sudo bash tools/install-spyserver.sh
#
# Idempotent: safe to re-run. It stops/disables any rtl_tcp service (the
# dongle can only be held by one server at a time) but does NOT uninstall
# the rtl_tcp package yet — run tools/uninstall-rtl-tcp.sh only after
# SpyServer has been verified (tools/probe_spyserver.py shows IQ arriving
# and GlobeTune plays audio from a SpyServer tuner on port 5555).
#
# Set SPYSERVER_PORT to use a port other than 5555.

set -euo pipefail

PORT="${SPYSERVER_PORT:-5555}"
INSTALL_DIR=/opt/spyserver

if [[ $EUID -ne 0 ]]; then
    echo "re-running with sudo..." >&2
    exec sudo -E bash "$0" "$@"
fi

case "$(uname -m)" in
    aarch64) PKG=spyserver-arm64 ;;
    armv7l|armhf) PKG=spyserver-arm32 ;;
    *) echo "ERROR: unsupported architecture $(uname -m) (need aarch64 or armv7l)" >&2; exit 1 ;;
esac
URL="https://airspy.com/downloads/${PKG}.tgz"
echo "==> SpyServer package: ${PKG} (port ${PORT})"

echo "==> Installing runtime dependencies"
apt-get update
apt-get install -y ca-certificates curl libusb-1.0-0
# The SpyServer binary may dynamically link librtlsdr; install the runtime
# library (not the rtl-sdr tools package) and mark it manual so a later
# rtl_tcp uninstall+autoremove cannot take it away from SpyServer.
if apt-get install -y librtlsdr0; then
    apt-mark manual librtlsdr0 || true
elif apt-get install -y librtlsdr2; then
    apt-mark manual librtlsdr2 || true
else
    echo "WARNING: could not install librtlsdr runtime; will check with ldd after download" >&2
fi

echo "==> Keeping the kernel DVB driver off the RTL-SDR dongle"
BLACKLIST=/etc/modprobe.d/blacklist-rtl.conf
if ! grep -Rqs "blacklist dvb_usb_rtl28xxu" /etc/modprobe.d/; then
    echo "blacklist dvb_usb_rtl28xxu" > "$BLACKLIST"
    echo "    wrote $BLACKLIST (applies at next boot)"
fi
if lsmod | grep -q "^dvb_usb_rtl28xxu"; then
    echo "    dvb_usb_rtl28xxu is loaded; unloading it now (reboot also works)"
    modprobe -r dvb_usb_rtl28xxu 2>/dev/null || \
        echo "    WARNING: could not unload dvb_usb_rtl28xxu; reboot the Pi and re-run" >&2
fi

echo "==> udev rule: allow the plugdev group to open the dongle"
getent group plugdev >/dev/null || groupadd plugdev
cat > /etc/udev/rules.d/99-rtl-sdr-spyserver.rules <<'EOF'
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2832", MODE="0660", GROUP="plugdev", TAG+="systemd"
SUBSYSTEM=="usb", ATTRS{idVendor}=="0bda", ATTRS{idProduct}=="2838", MODE="0660", GROUP="plugdev", TAG+="systemd"
EOF
udevadm control --reload-rules 2>/dev/null || true
udevadm trigger 2>/dev/null || true

echo "==> Stopping any rtl_tcp service (dongle is exclusive-use)"
for unit in rtl_tcp rtl-tcp; do
    if systemctl cat "$unit" >/dev/null 2>&1; then
        systemctl disable --now "$unit" || true
        echo "    disabled $unit"
    fi
done
pkill -f rtl_tcp 2>/dev/null || true

echo "==> Service user"
getent group plugdev >/dev/null || groupadd plugdev
if ! id spyserver >/dev/null 2>&1; then
    useradd --system --no-create-home --shell /usr/sbin/nologin -G plugdev spyserver
fi
usermod -aG plugdev spyserver

echo "==> Downloading ${URL}"
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT
curl -fL "$URL" -o "$TMPDIR/${PKG}.tgz"
mkdir -p "$INSTALL_DIR"
tar -xzf "$TMPDIR/${PKG}.tgz" -C "$INSTALL_DIR"
chmod +x "$INSTALL_DIR/spyserver"
# Fail loudly (with the missing-library list) instead of a broken service.
if ldd "$INSTALL_DIR/spyserver" 2>/dev/null | grep -q "not found"; then
    echo "ERROR: spyserver has unresolved libraries:" >&2
    ldd "$INSTALL_DIR/spyserver" | grep "not found" >&2 || true
    echo "Install the matching librtlsdr runtime (librtlsdr0 or librtlsdr2) and re-run." >&2
    exit 1
fi

echo "==> Writing $INSTALL_DIR/spyserver.config"
cat > "$INSTALL_DIR/spyserver.config" <<EOF
# SPY Server Configuration File (GlobeTune / Raspberry Pi, RTL-SDR)
bind_host = 0.0.0.0
bind_port = ${PORT}
list_in_directory = 0
owner_name =
owner_email =
antenna_type =
antenna_location =
general_description =
maximum_clients = 5
allow_control = 1
device_type = RTL-SDR
device_serial = 0
# NOTE: this SpyServer build ignores client GAIN settings for RTL-SDR
# (verified on a Blog V4: CLIENT_SYNC kept reporting the config gain), so
# initial_gain governs the tuner gain. 29 = maximum index. The server
# default is 5, which made FM nearly silent in testing.
initial_gain = 29
maximum_bandwidth = 300000
rtl_sampling_mode = 0
initial_frequency = 98500000
fft_fps = 15
fft_bin_bits = 15
input_buffer_size_ms = 10
input_buffer_count = 4
output_buffer_size_ms = 50
EOF
chown -R spyserver:plugdev "$INSTALL_DIR"

echo "==> Installing systemd unit"
cat > /etc/systemd/system/spyserver.service <<EOF
[Unit]
Description=Airspy SpyServer (RTL-SDR)
After=network.target

[Service]
User=spyserver
Group=plugdev
ExecStart=${INSTALL_DIR}/spyserver ${INSTALL_DIR}/spyserver.config
Restart=on-failure
RestartSec=2

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now spyserver
sleep 1

echo "==> Status"
systemctl --no-pager status spyserver || true
ss -tlnp 2>/dev/null | grep ":${PORT} " || netstat -tlnp 2>/dev/null | grep ":${PORT} " || true
lsusb | grep -i "RTL\|2832\|Realtek" || lsusb || true

cat <<EOF

Done. SpyServer should now listen on port ${PORT}.
Verify from any machine on the LAN:
    python3 tools/probe_spyserver.py --host <this-pi-ip> --port ${PORT}
    journalctl -u spyserver -f        # if it misbehaves

In GlobeTune add/select a tuner: protocol SpyServer, this Pi's IP, port ${PORT}.
Uninstall rtl_tcp only after that works:  sudo bash tools/uninstall-rtl-tcp.sh
EOF
