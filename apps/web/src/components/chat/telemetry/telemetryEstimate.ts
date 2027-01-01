const MAX_ESTIMATE_CHARS = 400_000;

export interface TextCharStats {
  asciiChars: number;
  nonAsciiChars: number;
}

export function createTextCharStats(): TextCharStats {
  return { asciiChars: 0, nonAsciiChars: 0 };
}

function addStringChars(text: string, acc: TextCharStats): void {
  const remaining = MAX_ESTIMATE_CHARS - (acc.asciiChars + acc.nonAsciiChars);
  if (remaining <= 0) return;
  let scanned = 0;
  for (let i = 0; i < text.length && scanned < remaining; i += 1) {
    const code = text.charCodeAt(i);
    if (code <= 0x7f) {
      acc.asciiChars += 1;
    } else {
      if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
        const next = text.charCodeAt(i + 1);
        if (next >= 0xdc00 && next <= 0xdfff) i += 1;
      }
      acc.nonAsciiChars += 1;
    }
    scanned += 1;
  }
}

function collectValueTextStats(value: unknown, acc: TextCharStats, depth: number): void {
  if (value == null || depth > 3) return;
  if (acc.asciiChars + acc.nonAsciiChars >= MAX_ESTIMATE_CHARS) return;
  if (typeof value === "string") {
    addStringChars(value, acc);
    return;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    const len = Math.min(
      String(value).length,
      MAX_ESTIMATE_CHARS - (acc.asciiChars + acc.nonAsciiChars),
    );
    acc.asciiChars += Math.max(0, len);
    return;
  }
  if (Array.isArray(value)) {
    for (const entry of value) {
      collectValueTextStats(entry, acc, depth + 1);
      if (acc.asciiChars + acc.nonAsciiChars >= MAX_ESTIMATE_CHARS) return;
    }
    return;
  }
  if (typeof value === "object") {
    for (const entry of Object.values(value)) {
      collectValueTextStats(entry, acc, depth + 1);
      if (acc.asciiChars + acc.nonAsciiChars >= MAX_ESTIMATE_CHARS) return;
    }
  }
}

export function estimateValueTextStats(value: unknown): TextCharStats {
  const acc = createTextCharStats();
  collectValueTextStats(value, acc, 0);
  return acc;
}

export function addTextCharStats(target: TextCharStats, delta: TextCharStats): void {
  target.asciiChars += delta.asciiChars;
  target.nonAsciiChars += delta.nonAsciiChars;
}

export function estimateTokensFromTextStats(stats: TextCharStats): number {
  if (stats.asciiChars <= 0 && stats.nonAsciiChars <= 0) return 0;
  return Math.max(1, Math.round(stats.asciiChars / 4 + stats.nonAsciiChars / 1.5));
}

export function estimateTokensForValues(...values: readonly unknown[]): number {
  const acc = createTextCharStats();
  for (const value of values) {
    collectValueTextStats(value, acc, 0);
  }
  return estimateTokensFromTextStats(acc);
}
