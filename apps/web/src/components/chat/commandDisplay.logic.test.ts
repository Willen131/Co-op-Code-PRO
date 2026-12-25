import { describe, expect, it } from "vite-plus/test";
import {
  deriveCommandSummary,
  parseCleanStdout,
  tokenizeShellCode,
  unwrapShellCommand,
} from "./commandDisplay.logic";

describe("unwrapShellCommand", () => {
  it.each([
    {
      name: "unwraps Windows PowerShell double-quoted command while preserving path backslashes",
      input:
        '"C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" -NoProfile -NonInteractive -Command "Get-ChildItem -Path \\"C:\\Users\\dev\\docs\\" ; Get-FileHash \\"f:\\\\coop-code-release\\\\README.md\\""',
      expectedLabel: "PowerShell",
      expectedCode:
        'Get-ChildItem -Path "C:\\Users\\dev\\docs" ; Get-FileHash "f:\\coop-code-release\\README.md"',
    },
    {
      name: "unwraps pwsh -c single-quoted command and preserves -EncodedCommand untouched",
      input: "pwsh -NoProfile -c 'Write-Output ''hello'''",
      expectedLabel: "PowerShell",
      expectedCode: "Write-Output 'hello'",
    },
    {
      name: "keeps -EncodedCommand intact with PowerShell label",
      input: "powershell.exe -NoProfile -EncodedCommand UwB0AGEAcgB0AA==",
      expectedLabel: "PowerShell",
      expectedCode: "powershell.exe -NoProfile -EncodedCommand UwB0AGEAcgB0AA==",
    },
    {
      name: "unwraps /bin/bash -lc with escaped single quotes",
      input: "/bin/bash -lc 'echo '\\''hello world'\\'' && ls -la'",
      expectedLabel: "Bash",
      expectedCode: "echo 'hello world' && ls -la",
    },
    {
      name: "unwraps /usr/bin/env bash -c and sh -c",
      input: '/usr/bin/env bash -c "git status && echo \\"done\\""',
      expectedLabel: "Bash",
      expectedCode: 'git status && echo "done"',
    },
    {
      name: "unwraps cmd.exe /d /s /c and cmd /c",
      input: 'cmd.exe /d /s /c "dir C:\\Temp && echo \\"ok\\""',
      expectedLabel: "CMD",
      expectedCode: 'dir C:\\Temp && echo "ok"',
    },
    {
      name: "labels PowerShell · Python when unwrapped PowerShell pipes here-string to python",
      input:
        '"C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" -NoProfile -Command "$OutputEncoding = [Text.UTF8Encoding]::new($false)\r\n@\'\r\nimport sys\r\nprint(sys.version)\r\n\'@ | python -"',
      expectedLabel: "PowerShell · Python",
      expectedCode:
        "$OutputEncoding = [Text.UTF8Encoding]::new($false)\n@'\nimport sys\nprint(sys.version)\n'@ | python -",
    },
    {
      name: "unwraps direct python3 -c quotes and labels Python",
      input: "python3 -c 'import math; print(math.pi)'",
      expectedLabel: "Python",
      expectedCode: "import math; print(math.pi)",
    },
    {
      name: "detects bare PowerShell cmdlets vs generic Terminal commands",
      input: "Get-ChildItem -Path apps/web",
      expectedLabel: "PowerShell",
      expectedCode: "Get-ChildItem -Path apps/web",
    },
    {
      name: "labels plain CLI commands as Terminal",
      input: "git status --short",
      expectedLabel: "Terminal",
      expectedCode: "git status --short",
    },
  ])("$name", ({ input, expectedLabel, expectedCode }) => {
    expect(unwrapShellCommand(input)).toEqual({
      shellLabel: expectedLabel,
      cleanCode: expectedCode,
    });
  });
});

describe("deriveCommandSummary", () => {
  it("prioritizes meaningful explicitDescription and truncates cleanly at 42 chars", () => {
    expect(deriveCommandSummary("git status", "  核对工作区未提交变更  ")).toBe(
      "核对工作区未提交变更",
    );
    const longDesc =
      "这是一段非常详细的自定义命令说明文本用于验证超过四十二个字符上限时的优雅省略号截断行为表现";
    const truncated = deriveCommandSummary("git status", longDesc);
    expect(Array.from(truncated).length).toBeLessThanOrEqual(42);
    expect(truncated.endsWith("…")).toBe(true);

    expect(deriveCommandSummary("git status", "Ran command")).toBe("检查仓库工作区变更");
    expect(deriveCommandSummary("git status", "Command")).toBe("检查仓库工作区变更");
    expect(deriveCommandSummary("git status", "已运行命令")).toBe("检查仓库工作区变更");
    expect(deriveCommandSummary("git status", "git status")).toBe("检查仓库工作区变更");
  });
  it.each([
    {
      cmd: `"powershell.exe" -NoProfile -Command "$OutputEncoding = [Text.UTF8Encoding]::new($false)\n@'\nfrom pathlib import Path\nprint(1)\n'@ | python"`,
      expected: "运行内联 Python 校验脚本",
    },
    {
      cmd: "python -c \"import json; print(json.dumps({'ok': True}))\"",
      expected: "运行内联 Python 校验脚本",
    },
    {
      cmd: "python f:\\coop-code-release\\scripts\\verify-build.py --strict",
      expected: "执行脚本 verify-build.py",
    },
    {
      cmd: [
        "$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)",
        "Set-Location f:\\coop-code-release",
        "Get-ChildItem -Path f:\\coop-code-release\\dist | Select-Object Name, Length",
        "Get-FileHash f:\\coop-code-release\\dist\\app.js",
        "Get-Content package.json -TotalCount 10",
      ].join("\n"),
      expected: "列出目录文件 (dist)与计算文件哈希 (app.js) 等 3 条命令",
    },
    {
      cmd: "cd apps/web && ls -la src/chat && git diff --stat",
      expected: "列出目录文件 (src/chat)与检查仓库工作区变更",
    },
    {
      cmd: "Get-ChildItem",
      expected: "列出目录文件",
    },
    {
      cmd: "Get-Content -Encoding UTF8 README.md, package.json, tsconfig.json",
      expected: "读取 README.md 等 3 个文件",
    },
    {
      cmd: "cat apps/web/package.json",
      expected: "读取文件 package.json",
    },
    {
      cmd: "Unregister-ScheduledTask -TaskName OldJob -Confirm:$false",
      expected: "清理或核验计划任务",
    },
    {
      cmd: "vp test run apps/web/src/components/chat/commandDisplay.logic.test.ts",
      expected: "运行单元测试",
    },
    {
      cmd: "vp run typecheck",
      expected: "运行类型检查",
    },
    {
      cmd: "$OutputEncoding = [Text.UTF8Encoding]::new($false); rg --files apps/web",
      expected: "列出目录文件 (apps/web)",
    },
    {
      cmd: "git ls-tree -d --name-only HEAD apps/web/src",
      expected: "列出仓库目录文件 (apps/web/src)",
    },
    {
      cmd: "git ls-tree HEAD:apps/web/src/components/chat",
      expected: "列出仓库目录文件 (components/chat)",
    },
    {
      cmd: "git ls-tree --name-only HEAD",
      expected: "列出仓库目录文件",
    },
    {
      cmd: "git ls-files apps/web/src",
      expected: "列出仓库跟踪文件 (apps/web/src)",
    },
    {
      cmd: "git show HEAD:apps/web/package.json",
      expected: "查看指定版本文件 (web/package.json)",
    },
    {
      cmd: "git show c872779 -- path/to/file.ts",
      expected: "查看指定版本文件 (path/to/file.ts)",
    },
    {
      cmd: "git show --stat c872779123456",
      expected: "查看提交详情 (c872779)",
    },
    {
      cmd: "git log -n 10 --oneline",
      expected: "查看提交历史",
    },
    {
      cmd: "git branch --show-current",
      expected: "查看 Git 分支",
    },
    {
      cmd: "git rev-parse --short HEAD",
      expected: "查询 Git 版本引用",
    },
    {
      cmd: 'rg --files -g "*.tsx" apps/web/src',
      expected: "列出目录文件 (apps/web/src)",
    },
    {
      cmd: 'rg -n -i -g "*.ts" -C 2 "deriveCommandSummary" apps/web/src',
      expected: "检索代码关键字 (deriveCommandSu…)",
    },
    {
      cmd: 'Select-String -Path "apps/web/src/*.ts" -Pattern "unwrapShellCommand"',
      expected: "检索代码关键字 (unwrapShellComm…)",
    },
    {
      cmd: 'grep -rn "ClaudeCommandCard" apps/web/src',
      expected: "检索代码关键字 (ClaudeCommandCa…)",
    },
    {
      cmd: [
        "git ls-tree -d --name-only HEAD apps/web/src",
        'rg -n "deriveCommandSummary" apps/web/src',
        "git show HEAD:apps/web/package.json",
        "git status --short",
        "git log -n 5 --oneline",
      ].join("\n"),
      expected: "列出仓库目录文件 (apps/web/src) 等 5 条命令",
    },
    {
      cmd: [
        'Write-Output "=== inspect ==="',
        "git ls-tree HEAD:apps/web/src",
        'rg -n "ClaudeCommandCard" apps/web',
        "git show c872779 -- README.md",
        "git diff --stat",
      ].join(" ; "),
      expected: "列出仓库目录文件 (apps/web/src) 等 5 条命令",
    },
  ])("derives semantic summary: $expected", ({ cmd, expected }) => {
    const summary = deriveCommandSummary(cmd);
    expect(summary).toBe(expected);
    expect(Array.from(summary).length).toBeLessThanOrEqual(42);
  });
});

describe("tokenizeShellCode", () => {
  it("tokenizes shell and inline Python losslessly in a single pass and merges plain tokens", () => {
    const sample = [
      "# verify artifacts & <script>alert(1)</script>",
      "$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)",
      'Get-ChildItem -LiteralPath "f:\\coop-code-release\\dist" -Force | Where-Object { $_.Length -ne 0 }',
      '\'{0}\'\'s {1}\' -f $env:USERPROFILE, "say `"hi`" and \\"bye\\""',
      "@'",
      "from pathlib import Path",
      "def check():",
      '    print("ok")',
      "    return True",
      "'@ | python3 && git --no-pager status || vp",
    ].join("\n");

    const tokens = tokenizeShellCode(sample);
    expect(tokens.map((t) => t.value).join("")).toBe(sample);

    for (let i = 1; i < tokens.length; i += 1) {
      expect(tokens[i]?.type === "plain" && tokens[i - 1]?.type === "plain").toBe(false);
    }

    const byType = (type: string) => tokens.filter((t) => t.type === type).map((t) => t.value);
    expect(byType("comment")).toEqual(["# verify artifacts & <script>alert(1)</script>"]);
    expect(byType("type")).toEqual(["[Console]", "[Text.UTF8Encoding]"]);
    expect(byType("var")).toEqual(["$OutputEncoding", "$false", "$_", "$env:USERPROFILE"]);
    expect(byType("flag")).toEqual(["-LiteralPath", "-Force", "--no-pager"]);
    expect(byType("op")).toEqual(["::", "::", "|", "-ne", "-f", "|", "&&", "||"]);
    expect(byType("cmd")).toEqual([
      "Get-ChildItem",
      "Where-Object",
      "from",
      "import",
      "def",
      "print",
      "return",
      "python3",
      "git",
      "vp",
    ]);
  });

  it("preserves lossless reconstruction on empty strings and unclosed quotes", () => {
    expect(tokenizeShellCode("")).toEqual([]);
    const broken = "Write-Output '' 'C:\\Windows\\' 'unclosed";
    const tokens = tokenizeShellCode(broken);
    expect(tokens.map((t) => t.value).join("")).toBe(broken);
    expect(tokens.filter((t) => t.type === "str").map((t) => t.value)).toEqual([
      "''",
      "'C:\\Windows\\'",
    ]);
  });
});
describe("parseCleanStdout", () => {
  it("normalizes CRLF, strips dashed dividers, extracts aligned byte rows, and truncates footer ISO timestamp", () => {
    const rawStdout = [
      "",
      "   ----          ------   ",
      "f:\\coop-code-release\\README.md       512",
      "apps/web/dist/index.js             923443",
      "assets/demo video.mp4             1698693",
      "--------",
      "Verification passed with 0 errors.",
      "Checked 3 targets.",
      "2026-12-04T21:33:39.3518734+08:00",
      "",
    ].join("\r\n");

    const parsed = parseCleanStdout(rawStdout);
    expect(parsed).toEqual({
      alignedRows: [
        { path: "f:\\coop-code-release\\README.md", rawBytes: 512, humanSize: "512 B" },
        { path: "apps/web/dist/index.js", rawBytes: 923443, humanSize: "901.8 KB" },
        { path: "assets/demo video.mp4", rawBytes: 1698693, humanSize: "1.62 MB" },
      ],
      restText: "Verification passed with 0 errors.\nChecked 3 targets.",
      footerTimestamp: "2026-12-04T21:33:39.351+08:00",
    });
  });

  it("handles Z-terminated timestamps and omits footerTimestamp when absent", () => {
    expect(parseCleanStdout("Done\n2026-12-05T06:21:30.987654Z\n")).toEqual({
      alignedRows: [],
      restText: "Done",
      footerTimestamp: "2026-12-05T06:21:30.987Z",
    });

    expect(parseCleanStdout("\n  Plain output line  \n")).toEqual({
      alignedRows: [],
      restText: "  Plain output line  ",
    });
  });
});
