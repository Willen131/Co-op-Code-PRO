export default function pickElements(inspect) {
  globalThis.cancelCoopPicker?.();
  return new Promise((resolve) => {
    const abort = new AbortController();
    const { signal } = abort;
    const selected = [];
    const trail = [];
    const shields = [];
    const MAX_ITEMS = 20;
    let active = null;
    let locked = false;
    const clip = (v, limit) => (typeof v === "string" ? v.slice(0, limit) : "");
    const parent = (el) =>
      el.parentElement || el.getRootNode().host || el.ownerDocument.defaultView.frameElement;
    const publicUrl = (url) => clip(url, 2048).split(/[?#]/, 1)[0];

    function localSelector(el, root) {
      const unique = (s) => {
        const found = root.querySelectorAll(s);
        return found.length === 1 && found[0] === el;
      };
      const parts = [];
      for (let node = el; node && parts.length < 32; node = node.parentElement) {
        const tag = CSS.escape(node.localName);
        const choices = [];
        if (node.id && node.id.length <= 128) choices.push("#" + CSS.escape(node.id));
        for (const key of ["data-testid", "data-test-id", "data-cy"]) {
          const val = node.getAttribute(key);
          if (val && /^[\w.-]{1,100}$/.test(val)) choices.push(tag + "[" + key + '="' + val + '"]');
        }
        // Skip generated classes. Escaping a CSS Modules hash only makes it valid
        // syntax, not a reliable selector for the next compilation.
        for (let index = 0; index < Math.min(8, node.classList.length); index++) {
          const cls = node.classList[index];
          if (/^[a-z][a-z-]{1,40}$/.test(cls) && !/^(css-|sc-|tw-|jsx-)/.test(cls))
            choices.push("." + cls);
        }
        choices.push(tag);
        for (const s of choices) {
          const candidate = [s, ...parts].join(" > ");
          if (unique(candidate)) return candidate;
        }
        let ordinal = 1;
        for (let sib = node.previousElementSibling; sib; sib = sib.previousElementSibling) {
          if (sib.localName === node.localName) ordinal++;
        }
        parts.unshift(tag + ":nth-of-type(" + ordinal + ")");
        const path = parts.join(" > ");
        if (unique(path)) return path;
      }
      return parts.join(" > ");
    }
    function selector(el) {
      const chain = [];
      for (let i = 0; i < 12 && el; i++) {
        const root = el.getRootNode();
        chain.unshift(localSelector(el, root));
        el = root.host || el.ownerDocument.defaultView.frameElement;
      }
      return clip(chain.join(" >>> "), 4096);
    }

    function bounds(el) {
      const rect = el.getBoundingClientRect();
      let { x, y, width, height } = rect;
      let win = el.ownerDocument.defaultView;
      for (let i = 0; win !== window && win && i < 8; i++) {
        const frame = win.frameElement;
        if (!frame) break;
        win = frame.ownerDocument.defaultView;
        const style = win.getComputedStyle(frame);
        const box = frame.getBoundingClientRect();
        const sx = box.width / (frame.offsetWidth || 1);
        const sy = box.height / (frame.offsetHeight || 1);
        x = box.x + (x + frame.clientLeft + parseFloat(style.paddingLeft)) * sx;
        y = box.y + (y + frame.clientTop + parseFloat(style.paddingTop)) * sy;
        width *= sx;
        height *= sy;
      }
      return { x, y, width, height, left: x, top: y, right: x + width, bottom: y + height };
    }
    const layout = [
      "display",
      "position",
      "box-sizing",
      "width",
      "height",
      "margin",
      "padding",
      "border",
      "border-radius",
      "overflow",
      "z-index",
      "flex-direction",
      "justify-content",
      "align-items",
      "gap",
      "grid-template-columns",
      "grid-template-rows",
      "font-size",
      "font-weight",
      "line-height",
      "text-align",
      "color",
      "background-color",
      "opacity",
    ];
    function serialize(el) {
      const doc = el.ownerDocument;
      const tagName = clip(el.localName, 128);
      const cs = doc.defaultView.getComputedStyle(el);
      const styles = layout.map((name) => name + ": " + clip(cs.getPropertyValue(name), 128) + ";");
      // Avoid cloning large DOM trees, custom elements and form values.
      const walker = doc.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      let text = "";
      for (let i = 0; i < 64 && text.length < 1024; i++) {
        const node = walker.nextNode();
        if (!node) break;
        if (!node.parentElement.closest("input,textarea,select,script,style,[contenteditable]")) {
          text += clip(node.data, 1024 - text.length);
        }
      }
      text = text.trim();
      const safe = text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
      const image = el.getAttribute("src")?.startsWith("data:") ? ' src="[truncated]"' : "";
      return {
        tagName,
        text,
        selector: selector(el),
        rect: bounds(el),
        htmlPreview: clip("<" + tagName + image + ">" + safe + "</" + tagName + ">", 4000),
        styles: clip(styles.join("\n"), 4000),
        url: publicUrl(doc.URL),
        title: clip(doc.title, 512),
        ...inspect(el),
      };
    }

    const host = document.createElement("div");
    host.setAttribute("data-coop-picker-root", "");
    const shadow = host.attachShadow({ mode: "closed" });
    const add = (name, className, root = shadow) => {
      const node = document.createElement(name);
      node.className = className;
      root.append(node);
      return node;
    };
    const css = [
      ":host{all:initial!important;position:fixed!important;inset:0!important;width:0!important;height:0!important;margin:0!important;padding:0!important;border:0!important;background:transparent!important;overflow:visible!important;pointer-events:none!important;z-index:2147483647!important}",
      ":host::backdrop{pointer-events:none;background:transparent}",
      "div{position:fixed;pointer-events:none;box-sizing:border-box;border-radius:4px}",
      ".shield{pointer-events:auto;cursor:crosshair}",
      ".hover{border:2px solid #3488ff;background:#3488ff24}",
      ".sel{border:2px solid #10b981;background:#10b98124}",
      ".tip,.bar{font:12px/1.4 system-ui;color:white;background:#0f172af5;padding:6px 10px;white-space:nowrap}",
      ".tip{max-width:90vw;overflow:hidden;text-overflow:ellipsis}",
      ".bar{bottom:16px;left:50%;transform:translateX(-50%);pointer-events:auto}",
      "button{margin-left:6px;cursor:pointer;background:#ffffff22;color:white;border:0;border-radius:4px;padding:4px 8px}",
      "button:first-of-type{background:#047857}",
    ].join("");
    let styled = false;
    if (typeof CSSStyleSheet === "function" && "adoptedStyleSheets" in shadow) {
      try {
        const sheet = new CSSStyleSheet();
        sheet.replaceSync(css);
        shadow.adoptedStyleSheets = [sheet];
        styled = true;
      } catch {
        styled = false;
      }
    }
    if (!styled) {
      host.style.cssText =
        "position:fixed;inset:0;width:0;height:0;margin:0;padding:0;border:0;background:transparent;overflow:visible;pointer-events:none;z-index:2147483647";
      add("style", "").textContent = css;
    }
    const shade = add("span", "");
    const layer = add("span", "");
    const hover = add("div", "hover");
    const tip = add("div", "tip");
    const bar = add("div", "bar");
    const count = add("span", "", bar);
    bar.hidden = tip.hidden = hover.hidden = true;
    // A modal makes its siblings inert even in the top layer.
    const modal = Array.from(document.querySelectorAll("dialog:modal")).at(-1);
    const container = modal || document.documentElement;
    if (!container) return resolve(null);
    let popoverReady = false;
    if (typeof host.showPopover === "function") {
      try {
        host.popover = "manual";
        popoverReady = true;
      } catch {
        popoverReady = false;
      }
    }
    container.append(host);
    if (popoverReady && host.isConnected) {
      try {
        if (!host.matches?.(":popover-open")) host.showPopover();
      } catch {
        // Remove popover so UA [popover]:not(:popover-open){display:none} does not hide the fallback overlay.
        host.removeAttribute("popover");
      }
    }

    function finish(value) {
      if (signal.aborted) return;
      abort.abort();
      clearTimeout(timer);
      resize.disconnect();
      host.remove();
      if (globalThis.cancelCoopPicker === cancel) delete globalThis.cancelCoopPicker;
      resolve(value);
    }
    function cancel() {
      finish(null);
    }
    function confirm() {
      const targets = selected.length ? selected : active ? [active] : [];
      const elements = targets.filter((el) => el.isConnected).map(serialize);
      if (elements.length) {
        finish({
          ...elements[0],
          elements,
          url: publicUrl(location.href),
          title: clip(document.title, 512),
        });
      }
    }
    function position(box, rect) {
      for (const key of ["left", "top", "width", "height"]) box.style[key] = rect[key] + "px";
    }
    function render() {
      if (!host.isConnected) return cancel();
      for (const [frame, shield] of shields) position(shield, bounds(frame));
      for (const [idx, el] of selected.entries()) position(layer.children[idx], bounds(el));
      hover.hidden = tip.hidden = !active?.isConnected;
      if (hover.hidden) return;
      const rect = bounds(active);
      position(hover, rect);
      const width = visualViewport?.width ?? innerWidth;
      const dx = visualViewport?.offsetLeft ?? 0;
      const dy = visualViewport?.offsetTop ?? 0;
      tip.style.left = Math.max(dx, Math.min(rect.x, dx + width - tip.offsetWidth)) + "px";
      tip.style.top =
        (rect.top - dy > tip.offsetHeight + 8 ? rect.top - tip.offsetHeight - 5 : rect.bottom + 5) +
        "px";
    }
    const resize = new ResizeObserver(render);
    function watch() {
      resize.disconnect();
      for (const el of selected) resize.observe(el);
      if (active) resize.observe(active);
      for (const [frame] of shields) resize.observe(frame);
      render();
    }
    function update() {
      layer.replaceChildren();
      for (let i = 0; i < selected.length; i++) add("div", "sel", layer);
      count.textContent = String(selected.length);
      count.dataset.coopPickerCount = count.textContent;
      bar.hidden = !selected.length;
      watch();
    }
    function focus(el) {
      if (!el || el === active) return;
      active = el;
      const name = inspect(el).componentName;
      tip.textContent = el.localName + (name ? " <" + name + ">" : "") + "   ⇧ + Click";
      watch();
    }
    function choose(el, event) {
      if (!el || !event.isTrusted) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      const idx = selected.indexOf(el);
      const multi = event.shiftKey || event.ctrlKey || event.metaKey;
      if (multi && idx >= 0) selected.splice(idx, 1);
      else if (idx < 0 && selected.length < MAX_ITEMS) selected.push(el);
      if (multi) update();
      else confirm();
    }
    function keydown(e) {
      if (!e.isTrusted || e.isComposing) return;
      const actions = {
        Escape: cancel,
        Enter: confirm,
        Backspace: () => {
          selected.pop();
          update();
        },
      };
      const action = Object.hasOwn(actions, e.key) && actions[e.key];
      if (action) {
        e.preventDefault();
        e.stopImmediatePropagation();
        action();
        return;
      }
      if (!active) return;
      let next;
      if (e.key === "ArrowUp") {
        next = parent(active);
        if (next) trail.push(active);
      } else if (e.key === "ArrowDown") next = trail.pop() || active.firstElementChild;
      else if (e.key === "ArrowLeft") next = active.previousElementSibling;
      else if (e.key === "ArrowRight") next = active.nextElementSibling;
      if (!next || next === host) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      locked = true;
      focus(next);
    }

    const button = (action, label, fn) => {
      const btn = add("button", "", bar);
      btn.type = "button";
      btn.textContent = label;
      btn.dataset.coopPickerAction = action;
      btn.addEventListener(
        "click",
        (e) => {
          e.stopPropagation();
          if (e.isTrusted) fn();
        },
        { signal },
      );
    };
    button("done", "✓ Enter", confirm);
    button("clear", "↶", () => {
      selected.length = 0;
      update();
    });
    button("cancel", "× Esc", cancel);
    function protectFrame(frame) {
      const shield = add("div", "shield", shade);
      shields.push([frame, shield]);
      shield.addEventListener("pointermove", () => focus(frame), { signal });
      shield.addEventListener("click", (e) => choose(frame, e), { signal });
    }
    let frames = 0;
    function install(win, depth) {
      const listen = (name, fn) => win.addEventListener(name, fn, { capture: true, signal });
      const target = (e) => e.composedPath().find((n) => n?.nodeType === 1);
      listen("keydown", keydown);
      listen("scroll", render);
      listen("resize", render);
      listen("pointermove", (e) => {
        if (e.target === host) return;
        trail.length = 0;
        locked = false;
        focus(target(e));
      });
      for (const name of [
        "pointerdown",
        "pointerup",
        "mousedown",
        "mouseup",
        "auxclick",
        "contextmenu",
      ]) {
        listen(name, (e) => {
          if (e.target === host) return;
          e.preventDefault();
          e.stopImmediatePropagation();
        });
      }
      listen("click", (e) => {
        if (e.target !== host) choose(locked ? active : target(e), e);
      });
      if (depth >= 3) return;
      for (const iframe of win.document.querySelectorAll("iframe")) {
        if (++frames > 32) break;
        if (iframe.contentDocument) install(iframe.contentWindow, depth + 1);
        else protectFrame(iframe);
      }
    }

    const timer = setTimeout(cancel, 110000);
    globalThis.cancelCoopPicker = cancel;
    window.addEventListener("pagehide", cancel, { capture: true, signal });
    modal?.addEventListener("close", cancel, { signal });
    window.visualViewport?.addEventListener("scroll", render, { signal });
    window.visualViewport?.addEventListener("resize", render, { signal });
    install(window, 0);
    watch();
  });
}
