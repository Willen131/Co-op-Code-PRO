import type { ProviderDriverKind } from "@coop-code/contracts";
import { resolveModelShortName } from "@coop-code/client-runtime/provider-clients";

export type ModelEsque = {
  slug: string;
  name: string;
  shortName?: string | undefined;
  subProvider?: string | undefined;
  aliases?: ReadonlyArray<string> | undefined;
  isDefault?: boolean | undefined;
  badge?: "new" | undefined;
  isLegacy?: boolean | undefined;
  isUnavailable?: boolean | undefined;
};

const WHITESPACE_RE = /\s/;

function isWhitespaceAt(value: string, index: number): boolean {
  const code = value.charCodeAt(index);
  return (
    code === 32 ||
    code === 9 ||
    code === 10 ||
    code === 13 ||
    code === 12 ||
    code === 11 ||
    (code > 127 && WHITESPACE_RE.test(value[index]!))
  );
}

function isQualifierSeparator(code: number): boolean {
  return code === 46 || code === 58 || code === 47 || code === 45;
}

function stripLeadingQualifier(value: string, qualifier: string | null | undefined): string {
  const trimmedQualifier = qualifier?.trim();
  if (!trimmedQualifier || value.length <= trimmedQualifier.length) {
    return value;
  }
  if (value.slice(0, trimmedQualifier.length).toLowerCase() !== trimmedQualifier.toLowerCase()) {
    return value;
  }
  let pos = trimmedQualifier.length;
  const wsStart = pos;
  while (pos < value.length && isWhitespaceAt(value, pos)) {
    pos += 1;
  }
  if (pos < value.length && isQualifierSeparator(value.charCodeAt(pos))) {
    pos += 1;
  } else if (pos === wsStart) {
    return value;
  }
  return value.slice(pos).trim() || value;
}

export function getDisplayModelName(
  model: ModelEsque,
  options?: { preferShortName?: boolean },
): string {
  const name = options?.preferShortName && model.shortName ? model.shortName : model.name;
  return stripLeadingQualifier(name, model.subProvider);
}

export function getTriggerDisplayModelName(
  model: ModelEsque,
  driverKind: ProviderDriverKind | null | undefined,
): string {
  const shortName = resolveModelShortName(model, driverKind);
  return getDisplayModelName({ ...model, shortName }, { preferShortName: true });
}
