import { describe, expect, it } from "vite-plus/test";
import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import { AssetCreateUrlResult, AttachmentCreateUploadUrlResult } from "./assets.ts";
import { AuthOrchestrationReadScope, AuthSettingsWriteScope } from "./auth.ts";
import { CLIENT_GUARDED_RPC_SCOPES, pairedPhoneRpcScope } from "./clientRpcPermissions.ts";
import { ORCHESTRATION_V2_WS_METHODS } from "./orchestrationV2.ts";
import { WS_METHODS, WsRpcGroup } from "./rpc.ts";
import { WorktreeSetupStreamEvent } from "./worktreeSetup.ts";

describe("WebSocket RPC contracts", () => {
  it("accepts setup labels and preserves terminal information from older servers", () => {
    const rpc = WsRpcGroup.requests.get(WS_METHODS.subscribeWorktreeSetup);
    if (!rpc) throw new Error("Missing worktree setup subscription");
    const decode = Schema.decodeUnknownSync(WorktreeSetupStreamEvent);
    expect(decode(null)).toBeNull();
    for (const setupScript of [
      null,
      "Dependencies",
      { name: "Install", command: "install", terminalId: "setup-1" },
    ]) {
      const snapshot = {
        threadId: "t1",
        phase: "running",
        startedAt: "2026-12-27T00:00:00.000Z",
        endedAt: null,
        branch: "feature",
        baseRef: "main",
        worktreePath: "/temp/worktrees/feature",
        setupScript,
        stages: [],
        error: null,
        sequence: 3,
      };
      expect(decode(snapshot)).toEqual(snapshot);
    }
  });

  it("preserves the cleanup preview flag on the wire and accepts legacy requests", () => {
    const rpc = WsRpcGroup.requests.get(WS_METHODS.serverRunStorageCleanup);
    if (!rpc) throw new Error("Missing storage cleanup RPC");
    const decode = Schema.decodeUnknownSync(rpc.payloadSchema);
    const encode = Schema.encodeSync(rpc.payloadSchema);
    for (const input of [{}, { dryRun: true }, { dryRun: false }]) {
      expect(encode(decode(input))).toEqual(input);
    }
    expect(() => decode({ dryRun: "true" })).toThrow();
  });

  it("round-trips calibration resets and read-only provider skills through registered codecs", () => {
    const instanceId = "codex";
    const list = { instanceId, cwd: "/project" };
    const detail = { ...list, skillPath: "/skills/review/SKILL.md" };
    const relativePath = "references/guide.md";
    const skill = { name: "review", enabled: false, manageable: true, updatedAtMs: null };
    const cases = [
      [
        WS_METHODS.providerResetContextCalibration,
        { instanceId, modelId: "gpt" },
        { clearedCount: 0 },
      ],
      [
        WS_METHODS.providerSkillsList,
        list,
        {
          skills: [
            {
              ...skill,
              key: "review",
              path: detail.skillPath,
              scope: "user",
              canToggle: true,
              canTrash: false,
              canReveal: true,
              disabledReason: "disabled",
            },
          ],
        },
      ],
      [
        WS_METHODS.providerSkillsDetail,
        detail,
        {
          ...skill,
          agentId: instanceId,
          description: "",
          rawContent: "# Review",
          bodyMarkdown: "# Review",
          skillPath: detail.skillPath,
          skillDirPath: "/skills/review",
          bundledFiles: [relativePath],
          scopeLabel: "User",
        },
      ],
      [
        WS_METHODS.providerSkillsReadBundledFile,
        { ...detail, relativePath },
        { relativePath, content: "hello", truncated: false, byteLength: 5 },
      ],
    ] as const;
    for (const [tag, payload, result] of cases) {
      const rpc = WsRpcGroup.requests.get(tag);
      if (!rpc) throw new Error(`Missing RPC ${tag}`);
      const decodePayload = Schema.decodeSync(rpc.payloadSchema);
      const encodePayload = Schema.encodeSync(rpc.payloadSchema);
      const decodeResult = Schema.decodeSync(rpc.successSchema);
      const encodeResult = Schema.encodeSync(rpc.successSchema);
      expect(encodePayload(decodePayload(payload))).toEqual(payload);
      expect(encodeResult(decodeResult(result))).toEqual(result);
      expect(() => decodePayload({ ...payload, instanceId: "" })).toThrow();
      if (tag === WS_METHODS.providerResetContextCalibration) {
        expect(CLIENT_GUARDED_RPC_SCOPES[tag]).toBe(AuthSettingsWriteScope);
        expect(() => decodeResult({ clearedCount: -1 })).toThrow();
      } else {
        expect(CLIENT_GUARDED_RPC_SCOPES[tag]).toBe(AuthOrchestrationReadScope);
        expect(pairedPhoneRpcScope(tag)).toBe(
          tag === WS_METHODS.providerSkillsList ? AuthOrchestrationReadScope : undefined,
        );
        const error = {
          _tag: "ProviderSkillsError",
          reason: "invalid_path",
          message: "Invalid path",
        };
        const decodeError = Schema.decodeUnknownSync(rpc.errorSchema);
        const encodeError = Schema.encodeSync(rpc.errorSchema);
        expect(encodeError(decodeError(error))).toEqual(error);
      }
    }
  });

  it("guards each phone override at the client boundary", () => {
    for (const method of WsRpcGroup.requests.keys()) {
      if (pairedPhoneRpcScope(method)) {
        expect(Object.hasOwn(CLIENT_GUARDED_RPC_SCOPES, method), method).toBe(true);
      }
    }
  });

  it("only accepts asset and upload URLs on their own server routes", () => {
    const decodeAsset = Schema.decodeUnknownExit(AssetCreateUrlResult);
    const decodeUpload = Schema.decodeUnknownExit(AttachmentCreateUploadUrlResult);
    const expiresAt = 10_000;

    expect(
      Exit.isSuccess(
        decodeAsset({ relativeUrl: "/api/assets/token.sig/my%20file.png", expiresAt }),
      ),
    ).toBe(true);
    expect(
      Exit.isSuccess(
        decodeUpload({
          relativeUrl: "/api/attachments/upload/token.sig",
          expiresAt,
          attachmentId: "attachment",
        }),
      ),
    ).toBe(true);

    for (const relativeUrl of [
      "data:text/plain,hello",
      "file:///tmp/document",
      "https://other.example/document",
      "//other.example/document",
      "/api/assets/token/../../../other",
    ]) {
      expect(Exit.isFailure(decodeAsset({ relativeUrl, expiresAt }))).toBe(true);
      expect(
        Exit.isFailure(decodeUpload({ relativeUrl, expiresAt, attachmentId: "attachment" })),
      ).toBe(true);
    }
  });

  it("rejects server-internal commands sent to dispatchCommand", () => {
    const dispatchCommand = WsRpcGroup.requests.get(ORCHESTRATION_V2_WS_METHODS.dispatchCommand);
    if (dispatchCommand === undefined) throw new Error("dispatchCommand is not registered");
    const decode = Schema.decodeUnknownExit(dispatchCommand.payloadSchema);

    expect(
      Exit.isFailure(
        decode({
          type: "checkpoint.rollback.fail",
          commandId: "forged-rollback-failure",
          threadId: "thread-1",
          requestId: "rollback-1",
          message: "Forged failure.",
        }),
      ),
    ).toBe(true);
    expect(
      Exit.isSuccess(
        decode({
          type: "checkpoint.rollback",
          commandId: "rollback-1",
          threadId: "thread-1",
          scopeId: "scope-1",
          checkpointId: "checkpoint-1",
        }),
      ),
    ).toBe(true);
  });
});
