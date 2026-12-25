import { isProviderSkillUserInvocable } from "@coop-code/client-runtime/providerSkills";
import type { AgentPreset, ServerProviderSkill } from "@coop-code/contracts";
import { assistantCitationLabel } from "@coop-code/shared/assistantCitations";
import { formatProviderSkillDisplayName } from "@coop-code/shared/inlineSkills";
import { fileBasename } from "@coop-code/shared/path";
import {
  CircleDashedIcon,
  ImageIcon,
  MessageCircleIcon,
  MessagesSquareIcon,
  MonitorIcon,
  MousePointerClickIcon,
  QuoteIcon,
  TerminalIcon,
} from "lucide-react";
import type { ReactElement } from "react";

import { splitPromptIntoComposerSegments } from "~/composer-editor-mentions";
import { composerFileNeedsReattach } from "~/composerDraftStore";
import type {
  ComposerDraftContextRecord,
  ComposerDraftContextRecords,
} from "../composerContextPresentation";
import { ContextChip, ContextChipLabel } from "../ContextChip";
import { ContextChipShell } from "../contextChipParts";
import { resolveComposerPreset } from "./composerPresetMentions";
import { PierreEntryIcon } from "./PierreEntryIcon";
import { SkillChipIcon } from "./SkillInlineText";

type Theme = "light" | "dark";

// Upload progress and PR state stay with the editor, so the row shows each reference by kind.
const CONTEXT_REFERENCE_ICONS: Record<
  ComposerDraftContextRecord["kind"],
  (label: string, theme: Theme) => ReactElement
> = {
  image: () => <ImageIcon />,
  file: (label, theme) => <PierreEntryIcon pathValue={label} kind="file" theme={theme} />,
  terminal: () => <TerminalIcon />,
  "preview-annotation": () => <MousePointerClickIcon />,
  "review-comment": () => <MessageCircleIcon />,
  thread: () => <MessagesSquareIcon />,
  environment: () => <MonitorIcon />,
};

// Mirrors the editor's chip: only a draft record of the same kind resolves a reference.
function resolvedContextRecord(
  records: ComposerDraftContextRecords,
  kind: string,
  contextId: string,
): ComposerDraftContextRecord | null {
  const entry = records.get(contextId);
  if (entry === undefined || entry.kind !== kind) return null;
  if (entry.kind === "file" && composerFileNeedsReattach(entry.record)) return null;
  return entry;
}

/**
 * The draft as the editor's chips, drawn inert: the collapsed row is a single button that
 * expands the composer, so these chips carry no popovers, links or focus stops.
 */
export function CollapsedComposerPromptPreview(props: {
  prompt: string;
  skills: ReadonlyArray<ServerProviderSkill>;
  presets?: ReadonlyArray<AgentPreset>;
  contextRecords: ComposerDraftContextRecords;
  theme: Theme;
  expanded?: boolean;
}) {
  if (props.expanded === true) return null;
  const keyedSegments = splitPromptIntoComposerSegments(props.prompt).reduce<
    Array<{
      readonly key: number;
      readonly segment: ReturnType<typeof splitPromptIntoComposerSegments>[number];
    }>
  >((acc, segment) => {
    const prev = acc.at(-1);
    const key =
      prev === undefined
        ? 0
        : prev.key +
          (prev.segment.type === "text" ? prev.segment.text.length : prev.segment.source.length);
    acc.push({ key, segment });
    return acc;
  }, []);
  return (
    <span className="inline-block max-w-full truncate align-middle leading-normal">
      {keyedSegments.map(({ key, segment }) => {
        switch (segment.type) {
          case "text":
            return segment.text;
          case "model":
            return segment.source;
          case "preset": {
            const preset = resolveComposerPreset(props.presets ?? [], segment.presetId);
            return preset ? (
              <ContextChip key={key} kind="model">
                <ContextChipLabel>*{preset.name}</ContextChipLabel>
              </ContextChip>
            ) : (
              segment.source
            );
          }
          case "citation":
            return (
              <ContextChip key={key} kind="citation">
                <QuoteIcon aria-hidden="true" />
                <ContextChipLabel className="max-w-[16em]">
                  {assistantCitationLabel(segment.citation)}
                </ContextChipLabel>
              </ContextChip>
            );
          case "mention":
            return (
              <ContextChipShell
                key={key}
                kind="mention"
                icon={<PierreEntryIcon pathValue={segment.path} kind="file" theme={props.theme} />}
                label={fileBasename(segment.path)}
              />
            );
          case "context-reference": {
            const entry = resolvedContextRecord(
              props.contextRecords,
              segment.kind,
              segment.contextId,
            );
            return entry ? (
              <ContextChipShell
                key={key}
                kind={entry.kind}
                icon={CONTEXT_REFERENCE_ICONS[entry.kind](segment.label, props.theme)}
                label={segment.label}
              />
            ) : (
              <ContextChipShell
                key={key}
                state="unresolved"
                icon={<CircleDashedIcon />}
                label={segment.label}
              />
            );
          }
          case "skill": {
            const skill = props.skills.find(
              (candidate) =>
                candidate.name === segment.name && isProviderSkillUserInvocable(candidate),
            );
            return skill ? (
              <ContextChip key={key} kind="skill">
                <SkillChipIcon />
                <ContextChipLabel>{formatProviderSkillDisplayName(skill)}</ContextChipLabel>
              </ContextChip>
            ) : (
              segment.source
            );
          }
        }
      })}
    </span>
  );
}
