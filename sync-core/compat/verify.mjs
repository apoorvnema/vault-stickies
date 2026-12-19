// Reads what the Rust tests wrote (target/compat-rust-out.json) and checks
// that the plugin's own code decrypts and parses it.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import * as p from "./plugin.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const src = path.join(here, "../target/compat-rust-out.json");
if (!fs.existsSync(src)) {
  console.error(`${src} is missing: run \`cargo test --test compat\` first`);
  process.exit(1);
}
const data = JSON.parse(fs.readFileSync(src, "utf8"));
const bytes = (s) => new Uint8Array(Buffer.from(s, "base64"));
let failures = 0;
const check = (ok, what) => { if (!ok) { failures++; console.error(`FAIL ${what}`); } else console.log(`ok   ${what}`); };

for (const [i, f] of data.files.entries()) {
  const dec = new Uint8Array(await p.decryptArrayBuffer(bytes(f.enc).buffer, data.password));
  check(Buffer.from(dec).equals(Buffer.from(bytes(f.plain))), `file ${i} decrypts in the plugin`);
}
for (const n of data.names) {
  check((await p.decryptBase64urlToString(n.enc, data.password)) === n.plain, `name ${JSON.stringify(n.plain)} decrypts in the plugin`);
}
const meta = p.deserializeMetadataOnRemote(data.metadata.text);
check(JSON.stringify(meta.deletions) === JSON.stringify(data.metadata.deletions), "metadata written by Rust parses in the plugin");
const metaEnc = new Uint8Array(await p.decryptArrayBuffer(bytes(data.metadata.enc).buffer, data.password));
const meta2 = p.deserializeMetadataOnRemote(new TextDecoder().decode(metaEnc));
check(JSON.stringify(meta2.deletions) === JSON.stringify(data.metadata.deletions), "encrypted metadata written by Rust parses in the plugin");

if (failures) { console.error(`${failures} check(s) failed`); process.exit(1); }
console.log("all checks passed: the plugin reads what the Rust core writes");
