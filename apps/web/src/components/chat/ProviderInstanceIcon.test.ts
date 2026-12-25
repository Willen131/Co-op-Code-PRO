import { ProviderDriverKind } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  resolveProviderInstanceAcpRegistryIconUrl,
  resolveProviderInstanceBundledAcpIcon,
} from "./ProviderInstanceIcon";

describe("resolveProviderInstanceAcpRegistryIconUrl", () => {
  it("uses allowlisted catalog metadata and rejects untrusted overrides", () => {
    expect(
      resolveProviderInstanceAcpRegistryIconUrl({
        driverKind: ProviderDriverKind.make("acpRegistry"),
        agentId: "kilo",
        iconUrl: "https://cdn.agentclientprotocol.com/registry/icons/kilo.svg",
      }),
    ).toBe("https://cdn.agentclientprotocol.com/registry/icons/kilo.svg");
    expect(
      resolveProviderInstanceAcpRegistryIconUrl({
        driverKind: ProviderDriverKind.make("acpRegistry"),
        agentId: "generic-agent",
        iconUrl: "https://example.com/not-official.svg",
      }),
    ).toBe("https://cdn.agentclientprotocol.com/registry/v1/latest/generic-agent.svg");
  });

  it("uses bundled vector icons for supplemental ACP presets instead of nonexistent CDN URLs", () => {
    for (const agentId of ["deepseek-harness", "zcode", "hermes"]) {
      expect(
        resolveProviderInstanceBundledAcpIcon({
          driverKind: ProviderDriverKind.make("acpRegistry"),
          agentId,
        })?.paths.length,
      ).toBeGreaterThan(0);
      expect(
        resolveProviderInstanceAcpRegistryIconUrl({
          driverKind: ProviderDriverKind.make("acpRegistry"),
          agentId,
        }),
      ).toBeNull();
    }

    expect(
      resolveProviderInstanceBundledAcpIcon({
        driverKind: ProviderDriverKind.make("acpRegistry"),
        agentId: "kimi-code",
      }),
    ).toBeNull();
  });
});
