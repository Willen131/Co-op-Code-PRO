import {
  ChatBrowserProxy,
  type ChatBrowserProxyCheckResult,
  MAX_CHAT_BROWSER_PROXY_TEST_URLS,
  normalizeChatBrowserProxyTestUrl,
} from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import { useRef, useState } from "react";
import { flushSync } from "react-dom";
import { ChatSiteDialog } from "../../browser/ChatSiteDialog";
import {
  closeAllChatTabs,
  NEW_CHAT_SITE,
  useChatSites,
  type ChatSite,
} from "../../browser/chatStorage";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import {
  persistClientSettingsUpdate,
  useClientSettings,
  useClientSettingsHydrated,
} from "../../hooks/useSettings";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { toastManager } from "../ui/toast";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

const isChatBrowserProxy = Schema.is(ChatBrowserProxy);

function ChatBrowserProxySettings() {
  const gt = useGT();
  const setting = useSearchableSetting();
  const bridge = window.desktopBridge;
  const testConnection = bridge?.testChatBrowserProxy;
  const detectProxy =
    bridge?.getClientPlatform() === "win32" ? bridge.detectChatBrowserProxy : null;
  const savedProxy = useClientSettings((settings) => settings.chatBrowserProxy);
  const hydrated = useClientSettingsHydrated();
  const [draft, setDraft] = useState<string | null>(null);
  const [operation, setOperation] = useState<"save" | "test" | "detect" | null>(null);
  const [results, setResults] = useState<readonly ChatBrowserProxyCheckResult[] | null>(null);
  const [urls, setUrls] = useState([{ id: 0, value: "" }]);
  const nextUrlId = useRef(1);
  const [urlError, setUrlError] = useState<{ id?: number; reason: "empty" | "invalid" } | null>(
    null,
  );
  const proxy = (draft ?? savedProxy).trim();
  const valid = isChatBrowserProxy(proxy);
  const busy = operation !== null;
  const label = gt("Chat browser proxy");

  async function save() {
    if (!hydrated || !valid || busy || proxy === savedProxy) return;
    setOperation("save");
    try {
      await persistClientSettingsUpdate((current) => ({ ...current, chatBrowserProxy: proxy }));
      setDraft(null);
      toastManager.add({
        type: "success",
        title: gt("Restart Co-op Code to apply the proxy setting."),
      });
    } catch {
      toastManager.add({ type: "error", title: gt("Could not save device settings") });
    }
    setOperation(null);
  }

  async function test() {
    if (!testConnection || !hydrated || !valid || busy) return;
    setResults(null);
    if (urls.length === 0) {
      setUrlError({ reason: "empty" });
      return;
    }
    const normalized: string[] = [];
    for (const { id, value } of urls) {
      const url = normalizeChatBrowserProxyTestUrl(value.trim());
      if (!url) {
        setUrlError({ id, reason: value.trim() ? "invalid" : "empty" });
        return;
      }
      normalized.push(url);
    }
    setUrlError(null);
    setOperation("test");
    try {
      setResults(await testConnection({ address: proxy, urls: normalized }));
    } catch {
      toastManager.add({ type: "error", title: gt("Could not test the Chat browser connection") });
    }
    setOperation(null);
  }

  async function detect() {
    if (!detectProxy || !hydrated || busy) return;
    setOperation("detect");
    try {
      const address = await detectProxy();
      if (address === null) {
        toastManager.add({
          type: "info",
          title: gt("No active local proxy found in Windows settings."),
        });
      } else {
        setDraft(address);
        setResults(null);
      }
    } catch {
      toastManager.add({ type: "error", title: gt("Could not detect the local proxy") });
    }
    setOperation(null);
  }

  const routeLabels = {
    system: gt("System proxy"),
    manual: gt("Manual proxy"),
    direct: gt("Direct connection"),
    unknown: gt("Unknown route"),
  };
  const outcomeLabels = {
    reachable: gt("Reachable"),
    unreachable: gt("Unreachable"),
    timeout: gt("Connection timed out"),
    proxyAuthRequired: gt("Proxy authentication required"),
    domainNotFound: gt("Domain not found"),
    notFound: gt("Page not found"),
  };

  return (
    <SettingsSection title={gt("Network")}>
      <SettingsRow
        {...setting("chat-browser-proxy")}
        description={gt(
          "Use a local HTTP or mixed proxy for Chat. Leave blank to use system settings. Restart Co-op Code after saving.",
        )}
        control={
          <div className="max-w-68 space-y-2">
            <form
              className="flex items-center gap-2"
              onSubmit={(event) => {
                event.preventDefault();
                void save();
              }}
            >
              <Input
                size="sm"
                aria-label={label}
                aria-invalid={!valid}
                aria-describedby={valid ? undefined : "chat-proxy-address-error"}
                value={draft ?? savedProxy}
                placeholder="127.0.0.1:7890"
                autoComplete="off"
                spellCheck={false}
                disabled={!hydrated || busy}
                onChange={(event) => {
                  setDraft(event.target.value);
                  setResults(null);
                }}
              />
              <Button
                type="submit"
                size="sm-pill"
                variant="outline"
                disabled={!hydrated || !valid || busy || proxy === savedProxy}
              >
                {gt("Save")}
              </Button>
            </form>
            {!valid && (
              <p id="chat-proxy-address-error" className="text-xs text-destructive">
                {gt("Enter a local host and port, such as 127.0.0.1:7890.")}
              </p>
            )}
            <div className="flex flex-wrap justify-end gap-2">
              {detectProxy && (
                <Button
                  type="button"
                  size="sm-pill"
                  variant="outline"
                  disabled={!hydrated || busy}
                  onClick={() => void detect()}
                >
                  {operation === "detect" ? gt("Detecting…") : gt("Detect local proxy")}
                </Button>
              )}
            </div>
          </div>
        }
      >
        {testConnection && (
          <form
            className="mt-2 space-y-2 rounded-xl bg-subcard p-3"
            onSubmit={(event) => {
              event.preventDefault();
              void test();
            }}
          >
            {urls.map(({ id, value }, index) => (
              <div key={id} className="flex items-center gap-2">
                <Input
                  size="sm"
                  aria-label={gt("Test URL {number}", { number: index + 1 })}
                  aria-invalid={urlError?.id === id}
                  placeholder="https://example.com/"
                  value={value}
                  autoComplete="off"
                  spellCheck={false}
                  disabled={busy}
                  onChange={(event) => {
                    const next = event.target.value;
                    setUrls((current) =>
                      current.map((entry) => (entry.id === id ? { id, value: next } : entry)),
                    );
                    setUrlError(null);
                    setResults(null);
                  }}
                />
                <Button
                  type="button"
                  size="sm-pill"
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    setUrls((current) => current.filter((entry) => entry.id !== id));
                    setResults(null);
                    setUrlError(null);
                  }}
                >
                  {gt("Remove")}
                </Button>
              </div>
            ))}
            {urlError && (
              <p role="alert" className="text-xs text-destructive">
                {urlError.reason === "empty"
                  ? gt("Enter a URL to test.")
                  : gt("Enter a valid HTTP or HTTPS URL.")}
              </p>
            )}
            <div className="flex flex-wrap justify-end gap-2">
              <Button
                type="button"
                size="sm-pill"
                variant="outline"
                disabled={busy || urls.length >= MAX_CHAT_BROWSER_PROXY_TEST_URLS}
                onClick={() => {
                  const id = nextUrlId.current++;
                  setUrls((current) => [...current, { id, value: "" }]);
                  setUrlError(null);
                  setResults(null);
                }}
              >
                {gt("Add test URL")}
              </Button>
              <Button
                type="submit"
                size="sm-pill"
                variant="outline"
                disabled={!hydrated || !valid || busy}
              >
                {operation === "test" ? gt("Testing connection…") : gt("Test connection")}
              </Button>
            </div>
          </form>
        )}
        {results && (
          <div className="mt-2 space-y-2" aria-live="polite">
            <ul className="divide-y divide-hairline rounded-xl bg-subcard">
              {results.map(({ url, route, outcome, httpStatus }) => (
                <li
                  key={url}
                  className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 px-3.5 py-2.5 text-xs"
                >
                  <span className="min-w-0 break-all font-medium text-foreground">{url}</span>
                  <span className="inline-flex flex-wrap items-center gap-1.5 text-muted-foreground tabular-nums">
                    <span
                      className={
                        outcome === "reachable"
                          ? "rounded-full border border-accent-border bg-accent-soft px-2 py-0.5 font-medium text-accent-soft-fg"
                          : "rounded-full bg-track px-2 py-0.5 text-text-secondary"
                      }
                    >
                      {outcomeLabels[outcome]}
                    </span>
                    <span>
                      · {routeLabels[route]}
                      {httpStatus !== null && " · " + gt("HTTP {status}", { status: httpStatus })}
                    </span>
                  </span>
                </li>
              ))}
            </ul>
            <p className="text-xs text-muted-foreground">
              {gt(
                "Results use the address entered above. HTTP errors can still indicate a reachable site.",
              )}
            </p>
          </div>
        )}
      </SettingsRow>
    </SettingsSection>
  );
}

export function ChatBrowserSettings() {
  const gt = useGT();
  const setting = useSearchableSetting();
  const { sites, saveSite, removeSite, hasMissingPresets, restorePresets } = useChatSites();
  const [editing, setEditing] = useState<ChatSite | null>(null);
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearing, setClearing] = useState(false);
  const clearSiteData = window.desktopBridge?.clearChatSiteData;

  async function clear() {
    if (!clearSiteData || clearing) return;
    setClearing(true);
    try {
      flushSync(closeAllChatTabs);
      await clearSiteData();
      setConfirmClear(false);
      toastManager.add({ type: "success", title: gt("Chat site data cleared") });
    } catch {
      toastManager.add({ type: "error", title: gt("Could not clear Chat site data") });
    }
    setClearing(false);
  }

  return (
    <SettingsPageContainer>
      <SettingsSection
        {...setting("chat-ai-sites")}
        headerAction={
          <Button size="sm-pill" variant="outline" onClick={() => setEditing(NEW_CHAT_SITE)}>
            {gt("Add AI site")}
          </Button>
        }
      >
        {sites.map((site) => (
          <SettingsRow
            key={site.id}
            title={site.name}
            description={<span className="break-all">{site.url}</span>}
            control={
              <Button
                size="sm-pill"
                variant="outline"
                aria-label={gt("Edit") + " " + site.name}
                onClick={() => setEditing(site)}
              >
                {gt("Edit")}
              </Button>
            }
          />
        ))}
        <SettingsRow
          {...setting("chat-restore-presets")}
          description={gt("Add missing presets and keep your saved sites.")}
          control={
            <Button
              size="sm-pill"
              variant="outline"
              disabled={!hasMissingPresets}
              onClick={restorePresets}
            >
              {gt("Restore presets")}
            </Button>
          }
        />
      </SettingsSection>
      {window.desktopBridge && <ChatBrowserProxySettings />}
      {clearSiteData && (
        <SettingsSection title={gt("Site data")}>
          <SettingsRow
            {...setting("chat-site-data")}
            description={gt("Sign-ins are saved in the desktop Chat browser across restarts.")}
            control={
              <Button size="sm-pill" variant="outline" onClick={() => setConfirmClear(true)}>
                {gt("Clear site data")}
              </Button>
            }
          />
        </SettingsSection>
      )}
      {editing && (
        <ChatSiteDialog
          site={editing}
          onSave={saveSite}
          onDelete={removeSite}
          onClose={() => setEditing(null)}
        />
      )}
      <AlertDialog
        open={confirmClear}
        onOpenChange={(open) => {
          if (!clearing) setConfirmClear(open);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>{gt("Clear Chat site data?")}</AlertDialogTitle>
            <AlertDialogDescription>
              {gt(
                "This closes Chat tabs and clears their cookies and site storage. You will need to sign in again.",
              )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose
              render={<Button size="sm-pill" variant="outline" disabled={clearing} />}
            >
              {gt("Cancel")}
            </AlertDialogClose>
            <Button
              size="sm-pill"
              variant="destructive"
              disabled={clearing}
              onClick={() => void clear()}
            >
              {gt("Clear site data")}
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </SettingsPageContainer>
  );
}
