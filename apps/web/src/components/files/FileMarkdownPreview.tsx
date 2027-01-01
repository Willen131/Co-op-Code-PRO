import type { ScopedThreadRef } from "@coop-code/contracts";

import ChatMarkdown from "~/components/ChatMarkdown";
import { resolvePathLinkTarget } from "@coop-code/shared/fileLinks";
import { maskMarkdownFrontmatter } from "@coop-code/shared/markdownFrontmatter";

export function FileMarkdownPreview(props: {
  readonly cwd: string;
  readonly relativePath: string;
  readonly text: string;
  readonly threadRef: ScopedThreadRef;
  readonly workspaceMutationId: string | null;
  readonly onTaskListChange?:
    | ((input: { readonly markerOffset: number; readonly checked: boolean }) => void)
    | undefined;
}) {
  const lastSeparator = Math.max(
    props.relativePath.lastIndexOf("/"),
    props.relativePath.lastIndexOf("\\"),
  );
  const rawParent = lastSeparator >= 0 ? props.relativePath.slice(0, lastSeparator) : null;
  const normalizedParent =
    rawParent !== null && /^[A-Za-z]:$/.test(rawParent) ? `${rawParent}\\` : rawParent;
  const imageBaseDir =
    normalizedParent !== null ? resolvePathLinkTarget(normalizedParent, props.cwd) : props.cwd;

  return (
    <ChatMarkdown
      text={maskMarkdownFrontmatter(props.text)}
      cwd={props.cwd}
      imageBaseDir={imageBaseDir}
      threadRef={props.threadRef}
      workspaceMutationId={props.workspaceMutationId}
      className="mx-auto max-w-4xl px-6 py-5"
      onTaskListChange={props.onTaskListChange}
    />
  );
}
