import {
  EnvironmentId,
  ProviderDriverKind,
  type AcpRegistrySearchAgent,
} from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";

const state = vi.hoisted(() => ({
  result: null as { readonly agents: ReadonlyArray<AcpRegistrySearchAgent> } | null,
  error: null as string | null,
  isPending: false,
  canManage: true,
  refresh: vi.fn(),
  search: vi.fn(),
  prepare: vi.fn(),
}));

vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      searchAcpRegistry: ((input: unknown) => {
        state.search(input);
        return "search";
      }) as never,
    },
  };
});
vi.mock(import("../../state/session"), async (original) => ({
  ...(await original()),
  useEnvironmentScope: () => state.canManage,
  readEnvironmentScope: () => state.canManage,
}));
vi.mock(import("../../state/query"), async (original) => ({
  ...(await original()),
  useEnvironmentQuery: (() => ({
    data: state.result,
    error: state.error,
    isPending: state.isPending,
    refresh: state.refresh,
  })) as never,
}));
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: (() => state.prepare) as never,
}));

import { AcpRegistrySearchStep, useAcpRegistrySearch } from "./AcpRegistrySearchStep";

const environmentId = EnvironmentId.make("remote-device");
const kilo: AcpRegistrySearchAgent = {
  id: "kilo",
  name: "Kilo Code",
  version: "1.2.3",
  description: "Community coding agent",
  authors: ["Kilo <kilo@example.com>", "Contributor"],
  license: "Apache-2.0",
  website: "https://example.com/docs",
  repository: "https://example.com/source",
  icon: null,
  distribution: "npx",
  integrity: "registry",
};

function Step({
  enabled = true,
  configured = false,
  onPrepared = vi.fn(),
}: {
  readonly enabled?: boolean;
  readonly configured?: boolean;
  readonly onPrepared?: (agent: AcpRegistrySearchAgent) => void;
}) {
  const registry = useAcpRegistrySearch(environmentId, enabled);
  return (
    <AcpRegistrySearchStep
      environmentId={environmentId}
      registry={registry}
      providerInstances={
        configured
          ? {
              acpRegistry_kilo: {
                driver: ProviderDriverKind.make("acpRegistry"),
                config: { agentId: "kilo" },
              },
            }
          : {}
      }
      onPrepared={onPrepared}
      onManualConfiguration={vi.fn()}
    />
  );
}

function setup() {
  state.canManage = true;
  state.result = null;
  state.error = null;
  state.isPending = false;
  state.refresh.mockReset();
  state.search.mockReset();
  state.prepare.mockReset().mockResolvedValue({
    _tag: "Success",
    value: { agentId: "kilo", version: "1.2.3", distribution: "npx", prepared: true },
  });
}

it("waits for the registry step to open before searching", async () => {
  setup();
  await using screen = await render(<Step enabled={false} />);
  expect(state.search).not.toHaveBeenCalled();
  await screen.rerender(<Step enabled />);
  expect(state.search).toHaveBeenCalled();
});

it("rechecks the grant before preparing an agent", async () => {
  setup();
  state.result = { agents: [kilo] };
  const onPrepared = vi.fn();
  await using _screen = await render(<Step onPrepared={onPrepared} />);
  state.canManage = false;

  await page.getByRole("button", { name: "Add Kilo Code" }).click();

  expect(state.prepare).not.toHaveBeenCalled();
  expect(onPrepared).not.toHaveBeenCalled();
});

it("bounds pasted registry searches before debounce and submission", async () => {
  setup();
  await using screen = await render(<Step />);
  const searchbox = screen.getByRole("searchbox", { name: "Search ACP Registry" });

  await searchbox.fill("agent".repeat(26));
  await vi.waitFor(() => {
    expect(state.search).toHaveBeenLastCalledWith({
      environmentId,
      input: { query: "agent".repeat(24) },
    });
  });
  await userEvent.keyboard("{Enter}");
  expect(state.refresh).toHaveBeenCalledTimes(1);
  await expect.element(searchbox).toHaveValue("agent".repeat(24));
});

it("leaves out Registry agents that Co-op Code supports as their own providers", async () => {
  setup();
  state.result = {
    agents: [
      kilo,
      { ...kilo, id: "codex-acp", name: "Codex" },
      { ...kilo, id: "gemini", name: "Gemini CLI" },
    ],
  };
  await using _screen = await render(<Step />);

  expect(page.getByRole("button", { name: "Add Kilo Code" }).query()).not.toBeNull();
  expect(page.getByRole("button", { name: "Add Codex" }).query()).toBeNull();
  expect(page.getByRole("button", { name: "Add Gemini CLI" }).query()).toBeNull();
});
