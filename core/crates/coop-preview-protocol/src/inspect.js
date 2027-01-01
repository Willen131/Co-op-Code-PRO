export default function inspectElement(el) {
  const clip = (v, limit) => (typeof v === "string" ? v.slice(0, limit) : "");
  const parent = (el) =>
    el.parentElement || el.getRootNode().host || el.ownerDocument.defaultView.frameElement;
  // Framework metadata lives in the page's world. Never execute a component,
  // invoke its getters or walk arbitrary props/state returned by an application.
  const field = (obj, key) => obj && Object.getOwnPropertyDescriptor(obj, key)?.value;
  const int = (v) => (Number.isSafeInteger(v) && v >= 0 ? v : null);
  const stack = [];
  let componentName = null;
  const record = (fn, file, line, col) => {
    const functionName = clip(fn, 256) || null;
    const fileName = clip(file, 1024).split(/[?#]/, 1)[0] || null;
    if ((!fileName && !functionName) || stack.length >= 16) return;
    stack.push({ functionName, fileName, lineNumber: int(line), columnNumber: int(col) });
  };
  function react(fiber) {
    for (let i = 0; fiber && i < 48 && stack.length < 16; i++) {
      const type = field(fiber, "type");
      const render = field(type, "render") || field(type, "type") || type;
      const name = clip(
        field(type, "displayName") || field(render, "displayName") || field(render, "name"),
        256,
      );
      if (name) componentName ||= name;
      const src = field(fiber, "_debugSource");
      if (src || name) {
        record(name, field(src, "fileName"), field(src, "lineNumber"), field(src, "columnNumber"));
      }
      const debug = field(fiber, "_debugStack");
      const trace = field(debug, "stack") ?? (debug instanceof Error ? debug.stack : null);
      for (const row of clip(trace, 4096).split("\n", 12)) {
        const match = row.match(/^\s*at (?:(.*?) \()?(.+):(\d+):(\d+)\)?$/);
        if (match && !/node_modules[\\/]react(-dom)?[\\/]/i.test(row)) {
          record(match[1], match[2], Number(match[3]), Number(match[4]));
        }
      }
      fiber = field(fiber, "return") || field(fiber, "_debugOwner");
    }
  }
  function read(node) {
    const key = Object.getOwnPropertyNames(node).find(
      (k) => k.startsWith("__reactFiber$") || k.startsWith("__reactInternalInstance$"),
    );
    if (key) return react(field(node, key));
    const vue = field(node, "__vueParentComponent") || field(node, "__vue__");
    if (vue) {
      let vm = vue;
      for (let i = 0; i < 16 && vm; i++) {
        const type = field(vm, "type") || field(vm, "$options");
        const name = clip(field(type, "name") || field(type, "__name"), 256);
        componentName ||= name || null;
        record(name, field(type, "__file"));
        vm = field(vm, "parent") || field(vm, "$parent");
      }
      return;
    }
    const loc = field(field(node, "__svelte_meta"), "loc");
    if (loc) return record(null, field(loc, "file"), field(loc, "line"), field(loc, "char"));
    const mark = node
      .getAttribute("data-source")
      ?.slice(0, 1024)
      .match(/^(.+):(\d+):(\d+)$/);
    componentName ||= clip(node.getAttribute("data-component"), 256) || null;
    if (mark) record(componentName, mark[1], Number(mark[2]), Number(mark[3]));
    if (node.localName.includes("-")) componentName ||= node.localName;
  }
  try {
    for (let i = 0; el && i < 12 && !stack.length && !componentName; i++, el = parent(el)) read(el);
  } catch {
    // Revoked proxies or navigated frames carry no reliable metadata.
  }
  const source = stack.find((item) => item.fileName) || stack[0] || null;
  if (source && !source.functionName) source.functionName = componentName;
  return { source, componentName, stack };
}
