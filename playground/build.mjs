// Assembles the playground site: the page and its scripts (bundled with
// esbuild), the lilytub binary built for wasm32-wasip1, LilyTub's data
// tree packed into one gzipped bundle and rumpl built for
// wasm32-unknown-unknown (crates/playground-audio), which plays the MIDI
// files.
//
// Usage: node build.mjs [WASM] [OUT_DIR] [AUDIO_WASM]

import fs from "node:fs"
import path from "node:path"
import zlib from "node:zlib"
import crypto from "node:crypto"
import { fileURLToPath } from "node:url"
import * as esbuild from "esbuild"

const here = path.dirname(fileURLToPath(import.meta.url))
const root = path.dirname(here)
const wasmPath = path.resolve(
  process.argv[2] ?? path.join(root, "target/wasm32-wasip1/release/lilytub.wasm"),
)
const outDir = path.resolve(process.argv[3] ?? path.join(root, "target/playground"))
const audioWasmPath = path.resolve(
  process.argv[4] ?? path.join(root, "target/wasm32-unknown-unknown/wasm/lilytub_playground_audio.wasm"),
)
const dataDir = path.join(root, "crates/lilytub/data")

/** Every file under `dir`, as paths relative to it, sorted. */
function walk(dir, prefix = "") {
  return fs
    .readdirSync(dir, { withFileTypes: true })
    .flatMap((entry) => {
      const rel = prefix + entry.name
      if (entry.isDirectory()) return walk(path.join(dir, entry.name), `${rel}/`)
      if (entry.name === "GNUmakefile" || entry.name === ".DS_Store") return []
      return [rel]
    })
    .sort()
}

/** The format `unpackData` in src/lilytub.js reads. */
function packData() {
  const files = walk(dataDir).map((rel) => [rel, fs.readFileSync(path.join(dataDir, rel))])
  const header = Buffer.from(JSON.stringify(files.map(([rel, data]) => [rel, data.length])))
  const length = Buffer.alloc(4)
  length.writeUInt32LE(header.length)
  return zlib.gzipSync(Buffer.concat([length, header, ...files.map(([, data]) => data)]), {
    level: 9,
  })
}

/** Writes `data` under a name containing its hash, so that a new build
 * never meets a stale copy in a cache, and returns that name. */
function writeHashed(name, data) {
  const hash = crypto.createHash("sha256").update(data).digest("hex").slice(0, 12)
  const ext = name.slice(name.indexOf("."))
  const hashed = `${name.slice(0, name.indexOf("."))}-${hash}${ext}`
  fs.writeFileSync(path.join(outDir, hashed), data)
  return hashed
}

for (const [file, target] of [
  [wasmPath, "playground-wasm"],
  [audioWasmPath, "playground-audio-wasm"],
]) {
  if (!fs.existsSync(file)) {
    console.error(`${file} is missing; build it with \`make ${target}\``)
    process.exit(1)
  }
}

fs.rmSync(outDir, { recursive: true, force: true })
fs.mkdirSync(outDir, { recursive: true })
// icon.png is the project's icon cropped to a square and scaled to 64 px
// (twice the size it is shown at), not the full-size one, which is 0.8 MB.
for (const name of ["index.html", "style.css", "icon.png"]) {
  fs.copyFileSync(path.join(here, "src", name), path.join(outDir, name))
}
// The workers are loaded as `new URL("./worker.js", import.meta.url)`, so
// the bundles keep their names.
await esbuild.build({
  entryPoints: ["app.js", "worker.js", "audio-worker.js"].map((name) => path.join(here, "src", name)),
  outdir: outDir,
  bundle: true,
  format: "esm",
  target: "es2022",
  minify: true,
  sourcemap: true,
  legalComments: "linked",
  logLevel: "warning",
})

const version = JSON.parse(
  fs.readFileSync(path.join(root, "Cargo.toml"), "utf8").match(/^version = (".*")$/m)[1],
)
const manifest = {
  version,
  wasm: writeHashed("lilytub.wasm", fs.readFileSync(wasmPath)),
  data: writeHashed("data.bin.gz", packData()),
  audio: writeHashed("audio.wasm", fs.readFileSync(audioWasmPath)),
}
fs.writeFileSync(path.join(outDir, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`)
// GitHub Pages would otherwise run the site through Jekyll.
fs.writeFileSync(path.join(outDir, ".nojekyll"), "")

for (const name of [manifest.wasm, manifest.data, manifest.audio]) {
  const size = fs.statSync(path.join(outDir, name)).size
  console.log(`${name}: ${(size / 1e6).toFixed(1)} MB`)
}
console.log(`Wrote ${outDir}`)
