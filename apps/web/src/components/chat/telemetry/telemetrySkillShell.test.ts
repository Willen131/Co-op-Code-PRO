import { describe, expect, it } from "vite-plus/test";

import { extractShellSkillReadPaths, MAX_SHELL_COMMAND_BYTES } from "./telemetrySkillShell";

describe("extractShellSkillReadPaths", () => {
  it("unwraps up to 3 nested shells while preserving quoted paths and bounding input to 32KiB", () => {
    const wrapped = [
      String.raw`& 'C:\Program Files\PowerShell\pwsh.exe' -NoProfile -Command "Get-Content -LiteralPath 'C:\my skills\Demo\SKILL.md'"`,
      String.raw`powershell.exe -Command 'gc "C:\my skills\demo\SKILL.md"'`,
      String.raw`powershell -NoProfile -Command "& { Get-Content 'C:\skills\demo\SKILL.md' }"`,
      String.raw`cmd.exe /d /C type "C:\skills\demo\SKILL.md"`,
      String.raw`cmd /c "type C:\skills\demo\SKILL.md"`,
      `bash -lc "sh -c 'cat /skills/demo/SKILL.md'"`,
      `zsh -lc 'cat "/my skills/demo/SKILL.md"'`,
      `pwsh -c "bash -lc 'cat \\"/my skills/demo/SKILL.md\\"'"`,
      `pwsh -c "cmd /c 'sh -c \\"tail /demo/SKILL.md\\"'"`,
    ];
    for (const input of wrapped) {
      const paths = extractShellSkillReadPaths(input);
      expect(paths, input).toHaveLength(1);
      expect(paths[0]?.replaceAll("\\", "/").toLowerCase(), input).toContain("demo/skill.md");
    }

    expect(extractShellSkillReadPaths("cmd /c cmd /c cmd /c cmd /c type /demo/SKILL.md")).toEqual(
      [],
    );

    const cmd = "cat /demo/SKILL.md";
    const exactLimit = " ".repeat(MAX_SHELL_COMMAND_BYTES - cmd.length) + cmd;
    expect(extractShellSkillReadPaths(exactLimit)).toEqual(["/demo/SKILL.md"]);
    expect(extractShellSkillReadPaths(" " + exactLimit)).toEqual([]);
  });

  it("matches real CLI, python, and node reads and excludes echo, edit, delete, diff, and redirects", () => {
    const readers = [
      "cat",
      "get-content",
      "gc",
      "type",
      "sed -n '1,4p'",
      "head -n 2",
      "tail",
      "bat",
      "less",
      "more",
      "awk '{print $1}'",
      "nl",
    ];
    for (const reader of readers) {
      expect(extractShellSkillReadPaths(`${reader} '/a b/test/Skill.md'`), reader).toEqual([
        "/a b/test/Skill.md",
      ]);
    }

    const scriptReads = [
      `python -c "Path('/a/test/SKILL.md').open('r')"`,
      `python -c "Path('/a/test/SKILL.md').open(encoding='utf-8')"`,
      `python -c "print(open('/a/test/SKILL.md','r').read())"`,
      `python3.12 -c 'print(Path("/my skills/test/SKILL.md").read_text())'`,
      `node -e "console.log(require('fs').readFileSync('/test/SKILL.md','utf8'))"`,
      `node -p 'fs.promises.readFile("/test/SKILL.md")'`,
    ];
    for (const input of scriptReads) {
      expect(extractShellSkillReadPaths(input), input).toHaveLength(1);
    }

    const nonReads = [
      `python -c "Path('/bad/SKILL.md').open(mode='w')"`,
      `python -c "open('/bad/SKILL.md','r+')"`,
      "echo cat /x/SKILL.md; git diff /foo/SKILL.md; rm /bar/SKILL.md",
      `pwsh -command "Write-Output 'cat /wrong/SKILL.md'"`,
      "cat file >/bad/SKILL.md; cat file # cat /bad/SKILL.md",
      "sed -i 's/x/y/' /bad/SKILL.md",
      `python -c "print('/bad/SKILL.md');open('/bad/SKILL.md','w')"`,
      `python -c "print(\\"open('/bad/SKILL.md')\\")"`,
      `node -e "console.log('/bad/SKILL.md');fs.writeFileSync('/bad/SKILL.md', data)"`,
      `node -e "console.log('cat /bad/SKILL.md')"`,
      "diff /a/SKILL.md /b/SKILL.md",
      "del /bad/SKILL.md",
    ];
    for (const input of nonReads) {
      expect(extractShellSkillReadPaths(input), input).toEqual([]);
    }
  });
});
