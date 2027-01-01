import { useAtomValue } from "@effect/atom-react";
import { Link } from "@tanstack/react-router";
import type {
  EnvironmentId,
  ServerProviderUsageWindow,
  UsageSnapshot,
  UsageDashboard,
  UsageMonitorTier,
} from "@coop-code/contracts";
import { formatResetsIn } from "@coop-code/shared/usageLimitsCopy";
import { useGT, useLocale, useMessages } from "gt-react";
import { useState } from "react";
import { useNowMinute } from "../../hooks/useNowMinute";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { toastManager } from "../ui/toast";
import { UsageDashboardButton } from "./UsageDashboardButton";
import { USAGE_MONITOR_STATUS, USAGE_PROVIDER_NAMES } from "./usageMonitorCopy";

function LimitBar({
  window,
  showPeriod,
}: {
  window: ServerProviderUsageWindow;
  showPeriod: boolean;
}) {
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  const now = useNowMinute(window.resetsAt !== undefined);
  const remaining = new Intl.NumberFormat(locale, {
    style: "percent",
    maximumFractionDigits: 1,
  }).format((100 - window.usedPercent) / 100);
  const resets = formatResetsIn(window, Date.parse(now), m);
  let label = window.label;
  if (showPeriod) {
    if (window.kind === "weekly") label = gt("{model} · Weekly limit", { model: label });
    if (window.kind === "monthly") label = gt("{model} · Monthly limit", { model: label });
    if (window.kind === "session") label = gt("{model} · Session limit", { model: label });
  }
  return (
    <div className="space-y-1">
      <div className="flex flex-wrap justify-between gap-x-2 text-xs">
        <span>{label}</span>
        <span className="tabular-nums">{gt("{percent} remaining", { percent: remaining })}</span>
      </div>
      <progress
        aria-label={gt("{window} remaining", { window: label })}
        className="block h-1.5 w-full accent-primary"
        max={100}
        value={100 - window.usedPercent}
      />
      {resets ? <p className="text-xs text-muted-foreground">{resets}</p> : null}
    </div>
  );
}

function UsageSnapshotRow({ snapshot }: { snapshot: UsageSnapshot }) {
  const gt = useGT();
  const locale = useLocale();
  const m = useMessages();
  const stamp = snapshot.checkedAt
    ? new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" }).format(
        new Date(snapshot.checkedAt),
      )
    : null;
  return (
    <div className="min-w-0 space-y-3 rounded-xl border border-hairline bg-subcard p-4 wrap-anywhere">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="font-medium">{m(USAGE_PROVIDER_NAMES[snapshot.provider])}</span>
        <span className="text-xs text-muted-foreground">{snapshot.source}</span>
      </div>
      {snapshot.status !== "ok" && (
        <p className="text-sm text-muted-foreground">{m(USAGE_MONITOR_STATUS[snapshot.status])}</p>
      )}
      {snapshot.amounts.map((entry) => {
        const credits = entry.kind === "credits";
        const label = credits
          ? gt("Remaining credits")
          : entry.kind === "balance"
            ? gt("Balance")
            : gt("Billed costs · last 7 UTC days");
        return (
          <p className="text-sm" key={credits ? entry.kind : entry.currency}>
            {label}
            {" · "}
            <span className="font-medium tabular-nums">
              {new Intl.NumberFormat(locale, {
                ...(credits ? {} : { style: "currency", currency: entry.currency }),
                maximumFractionDigits: 4,
              }).format(entry.amount)}
            </span>
          </p>
        );
      })}
      {snapshot.accounts.map(({ id, label, checkedAt, windows, status }) => (
        <div key={id} className="space-y-2 border-t border-hairline pt-3">
          {snapshot.accounts.length > 1 && <p className="text-sm">{label}</p>}
          {status === "ok" ? (
            windows.map((window) => (
              <LimitBar
                key={window.id}
                window={window}
                showPeriod={snapshot.tier === "subscription" && snapshot.source === "api"}
              />
            ))
          ) : (
            <p className="text-sm text-muted-foreground">{m(USAGE_MONITOR_STATUS[status])}</p>
          )}
          {status === "ok" && (
            <time dateTime={checkedAt} className="text-xs text-muted-foreground">
              {gt("Data updated {time}", {
                time: new Intl.DateTimeFormat(locale, {
                  dateStyle: "medium",
                  timeStyle: "short",
                }).format(new Date(checkedAt)),
              })}
            </time>
          )}
        </div>
      ))}
      {stamp && (
        <p className="text-xs text-muted-foreground">
          <time dateTime={snapshot.checkedAt ?? undefined}>
            {gt("Last checked {time}", { time: stamp })}
          </time>
        </p>
      )}
    </div>
  );
}

function UsageMonitorSection({
  tier,
  snapshots,
  dashboards,
  canRefresh,
  pending,
  onRefresh,
}: {
  tier: UsageMonitorTier;
  snapshots: readonly UsageSnapshot[];
  dashboards: Readonly<Record<string, UsageDashboard>>;
  canRefresh: boolean;
  pending: UsageMonitorTier | null;
  onRefresh: (tier: UsageMonitorTier) => void;
}) {
  const gt = useGT();
  const cards = snapshots.filter((snapshot) => snapshot.tier === tier);
  const links = Object.entries(dashboards).filter(([, dashboard]) => dashboard.tier === tier);
  const api = tier === "api";
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-sm font-semibold">
          {api ? gt("API usage") : gt("Subscription limits")}
        </h3>
        {cards.some((entry) => entry.status !== "disabled") && (
          <Button
            size="sm"
            variant="outline"
            disabled={!canRefresh || pending !== null}
            onClick={() => onRefresh(tier)}
          >
            {pending === tier
              ? gt("Refreshing…")
              : api
                ? gt("Refresh API usage")
                : gt("Refresh limits")}
          </Button>
        )}
      </div>
      {cards.length === 0 && links.length === 0 ? (
        <p className="text-sm text-muted-foreground">
          {api ? gt("No providers added") : gt("Off by default to reduce account risk.")}
        </p>
      ) : (
        <div className="grid gap-2 md:grid-cols-3">
          {cards.map((snapshot) => (
            <UsageSnapshotRow key={snapshot.provider} snapshot={snapshot} />
          ))}
          {links.map(([id, dashboard]) => (
            <div
              key={id}
              className="min-w-0 space-y-3 rounded-xl border border-hairline bg-subcard p-4 wrap-anywhere"
            >
              <p className="font-medium">{dashboard.label}</p>
              <p className="text-xs text-muted-foreground">
                {gt("Dashboard link · {host}", { host: new URL(dashboard.url).hostname })}
              </p>
              <UsageDashboardButton url={dashboard.url} />
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export function UsageMonitoring({
  environmentId,
  label,
}: {
  environmentId: EnvironmentId;
  label?: string;
}) {
  const gt = useGT();
  const snapshots = useAtomValue(serverEnvironment.usageMonitor({ environmentId, input: {} }));
  const config = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const canRefresh = useAtomValue(
    serverEnvironment.refreshUsageMonitor.permissionAtom(environmentId),
  );
  const canManage = useAtomValue(
    serverEnvironment.setUsageMonitorCredential.permissionAtom(environmentId),
  );
  const run = useAtomCommand(serverEnvironment.refreshUsageMonitor, { reportFailure: false });
  const [pending, setPending] = useState<UsageMonitorTier | null>(null);
  const refresh = async (tier: UsageMonitorTier) => {
    setPending(tier);
    const result = await run({ environmentId, input: { tier } }).finally(() => setPending(null));
    if (result._tag !== "Success") {
      toastManager.add({ type: "error", title: gt("Could not refresh usage monitoring.") });
    }
  };

  if (snapshots._tag !== "Success") {
    return snapshots._tag === "Failure" ? (
      <p className="mt-6 animate-banner-in rounded-xl border border-error/30 bg-error-surface p-3 text-sm text-error-foreground">
        {gt("Usage monitoring is unavailable on this environment.")}
      </p>
    ) : (
      <p role="status" className="text-sm text-muted-foreground">
        {gt("Loading…")}
      </p>
    );
  }
  return (
    <section className="space-y-5 py-5">
      {label && <h2 className="font-medium wrap-anywhere">{label}</h2>}
      {(["api", "subscription"] as const).map((tier) => (
        <UsageMonitorSection
          key={tier}
          tier={tier}
          snapshots={snapshots.value}
          dashboards={config?.settings.usageMonitoring.dashboards ?? {}}
          canRefresh={canRefresh}
          pending={pending}
          onRefresh={(tier) => void refresh(tier)}
        />
      ))}
      {canManage && (
        <Link
          className="text-sm font-medium text-emerald-accent underline-offset-4 hover:underline"
          to="/settings/usage-monitor"
          search={{ machine: environmentId }}
        >
          {gt("Manage usage providers")}
        </Link>
      )}
    </section>
  );
}
