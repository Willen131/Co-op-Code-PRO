import { useAtomValue } from "@effect/atom-react";
import type { EnvironmentId, ProviderInstanceId } from "@coop-code/contracts";
import { useGT } from "gt-react";

import { serverEnvironment } from "../../state/server";
import { Button } from "../ui/button";
import { WizardFooter, WizardPanel } from "../ui/wizard";
import { ProviderSetupSection } from "./ProviderSetupSection";

export function AntigravityWizardSetupStep({
  environmentId,
  environmentLabel,
  instanceId,
  binaryPath,
  readOnly,
  onFinish,
}: {
  readonly environmentId: EnvironmentId;
  readonly environmentLabel: string;
  readonly instanceId: ProviderInstanceId;
  readonly binaryPath: string | undefined;
  readonly readOnly: boolean;
  readonly onFinish: () => void;
}) {
  const gt = useGT();
  const providers = useAtomValue(serverEnvironment.providersValueAtom(environmentId));
  const provider = providers?.find((candidate) => candidate.instanceId === instanceId);
  const ready = provider?.auth.status === "authenticated" && provider.models.length > 0;

  return (
    <>
      <WizardPanel>
        {provider ? (
          <ProviderSetupSection
            environmentId={environmentId}
            environmentLabel={environmentLabel}
            instanceId={instanceId}
            provider={provider}
            binaryPath={binaryPath}
            enabled={provider.enabled}
            readOnly={readOnly}
          />
        ) : (
          <p role="status" className="py-3 text-sm text-muted-foreground">
            {gt("Preparing Antigravity setup…")}
          </p>
        )}
        {ready ? (
          <p role="status" className="py-3 text-sm text-muted-foreground">
            {gt("Antigravity models are ready to use.")}
          </p>
        ) : null}
      </WizardPanel>
      <WizardFooter>
        <Button size="sm" variant={ready ? "default" : "outline"} onClick={onFinish}>
          {ready ? gt("Done") : gt("Finish later")}
        </Button>
      </WizardFooter>
    </>
  );
}
