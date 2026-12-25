// Paint the pressed row before mounting the destination and its subscriptions.
const pending = new WeakMap<Document, Element>();

export function navigateFromSidebar(row: Element, navigate: () => Promise<void>) {
  const doc = row.ownerDocument;
  if (row.getAttribute("aria-busy") === "true") return;
  pending.set(doc, row);
  row.setAttribute("aria-busy", "true");
  const clear = () => row.removeAttribute("aria-busy");
  requestAnimationFrame(() => {
    setTimeout(() => {
      if (pending.get(doc) !== row) return clear();
      pending.delete(doc);
      if (!row.isConnected) return clear();
      void navigate().finally(clear);
    }, 0);
  });
}
