// Loads lilytub.wasm and the data bundle, then typesets the scores the
// page sends.  Runs in a Web Worker so that a long run (or an endless
// loop in a score's Scheme code) never blocks the page.

import { LilyTub, unpackData } from "./lilytub.js"
import { fetchChecked, loadManifest, loadWasm } from "./load.js"

/** The text fonts in the data bundle, for the page to draw the SVG text
 * with the fonts LilyTub measured it with. */
const TEXT_FONTS = [
  [/^fonts\/otf\/C059-(\w+)\.otf$/, "C059"],
  [/^fonts\/otf\/NimbusSans-(\w+)\.otf$/, "Nimbus Sans"],
  [/^fonts\/otf\/NimbusMonoPS-(\w+)\.otf$/, "Nimbus Mono PS"],
  [/^fonts\/otf\/texgyreschola-(\w+)\.otf$/, "TeX Gyre Schola"],
  [/^fonts\/otf\/texgyreheros-(\w+)\.otf$/, "TeX Gyre Heros"],
  [/^fonts\/otf\/texgyrecursor-(\w+)\.otf$/, "TeX Gyre Cursor"],
]

function fontStyle(variant) {
  const v = variant.toLowerCase()
  const bold = v.startsWith("bold") || v.startsWith("bd")
  const italic = v.includes("ita")
  return { weight: bold ? "700" : "400", style: italic ? "italic" : "normal" }
}

async function loadData(url) {
  const bytes = new Uint8Array(await (await fetchChecked(url)).arrayBuffer())
  // A server may already have removed the gzip layer.
  if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) return unpackData(bytes)
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("gzip"))
  return unpackData(new Uint8Array(await new Response(stream).arrayBuffer()))
}

const ready = (async () => {
  const manifest = await loadManifest()
  const [module, data] = await Promise.all([loadWasm(manifest.wasm), loadData(manifest.data)])
  const fonts = []
  for (const [path, bytes] of data) {
    for (const [pattern, family] of TEXT_FONTS) {
      const match = path.match(pattern)
      if (match) fonts.push({ family, ...fontStyle(match[1]), data: bytes.slice() })
    }
  }
  const lilytub = new LilyTub(module, data)
  // Starting up takes longer than typesetting a short score; done here,
  // it is not counted in the time the page shows for the first score.
  await lilytub.prepare()
  postMessage({ type: "ready", version: manifest.version, fonts })
  return lilytub
})()

ready.catch((error) => postMessage({ type: "failed", message: String(error) }))

onmessage = async ({ data: message }) => {
  if (message.type !== "compile") return
  const lilytub = await ready
  const started = performance.now()
  const result = await lilytub.compile(message.source, {
    format: message.format,
    crop: message.crop,
    settings: message.settings,
    onLog: (stream, line) => postMessage({ type: "log", id: message.id, stream, line }),
  })
  // Copies, so that each file has a buffer of its own to transfer.
  const files = Object.fromEntries([...result.files].map(([name, bytes]) => [name, bytes.slice()]))
  postMessage(
    {
      type: "result",
      id: message.id,
      exitCode: result.exitCode,
      files,
      milliseconds: performance.now() - started,
    },
    Object.values(files).map((bytes) => bytes.buffer),
  )
}
