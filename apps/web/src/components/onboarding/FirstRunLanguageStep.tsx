import { nativeLanguageName, resolveLocale } from "@coop-code/client-runtime/locales";
import { useGT } from "gt-react";
import { ArrowRightIcon } from "lucide-react";
import { useState } from "react";

import { isElectron } from "../../env";
import { getClientSettings, persistClientSettingsUpdate } from "../../hooks/useSettings";
import { DEFAULT_LOCALE, SUPPORTED_LOCALES } from "../../i18n/locales";
import { Button } from "../ui/button";
import { Radio, RadioGroup } from "../ui/radio-group";
import { StandalonePage, StandalonePageHeader } from "../ui/standalone-page";
import { WorkspacePageHeader } from "../WorkspacePageHeader";

export function FirstRunLanguageStep() {
  const gt = useGT();
  const [language, setLanguage] = useState(() =>
    resolveLocale(
      getClientSettings().language,
      navigator.languages,
      SUPPORTED_LOCALES,
      DEFAULT_LOCALE,
    ),
  );
  const [saveState, setSaveState] = useState<"idle" | "saving" | "failed">("idle");
  const saving = saveState === "saving";

  const saveLanguage = async () => {
    setSaveState("saving");
    try {
      await persistClientSettingsUpdate((current) => ({
        ...current,
        language,
        onboardingLanguageSelected: true,
      }));
    } catch {
      setSaveState("failed");
    }
  };

  return (
    <main className="flex h-dvh min-h-0 flex-col bg-background">
      {isElectron ? <WorkspacePageHeader electron /> : null}
      <div className="min-h-0 flex-1">
        <StandalonePage>
          <StandalonePageHeader
            title={gt("Choose your language")}
            description={gt("You can change your language later in Settings.")}
          />
          <form
            className="mt-6"
            aria-busy={saving}
            onSubmit={(event) => {
              event.preventDefault();
              if (!saving) void saveLanguage();
            }}
          >
            <RadioGroup
              aria-label={gt("Language")}
              className="grid grid-cols-1 sm:grid-cols-2"
              disabled={saving}
              value={language}
              onValueChange={setLanguage}
            >
              {SUPPORTED_LOCALES.map((locale) => (
                <label
                  key={locale}
                  lang={locale}
                  className="flex min-w-0 cursor-pointer items-center gap-3 rounded-xl border border-hairline bg-subcard px-3.5 py-2.5 text-sm text-text-primary transition-[border-color,background-color,scale] duration-150 ease-snappy hover:bg-track not-has-aria-checked:hover:border-border-strong active:scale-99 motion-reduce:transition-none has-aria-checked:border-accent-border has-aria-checked:bg-accent-soft"
                >
                  <Radio value={locale} />
                  <span>{nativeLanguageName(locale)}</span>
                </label>
              ))}
            </RadioGroup>
            <div className="mt-6 flex flex-wrap items-center justify-end gap-3">
              {saveState === "failed" ? (
                <p role="alert" className="mr-auto text-sm text-destructive">
                  {gt("Your settings could not be saved. Try again.")}
                </p>
              ) : null}
              <Button type="submit" variant="cta" disabled={saving}>
                {saving ? gt("Saving…") : gt("Continue")}
                <ArrowRightIcon />
              </Button>
            </div>
          </form>
        </StandalonePage>
      </div>
    </main>
  );
}
