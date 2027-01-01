// Included in the desktop bridge closure. Only outstanding requests own a timer.
const topologyTimeoutMs = 5000;
let topologyRead;

function topologyTimeout(reject, id) {
  return setTimeout(() => {
    if (id !== undefined) pending.delete(id);
    reject(new Error("Desktop topology read timed out"));
  }, topologyTimeoutMs);
}

function invokeTopology() {
  if (wv && typeof wv.postMessage === "function") return inv(topologyChannel);
  // Alternate IPC hosts don't use the WebView pending map.
  return new Promise((resolve, reject) => {
    const timer = topologyTimeout(reject);
    Promise.resolve()
      .then(() => inv(topologyChannel))
      .then(resolve, reject)
      .finally(() => clearTimeout(timer));
  });
}

function readBootstraps() {
  if (topologyRead) return topologyRead;
  const request = invokeTopology()
    .then((rows) => {
      if (!Array.isArray(rows)) throw new Error("Invalid desktop topology reply");
      // A restart supersedes in-flight reads, including their synchronous cache updates.
      if (topologyRead !== request) return topologyRead ?? state.bootstraps.slice();
      state.bootstraps = rows.slice();
      B.localEnvironmentBootstraps = state.bootstraps;
      return rows;
    })
    .finally(() => {
      if (topologyRead === request) topologyRead = undefined;
    });
  topologyRead = request;
  return request;
}

sub(topologyChanged, () => {
  topologyRead = undefined;
  void readBootstraps().catch(() => {});
});
