#!/usr/bin/env python3
"""A DNS server that answers every question "no such name" and writes each
name it is asked about to a file, one per line.

    python3 scripts/dns-recorder.py ADDRESS PORT LOG

The Linux self-test points the browser's resolver at it
(scripts/linux-selftest.sh): a name in the file is a name some part of the
browser looked up itself, on this computer, instead of leaving it to the
proxy. Nothing is forwarded anywhere.
"""
import socket
import sys


def question(packet):
    """The name asked about, lower-case, or None for a packet that is no
    question."""
    if len(packet) < 12 or packet[2] & 0x80:
        return None
    labels, at = [], 12
    while at < len(packet):
        length = packet[at]
        if length == 0:
            return ".".join(labels).lower(), at + 5  # zero, type and class
        if length & 0xC0 or at + 1 + length > len(packet):
            return None
        labels.append(packet[at + 1 : at + 1 + length].decode("ascii", "replace"))
        at += 1 + length
    return None


def no_such_name(packet, end):
    """The answer "no such name" to a question that ends at `end`."""
    flags = 0x8000 | (packet[2] << 8 & 0x0100) | 0x0080 | 3  # QR, RD as asked, RA, NXDOMAIN
    header = packet[:2] + flags.to_bytes(2, "big") + b"\x00\x01" + b"\x00\x00" * 3
    return header + packet[12:end]


def main(argv):
    if len(argv) != 4:
        print(__doc__)
        return 2
    address, port, log = argv[1], int(argv[2]), argv[3]
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((address, port))
    with open(log, "a", buffering=1) as names:
        print(f"dns-recorder: listening on {address}:{port}, writing to {log}", flush=True)
        while True:
            packet, sender = server.recvfrom(4096)
            asked = question(packet)
            if not asked:
                continue
            name, end = asked
            names.write(name + "\n")
            server.sendto(no_such_name(packet, end), sender)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
