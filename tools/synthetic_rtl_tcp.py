#!/usr/bin/env python3
"""Serve a raw 250 kHz IQ capture as a synthetic rtl_tcp server.

Generate the capture with:

    cargo test --manifest-path src-tauri/Cargo.toml generate_synthetic_rds_iq_capture -- --ignored

Then serve it and point a GlobeTune tuner at the server, for example through
`adb reverse tcp:12345 tcp:12345` and host 127.0.0.1:12345 on the phone.
"""

from __future__ import annotations

import argparse
import socket
import struct
import threading
import time


def drain_commands(connection: socket.socket) -> None:
    """Discard rtl_tcp control packets so the client never blocks on writes."""
    try:
        while connection.recv(4096):
            pass
    except OSError:
        pass


def serve(args: argparse.Namespace) -> None:
    with open(args.capture, "rb") as capture:
        data = capture.read()
    if len(data) % 2:
        data = data[:-1]
    if not data:
        raise SystemExit("capture is empty")

    bytes_per_second = args.sample_rate * 2.0
    chunk_size = 32 * 1024

    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((args.host, args.port))
    server.listen(1)
    print(
        f"synthetic rtl_tcp on {args.host}:{args.port} "
        f"({len(data)} bytes, {args.sample_rate:.0f} Hz IQ)",
        flush=True,
    )

    while True:
        connection, address = server.accept()
        print(f"client connected: {address}", flush=True)
        threading.Thread(
            target=drain_commands, args=(connection,), daemon=True
        ).start()
        try:
            connection.sendall(
                b"RTL0" + struct.pack(">II", args.tuner_type, args.gain_count)
            )
            started = time.monotonic()
            sent = 0
            while True:
                for offset in range(0, len(data), chunk_size):
                    connection.sendall(data[offset : offset + chunk_size])
                    sent += len(data[offset : offset + chunk_size])
                    due = started + sent / bytes_per_second
                    delay = due - time.monotonic()
                    if delay > 0:
                        time.sleep(delay)
        except OSError as error:
            print(f"client disconnected: {error}", flush=True)
        finally:
            connection.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", help="raw interleaved unsigned 8-bit IQ file")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=12345)
    parser.add_argument("--sample-rate", type=float, default=250_000)
    parser.add_argument("--tuner-type", type=int, default=6)
    parser.add_argument("--gain-count", type=int, default=29)
    serve(parser.parse_args())


if __name__ == "__main__":
    main()
