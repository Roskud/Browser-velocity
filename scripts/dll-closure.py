#!/usr/bin/env python3
"""Lists the DLLs of a folder that some programs or libraries need.

Usage: dll-closure.py <folder> <program or DLL>...

Prints the names of the DLLs in <folder> that the given files import,
directly or through each other (their imports read from the PE import
table). DLLs that are not in <folder> (the system's) are left out.

scripts/gstreamer-windows.sh uses it to ship only the libraries of GStreamer
that velocity-servo.exe and the plugins Servo loads need, and none of the
rest of the installation.
"""
import pathlib
import struct
import sys


def imports(path: pathlib.Path) -> list[str]:
    data = path.read_bytes()
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe : pe + 4] != b"PE\0\0":
        raise ValueError(f"{path}: not a PE file")
    sections = struct.unpack_from("<H", data, pe + 6)[0]
    optional_size = struct.unpack_from("<H", data, pe + 20)[0]
    optional = pe + 24
    magic = struct.unpack_from("<H", data, optional)[0]
    directories = optional + (112 if magic == 0x20B else 96)
    import_rva = struct.unpack_from("<I", data, directories + 8)[0]
    table = optional + optional_size

    def offset(rva: int) -> int:
        for i in range(sections):
            header = table + i * 40
            size, address, raw_size, raw = struct.unpack_from("<IIII", data, header + 8)
            if address <= rva < address + max(size, raw_size):
                return rva - address + raw
        raise ValueError(f"{path}: address {rva:#x} is in no section")

    names = []
    if import_rva == 0:
        return names
    entry = offset(import_rva)
    while True:
        name_rva = struct.unpack_from("<I", data, entry + 12)[0]
        if name_rva == 0:
            break
        start = offset(name_rva)
        names.append(data[start : data.index(b"\0", start)].decode("ascii"))
        entry += 20
    return names


def main() -> None:
    folder = pathlib.Path(sys.argv[1])
    available = {p.name.lower(): p for p in folder.glob("*.dll")}
    needed: set[str] = set()
    stack = [pathlib.Path(arg) for arg in sys.argv[2:]]
    while stack:
        for name in imports(stack.pop()):
            key = name.lower()
            if key in available and key not in needed:
                needed.add(key)
                stack.append(available[key])
    for key in sorted(needed):
        print(available[key].name)


if __name__ == "__main__":
    main()
