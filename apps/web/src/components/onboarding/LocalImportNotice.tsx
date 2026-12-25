import { AuthOrchestrationOperateScope, type EnvironmentId } from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { Link } from "@tanstack/react-router";
import { TerminalIcon, ChevronRightIcon, XIcon } from "lucide-react";
import { IMPORT_SOURCE_NAMES } from "../../onboarding/importSourceNames";
import { useGT } from "gt-react";
import { useLocalStorage } from "../../hooks/useLocalStorage";
import { useProjectScans } from "../../onboarding/useProjectScans";
import { usePrimaryEnvironmentId } from "../../state/environments";
import { useEnvironmentScope } from "../../state/session";
import { Button } from "../ui/button";

export function LocalImportNotice() {
  const id = usePrimaryEnvironmentId();
  const canImport = useEnvironmentScope(id, AuthOrchestrationOperateScope);
  return id && canImport ? <Notice key={id} id={id} /> : null;
}

function Notice({ id }: { id: EnvironmentId }) {
  const gt = useGT();
  const [dismissed, dismiss] = useLocalStorage(`coop.import-notice:${id}`, false, Schema.Boolean);
  const [scan] = useProjectScans(dismissed ? [] : [id]);
  const pending = (scan?.data?.candidates ?? [])
    .map((candidate) => ({
      sources: candidate.sources,
      count: candidate.pendingCount ?? (candidate.alreadyImported ? 0 : candidate.threadCount),
    }))
    .filter((candidate) => candidate.count > 0);
  if (dismissed || !pending.length) return null;
  const count = pending.reduce((total, candidate) => total + candidate.count, 0);
  const sources = new Set(pending.flatMap((candidate) => candidate.sources));
  const [source] = sources;
  const label =
    sources.size === 1 && source
      ? gt("{count, plural, one {Import # {source} session} other {Import # {source} sessions}}", {
          count,
          source: IMPORT_SOURCE_NAMES[source],
        })
      : gt("{count, plural, one {Import # local session} other {Import # local sessions}}", {
          count,
        });
  return (
    <aside
      data-local-import-notice
      className="mx-auto mt-3 flex w-full max-w-80 items-center rounded-xl border border-hairline bg-subcard text-text-primary"
    >
      <Link
        to="/welcome"
        hash="import"
        className="flex min-w-0 flex-1 items-center gap-2 rounded-lg px-3 py-2.5 text-start text-sm transition-colors duration-120 hover:bg-track focus-visible:outline-ring"
      >
        <TerminalIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <span className="flex-1">{label}</span>
        <ChevronRightIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
      </Link>
      <Button
        size="icon-xs"
        variant="ghost"
        aria-label={gt("Dismiss")}
        onClick={() => dismiss(true)}
      >
        <XIcon className="size-3.5" />
      </Button>
    </aside>
  );
}
