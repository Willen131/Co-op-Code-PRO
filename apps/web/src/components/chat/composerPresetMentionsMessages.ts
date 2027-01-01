import { msg } from "gt-react";

import type { MessageResolver } from "../../i18n/messages";

export function formatAmbiguousPresetTitle(resolve: MessageResolver, name: string): string {
  return resolve(msg('Multiple presets match "{name}". Choose one to send:', { name }));
}

export function formatMissingPresetTaskMessage(resolve: MessageResolver, name: string): string {
  return resolve(
    msg('Add a task description, file mention, or attachment for "{name}" before sending.', {
      name,
    }),
  );
}

export function composerPresetLabel(resolve: MessageResolver, key: "cancel" | "readOnly"): string {
  switch (key) {
    case "cancel":
      return resolve(msg("Cancel"));
    case "readOnly":
      return resolve(msg("Read only"));
  }
}
