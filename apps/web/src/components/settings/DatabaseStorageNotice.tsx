import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { m } from "~/i18n/messages";
import { useAtomValue } from "@effect/atom-react";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import {
  databaseReclaimMinutes,
  type DatabaseStorageStatus,
  type EnvironmentId,
} from "@coop-code/contracts";
import { msg, T, useGT, Var } from "gt-react";
import { useState } from "react";

import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { formatBytes } from "../../lib/formatBytes";
import { environmentAtomList, environmentIdsKey } from "../../state/environmentAtomList";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Button } from "../ui/button";
import { toastManager } from "../ui/toast";
import { SettingsRow, SettingsSection } from "./settingsLayout";

const databaseStorageAtom = environmentAtomList("web-database-storage", (environmentId) =>
  serverEnvironment.databaseStorage({ environmentId, input: {} }),
);
const reclaimPermissionsAtom = environmentAtomList(
  "web-database-reclaim-permissions",
  serverEnvironment.reclaimDatabaseSpace.permissionAtom,
);

function ReclaimableBadge({ bytes }: { readonly bytes: number }) {
  const gt = useGT();
  return (
    <span
      className={
        bytes === 0
          ? "rounded-full border border-accent-border bg-accent-soft px-2.5 py-0.5 text-xs font-medium tabular-nums text-accent-soft-fg"
          : "rounded-full bg-track px-2.5 py-0.5 text-xs font-medium tabular-nums text-text-secondary"
      }
    >
      {gt("{amount} reclaimable", { amount: formatBytes(bytes) })}
    </span>
  );
}

/** Shows SQLite total and reclaimable space, offering compaction only when freed pages can be reclaimed. */
export function DatabaseStorageNotice({
  environments,
}: {
  environments: ReadonlyArray<{ readonly environmentId: EnvironmentId; readonly label: string }>;
}) {
  const gt = useGT();
  const environmentIds = environments.map((environment) => environment.environmentId);
  const idsKey = environmentIdsKey(environmentIds);
  const queries = useAtomValue(databaseStorageAtom(idsKey));
  const permissions = useAtomValue(reclaimPermissionsAtom(idsKey));
  const entries = environments
    .flatMap((environment, index) => {
      const query = queries[index];
      if (!query || query._tag !== "Success" || query.value === null) return [];
      return [
        {
          environmentId: environment.environmentId,
          label: environment.label,
          status: query.value,
          canWrite: permissions[index] === true,
        },
      ];
    })
    .sort((left, right) => right.status.reclaimableBytes - left.status.reclaimableBytes);

  if (entries.length === 0) return null;

  return (
    <SettingsSection id="storage-database" title={gt("Database")}>
      {entries.map(({ environmentId, label, status, canWrite }) => {
        const title =
          entries.length > 1
            ? gt("Database on {environment}", { environment: label })
            : gt("SQLite database");
        const total = formatBytes(status.databaseBytes);
        const hasReclaimable = status.reclaimableBytes > 0;
        const canRunReclaim = status.canReclaim === true && hasReclaimable;
        const needsOfflineCommand =
          !status.incrementalVacuumEnabled &&
          status.canReclaim !== true &&
          hasReclaimable &&
          status.compactCommand.length > 0;

        if (canRunReclaim) {
          return (
            <ReclaimRow
              key={environmentId}
              environmentId={environmentId}
              label={label}
              title={title}
              status={status}
              canWrite={canWrite}
            />
          );
        }
        if (needsOfflineCommand) {
          return <OfflineCommandRow key={environmentId} title={title} status={status} />;
        }
        return (
          <SettingsRow
            key={environmentId}
            title={title}
            description={
              status.incrementalVacuumEnabled
                ? gt("Database size {total}. Automatic space shrinking is enabled.", { total })
                : gt("Database size {total}. No freed space to reclaim.", { total })
            }
            control={<ReclaimableBadge bytes={status.reclaimableBytes} />}
          />
        );
      })}
    </SettingsSection>
  );
}

function OfflineCommandRow({
  title,
  status,
}: {
  readonly title: string;
  readonly status: DatabaseStorageStatus;
}) {
  const gt = useGT();
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    target: {
      target: "command",
      unavailableMessage: msg("Clipboard API is unavailable while copying command."),
      failureMessage: msg("Failed to copy command to the clipboard."),
    },
  });
  const total = formatBytes(status.databaseBytes);
  return (
    <SettingsRow
      title={title}
      description={
        <>
          {status.reclaimFailure === undefined
            ? gt("Database size {total}. Run this command offline on the host to reclaim space.", {
                total,
              })
            : gt("Database size {total}. The last attempt failed: {reason}", {
                total,
                reason: status.reclaimFailure,
              })}
          <bdi
            className="mt-1 block break-all font-mono text-xs text-muted-foreground select-text"
            dir="ltr"
          >
            {status.compactCommand}
          </bdi>
        </>
      }
      control={
        <div className="flex flex-wrap items-center gap-2">
          <ReclaimableBadge bytes={status.reclaimableBytes} />
          <Button
            variant="outline"
            size="sm-pill"
            onClick={() => copyToClipboard(status.compactCommand, undefined)}
          >
            {isCopied ? gt("Copied") : gt("Copy command")}
          </Button>
        </div>
      }
    />
  );
}

function ReclaimRow({
  environmentId,
  label,
  title,
  status,
  canWrite,
}: {
  readonly environmentId: EnvironmentId;
  readonly label: string;
  readonly title: string;
  readonly status: DatabaseStorageStatus;
  readonly canWrite: boolean;
}) {
  const gt = useGT();
  const reclaim = useAtomCommand(serverEnvironment.reclaimDatabaseSpace);
  const [confirming, setConfirming] = useState(false);
  const [inFlight, setInFlight] = useState(false);
  const [requestedSnapshot, setRequestedSnapshot] = useState<string | null>(null);
  const snapshotKey = `${status.databaseBytes}:${status.reclaimableBytes}`;
  // Prevents duplicate reclaim requests for the same database snapshot until status updates or fails.
  const busy =
    inFlight || (requestedSnapshot === snapshotKey && status.reclaimFailure === undefined);
  const minutes = databaseReclaimMinutes(status);
  const total = formatBytes(status.databaseBytes);
  const amount = formatBytes(status.reclaimableBytes);
  const start = async () => {
    if (busy || !canWrite) return;
    setConfirming(false);
    setInFlight(true);
    const result = await reclaim({ environmentId, input: {} });
    setInFlight(false);
    if (result._tag === "Success") {
      if (!status.incrementalVacuumEnabled) setRequestedSnapshot(snapshotKey);
      toastManager.add({
        type: "success",
        title: status.incrementalVacuumEnabled
          ? gt("Database on {environment}", { environment: label })
          : gt("Reclaiming {amount} on {environment}", { amount, environment: label }),
        description: status.incrementalVacuumEnabled
          ? undefined
          : gt("Database compaction started. Space updates once finished."),
      });
      return;
    }
    if (isAtomCommandInterrupted(result)) return;
    const error = squashAtomCommandFailure(result);
    toastManager.add({
      type: "error",
      title: gt("Could not reclaim space on {environment}", { environment: label }),
      description:
        error instanceof Error
          ? (thrownErrorMessage(error, m) ?? error.message)
          : gt("An error occurred."),
    });
  };
  return (
    <SettingsRow
      title={title}
      description={
        status.reclaimFailure !== undefined
          ? gt("Database size {total}. The last attempt failed: {reason}", {
              total,
              reason: status.reclaimFailure,
            })
          : canWrite
            ? status.incrementalVacuumEnabled
              ? gt("Database size {total}. Automatic space shrinking is enabled.", { total })
              : gt("Database size {total}. Reclaim freed pages (takes about {minutes} min).", {
                  total,
                  minutes,
                })
            : gt("Database size {total}. Reclaiming freed pages requires settings permission.", {
                total,
              })
      }
      control={
        <div className="flex flex-wrap items-center gap-2">
          <ReclaimableBadge bytes={status.reclaimableBytes} />
          <Button
            variant="outline"
            size="sm-pill"
            disabled={!canWrite || busy}
            onClick={() => setConfirming(true)}
          >
            {busy ? gt("Reclaiming…") : gt("Reclaim space")}
          </Button>
          <AlertDialog open={confirming} onOpenChange={setConfirming}>
            <AlertDialogPopup>
              <AlertDialogHeader>
                <AlertDialogTitle>
                  <T>
                    Reclaim <Var>{amount}</Var> on <Var>{label}</Var>?
                  </T>
                </AlertDialogTitle>
                <AlertDialogDescription>
                  {status.incrementalVacuumEnabled ? (
                    gt("Database size {total}. Automatic space shrinking is enabled.", { total })
                  ) : (
                    <T>
                      Co-op Code compacts the database on <Var>{label}</Var> and enables automatic
                      space shrinking. This takes about <Var>{minutes}</Var> min and may briefly
                      pause or restart the environment.
                    </T>
                  )}
                </AlertDialogDescription>
              </AlertDialogHeader>
              <AlertDialogFooter>
                <AlertDialogClose render={<Button variant="outline" />}>
                  <T>Cancel</T>
                </AlertDialogClose>
                <Button onClick={() => void start()}>
                  <T>Reclaim space</T>
                </Button>
              </AlertDialogFooter>
            </AlertDialogPopup>
          </AlertDialog>
        </div>
      }
    />
  );
}
