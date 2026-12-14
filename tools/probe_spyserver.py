#!/usr/bin/env python3
"""Probe a SpyServer (e.g. on a Raspberry Pi) and report what GlobeTune will see.

Connects, performs the HELLO handshake, prints the DEVICE_INFO payload,
negotiates the same IQ decimation GlobeTune's client picks (250 kHz target:
exact match, else smallest rate >= target, else largest), streams a few
uint8 IQ messages, and prints their type/gain flags and sample statistics
(centered near 128 means healthy IQ). Exits 0 only if IQ actually arrived.

Examples:
    python tools/probe_spyserver.py                        # 192.168.0.101:5555
    python tools/probe_spyserver.py --host 192.168.0.101 --port 5555
"""

from __future__ import annotations

import argparse
import socket
import struct
import sys

PROTOCOL_VERSION = (2 << 24) | 1700
TARGET_RATE_HZ = 250_000

CMD_HELLO = 0
CMD_SET_SETTING = 2

SETTING_STREAMING_MODE = 0
SETTING_STREAMING_ENABLED = 1
SETTING_GAIN = 2
SETTING_IQ_FORMAT = 100
SETTING_IQ_FREQUENCY = 101
SETTING_IQ_DECIMATION = 102
SETTING_IQ_DIGITAL_GAIN = 103

MSG_DEVICE_INFO = 0
MSG_UINT8_IQ = 100
MSG_INT16_IQ = 101

HEADER = struct.Struct("<IIIII")
COMMAND_HEADER = struct.Struct("<II")

DEVICE_TYPES = {0: "Invalid", 1: "Airspy One", 2: "Airspy HF+", 3: "RTL-SDR"}
FORMAT_NAMES = {0: "invalid", 1: "uint8", 2: "int16", 3: "int24", 4: "float", 5: "dint4"}


def recv_exact(connection: socket.socket, count: int) -> bytes:
    data = b""
    while len(data) < count:
        chunk = connection.recv(count - len(data))
        if not chunk:
            raise ConnectionError("server closed the connection")
        data += chunk
    return data


def read_message(
    connection: socket.socket,
) -> tuple[int, int, int, int, bytes]:
    protocol, mtype, stream_type, seq, size = HEADER.unpack(
        recv_exact(connection, HEADER.size)
    )
    body = recv_exact(connection, size) if size else b""
    return protocol, mtype, stream_type, seq, body


def send_command(connection: socket.socket, command: int, body: bytes) -> None:
    connection.sendall(COMMAND_HEADER.pack(command, len(body)) + body)


def send_setting(connection: socket.socket, setting: int, value: int) -> None:
    send_command(connection, CMD_SET_SETTING, struct.pack("<II", setting, value))


def choose_decimation(max_rate: int, min_exp: int, max_exp: int) -> tuple[int, int] | None:
    best_above: tuple[int, int] | None = None
    largest: tuple[int, int] | None = None
    for exponent in range(min_exp, max_exp + 1):
        rate = max_rate >> exponent
        if rate == 0:
            continue
        if rate == TARGET_RATE_HZ:
            return exponent, rate
        if rate > TARGET_RATE_HZ and (best_above is None or rate < best_above[1]):
            best_above = (exponent, rate)
        if largest is None or rate > largest[1]:
            largest = (exponent, rate)
    return best_above or largest


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="192.168.0.101")
    parser.add_argument("--port", type=int, default=5555)
    parser.add_argument("--frequency", type=int, default=98_500_000)
    parser.add_argument("--timeout", type=float, default=5.0)
    parser.add_argument("--iq-messages", type=int, default=5)
    parser.add_argument("--gain", type=int, default=None, help="tuner gain index (default: maximum)")
    parser.add_argument("--digital-gain", type=int, default=0, help="IQ digital gain dB (default: 0)")
    args = parser.parse_args()

    print(f"connecting to SpyServer {args.host}:{args.port} ...")
    connection = socket.create_connection((args.host, args.port), timeout=args.timeout)
    connection.settimeout(args.timeout)

    hello_body = struct.pack("<I", PROTOCOL_VERSION) + b"GlobeTune-Probe"
    send_command(connection, CMD_HELLO, hello_body)

    info = None
    while info is None:
        protocol, mtype, stream_type, seq, body = read_message(connection)
        kind = mtype & 0xFFFF
        print(f"  message type={kind} stream={stream_type} seq={seq} body={len(body)} bytes")
        if kind == MSG_DEVICE_INFO:
            if len(body) < 48:
                print(f"FAIL: DEVICE_INFO body too small ({len(body)} bytes)", file=sys.stderr)
                return 1
            info = struct.unpack("<12I", body[:48])

    (
        device_type,
        serial,
        max_rate,
        max_bandwidth,
        stages,
        gain_stages,
        max_gain_index,
        min_freq,
        max_freq,
        resolution,
        min_decimation,
        forced_format,
    ) = info
    print(
        "DEVICE_INFO:\n"
        f"  device type      = {device_type} ({DEVICE_TYPES.get(device_type, 'unknown')})\n"
        f"  serial           = 0x{serial:08X}\n"
        f"  max sample rate  = {max_rate} Hz\n"
        f"  max bandwidth    = {max_bandwidth} Hz\n"
        f"  decimation range = exponents {min_decimation}..{stages}\n"
        f"  gain stages      = {gain_stages} (max index {max_gain_index})\n"
        f"  frequency range  = {min_freq}..{max_freq} Hz (resolution {resolution})\n"
        f"  forced IQ format = {forced_format} ({FORMAT_NAMES.get(forced_format, 'unknown')})"
    )
    rates = [
        (exp, max_rate >> exp) for exp in range(min_decimation, stages + 1) if max_rate >> exp
    ]
    print("  available IQ rates: " + ", ".join(f"{r} Hz (2^{e})" for e, r in rates))

    chosen = choose_decimation(max_rate, min_decimation, stages)
    if chosen is None:
        print("FAIL: server reports no usable IQ sample rate", file=sys.stderr)
        return 1
    exponent, rate = chosen
    print(f"GlobeTune would negotiate decimation 2^{exponent} = {rate} Hz IQ")

    send_setting(connection, SETTING_IQ_FORMAT, 1)  # uint8
    send_setting(connection, SETTING_IQ_DECIMATION, exponent)
    send_setting(connection, SETTING_IQ_FREQUENCY, args.frequency)
    send_setting(connection, SETTING_STREAMING_MODE, 1)  # IQ only
    gain = max_gain_index if args.gain is None else args.gain
    send_setting(connection, SETTING_GAIN, gain)  # default: tuner AGC on -> max
    send_setting(connection, SETTING_IQ_DIGITAL_GAIN, args.digital_gain)
    send_setting(connection, SETTING_STREAMING_ENABLED, 1)
    print(f"settings: gain={gain} digital_gain={args.digital_gain} dB freq={args.frequency}")

    iq_seen = 0
    while iq_seen < args.iq_messages:
        protocol, mtype, stream_type, seq, body = read_message(connection)
        kind = mtype & 0xFFFF
        flags = (mtype >> 16) & 0xFFFF
        gain_db = flags - 0x10000 if flags & 0x8000 else flags
        if kind == MSG_UINT8_IQ:
            iq_seen += 1
            if body:
                mean = sum(body) / len(body)
                print(
                    f"  UINT8_IQ #{iq_seen}: {len(body)} bytes, digital gain {gain_db} dB, "
                    f"min={min(body)} max={max(body)} mean={mean:.1f} (128 = silence)"
                )
            else:
                print(f"  UINT8_IQ #{iq_seen}: empty body")
        elif kind == MSG_INT16_IQ:
            iq_seen += 1
            samples = struct.unpack(f"<{len(body) // 2}h", body[: len(body) // 2 * 2])
            print(
                f"  INT16_IQ #{iq_seen}: {len(body)} bytes, digital gain {gain_db} dB, "
                f"min={min(samples, default=0)} max={max(samples, default=0)} "
                "(server forced int16; GlobeTune converts to uint8)"
            )
        elif kind == MSG_DEVICE_INFO:
            continue
        elif kind == 1 and len(body) >= 8:  # CLIENT_SYNC: canControl, gain, ...
            words = struct.unpack(f"<{len(body) // 4}I", body[: len(body) // 4 * 4])
            print(f"  CLIENT_SYNC: canControl={words[0]} gain={words[1]} words={words}")
        else:
            print(f"  (ignoring message type {kind}, {len(body)} bytes)")

    send_setting(connection, SETTING_STREAMING_ENABLED, 0)
    connection.close()
    print(f"PASS: received {iq_seen} IQ message(s) at {rate} Hz from {args.host}:{args.port}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
