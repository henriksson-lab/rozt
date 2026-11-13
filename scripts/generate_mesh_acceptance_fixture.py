#!/usr/bin/env python3
"""Generate ROZT's deterministic >10k-face GLB browser-acceptance mesh."""

import hashlib
import json
import math
import pathlib
import struct
import sys


def padded(data: bytes, byte: bytes) -> bytes:
    return data + byte * ((-len(data)) % 4)


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: generate_mesh_acceptance_fixture.py OUTPUT.glb")
    output = pathlib.Path(sys.argv[1])
    cells = 72
    positions = []
    for row in range(cells + 1):
        y = 50.0 + 300.0 * row / cells
        for column in range(cells + 1):
            x = 100.0 + 600.0 * column / cells
            z = 15.0 + 4.0 * math.sin(column * math.tau / 18.0) * math.cos(row * math.tau / 24.0)
            positions.append((x, y, z))
    indices = []
    for row in range(cells):
        for column in range(cells):
            a = row * (cells + 1) + column
            b = a + 1
            c = a + cells + 1
            d = c + 1
            indices.extend((a, b, d, a, d, c))
    position_bytes = b"".join(struct.pack("<3f", *position) for position in positions)
    index_bytes = b"".join(struct.pack("<I", index) for index in indices)
    binary = padded(position_bytes + index_bytes, b"\0")
    document = {
        "asset": {"version": "2.0", "generator": "ROZT mesh acceptance fixture"},
        "buffers": [{"byteLength": len(binary)}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": len(position_bytes)},
            {"buffer": 0, "byteOffset": len(position_bytes), "byteLength": len(index_bytes)},
        ],
        "accessors": [
            {
                "bufferView": 0,
                "componentType": 5126,
                "count": len(positions),
                "type": "VEC3",
                "min": [100.0, 50.0, 11.0],
                "max": [700.0, 350.0, 19.0],
            },
            {
                "bufferView": 1,
                "componentType": 5125,
                "count": len(indices),
                "type": "SCALAR",
            },
        ],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]}],
        "nodes": [{"mesh": 0}],
        "scenes": [{"nodes": [0]}],
        "scene": 0,
    }
    encoded = padded(json.dumps(document, separators=(",", ":")).encode(), b" ")
    total = 12 + 8 + len(encoded) + 8 + len(binary)
    glb = (
        struct.pack("<III", 0x46546C67, 2, total)
        + struct.pack("<II", len(encoded), 0x4E4F534A)
        + encoded
        + struct.pack("<II", len(binary), 0x004E4942)
        + binary
    )
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(glb)
    print(json.dumps({"path": str(output), "sha256": hashlib.sha256(glb).hexdigest(), "vertices": len(positions), "triangles": len(indices) // 3}))


if __name__ == "__main__":
    main()
