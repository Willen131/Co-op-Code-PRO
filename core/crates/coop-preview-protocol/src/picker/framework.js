export default function frameworkHints(targets, inspect) {
  return targets.map(([selector, tag]) => {
    try {
      const path = selector.split(" >>> ");
      if (path.length > 12) return null;
      let root = document;
      let node = null;
      for (const part of path) {
        node = root?.querySelector(part);
        if (!node) return null;
        root = node.shadowRoot || node.contentDocument;
      }
      return node?.localName === tag ? inspect(node) : null;
    } catch {
      // A navigation or cross-origin frame can invalidate the selected path.
      return null;
    }
  });
}
