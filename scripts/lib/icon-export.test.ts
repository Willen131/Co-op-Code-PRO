import { assert, describe, it } from "@effect/vitest";

import { checkWindowsIcon, encodePngIco, WINDOWS_ICON_SIZES } from "./icon-export.ts";

const pngHeader = (width: number, height: number) => {
  const contents = Buffer.alloc(24);
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(contents);
  contents.write("IHDR", 12, "ascii");
  contents.writeUInt32BE(width, 16);
  contents.writeUInt32BE(height, 20);
  return contents;
};

describe("icon export", () => {
  it("checks every ICO directory entry and the separate favicon copies", () => {
    const ico = encodePngIco(
      WINDOWS_ICON_SIZES.map((size) => ({ size, contents: pngHeader(size, size) })),
    );
    const small = pngHeader(16, 16);
    const large = pngHeader(32, 32);
    assert.isTrue(checkWindowsIcon(ico, small, large));
    assert.isFalse(checkWindowsIcon(ico, small, small));
    assert.isFalse(checkWindowsIcon(ico.subarray(0, -1), small, large));
    assert.isFalse(checkWindowsIcon(Buffer.alloc(0), small, large));
    const corrupt = Buffer.from(ico);
    corrupt[ico.readUInt32LE(18)] = 0;
    assert.isFalse(checkWindowsIcon(corrupt, small, large));
    ico[6] = 24;
    assert.isFalse(checkWindowsIcon(ico, small, large));
  });

  it("encodes PNG renditions into an ICO directory", () => {
    const small = pngHeader(16, 16);
    const large = pngHeader(256, 256);
    const ico = encodePngIco([
      { size: 16, contents: small },
      { size: 256, contents: large },
    ]);

    assert.equal(ico.readUInt16LE(2), 1);
    assert.equal(ico.readUInt16LE(4), 2);
    assert.equal(ico.readUInt8(6), 16);
    assert.equal(ico.readUInt8(22), 0);
    assert.equal(ico.readUInt32LE(18), 38);
    assert.equal(ico.readUInt32LE(34), 38 + small.length);
    assert.deepEqual(ico.subarray(38, 38 + small.length), small);
    assert.deepEqual(ico.subarray(38 + small.length), large);
  });
});
