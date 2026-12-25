export type SkillInlineToken =
  | { readonly type: "text"; readonly text: string }
  | { readonly type: "code"; readonly text: string }
  | { readonly type: "bold"; readonly text: string }
  | { readonly type: "italic"; readonly text: string }
  | { readonly type: "link"; readonly label: string; readonly href: string };

export type SkillMarkdownBlock =
  | { readonly type: "heading"; readonly level: 1 | 2 | 3; readonly text: string }
  | { readonly type: "code"; readonly language: string; readonly content: string }
  | { readonly type: "list"; readonly ordered: boolean; readonly items: readonly string[] }
  | { readonly type: "blockquote"; readonly lines: readonly string[] }
  | { readonly type: "hr" }
  | { readonly type: "paragraph"; readonly text: string };

function isSafeSkillUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl.trim());
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

const INLINE_TOKEN_RE =
  /`([^`\n]+)`|\*\*([^*\n]+)\*\*|\*([^*\n]+)\*|\[([^\]\n]+)\]\(((?:[^()\s]+|\([^()\s]*\))+)\)/g;

export function parseInlineTokens(text: string): readonly SkillInlineToken[] {
  if (!text) return [];
  const tokens: SkillInlineToken[] = [];
  let cursor = 0;

  for (const match of text.matchAll(INLINE_TOKEN_RE)) {
    const index = match.index ?? 0;
    if (index > cursor) {
      tokens.push({ type: "text", text: text.slice(cursor, index) });
    }
    const [full, code, bold, italic, linkLabel, linkHref] = match;
    if (code !== undefined) {
      tokens.push({ type: "code", text: code });
    } else if (bold !== undefined) {
      tokens.push({ type: "bold", text: bold });
    } else if (italic !== undefined) {
      tokens.push({ type: "italic", text: italic });
    } else if (linkLabel !== undefined && linkHref !== undefined) {
      if (isSafeSkillUrl(linkHref)) {
        tokens.push({ type: "link", label: linkLabel, href: linkHref.trim() });
      } else {
        tokens.push({ type: "text", text: linkLabel });
      }
    } else {
      tokens.push({ type: "text", text: full });
    }
    cursor = index + full.length;
  }

  if (cursor < text.length) {
    tokens.push({ type: "text", text: text.slice(cursor) });
  }
  return tokens;
}

const HR_RE = /^(?:-[ \t]*){3,}$|^(?:\*[ \t]*){3,}$|^(?:_[ \t]*){3,}$/;
const UNORDERED_ITEM_RE = /^[ \t]*[-*+][ \t]+(.*)$/;
const ORDERED_ITEM_RE = /^[ \t]*\d+\.[ \t]+(.*)$/;
const HEADING_RE = /^(#{1,6})[ \t]+(.+?)[ \t]*#*$/;
const FENCE_RE = /^```([A-Za-z0-9_+-]*)[ \t]*$/;

function isBlockBoundary(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed) return true;
  return (
    FENCE_RE.test(trimmed) ||
    HEADING_RE.test(trimmed) ||
    HR_RE.test(trimmed) ||
    trimmed.startsWith(">") ||
    UNORDERED_ITEM_RE.test(line) ||
    ORDERED_ITEM_RE.test(line)
  );
}

export function parseSkillMarkdownBlocks(markdown: string): readonly SkillMarkdownBlock[] {
  const lines = markdown.replace(/\r\n/g, "\n").split("\n");
  const blocks: SkillMarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const rawLine = lines[i] ?? "";
    const trimmed = rawLine.trim();
    if (!trimmed) {
      i += 1;
      continue;
    }

    const fenceMatch = FENCE_RE.exec(trimmed);
    if (fenceMatch) {
      const language = (fenceMatch[1] ?? "").trim();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !(lines[i] ?? "").trim().startsWith("```")) {
        codeLines.push(lines[i] ?? "");
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push({ type: "code", language, content: codeLines.join("\n") });
      continue;
    }

    const headingMatch = HEADING_RE.exec(trimmed);
    if (headingMatch) {
      const hashes = headingMatch[1] ?? "#";
      const level = (hashes.length >= 3 ? 3 : hashes.length) as 1 | 2 | 3;
      blocks.push({ type: "heading", level, text: (headingMatch[2] ?? "").trim() });
      i += 1;
      continue;
    }

    if (HR_RE.test(trimmed)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    if (trimmed.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && (lines[i] ?? "").trim().startsWith(">")) {
        quoteLines.push((lines[i] ?? "").trim().replace(/^>[ \t]?/, ""));
        i += 1;
      }
      blocks.push({ type: "blockquote", lines: quoteLines });
      continue;
    }

    const unorderedMatch = UNORDERED_ITEM_RE.exec(rawLine);
    if (unorderedMatch) {
      const items: string[] = [];
      while (i < lines.length) {
        const m = UNORDERED_ITEM_RE.exec(lines[i] ?? "");
        if (!m) break;
        items.push((m[1] ?? "").trim());
        i += 1;
      }
      blocks.push({ type: "list", ordered: false, items });
      continue;
    }

    const orderedMatch = ORDERED_ITEM_RE.exec(rawLine);
    if (orderedMatch) {
      const items: string[] = [];
      while (i < lines.length) {
        const m = ORDERED_ITEM_RE.exec(lines[i] ?? "");
        if (!m) break;
        items.push((m[1] ?? "").trim());
        i += 1;
      }
      blocks.push({ type: "list", ordered: true, items });
      continue;
    }

    const paraLines: string[] = [];
    while (i < lines.length && !isBlockBoundary(lines[i] ?? "")) {
      paraLines.push((lines[i] ?? "").trim());
      i += 1;
    }
    if (paraLines.length > 0) {
      blocks.push({ type: "paragraph", text: paraLines.join(" ") });
    }
  }

  return blocks;
}
