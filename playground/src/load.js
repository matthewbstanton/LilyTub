// Loading the site's files, shared by the playground's workers.

export async function fetchChecked(url, options) {
  const response = await fetch(url, options)
  if (!response.ok) throw new Error(`cannot load ${url}: HTTP ${response.status}`)
  return response
}

/** The site's manifest.json, written by build.mjs. */
export async function loadManifest() {
  return (await fetchChecked("manifest.json", { cache: "no-cache" })).json()
}

export async function loadWasm(url) {
  try {
    return await WebAssembly.compileStreaming(fetchChecked(url))
  } catch {
    // Servers that send no `application/wasm` content type.
    return WebAssembly.compile(await (await fetchChecked(url)).arrayBuffer())
  }
}
