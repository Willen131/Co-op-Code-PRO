import { T, useGT, useMessages, Var } from "gt-react";
import { useState } from "react";

import { Button } from "~/components/ui/button";

import { describePreviewError } from "./errorCodeMessages";

interface Props {
  url: string;
  code: number;
  description: string;
  onReload: () => void;
  move?: { readonly label: string; readonly onMove: () => void };
}

export function PreviewFileNotShown({
  url,
  fileName,
  downloadUrl,
  onOpen,
}: {
  url: string;
  fileName: string;
  downloadUrl: string | null;
  onOpen: () => void;
}) {
  const host = safeHost(url) ?? url;
  return (
    <div className="scrollbar-gutter-both relative flex h-full min-h-0 w-full overflow-y-auto bg-canvas">
      <div className="mx-auto flex w-full max-w-xl flex-1 animate-surface-in flex-col px-8 py-12 sm:py-16">
        <ErrorIcon className="mb-5 size-10 text-text-faint" />
        <h1 className="mb-2 text-lg font-semibold leading-tight text-balance text-text-primary">
          <T>This file can&rsquo;t be shown here</T>
        </h1>
        <p className="text-sm leading-relaxed text-text-secondary">
          <T>
            <span className="font-medium text-text-primary">
              <Var>{fileName}</Var>
            </span>{" "}
            from <Var>{host}</Var> was downloaded instead.
          </T>
        </p>
        <div className="mt-auto flex items-center gap-2 pt-8">
          <div className="flex-1" />
          <Button type="button" variant="outline" size="sm" onClick={onOpen}>
            <T>Open in browser</T>
          </Button>
          {downloadUrl ? (
            <Button
              type="button"
              variant="cta"
              size="sm"
              render={<a href={downloadUrl} download={fileName} />}
            >
              <T context="verb">Download</T>
            </Button>
          ) : null}
        </div>
      </div>
    </div>
  );
}

export function PreviewUnreachable({ url, code, description, onReload, move }: Props) {
  const gt = useGT();
  const m = useMessages();
  const [showDetails, setShowDetails] = useState(false);
  const host = safeHost(url) ?? url;
  const friendly = describePreviewError(description, m);
  const errorLabel = description.length > 0 ? description : `ERR_${Math.abs(code) || "FAILED"}`;

  return (
    <div className="scrollbar-gutter-both relative flex h-full min-h-0 w-full overflow-y-auto bg-canvas">
      <div className="mx-auto flex w-full max-w-xl flex-1 animate-surface-in flex-col px-8 py-12 sm:py-16">
        <ErrorIcon className="mb-5 size-10 text-text-faint" />
        <h1 className="mb-2 text-lg font-semibold leading-tight text-balance text-text-primary">
          <T>This site can&rsquo;t be reached</T>
        </h1>
        <p className="text-sm leading-relaxed text-text-secondary">
          <T>
            <span className="font-medium text-text-primary">
              <Var>{host}</Var>
            </span>
            : <Var>{friendly}</Var>.
          </T>
        </p>

        {showDetails ? (
          <div className="mt-6 rounded-xl bg-tray p-4 text-sm">
            <p className="mb-2 font-medium text-text-primary">
              <T>Try:</T>
            </p>
            <ul className="list-disc space-y-1 pl-5 text-text-secondary">
              <li>
                <T>Checking your connection</T>
              </li>
              <li>
                <T>Confirming the dev server is running</T>
              </li>
              {move ? (
                <li>
                  <T>Opening it in the environment&rsquo;s browser, which reaches its network</T>
                </li>
              ) : null}
              <li>
                <T>Checking the proxy and the firewall</T>
              </li>
            </ul>
          </div>
        ) : null}

        <div className="mt-6 font-mono text-xs text-text-muted">{errorLabel}</div>

        <div className="mt-auto flex items-center gap-2 pt-8">
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => setShowDetails((value) => !value)}
          >
            {showDetails ? gt("Hide details") : gt("Details")}
          </Button>
          <div className="flex-1" />
          {move ? (
            <Button type="button" variant="outline" size="sm" onClick={move.onMove}>
              {move.label}
            </Button>
          ) : null}
          <Button type="button" variant="cta" size="sm" onClick={onReload}>
            <T>Reload</T>
          </Button>
        </div>
      </div>
    </div>
  );
}

function ErrorIcon({ className }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 64 64"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.5"
      className={className}
    >
      <path d="M16 12 L48 12 L48 52 L16 52 Z" />
      <path d="M22 22 L42 22 M22 30 L36 30 M22 38 L40 38" strokeLinecap="round" />
      <path d="M52 8 L12 56" strokeLinecap="round" />
    </svg>
  );
}

function safeHost(url: string): string | null {
  try {
    return new URL(url).host;
  } catch {
    return null;
  }
}
