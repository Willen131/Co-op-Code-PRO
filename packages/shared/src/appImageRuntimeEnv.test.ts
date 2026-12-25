import { describe, expect, it } from "vite-plus/test";

import { stripAppImageRuntimeEnv } from "./appImageRuntimeEnv.ts";

describe("stripAppImageRuntimeEnv", () => {
  it("returns the same env reference outside an AppImage runtime", () => {
    const env: NodeJS.ProcessEnv = { PATH: "/usr/bin:/bin", HOME: "/home/dev" };
    expect(stripAppImageRuntimeEnv(env)).toBe(env);
  });

  it("clears AppImage runtime keys and strips APPDIR entries from path-like variables", () => {
    const env: NodeJS.ProcessEnv = {
      APPIMAGE: "/opt/Co-opCode.AppImage",
      APPDIR: "/tmp/.mount_Coop123",
      ARGV0: "coop-code",
      OWD: "/home/dev",
      PATH: "/tmp/.mount_Coop123/usr/bin:/usr/local/bin:/tmp/.mount_Coop123/./bin:/usr/bin",
      LD_LIBRARY_PATH: "/tmp/.mount_Coop123/usr/lib;/usr/lib64",
      XDG_DATA_DIRS: "/tmp/.mount_Coop123/usr/share",
      GSETTINGS_SCHEMA_DIR: "/tmp/.mount_Coop123/usr/share/glib-2.0/schemas:/usr/share/schemas",
      HOME: "/home/dev",
    };

    const scrubbed = stripAppImageRuntimeEnv(env);
    expect(scrubbed).not.toBe(env);
    expect(scrubbed.APPIMAGE).toBeUndefined();
    expect(scrubbed.APPDIR).toBeUndefined();
    expect(scrubbed.ARGV0).toBeUndefined();
    expect(scrubbed.OWD).toBeUndefined();
    expect(scrubbed.PATH).toBe("/usr/local/bin:/usr/bin");
    expect(scrubbed.LD_LIBRARY_PATH).toBe("/usr/lib64");
    expect(scrubbed.XDG_DATA_DIRS).toBeUndefined();
    expect(scrubbed.GSETTINGS_SCHEMA_DIR).toBe("/usr/share/schemas");
    expect(scrubbed.HOME).toBe("/home/dev");
  });

  it("keeps parent-traversal entries and preserves a lone empty cwd segment as colon", () => {
    const env: NodeJS.ProcessEnv = {
      APPDIR: "/tmp/.mount_Coop123",
      PATH: "/tmp/.mount_Coop123/usr/bin/../outside:/tmp/.mount_Coop123/bin",
      LD_LIBRARY_PATH: ":/tmp/.mount_Coop123/usr/lib",
    };

    const scrubbed = stripAppImageRuntimeEnv(env);
    expect(scrubbed.PATH).toBe("/tmp/.mount_Coop123/usr/bin/../outside");
    expect(scrubbed.LD_LIBRARY_PATH).toBe(":");
  });
});
