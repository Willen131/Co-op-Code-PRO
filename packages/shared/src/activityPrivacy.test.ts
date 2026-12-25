import { expect, it } from "vite-plus/test";
import { containsActivityCredential } from "./activityPrivacy.ts";

it.each([
  "fixture data\n-----END OPENSSH PRIVATE KEY-----",
  '{"private_key":"fixture-value"}',
  "API key: fixture-value",
  "Authorization: Bearer fixture-value",
  "-----BEGIN ENCRYPTED PRIVATE KEY-----\nfixture data",
])("withholds activity containing credential material: %s", (output) => {
  expect(containsActivityCredential(output)).toBe(true);
});

it.each(["API key rotation completed", "-----END PUBLIC KEY-----", "15 tests passed"])(
  "keeps ordinary activity visible: %s",
  (output) => {
    expect(containsActivityCredential(output)).toBe(false);
  },
);
