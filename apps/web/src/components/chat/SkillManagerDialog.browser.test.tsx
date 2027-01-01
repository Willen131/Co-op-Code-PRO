import "~/index.css";
import { EnvironmentId, type DesktopBridge } from "@coop-code/contracts";
import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { formatSkillLastUsedDate } from "./skillManager.logic";
import { ContextSkillManager } from "./SkillManagerDialog";
import { SkillDetailPane } from "./SkillDetailPane";

function withDesktopManageSkills(
  manageSkills: NonNullable<DesktopBridge["manageSkills"]>,
): Disposable {
  const previous = window.desktopBridge;
  window.desktopBridge = { ...previous, manageSkills } as DesktopBridge;
  return {
    [Symbol.dispose]() {
      if (previous === undefined) {
        delete window.desktopBridge;
      } else {
        window.desktopBridge = previous;
      }
    },
  };
}

it("displays optional usageCount, lastUsedAt, and silent injection guidance in the skills list and detail pane", async () => {
  const lastUsedAt = "2026-12-20T12:30:00Z";
  const expectedDate = formatSkillLastUsedDate(lastUsedAt);
  expect(expectedDate).not.toBeNull();

  const manageSkills: NonNullable<DesktopBridge["manageSkills"]> = async (request) => {
    if (request.action === "list") {
      return [
        {
          name: "review",
          path: "/repo/.skills/review/SKILL.md",
          description: "Reviews pull requests",
          enabled: true,
          scope: "project",
          manageable: true,
          canToggle: true,
          usageCount: 4,
          lastUsedAt,
        } as never,
        {
          name: "unused-skill",
          path: "/repo/.skills/unused/SKILL.md",
          description: "Zero recorded triggers",
          enabled: true,
          scope: "user",
          manageable: false,
          canToggle: false,
          usageCount: 0,
          lastUsedAt: null,
        } as never,
        {
          name: "legacy-skill",
          path: "/repo/.skills/legacy/SKILL.md",
          description: "No usage fields provided",
          enabled: true,
          scope: "user",
          manageable: false,
          canToggle: false,
        },
      ];
    }
    if (request.action === "detail") {
      return {
        name: "review",
        description: "Reviews pull requests",
        enabled: true,
        rawContent: "# Review\nChecks diffs.",
        bodyMarkdown: "# Review\nChecks diffs.",
        skillDirPath: "/repo/.skills/review",
        bundledFiles: [],
      };
    }
    return null;
  };
  using _bridge = withDesktopManageSkills(manageSkills);

  await using _screen = await render(
    <ContextSkillManager
      details={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: null,
        environmentId: EnvironmentId.make("env-local"),
        workspaceRoot: "/repo",
      }}
      close={() => {}}
    />,
  );

  await expect
    .element(page.getByText(/Skills injected silently by a provider runtime/))
    .toBeVisible();
  await expect.element(page.getByText(`4 uses · Last used ${expectedDate}`)).toBeVisible();
  await expect.element(page.getByText("0 uses")).toBeVisible();
  await expect.element(page.getByText("legacy-skill")).toBeVisible();

  await userEvent.click(page.getByText("review"));
  await expect.element(page.getByText(`4 uses · Last used ${expectedDate}`)).toBeVisible();
  await userEvent.click(page.getByRole("button", { name: "Skill information" }));
  await expect.element(page.getByText("Usage")).toBeVisible();
});

it("omits usage metadata in SkillDetailPane when optional usage fields are absent", async () => {
  await using screen = await render(
    <SkillDetailPane
      skill={{
        name: "plain-skill",
        path: "/repo/.skills/plain/SKILL.md",
        description: "Plain skill",
        enabled: true,
      }}
      detail={{
        name: "plain-skill",
        description: "Plain skill",
        enabled: true,
        rawContent: "Plain body",
        bodyMarkdown: "Plain body",
        skillDirPath: "/repo/.skills/plain",
        bundledFiles: [],
      }}
      loading={false}
    />,
  );

  expect(screen.container.querySelector('[data-slot="skill-detail-usage"]')).toBeNull();
  expect(screen.container.querySelector('[data-slot="skill-detail-pane"]')).not.toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Skill information" }));
  await expect.element(screen.getByText("Location")).toBeVisible();
  await expect.element(screen.getByText("Usage")).not.toBeInTheDocument();
});

it("exposes skill-manager-dialog and skill-detail-pane slots cleanly on narrow viewports", async () => {
  const previousViewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(390, 844);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(previousViewport.width, previousViewport.height),
  };

  const longSkillPath =
    "/workspace/packages/extremely-long-skill-directory-name-for-narrow-viewport-wrapping/SKILL.md";
  const manageSkills: NonNullable<DesktopBridge["manageSkills"]> = async (request) => {
    if (request.action === "list") {
      return [
        {
          name: "narrow-check-skill",
          path: longSkillPath,
          description:
            "Verifies mobile dialog slot and narrow detail pane layout without overflow.",
          enabled: true,
          scope: "project",
          manageable: true,
          canToggle: true,
        } as never,
      ];
    }
    if (request.action === "detail") {
      return {
        name: "narrow-check-skill",
        description: "Verifies mobile dialog slot and narrow detail pane layout without overflow.",
        enabled: true,
        rawContent: `# Narrow Check\n\n${longSkillPath}`,
        bodyMarkdown: `# Narrow Check\n\n${longSkillPath}`,
        skillDirPath: longSkillPath,
        bundledFiles: [],
      };
    }
    return null;
  };
  using _bridge = withDesktopManageSkills(manageSkills);

  await using _screen = await render(
    <ContextSkillManager
      details={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: null,
        environmentId: EnvironmentId.make("env-local"),
        workspaceRoot: "/workspace",
      }}
      close={() => {}}
    />,
  );

  const dialog = page.getByRole("dialog");
  const manager = dialog.element().querySelector<HTMLElement>('[data-slot="skill-manager-dialog"]');
  expect(manager).not.toBeNull();
  expect(manager!.scrollWidth).toBeLessThanOrEqual(manager!.clientWidth + 1);

  await userEvent.click(page.getByText("narrow-check-skill"));
  const detailPane = dialog.element().querySelector<HTMLElement>('[data-slot="skill-detail-pane"]');
  expect(detailPane).not.toBeNull();
  expect(detailPane!.scrollWidth).toBeLessThanOrEqual(detailPane!.clientWidth + 1);
});
