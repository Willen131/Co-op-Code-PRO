import { describe, expect, it } from "vite-plus/test";

import {
  detectPrewarmToolGroupsFromPrompt,
  hasVisualContextRecords,
  mergePrewarmToolGroups,
} from "./mcpToolPrewarm.ts";

describe("detectPrewarmToolGroupsFromPrompt", () => {
  it("detects Chinese and English browser and preview intents", () => {
    expect(
      detectPrewarmToolGroupsFromPrompt("请打开内置浏览器访问 http://localhost:3000 并截图"),
    ).toEqual(["browser", "preview"]);
    expect(
      detectPrewarmToolGroupsFromPrompt("Open the preview browser and inspect localhost:5173"),
    ).toEqual(["browser", "preview"]);
    expect(detectPrewarmToolGroupsFromPrompt("帮我刷新一下前端页面看看渲染效果")).toEqual([
      "browser",
      "preview",
    ]);
    expect(
      detectPrewarmToolGroupsFromPrompt("用内置浏览器打开 https://example.com 看看页面标题是什么"),
    ).toEqual(["browser", "preview"]);
    expect(detectPrewarmToolGroupsFromPrompt("看看网页是什么样子")).toEqual(["browser", "preview"]);
    expect(
      detectPrewarmToolGroupsFromPrompt("打开 https://example.com 看看网页是什么样子"),
    ).toEqual(["browser", "preview"]);
  });

  it("detects single-clause and cross-clause external URL visual intents and screenshot variants", () => {
    expect(
      detectPrewarmToolGroupsFromPrompt("帮我访问 https://example.com 截张图看看排版"),
    ).toEqual(["browser", "preview"]);
    expect(
      detectPrewarmToolGroupsFromPrompt("帮我访问 https://example.com，截个图检查布局"),
    ).toEqual(["browser", "preview"]);
    expect(detectPrewarmToolGroupsFromPrompt("进入 https://example.com，截一张图")).toEqual([
      "browser",
      "preview",
    ]);
    expect(
      detectPrewarmToolGroupsFromPrompt(
        "Open https://example.com, take a screenshot and inspect the layout",
      ),
    ).toEqual(["browser", "preview"]);
    expect(
      detectPrewarmToolGroupsFromPrompt("请参考 https://example.com/docs 重构这个解析函数"),
    ).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt("打开 https://example.com/api.json 帮我解析一下 JSON 结构"),
    ).toEqual([]);
  });

  it("strips fenced code blocks, inline code, and blockquotes before matching", () => {
    expect(
      detectPrewarmToolGroupsFromPrompt(
        "```ts\n// open the browser at http://localhost:3000\n```\n重构一下参数校验逻辑",
      ),
    ).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt(
        "请清理 `打开内置浏览器访问 http://localhost:3000` 这段注释",
      ),
    ).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt("> 请打开浏览器预览 http://localhost:3000\n只修改后端接口"),
    ).toEqual([]);
  });

  it("ignores negated browser and preview clauses", () => {
    expect(detectPrewarmToolGroupsFromPrompt("不要打开浏览器，直接改代码")).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("不用预览页面，直接提交补丁")).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("不用内置浏览器查看，只看源码")).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt(
        "Don't open the browser or preview page, edit the test only",
      ),
    ).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt("不要打开 https://example.com，只帮我看看源码"),
    ).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt("打开 https://example.com，不要截张图，只读接口文档"),
    ).toEqual([]);
  });

  it("ignores conceptual browser and compatibility questions", () => {
    expect(detectPrewarmToolGroupsFromPrompt("浏览器兼容性怎么写")).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("看一下浏览器兼容性怎么写")).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("解释一下浏览器渲染流程")).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("浏览器是什么")).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("Explain how browser compatibility works")).toEqual(
      [],
    );
  });

  it("detects device intents and ignores negated or conceptual device mentions", () => {
    expect(detectPrewarmToolGroupsFromPrompt("启动 iOS 模拟器并截图检查登录页")).toEqual([
      "devices",
    ]);
    expect(detectPrewarmToolGroupsFromPrompt("启动 iOS 模拟器截张图")).toEqual(["devices"]);
    expect(
      detectPrewarmToolGroupsFromPrompt("Boot the Android emulator and inspect the home screen"),
    ).toEqual(["devices"]);
    expect(
      detectPrewarmToolGroupsFromPrompt(
        "打开浏览器预览 http://localhost:3000，并启动 iOS 模拟器截图",
      ),
    ).toEqual(["browser", "preview", "devices"]);
    expect(detectPrewarmToolGroupsFromPrompt("不要启动模拟器，直接跑单测")).toEqual([]);
    expect(
      detectPrewarmToolGroupsFromPrompt("Don't launch the iOS simulator, just update the config"),
    ).toEqual([]);
    expect(detectPrewarmToolGroupsFromPrompt("解释一下模拟器原理是什么")).toEqual([]);
  });
});

describe("hasVisualContextRecords & mergePrewarmToolGroups", () => {
  it("recognizes visual context records and merges groups in canonical order", () => {
    expect(hasVisualContextRecords(undefined)).toBe(false);
    expect(hasVisualContextRecords([{ kind: "file" }])).toBe(false);
    expect(hasVisualContextRecords([{ kind: "element" }])).toBe(true);
    expect(hasVisualContextRecords([{ kind: "preview-annotation" }])).toBe(true);
    expect(mergePrewarmToolGroups(["devices"], ["preview", "browser"], ["devices"])).toEqual([
      "browser",
      "preview",
      "devices",
    ]);
  });
});
