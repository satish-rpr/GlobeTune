#!/usr/bin/env python3
"""Serve a raw IQ capture as a synthetic SpyServer (RTL-SDR device).

Generate the capture with:

    cargo test --manifest-path src-tauri/Cargo.toml generate_synthetic_rds_iq_capture -- --ignored

Then serve it and point a GlobeTune tuner (protocol SpyServer) at the
server, for example through `adb reverse tcp:12345 tcp:12345` and host
127.0.0.1:12345 on the phone.

The capture is 250 kHz unsigned 8-bit IQ, so by default the emulated
device advertises a 2 MHz maximum sample rate: decimation by 8 then gives
the client exactly 250 kHz. If you change one, change the other
(--sample-rate / --max-rate) so the negotiated IQ rate matches the capture.
"""

from __future__ import annotations

import argparse
import socket
import struct
import threading
import time

PROTOCOL_VERSION = (2 << 24) | 1700

CMD_HELLO = 0
CMD_SET_SETTING = 2

SETTING_STREAMING_ENABLED = 1
SETTING_IQ_DECIMATION = 102

MSG_DEVICE_INFO = 0
MSG_UINT8_IQ = 100

HEADER = struct.Struct("<IIIII")  # protocol, type, stream, seq, body size
COMMAND_HEADER = struct.Struct("<II")  # command, body size


def recv_exact(connection: socket.socket, count: int) -> bytes:
    data = b""
    while len(data) < count:
        chunk = connection.recv(count - len(data))
        if not chunk:
            raise ConnectionError("client closed the connection")
        data += chunk
    return data


def read_command(connection: socket.socket) -> tuple[int, bytes]:
    command, size = COMMAND_HEADER.unpack(recv_exact(connection, COMMAND_HEADER.size))
    body = recv_exact(connection, size) if size else b""
    return command, body


def send_message(
    connection: socket.socket, message_type: int, stream_type: int, seq: int, body: bytes
) -> None:
    header = HEADER.pack(PROTOCOL_VERSION, message_type, stream_type, seq, len(body))
    connection.sendall(header + body)


def drain_commands(connection: socket.socket) -> None:
    """Discard SpyServer control packets so the client never blocks on writes."""
    try:
        while True:
            read_command(connection)
    except (ConnectionError, OSError):
        pass


def serve(args: argparse.Namespace) -> None:
    with open(args.capture, "rb") as capture:
        data = capture.read()
    if len(data) % 2:
        data = data[:-1]
    if not data:
        raise SystemExit("capture is empty")

    device_info = struct.pack(
        "<12I",
        args.device_type,
        0x474C4F42,  # "GLOB"
        args.max_rate,
        args.max_rate,
        4,  # decimation stage count (exponents 0..4)
        args.gain_count,
        args.gain_count - 1,
        0,
        1_700_000_000,
        1,
        0,  # minimum IQ decimation exponent
        0,  # forced IQ format (0 = client chooses)
    )

    chunk_size = 8192
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((args.host, args.port))
    server.listen(1)
    print(
        f"synthetic SpyServer on {args.host}:{args.port} "
        f"({len(data)} bytes, {args.sample_rate:.0f} Hz IQ, "
        f"max rate {args.max_rate} Hz)",
        flush=True,
    )

    while True:
        connection, address = server.accept()
        print(f"client connected: {address}", flush=True)
        seq = 0
        try:
            command, body = read_command(connection)
            if command != CMD_HELLO:
                raise ConnectionError(f"expected HELLO, got command {command}")
            version = struct.unpack("<I", body[:4])[0]
            print(f"client: {body[4:]!r} protocol 0x{version:08X}", flush=True)
            send_message(connection, MSG_DEVICE_INFO, 0, seq, device_info)
            seq += 1

            # Read settings until streaming is enabled, then stream IQ while
            # a side thread keeps draining further settings (retunes etc.).
            settings: dict[int, int] = {}
            while True:
                command, body = read_command(connection)
                if command != CMD_SET_SETTING or len(body) < 8:
                    continue
                setting, value = struct.unpack("<II", body[:8])
                settings[setting] = value
                if setting == SETTING_STREAMING_ENABLED and value == 1:
                    break
            decimation = settings.get(SETTING_IQ_DECIMATION, 0)
            negotiated = args.max_rate >> decimation
            print(
                f"streaming on; settings={settings} "
                f"negotiated IQ rate {negotiated} Hz "
                f"(capture {args.sample_rate:.0f} Hz)",
                flush=True,
            )
            if negotiated != int(args.sample_rate):
                print(
                    "WARNING: negotiated rate differs from the capture rate; "
                    "audio/RDS from this synthetic server will be wrong. "
                    "Adjust --max-rate/--sample-rate.",
                    flush=True,
                )

            threading.Thread(
                target=drain_commands, args=(connection,), daemon=True
            ).start()

            bytes_per_second = args.sample_rate * 2.0
            started = time.monotonic()
            sent = 0
            while True:
                for offset in range(0, len(data), chunk_size):
                    chunk = data[offset : offset + chunk_size]
                    send_message(connection, MSG_UINT8_IQ, 1, seq, chunk)
                    seq = (seq + 1) & 0xFFFFFFFF
                    sent += len(chunk)
                    due = started + sent / bytes_per_second
                    delay = due - time.monotonic()
                    if delay > 0:
                        time.sleep(delay)
        except (ConnectionError, OSError) as error:
            print(f"client disconnected: {error}", flush=True)
        finally:
            connection.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", help="raw interleaved unsigned 8-bit IQ file")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=12345)
    parser.add_argument("--sample-rate", type=float, default=250_000)
    parser.add_argument("--max-rate", type=int, default=2_000_000)
    parser.add_argument("--device-type", type=int, default=3, help="3 = RTL-SDR")
    parser.add_argument("--gain-count", type=int, default=29)
    serve(parser.parse_args())


if __name__ == "__main__":
    main()
