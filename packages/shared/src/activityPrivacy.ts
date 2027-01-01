export function containsActivityCredential(text: string) {
  return (
    /-----(?:BEGIN|END) (?:[A-Z0-9]+ )*PRIVATE KEY-----|\bBearer\s+[\w./+~-]+|\b(?:sk-|gh[pousr]_|github_pat_|glpat-|xox[baprs]-|AIza|AKIA|ASIA|eyJ)[\w-]*/i.test(
      text,
    ) ||
    /(?:(?:api|private)[ _-]?key|token|password|secret|authorization|cookie)["']?\s*[:=]\s*\S|--(?:api[_-]?key|token|password|secret)\s+\S|:\/\/[^/\s]+:[^/\s]+@/i.test(
      text,
    )
  );
}
