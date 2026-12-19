// Writes ../tests/fixtures/remotely-sync.json: data encrypted and serialized
// by the plugin's own code, which the Rust tests must read back.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import * as p from "./plugin.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const password = "correct horse battery staple";
const b64 = (buf) => Buffer.from(buf).toString("base64");

const texts = [
  "",
  "---\ncolor: yellow\ncssclasses: [sticky, sticky-yellow]\ncreated: 2026-12-17 18:02\nupdated: 2026-12-17 18:05\ntags: [sticky]\n---\n# Groceries\n- [ ] milk\n",
  "Unicode: नमस्ते, 日本語, emoji 🗒️\n",
  "x".repeat(70000),
];
const names = ["Sticky/", "Sticky/Groceries.md", "Sticky/नमस्ते 🗒️.md", "_remotely-secure-metadata-on-remote.json"];

const files = [];
for (const t of texts) {
  const plain = new TextEncoder().encode(t);
  const enc = await p.encryptArrayBuffer(plain.buffer, password);
  files.push({ plain: b64(plain), enc: b64(enc) });
}
const encNames = [];
for (const n of names) encNames.push({ plain: n, enc: await p.encryptStringToBase64url(n, password) });

const deletions = [
  { key: "Sticky/Old.md", actionWhen: 1766000000000 },
  { key: "Notes/Other.md", actionWhen: 1766000001000 },
];
const metadataText = p.serializeMetadataOnRemote({ deletions });
const metadataEnc = await p.encryptArrayBuffer(new TextEncoder().encode(metadataText).buffer, password);

const out = { password, files, names: encNames, metadata: { text: metadataText, deletions, enc: b64(metadataEnc) } };
const dest = path.join(here, "../tests/fixtures/remotely-sync.json");
fs.writeFileSync(dest, JSON.stringify(out, null, 2) + "\n");
console.log(`wrote ${dest}`);
