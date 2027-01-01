import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { ChevronRightIcon, ExternalLinkIcon, SearchIcon } from "lucide-react";
import { useAtomRefresh, useAtomValue } from "@effect/atom-react";
import * as Cause from "effect/Cause";
import * as Schema from "effect/Schema";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import { FetchHttpClient, HttpClient } from "effect/http";
import { Atom } from "effect/reactivity";
import { msg, T, useGT, useMessages } from "gt-react";
import { useState } from "react";

import {
  decodeThirdPartyLicenseManifest,
  filterThirdPartyLicenseEntries,
  formatLicenseBundles,
  thirdPartyLicenseEntryKey,
  type ThirdPartyLicenseEntry,
} from "@coop-code/shared/thirdPartyLicenses";

import { m } from "../../i18n/messages";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { InputGroup, InputGroupAddon, InputGroupInput } from "../ui/input-group";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { SettingsPageContainer, SettingsSection } from "./settingsLayout";
import { observeResize } from "~/lib/observeResize";

const ESTIMATED_LICENSE_ROW_HEIGHT = 36;
const INITIAL_LICENSE_WINDOW = 60;
const LICENSE_OVERSCAN_ROWS = 25;

class LicenseManifestLoadError extends Schema.TaggedError<LicenseManifestLoadError>()(
  "LicenseManifestLoadError",
  { message: Schema.String },
) {}

// Not keepAlive: a failed load must not stick for the session, so each visit to the page loads
// the manifest again (a static asset the HTTP cache serves).
const licenseManifestAtom = Atom.make(
  Effect.gen(function* () {
    const response = yield* HttpClient.get(
      `${import.meta.env.BASE_URL.replace(/\/$/, "")}/third-party-licenses.json`,
    );
    if (response.status < 200 || response.status >= 300) {
      return yield* new LicenseManifestLoadError({
        message: m(
          msg("The license manifest request failed with status {status}.", {
            status: String(response.status),
          }),
        ),
      });
    }
    const body = yield* response.json;
    return yield* Effect.try({
      try: () => decodeThirdPartyLicenseManifest(body, m),
      catch: (error) =>
        new LicenseManifestLoadError({
          message:
            error instanceof Error
              ? (thrownErrorMessage(error, m) ?? error.message)
              : m(msg("The license manifest could not load.")),
        }),
    });
  }).pipe(
    Effect.catchTags({
      HttpClientError: (error) =>
        Effect.fail(new LicenseManifestLoadError({ message: error.message })),
    }),
    Effect.timeoutOrElse({
      duration: "30 seconds",
      orElse: () =>
        Effect.fail(
          new LicenseManifestLoadError({
            message: m(msg("The license manifest took too long to load.")),
          }),
        ),
    }),
    Effect.provide(FetchHttpClient.layer),
  ),
).pipe(Atom.withLabel("settings:open-source-licenses"));

function LicenseNoticeRow({
  entry,
  open,
  onOpenChange,
}: {
  readonly entry: ThirdPartyLicenseEntry;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  return (
    <Collapsible open={open} onOpenChange={onOpenChange}>
      <article>
        <div className="flex min-h-10 items-center hover:bg-muted/35 sm:min-h-9">
          <CollapsibleTrigger className="group flex min-h-10 min-w-0 flex-1 items-center gap-2.5 px-3 text-left sm:min-h-9 sm:px-4">
            <ChevronRightIcon
              aria-hidden
              className="size-3.5 shrink-0 text-muted-foreground transition-transform duration-200 group-data-panel-open:rotate-90"
            />
            <span className="flex min-w-0 flex-1 items-baseline gap-2">
              <span className="truncate font-medium text-foreground">{entry.name}</span>
              {entry.version ? (
                <code className="shrink-0 text-xs text-muted-foreground">{entry.version}</code>
              ) : null}
            </span>
            <span className="max-w-[42%] shrink-0 truncate text-xs text-muted-foreground">
              {entry.license} · {formatLicenseBundles(entry.bundles, messages)}
            </span>
          </CollapsibleTrigger>
          {entry.sourceUrl ? (
            <Button
              aria-label={gt("View project source for {name}", { name: entry.name })}
              className="me-3 shrink-0 sm:me-4"
              render={<a href={entry.sourceUrl} rel="noreferrer noopener" target="_blank" />}
              size="icon-micro"
              title={gt("Project source")}
              variant="ghost-muted"
            >
              <ExternalLinkIcon aria-hidden className="size-3" />
            </Button>
          ) : null}
        </div>
        <CollapsiblePanel>
          {open ? (
            <div className="px-9 pt-1 pb-4 sm:px-10">
              <pre className="max-w-[76ch] whitespace-pre-wrap break-words font-mono text-xs/5 text-foreground/80">
                {entry.noticeText}
              </pre>
            </div>
          ) : null}
        </CollapsiblePanel>
      </article>
    </Collapsible>
  );
}

function LicenseCount({
  filteredCount,
  totalCount,
}: {
  filteredCount: number;
  totalCount: number;
}) {
  const gt = useGT();
  return (
    <p className="whitespace-nowrap text-xs font-normal text-muted-foreground tabular-nums">
      {filteredCount === totalCount
        ? gt("{count, plural, one {{count} notices} other {{count} notices}}", {
            count: totalCount,
          })
        : gt("{filtered} of {total}", {
            filtered: String(filteredCount),
            total: String(totalCount),
          })}
    </p>
  );
}

function LicenseHeaderAction({
  query,
  onQueryChange,
  searchOpen,
  onSearchOpenChange,
  filteredCount,
  totalCount,
}: {
  query: string;
  onQueryChange: (value: string) => void;
  searchOpen: boolean;
  onSearchOpenChange: (open: boolean) => void;
  filteredCount: number;
  totalCount: number;
}) {
  const gt = useGT();
  if (!searchOpen) {
    return (
      <div className="flex items-center gap-1.5">
        <LicenseCount filteredCount={filteredCount} totalCount={totalCount} />
        <Tooltip>
          <TooltipTrigger
            render={
              <Button
                aria-label={gt("Search open-source licenses")}
                onClick={() => onSearchOpenChange(true)}
                size="icon-micro"
                type="button"
                variant="ghost-muted"
              >
                <SearchIcon className="size-3" />
              </Button>
            }
          />
          <TooltipPopup side="top">
            <T>Search licenses</T>
          </TooltipPopup>
        </Tooltip>
      </div>
    );
  }

  return (
    <div className="flex items-center gap-2">
      <div className="hidden sm:block">
        <LicenseCount filteredCount={filteredCount} totalCount={totalCount} />
      </div>
      <InputGroup className="w-36 sm:w-44">
        <InputGroupAddon>
          <SearchIcon aria-hidden className="size-3" />
        </InputGroupAddon>
        <InputGroupInput
          aria-label={gt("Search open-source licenses")}
          autoFocus
          onBlur={() => {
            if (query.length === 0) onSearchOpenChange(false);
          }}
          onChange={(event) => onQueryChange(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key !== "Escape") return;
            event.preventDefault();
            onQueryChange("");
            onSearchOpenChange(false);
          }}
          placeholder={gt("Search licenses")}
          size="sm"
          type="search"
          value={query}
        />
      </InputGroup>
    </div>
  );
}

function LicenseManifestError({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <div className="flex flex-col items-start gap-3 px-3 py-5 sm:px-4">
      <div className="flex flex-col gap-1">
        <h3 className="text-sm font-medium text-foreground">
          <T>Open-source notices are unavailable</T>
        </h3>
        <p className="max-w-[70ch] text-pretty text-xs leading-normal text-muted-foreground/80">
          {message}
        </p>
      </div>
      <Button type="button" size="xs" variant="outline" onClick={onRetry}>
        <T>Try again</T>
      </Button>
    </div>
  );
}

interface LicenseWindowState {
  readonly start: number;
  readonly end: number;
  readonly topExtra: number;
}

function observeLicenseListWindow(
  listNode: HTMLDivElement,
  total: number,
  openIndex: number,
  onWindowChange: (next: LicenseWindowState) => void,
): (() => void) | undefined {
  const scroller = listNode.closest<HTMLElement>("[data-settings-page-scroll]");
  if (!scroller) return;
  let measuredOpenExtra = 0;
  const syncRange = () => {
    const openRow = listNode.querySelector<HTMLElement>("[data-license-open='true']");
    if (openRow) {
      measuredOpenExtra = Math.max(0, openRow.offsetHeight - ESTIMATED_LICENSE_ROW_HEIGHT);
    } else if (openIndex === -1) {
      measuredOpenExtra = 0;
    }
    const listTop =
      listNode.getBoundingClientRect().top -
      scroller.getBoundingClientRect().top +
      scroller.scrollTop;
    const viewportTop = Math.max(0, scroller.scrollTop - listTop);
    const viewportBottom = Math.max(
      viewportTop,
      scroller.scrollTop + scroller.clientHeight - listTop,
    );
    const openTop =
      openIndex >= 0 ? openIndex * ESTIMATED_LICENSE_ROW_HEIGHT : Number.POSITIVE_INFINITY;
    const adjust = (px: number) => (px > openTop + measuredOpenExtra ? px - measuredOpenExtra : px);
    const rawStart =
      Math.floor(adjust(viewportTop) / ESTIMATED_LICENSE_ROW_HEIGHT) - LICENSE_OVERSCAN_ROWS;
    const rawEnd =
      Math.ceil(adjust(viewportBottom) / ESTIMATED_LICENSE_ROW_HEIGHT) + LICENSE_OVERSCAN_ROWS;
    const start = Math.max(0, Math.min(rawStart, total - INITIAL_LICENSE_WINDOW));
    const end = Math.min(total, Math.max(rawEnd, start + INITIAL_LICENSE_WINDOW));
    const topExtra = openIndex >= 0 && openIndex < start ? measuredOpenExtra : 0;
    onWindowChange({ start, end, topExtra });
  };
  syncRange();
  scroller.addEventListener("scroll", syncRange, { passive: true });
  const unobserveResize = observeResize(scroller, syncRange);
  return () => {
    scroller.removeEventListener("scroll", syncRange);
    unobserveResize();
  };
}

function VirtualizedLicenseList({
  entries,
  openEntryKey,
  onOpenChange,
}: {
  readonly entries: readonly ThirdPartyLicenseEntry[];
  readonly openEntryKey: string | null;
  readonly onOpenChange: (entryKey: string, open: boolean) => void;
}) {
  const [windowState, setWindowState] = useState<LicenseWindowState>({
    start: 0,
    end: INITIAL_LICENSE_WINDOW,
    topExtra: 0,
  });
  const total = entries.length;
  const openIndex =
    openEntryKey === null
      ? -1
      : entries.findIndex((entry) => thirdPartyLicenseEntryKey(entry) === openEntryKey);

  const attachListScroll = (listNode: HTMLDivElement | null) => {
    if (!listNode || total <= INITIAL_LICENSE_WINDOW) return;
    return observeLicenseListWindow(listNode, total, openIndex, (next) => {
      setWindowState((prev) =>
        prev.start === next.start && prev.end === next.end && prev.topExtra === next.topExtra
          ? prev
          : next,
      );
    });
  };

  const useWindow = total > INITIAL_LICENSE_WINDOW;
  const start = useWindow
    ? Math.min(windowState.start, Math.max(0, total - INITIAL_LICENSE_WINDOW))
    : 0;
  const end = useWindow
    ? Math.min(total, Math.max(windowState.end, start + INITIAL_LICENSE_WINDOW))
    : total;
  const topSpacerHeight =
    start * ESTIMATED_LICENSE_ROW_HEIGHT +
    (openIndex >= 0 && openIndex < start ? windowState.topExtra : 0);
  const bottomSpacerHeight = Math.max(0, total - end) * ESTIMATED_LICENSE_ROW_HEIGHT;
  const visibleEntries = useWindow ? entries.slice(start, end) : entries;

  return (
    <div ref={attachListScroll} className="text-base sm:text-sm">
      {topSpacerHeight > 0 ? <div aria-hidden="true" style={{ height: topSpacerHeight }} /> : null}
      {visibleEntries.map((entry) => {
        const entryKey = thirdPartyLicenseEntryKey(entry);
        const isOpen = openEntryKey === entryKey;
        return (
          <div key={entryKey} data-license-open={isOpen ? "true" : undefined}>
            <LicenseNoticeRow
              entry={entry}
              open={isOpen}
              onOpenChange={(open) => onOpenChange(entryKey, open)}
            />
          </div>
        );
      })}
      {bottomSpacerHeight > 0 ? (
        <div aria-hidden="true" style={{ height: bottomSpacerHeight }} />
      ) : null}
    </div>
  );
}

export function OpenSourceLicensesPanel() {
  const gt = useGT();
  const result = useAtomValue(licenseManifestAtom);
  const retry = useAtomRefresh(licenseManifestAtom);
  const [query, setQuery] = useState("");
  const [searchOpen, setSearchOpen] = useState(false);
  const [openEntryKey, setOpenEntryKey] = useState<string | null>(null);
  const manifest = result._tag === "Success" ? result.value : null;
  const entries = manifest?.entries ?? [];
  const filteredEntries = filterThirdPartyLicenseEntries(entries, query);
  const errorMessage =
    result._tag === "Failure" && !result.waiting
      ? Option.match(Cause.findErrorOption(result.cause), {
          onNone: () => gt("The license manifest could not load."),
          onSome: (error) => error.message,
        })
      : null;

  return (
    <SettingsPageContainer>
      <SettingsSection
        title={gt("Third-party notices")}
        headerAction={
          manifest ? (
            <LicenseHeaderAction
              query={query}
              onQueryChange={setQuery}
              searchOpen={searchOpen}
              onSearchOpenChange={setSearchOpen}
              filteredCount={filteredEntries.length}
              totalCount={entries.length}
            />
          ) : null
        }
      >
        {manifest ? (
          filteredEntries.length > 0 ? (
            <VirtualizedLicenseList
              entries={filteredEntries}
              openEntryKey={openEntryKey}
              onOpenChange={(entryKey, open) => setOpenEntryKey(open ? entryKey : null)}
            />
          ) : (
            <div className="text-base sm:text-sm">
              <p className="px-3 py-8 text-center text-sm/6 text-muted-foreground sm:px-4">
                <T>No licenses match that search.</T>
              </p>
            </div>
          )
        ) : errorMessage !== null ? (
          <LicenseManifestError message={errorMessage} onRetry={retry} />
        ) : (
          <p className="px-3 py-5 text-sm/6 text-muted-foreground sm:px-4">
            <T>Loading open-source notices…</T>
          </p>
        )}
      </SettingsSection>
    </SettingsPageContainer>
  );
}
