// Bundles the Remotely Sync plugin's encrypt.ts and metadataOnRemote.ts into
// plugin.mjs. Set REMOTELY_SYNC_DIR to a checkout of the plugin
// (default: ../../../remotely-sync).
import { build } from "esbuild";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const dir = path.resolve(process.env.REMOTELY_SYNC_DIR || path.join(here, "../../../remotely-sync"));

await build({
  entryPoints: [path.join(here, "entry.ts")],
  bundle: true,
  format: "esm",
  platform: "node",
  outfile: path.join(here, "plugin.mjs"),
  nodePaths: [path.join(here, "node_modules")],
  banner: { js: "globalThis.window ??= globalThis;" },
  plugins: [{
    name: "paths",
    setup(b) {
      b.onResolve({ filter: /^REMOTELY_SYNC\// }, (a) => ({ path: path.join(dir, a.path.slice("REMOTELY_SYNC/".length) + ".ts") }));
      b.onResolve({ filter: /^obsidian$/ }, () => ({ path: path.join(here, "obsidian-stub.js") }));
    },
  }],
  logLevel: "warning",
});
console.log(`bundled plugin code from ${dir}`);
