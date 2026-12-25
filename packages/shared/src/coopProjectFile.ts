import * as Exit from "effect/Exit";
import * as Schema from "effect/Schema";

import { CoopProjectFile } from "@coop-code/contracts";

import { fromLenientJson } from "./schemaJson.ts";

export const CoopProjectFileFromJson = fromLenientJson(CoopProjectFile);

const decodeCoopProjectFile = Schema.decodeExit(CoopProjectFileFromJson);

export function parseCoopProjectFile(contents: string): CoopProjectFile | null {
  const decoded = decodeCoopProjectFile(contents);
  return Exit.isSuccess(decoded) ? decoded.value : null;
}
