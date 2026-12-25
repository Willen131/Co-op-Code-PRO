export type ShellLabel =
  | "PowerShell"
  | "PowerShell · Python"
  | "Bash"
  | "CMD"
  | "Python"
  | "Terminal";

export interface UnwrappedCommand {
  readonly shellLabel: ShellLabel;
  readonly cleanCode: string;
}

export type CodeTokenType = "cmd" | "flag" | "str" | "var" | "type" | "op" | "comment" | "plain";

export interface CodeToken {
  readonly type: CodeTokenType;
  readonly value: string;
}

export interface AlignedStdoutRow {
  readonly path: string;
  readonly rawBytes: number;
  readonly humanSize: string;
}

export interface ParsedStdout {
  readonly alignedRows: Array<AlignedStdoutRow>;
  readonly restText: string;
  readonly footerTimestamp?: string | undefined;
}
