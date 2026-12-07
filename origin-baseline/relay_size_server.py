#!/usr/bin/env python3
"""
Tiny HTTP size responder for RTT checks.

Examples:
  curl -o /dev/null -s -w '%{time_total}\n' http://HOST:8080/1024
  wget -O /dev/null http://HOST:8080/30KB
"""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse
import argparse
import time


MAX_BYTES = 30 * 1024
PAYLOAD_BLOCK = b"0123456789abcdef" * 2048


def parse_size(raw):
    if raw is None:
        return 0

    value = raw.strip().lower()
    multiplier = 1
    for suffix, scale in (("kib", 1024), ("kb", 1024), ("k", 1024), ("b", 1)):
        if value.endswith(suffix):
            value = value[: -len(suffix)]
            multiplier = scale
            break

    if not value or not value.isdigit():
        raise ValueError("size must be a non-negative integer, optionally ending in B, K, KB, or KiB")

    return int(value) * multiplier


class SizeResponder(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.respond(send_body=True)

    def do_HEAD(self):
        self.respond(send_body=False)

    def respond(self, send_body):
        started = time.time_ns()
        parsed = urlparse(self.path)
        query_size = parse_qs(parsed.query).get("size", [None])[0]
        path_size = parsed.path.strip("/") or None
        raw_size = query_size or path_size or "0"

        try:
            requested = parse_size(raw_size)
        except ValueError as exc:
            body = (str(exc) + "\n").encode("utf-8")
            self.send_response(400)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            if send_body:
                self.wfile.write(body)
            return

        size = min(requested, MAX_BYTES)
        body = PAYLOAD_BLOCK[:size]

        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(size))
        self.send_header("X-Requested-Bytes", str(requested))
        self.send_header("X-Max-Bytes", str(MAX_BYTES))
        self.send_header("X-Capped", "yes" if requested > MAX_BYTES else "no")
        self.send_header("X-Server-Time-Ns", str(started))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

        if send_body:
            self.wfile.write(body)

    def log_message(self, fmt, *args):
        print("%s - %s" % (self.address_string(), fmt % args), flush=True)


def main():
    parser = argparse.ArgumentParser(description="Return requested byte counts, capped at 30 KiB.")
    parser.add_argument("--host", default="0.0.0.0", help="bind address, default: 0.0.0.0")
    parser.add_argument("--port", type=int, default=8080, help="bind port, default: 8080")
    args = parser.parse_args()

    server = ThreadingHTTPServer((args.host, args.port), SizeResponder)
    print(f"Serving on http://{args.host}:{args.port} with max response {MAX_BYTES} bytes", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nShutting down.", flush=True)
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
