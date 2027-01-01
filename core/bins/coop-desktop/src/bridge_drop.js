const dropPaths = new WeakMap();
const pendingDrops = new WeakMap();
async function resolveDroppedFiles(files) {
  const list = Array.from(files ?? []);
  if (list.length > 256) throw new RangeError("Too many dropped files");
  const fresh = list.filter((f) => !dropPaths.has(f) && !pendingDrops.has(f));
  if (fresh.length && typeof wv?.postMessageWithAdditionalObjects === "function") {
    const id = nextReqId++;
    const batch = new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        resolve([]);
      }, 5000);
      pending.set(id, {
        resolve(paths) {
          clearTimeout(timer);
          resolve(paths);
        },
        reject(error) {
          clearTimeout(timer);
          reject(error);
        },
      });
      try {
        wv.postMessageWithAdditionalObjects({ kind: "resolve-drop-paths", id }, fresh);
      } catch (error) {
        clearTimeout(timer);
        pending.delete(id);
        reject(error);
      }
    })
      .then((paths) => {
        if (!Array.isArray(paths) || paths.length !== fresh.length) return;
        fresh.forEach((f, i) => {
          if (typeof paths[i] === "string" && paths[i]) dropPaths.set(f, paths[i]);
        });
      })
      .finally(() => fresh.forEach((f) => pendingDrops.delete(f)));
    fresh.forEach((f) => pendingDrops.set(f, batch));
  }
  await Promise.all(list.map((f) => pendingDrops.get(f)));
  return list.map((f) => dropPaths.get(f) ?? "");
}
window.addEventListener(
  "drop",
  (event) => {
    if (event.dataTransfer?.files?.length)
      void resolveDroppedFiles(event.dataTransfer.files).catch(() => {});
  },
  true,
);
