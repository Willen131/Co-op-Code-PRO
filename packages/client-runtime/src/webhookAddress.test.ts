import { expect, it } from "@effect/vitest";
import { webhookAddress } from "./webhookAddress.ts";

it("offers the direct local addresses accepted by the webhook listener", () => {
  const endpoint = { path: "/api/hooks/task/token", url: null, hasSecret: true };
  for (const origin of ["http://127.0.0.1:43773", "http://[::1]:43773", "https://localhost"]) {
    expect(webhookAddress(endpoint, origin)).toEqual({
      address: origin + endpoint.path,
      copyable: true,
      note: null,
    });
  }
  for (const origin of [null, "http://127.0.0.2:43773", "https://remote.example", "file:///app"]) {
    expect(webhookAddress(endpoint, origin)).toMatchObject({
      address: endpoint.path,
      copyable: false,
    });
  }
});
