"""Create deterministic workspace and host fixtures inside the isolated run tree."""

import os
from pathlib import Path
import struct
import zipfile
import zlib


def _png_chunk(tag: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(tag + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def _make_png(width: int, height: int) -> bytes:
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for x in range(width):
            raw.extend(((x * 4) % 256, (y * 5) % 256, 180, 255))
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", zlib.compress(bytes(raw)))
        + _png_chunk(b"IEND", b"")
    )


def _make_pdf(text: str) -> bytes:
    stream = f"BT /F1 18 Tf 48 160 Td ({text}) Tj ET".encode("ascii")
    objs = [
        b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
        b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n",
        b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 420 240] "
        b"/Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n",
        b"4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n",
        f"5 0 obj << /Length {len(stream)} >> stream\n".encode("ascii")
        + stream
        + b"\nendstream endobj\n",
    ]
    out = bytearray(b"%PDF-1.4\n")
    offsets = [0]
    for obj in objs:
        offsets.append(len(out))
        out.extend(obj)
    xref = len(out)
    out.extend(f"xref\n0 {len(offsets)}\n0000000000 65535 f \n".encode("ascii"))
    for off in offsets[1:]:
        out.extend(f"{off:010d} 00000 n \n".encode("ascii"))
    out.extend(
        f"trailer << /Size {len(offsets)} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode("ascii")
    )
    return bytes(out)


def create_fixtures(workspace: Path, host_outside: Path) -> dict[str, str]:
    (workspace / "src/alpha/deep").mkdir(parents=True, exist_ok=True)
    (workspace / "docs/nested/sub").mkdir(parents=True, exist_ok=True)
    (workspace / "artifacts").mkdir(parents=True, exist_ok=True)
    (host_outside / "host-folder").mkdir(parents=True, exist_ok=True)

    lines = [f"// service line {i:03d}" for i in range(1, 121)]
    lines[41] = 'export const LINE_42_MARKER = "PREVIEW_LINE_42_EXACT_TOKEN";'
    (workspace / "src/alpha/service.ts").write_text("\n".join(lines) + "\n", encoding="utf8")
    (workspace / "src/alpha/helper.ts").write_text(
        'export const HELPER_MARKER = "SIBLING_HELPER_VERIFIED";\n', encoding="utf8"
    )
    (workspace / "src/alpha/deep/notes.md").write_text("# Deep Notes\nDEEP_NOTES_OK\n", encoding="utf8")
    (workspace / "docs/nested/guide.md").write_text(
        "# Nested Guide\n\nNESTED_GUIDE_CONTENT_OK\n", encoding="utf8"
    )
    (workspace / "docs/nested/sub/item.txt").write_text("SUB_ITEM_OK\n", encoding="utf8")

    with zipfile.ZipFile(workspace / "artifacts/sample.zip", "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("manifest.txt", "ZIP_INNER_MANIFEST_TOKEN_42\nversion=1\n")
        zf.writestr("sub/readme.md", "# Zip Readme\nZIP_SUB_README_TOKEN_99\n")

    (workspace / "artifacts/sample.png").write_bytes(_make_png(64, 48))
    (workspace / "artifacts/sample.pdf").write_bytes(_make_pdf("PDF_PREVIEW_VERIFIED_CONTENT_2026"))

    # Exceeds the 1 MB inline readFile cap so LargeFilePreview fetches the full asset.
    body_line = "LARGE_LOG_ROW_" + ("A" * 110) + "\n"
    large_lines = ["LARGE_HEAD_MARKER_LINE_1\n"] + [body_line] * 10_200 + ["LARGE_TAIL_MARKER_PAST_1MB\n"]
    (workspace / "artifacts/large.log").write_text("".join(large_lines), encoding="utf8")

    bundle_bytes = b"# v2 git bundle\n\x00\x01\x02PREVIEW_BUNDLE_BINARY_PAYLOAD\xff\xfe\x00\x88"
    (workspace / "artifacts/release.bundle").write_bytes(bundle_bytes)

    host_regular = host_outside / "host-regular.txt"
    host_regular.write_text("HOST_REGULAR_CONTENT_VERIFIED_777\n", encoding="utf8")
    host_orig = host_outside / "host-original.txt"
    host_orig.write_text("HOST_HARDLINK_CONTENT_VERIFIED_991\n", encoding="utf8")
    host_hardlink = host_outside / "host-hardlink.txt"
    if host_hardlink.exists():
        host_hardlink.unlink()
    os.link(host_orig, host_hardlink)
    assert os.stat(host_hardlink).st_nlink >= 2, "Expected hardlink nlink >= 2"
    (host_outside / "host-folder/inside.txt").write_text("HOST_FOLDER_INSIDE_OK\n", encoding="utf8")
    nested = host_outside / "host-folder/chapter"
    nested.mkdir()
    (nested / "leaf.txt").write_text("HOST_NESTED_LEAF_OK\n", encoding="utf8")
    os.link(host_orig, workspace / "docs/nested/linked.txt")

    return {
        "hostRegular": host_regular.resolve().as_posix(),
        "hostHardlink": host_hardlink.resolve().as_posix(),
        "hostFolder": (host_outside / "host-folder").resolve().as_posix(),
    }
