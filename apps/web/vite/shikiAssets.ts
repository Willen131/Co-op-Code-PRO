import * as NodeURL from "node:url";
import type { Plugin } from "vite-plus";

// Both the diff worker and the main thread use Shiki's dynamic imports.
// Keep those boundaries and let both graphs share the same hashed assets.
export function shikiAssetsPlugin(): Plugin {
  return {
    name: "coop:shiki-assets",
    apply: "build",
    transform: {
      filter: {
        id: /\/node_modules\/(?:shiki\/dist\/wasm|@shikijs\/langs\/dist\/emacs-lisp)\.mjs$/,
      },
      async handler(_code, id) {
        if (id.endsWith("/wasm.mjs")) {
          // Shiki ships onig.wasm alongside its base64 wrapper. Its engine
          // expects the instance exports, while Vite's ?init returns the instance.
          return `
            import init from "./onig.wasm?init";
            export async function getWasmInstance(imports) {
              return (await init(imports)).exports;
            }
            export default getWasmInstance;
          `;
        }

        const { default: grammars } = await import(NodeURL.pathToFileURL(id).href);
        const ref = this.emitFile({
          type: "asset",
          name: "emacs-lisp.json",
          source: JSON.stringify(grammars),
        });
        return `
          const response = await fetch(import.meta.ROLLUP_FILE_URL_${ref});
          if (!response.ok) throw new Error("Could not load Emacs Lisp grammar: " + response.status);
          export default (await response.json()).map(Object.freeze);
        `;
      },
    },
  };
}
