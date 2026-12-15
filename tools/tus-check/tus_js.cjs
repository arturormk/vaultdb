// Drive VaultDB's tus endpoint with the official JS client (tus-js-client).
const { createRequire } = require("node:module");
const fs = require("node:fs");
const crypto = require("node:crypto");
const [, , modDir, port, vault, src] = process.argv;
const tus = createRequire(modDir + "/")("tus-js-client");
const token = fs.readFileSync(vault + "/.vaultdb/server.token", "utf8").trim();
const data = fs.readFileSync(src);
const sha = (b) => crypto.createHash("sha256").update(b).digest("hex");
const opts = (extra) => ({
  endpoint: `http://127.0.0.1:${port}/uploads`,
  headers: { Authorization: `Bearer ${token}` },
  chunkSize: 5 << 20,
  metadata: { path: "assets/js.bin" },
  retryDelays: [0, 200, 500],
  ...extra,
});

(async () => {
  // Abort once 20 MB have been sent, then resume with the upload URL.
  const url = await new Promise((resolve, reject) => {
    const up = new tus.Upload(data, opts({
      onError: reject,
      onChunkComplete: (_c, sent) => {
        if (sent >= 20 << 20) up.abort().then(() => resolve(up.url));
      },
    }));
    up.start();
  });
  console.log("aborted; upload url", url);
  const res = await fetch(url, { method: "HEAD", headers: { Authorization: `Bearer ${token}`, "Tus-Resumable": "1.0.0" } });
  console.log("server has", res.headers.get("upload-offset"), "of", res.headers.get("upload-length"));
  await new Promise((resolve, reject) => {
    const up = new tus.Upload(data, opts({ uploadUrl: url, onError: reject, onSuccess: resolve }));
    up.start();
  });
  const got = fs.readFileSync(vault + "/assets/js.bin");
  console.log("resumed and committed:", sha(got) === sha(data) ? "identical" : "DIFFERENT");
  const info = await (await fetch(url, { headers: { Authorization: `Bearer ${token}` } })).json();
  console.log("result:", info.done, info.result.path, info.result.revision.slice(0, 20) + "…");

  // A path that is taken: refused when the upload is created.
  await new Promise((resolve) => {
    const up = new tus.Upload(data, opts({
      onError: (e) => { console.log("taken path refused:", String(e).split("\n")[0].slice(0, 140)); resolve(); },
      onSuccess: () => { console.log("ERROR: overwrote an existing file"); resolve(); },
    }));
    up.start();
  });
})().catch((e) => { console.error("FAILED", e); process.exit(1); });
