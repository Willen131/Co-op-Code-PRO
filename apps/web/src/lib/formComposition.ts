// WebKit can dispatch the Enter that accepted a candidate just after compositionend.
// Use the event clock and the same editing host, so unrelated fields stay responsive.
const COMMIT_GRACE_MS = 50;
const OWN_KEYBOARD_HANDLING =
  '[data-terminal-owner], [role="terminal"], .xterm, [data-server-browser-surface], [data-preview-viewport], .monaco-editor, [data-composer-rich-text], .ProseMirror, .tiptap';

function editingHost(event: Event): Element | null {
  const target = event.composedPath()[0];
  if (!(target instanceof Element)) return null;
  const field = target.closest('input, textarea, [contenteditable]:not([contenteditable="false"])');
  return field?.closest(OWN_KEYBOARD_HANDLING) ? null : field;
}

export function guardFormComposition(owner: Window): () => void {
  const sessions = new WeakMap<Element, number>();
  const controller = new AbortController();
  const options = { capture: true, signal: controller.signal };
  owner.addEventListener(
    "compositionstart",
    (event) => {
      const field = editingHost(event);
      if (field) sessions.set(field, Infinity);
    },
    options,
  );
  owner.addEventListener(
    "compositionend",
    (event) => {
      const field = editingHost(event);
      if (field) sessions.set(field, event.timeStamp);
    },
    options,
  );
  owner.addEventListener(
    "focusout",
    (event) => {
      const field = editingHost(event);
      if (field) sessions.delete(field);
    },
    options,
  );
  owner.addEventListener(
    "submit",
    (event) => {
      // A native implicit submit can follow a composing keydown even when
      // the field's keyboard handlers never ran. Keep the candidate action.
      const field = owner.document.activeElement;
      if (!(field instanceof HTMLInputElement) || field.form !== event.target) return;
      if (sessions.get(field) !== Infinity) return;
      event.preventDefault();
      event.stopImmediatePropagation();
    },
    options,
  );
  owner.addEventListener(
    "keydown",
    (event) => {
      if (event.key !== "Enter" && event.code !== "Enter" && event.code !== "NumpadEnter") return;
      const field = editingHost(event);
      if (!field) return;
      const ended = sessions.get(field);
      const composing = event.isComposing || event.keyCode === 229 || ended === Infinity;
      const afterCommit =
        ended !== undefined &&
        event.timeStamp >= ended &&
        event.timeStamp - ended < COMMIT_GRACE_MS;
      if (!composing && !afterCommit) return;
      // Keep the native IME default action, but suppress a post-commit implicit form submit.
      if (afterCommit) {
        sessions.delete(field);
        event.preventDefault();
      }
      event.stopImmediatePropagation();
    },
    options,
  );
  return () => controller.abort();
}
