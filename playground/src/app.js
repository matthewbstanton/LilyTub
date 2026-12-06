import { examples } from "./examples.js"
import { ARTICULATE_CODE, usesArticulate } from "./articulate.js"
import { AudioPlayer } from "./audio.js"
import { DEBUG_OPTIONS, debugSettings } from "./debug.js"
import { createEditor } from "./editor.js"
import { midiTiming } from "./midi-timing.js"

const $ = (id) => document.getElementById(id)
const log = $("log")
const pages = $("pages")
const status = $("status")
const engraveButton = $("engrave")
const auto = $("auto")
const crop = $("crop")
const playButton = $("play")
const articulate = $("articulate")
const articulateLabel = articulate.closest("label")
const articulateTitle = articulateLabel.title
/** Whether the source puts music through \articulate itself. */
let articulatedInSource = false

/** Shows the Articulate checkbox as on and unchangeable while the source
 * applies \articulate itself (the setting is then not used), and as the
 * user set it otherwise. */
function updateArticulate(text) {
  articulatedInSource = usesArticulate(text, source.syntaxTree() ?? undefined)
  articulate.disabled = articulatedInSource
  articulate.checked = articulatedInSource || (settings.articulate ?? false)
  articulateLabel.classList.toggle("disabled", articulatedInSource)
  articulateLabel.title = articulatedInSource ? "The score applies \\articulate itself" : articulateTitle
}

const STORAGE_KEY = "lilytub-playground"
/** A run taking longer than this is taken to be stuck. */
const TIMEOUT_MS = 60_000
const AUTO_DELAY_MS = 500

const settings = JSON.parse(localStorage.getItem(`${STORAGE_KEY}:settings`) ?? "{}")
const saveSettings = () => localStorage.setItem(`${STORAGE_KEY}:settings`, JSON.stringify(settings))

// ---------------------------------------------------------------------
// Editor

/** Counts the edits, so that the pages are known to have been engraved
 * from the text as it is (see `highlightSelection`). */
let sourceVersion = 0

const source = createEditor($("editor"), {
  onChange: (text) => {
    sourceVersion++
    localStorage.setItem(`${STORAGE_KEY}:source`, text)
    updateArticulate(text)
    if (auto.checked) scheduleEngrave()
  },
  onSelect: (range) => {
    selection = range
    highlightSelection()
    scrollToSelection()
  },
  onRun: () => engrave(),
})

function setSource(text) {
  source.value = text
}

const goTo = (line, column) => source.goTo(line, column)

const select = $("examples")
for (const [index, example] of examples.entries()) {
  select.add(new Option(example.name, String(index)))
}
select.addEventListener("change", () => {
  setSource(examples[Number(select.value)].source)
  select.selectedIndex = 0
  engrave()
})

const openFile = $("open-file")
$("open").addEventListener("click", () => openFile.click())
openFile.addEventListener("change", async () => {
  const [file] = openFile.files
  openFile.value = ""
  if (!file) return
  setSource(await file.text())
  engrave()
})

// ---------------------------------------------------------------------
// Sharing: the source travels in the URL fragment, deflated.

const base64url = {
  encode: (bytes) => btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, ""),
  decode: (text) => Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0)),
}

async function transform(bytes, stream) {
  return new Uint8Array(await new Response(new Blob([bytes]).stream().pipeThrough(stream)).arrayBuffer())
}

async function shareLink(text) {
  const packed = await transform(new TextEncoder().encode(text), new CompressionStream("deflate-raw"))
  const url = new URL(location.href)
  url.hash = `code=${base64url.encode(packed)}`
  return url.href
}

async function sourceFromHash() {
  const match = location.hash.match(/^#code=([\w-]+)$/)
  if (!match) return null
  try {
    const bytes = await transform(base64url.decode(match[1]), new DecompressionStream("deflate-raw"))
    return new TextDecoder().decode(bytes)
  } catch {
    return null
  }
}

$("share").addEventListener("click", async () => {
  const link = await shareLink(source.value)
  history.replaceState(null, "", link)
  try {
    await navigator.clipboard.writeText(link)
    flash($("share"), "Link copied")
  } catch {
    flash($("share"), "Link in address bar")
  }
})

function flash(button, text) {
  const original = button.textContent
  button.textContent = text
  setTimeout(() => (button.textContent = original), 1500)
}

// ---------------------------------------------------------------------
// Downloads

let output = { pages: [], cropped: [], midi: [] }

function download(name, bytes, type) {
  const url = URL.createObjectURL(new Blob([bytes], { type }))
  const a = document.createElement("a")
  a.href = url
  a.download = name
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

/** The stem of the downloaded files' names: the score's title (from a
 * plain string, or the first string of a markup), or else "score". */
function fileStem(text) {
  const code = text.replace(/%\{[\s\S]*?%\}/g, "").replace(/%.*$/gm, "")
  const match = code.match(/(?<![\w-])title\s*=\s*(?:#|\\markup\b[^"]*?)?"((?:[^"\\]|\\.)*)"/)
  const title = (match?.[1] ?? "")
    .replace(/\\(.)/g, "$1")
    .replace(/[\x00-\x1f/\\:*?"<>|]+/g, " ")
    .replace(/\s+/g, " ")
    .replace(/^[\s.]+|[\s.]+$/g, "")
    .slice(0, 100)
  return title || "score"
}

$("download-ly").addEventListener("click", () => download(`${fileStem(source.value)}.ly`, source.value, "text/plain"))
$("download-midi").addEventListener("click", () => {
  for (const { name, bytes } of output.midi) download(name, bytes, "audio/midi")
})
$("download-svg").addEventListener("click", () => {
  for (const { name, bytes } of shownPages()) downloadSvg(name, bytes)
})

// The WAV files are rendered with rumpl when asked for, one at a time, in
// a worker of their own (see audio-worker.js), made at the first.
let wavWorker = null
let wavJob = null // { id, files, written }

function updateWavButton() {
  $("download-wav").disabled = !!wavJob || !output.midi.length
}

function endWav(status, error = false) {
  wavJob = null
  updateWavButton()
  setStatus(status, error)
}

function renderNextWav() {
  const { id, files, written } = wavJob
  const bytes = files[written].bytes.slice()
  wavWorker.postMessage({ type: "wav", id, midi: bytes }, [bytes.buffer])
}

$("download-wav").addEventListener("click", () => {
  if (wavJob || !output.midi.length) return
  if (!wavWorker) {
    wavWorker = new Worker(new URL("./audio-worker.js", import.meta.url), { type: "module" })
    wavWorker.onmessage = ({ data }) => {
      if (data.id !== wavJob?.id) return
      if (data.type === "error") {
        endWav(`Cannot write the WAV file: ${data.message}`, true)
        return
      }
      const name = wavJob.files[wavJob.written].name.replace(/\.midi?$/, ".wav")
      download(name, data.wav, "audio/wav")
      wavJob.written++
      if (wavJob.written < wavJob.files.length) renderNextWav()
      else endWav(wavJob.files.length === 1 ? `Wrote ${name}` : `Wrote ${wavJob.files.length} WAV files`)
    }
    wavWorker.onerror = (event) => {
      event.preventDefault()
      wavWorker.terminate()
      wavWorker = null
      if (wavJob) endWav(`Cannot write the WAV file: ${event.message || "the audio worker failed to start"}`, true)
    }
  }
  wavJob = { id: nextId++, files: output.midi, written: 0 }
  updateWavButton()
  setStatus("Rendering the WAV file…")
  renderNextWav()
})

// The PDF is engraved only when asked for: a run writes either SVG or PDF.
let pdfJob = null // { id, timer, stem, errors }

function updatePdfButton() {
  $("download-pdf").disabled = !workerReady || !!pdfJob || !output.pages.length
}

$("download-pdf").addEventListener("click", () => {
  if (!workerReady || pdfJob) return
  const id = nextId++
  const timer = setTimeout(() => {
    worker.terminate()
    if (running) {
      clearTimeout(running.timer)
      source.release(running.mark)
    }
    running = null
    pdfJob = null
    setStatus(`Stopped: the PDF took longer than ${TIMEOUT_MS / 1000} s`, true)
    startWorker()
  }, TIMEOUT_MS)
  // Like the SVG download, the PDF follows the Crop setting.
  const cropped = crop.checked
  pdfJob = { id, timer, stem: fileStem(source.value), cropped, errors: [] }
  updatePdfButton()
  setStatus("Engraving the PDF…")
  worker.postMessage({ type: "compile", id, source: source.value, format: "pdf", crop: cropped, settings: currentSettings() })
})

function finishPdf(message) {
  clearTimeout(pdfJob.timer)
  const { stem, cropped, errors } = pdfJob
  pdfJob = null
  updatePdfButton()
  // As with the SVG pages, a PDF written despite errors is still given.
  const suffix = cropped ? ".cropped.pdf" : ".pdf"
  const pdf = message.files[`score${suffix}`]
  const firstError = errors.length ? `: ${errors[0]}` : ""
  if (!pdf) {
    setStatus(`Cannot write the PDF${firstError}`, true)
    return
  }
  const name = `${stem}${suffix}`
  download(name, pdf, "application/pdf")
  if (message.exitCode === 0) setStatus(`Wrote ${name} in ${Math.round(message.milliseconds)} ms`)
  else setStatus(`Wrote ${name} despite errors${firstError}`, true)
}

// ---------------------------------------------------------------------
// MIDI playback

const player = new AudioPlayer()

/** Shows whether a score is "stopped", "loading" (until the first sound,
 * while the synthesizer is downloaded) or "playing".  A click stops it
 * unless it is stopped. */
function setPlayState(state) {
  playButton.textContent = { stopped: "▶ Play", loading: "Stop", playing: "■ Stop" }[state]
  playButton.title = state === "stopped" ? "Play the MIDI output, from the selected note if one is" : "Stop playing"
  playButton.classList.toggle("loading", state === "loading")
  if (state === "loading") playButton.setAttribute("aria-busy", "true")
  else playButton.removeAttribute("aria-busy")
}

player.onStart = () => setPlayState("playing")
player.onEnded = () => setPlayState("stopped")
player.onError = (message) => {
  setPlayState("stopped")
  setStatus(`Cannot play the MIDI file: ${message}`, true)
}

playButton.addEventListener("click", () => {
  if (player.playing) {
    player.stop()
    setPlayState("stopped")
    return
  }
  const midi = output.midi[0]
  if (!midi) return
  try {
    playedTiming = midiTiming(midi.bytes)
    const from = selectedMoment()
    player.play(midi.bytes, from === null || !playedTiming ? 0 : Math.max(0, playedTiming.seconds(from)))
    // Once the synthesizer is loaded, the first sound follows at once.
    setPlayState(player.loaded ? "playing" : "loading")
    if (!cursorFrame) cursorFrame = requestAnimationFrame(updateCursor)
  } catch (error) {
    setStatus(`Cannot play the MIDI file: ${error.message}`, true)
  }
})

// ---------------------------------------------------------------------
// Playback cursor: a bar across the system at the music being played.

/** The tempo map of the MIDI file being played (see midi-timing.js). */
let playedTiming = null
/** Where the played score's notes and rests are on the shown pages, made
 * on first use (see `cursorLayout`): undefined until then, null where
 * the cursor cannot be shown. */
let layout
/** The cursor's `<rect>` and the system it is in, or null. */
let cursor = null
let cursorFrame = 0

/** Half the extra height of the cursor above and below the staves, in
 * staff spaces (the SVG pages' unit), and its width. */
const CURSOR_OVERHANG = 1.5
const CURSOR_WIDTH = 0.4

/** A moment as written by SVG_PATCH: "3/8", "2" or "-1/4". */
function fraction(text) {
  const [numerator, denominator = "1"] = text.split("/")
  return Number(numerator) / Number(denominator)
}

/** Whether the MIDI file played is known to be that of the first score
 * on the pages, where the `data-score="0"` grobs are: the MIDI files are
 * those of the scores with a `\midi` block, in order, and the pages show
 * those with a `\layout` block, so only with as many scores on the pages
 * as MIDI files. */
function playedScoreShown() {
  const scores = new Set([...pages.querySelectorAll("[data-score]")].map((element) => element.dataset.score))
  return scores.size === output.midi.length
}

/** The moment (in whole notes) of the played score's note or rest that
 * was clicked, or the nearest to the grob clicked (as its stem), while it
 * is highlighted for the editor's selection, or else of the earliest one
 * highlighted, or null. */
function selectedMoment() {
  if (!playedScoreShown()) return null
  const links = [...pages.querySelectorAll(".source-link.selected[data-when][data-score='0']")]
  const clicked = clickedLink?.classList.contains("selected") ? clickedLink : null
  if (clicked && links.length) {
    const center = (element) => {
      const { x, y, width, height } = element.getBoundingClientRect()
      return [x + width / 2, y + height / 2]
    }
    const [cx, cy] = center(clicked)
    const distance = (link) => {
      const [x, y] = center(link)
      return Math.hypot(x - cx, y - cy)
    }
    const nearest = links.includes(clicked)
      ? clicked
      : links.reduce((best, link) => (distance(link) < distance(best) ? link : best))
    return fraction(nearest.dataset.when)
  }
  const moments = links.map((link) => fraction(link.dataset.when)).filter(Number.isFinite)
  return moments.length ? Math.min(...moments) : null
}

/** The places in the shown pages of the first score's notes and rests,
 * as `[{ when, system, x }]` by moment (in whole notes, with `system`
 * `{ svg, top, bottom, right }` in the coordinates of its page), or null
 * where the played score is not known (see `playedScoreShown`). */
function cursorLayout() {
  if (!playedScoreShown()) return null
  const box = (element) => {
    try {
      const { x, y, width, height } = element.getBBox()
      return width || height ? { left: x, right: x + width, top: y, bottom: y + height } : null
    } catch {
      return null // Not rendered.
    }
  }
  const systems = new Map()
  for (const staff of pages.querySelectorAll(".lilytub-staff[data-score='0']")) {
    const b = box(staff)
    if (!b) continue
    const system = systems.get(staff.dataset.system)
    if (!system) systems.set(staff.dataset.system, { svg: staff.ownerSVGElement, ...b })
    else if (system.svg === staff.ownerSVGElement) {
      system.top = Math.min(system.top, b.top)
      system.bottom = Math.max(system.bottom, b.bottom)
      system.right = Math.max(system.right, b.right)
    }
  }
  const columns = new Map()
  for (const link of pages.querySelectorAll(".source-link[data-when][data-score='0']")) {
    const system = systems.get(link.dataset.system)
    const b = box(link)
    if (!system || !b || link.ownerSVGElement !== system.svg) continue
    const column = columns.get(link.dataset.when)
    if (!column) columns.set(link.dataset.when, { when: fraction(link.dataset.when), system, ...b })
    else if (column.system === system) {
      column.left = Math.min(column.left, b.left)
      column.right = Math.max(column.right, b.right)
    }
  }
  const notes = [...columns.values()]
    .filter(({ when }) => Number.isFinite(when))
    .map(({ when, system, left, right }) => ({ when, system, x: (left + right) / 2 }))
    .sort((a, b) => a.when - b.when)
  return notes.length ? notes : null
}

/** The system and the horizontal position of the cursor at `wholes`:
 * between the note or rest last played and the next one, moving at an
 * even pace, or towards the end of the system before a line break. */
function cursorPlace(notes, wholes, endWholes) {
  let low = 0
  let high = notes.length
  while (low < high) {
    const mid = (low + high) >> 1
    if (notes[mid].when <= wholes) low = mid + 1
    else high = mid
  }
  const note = notes[Math.max(0, low - 1)]
  const next = notes[low]
  const sameSystem = next && next.system === note.system
  const toX = sameSystem ? next.x : note.system.right
  const toWhen = next ? next.when : Math.max(endWholes, note.when)
  const progress = toWhen > note.when ? Math.min(1, Math.max(0, (wholes - note.when) / (toWhen - note.when))) : 0
  return { system: note.system, x: note.x + (toX - note.x) * progress }
}

function hideCursor() {
  cursor?.element.remove()
  cursor = null
}

function updateCursor() {
  cursorFrame = 0
  if (!player.playing) {
    hideCursor()
    return
  }
  cursorFrame = requestAnimationFrame(updateCursor)
  const seconds = player.position
  if (seconds === null || !playedTiming) return
  layout ??= cursorLayout()
  if (!layout) return
  const { system, x } = cursorPlace(layout, playedTiming.wholes(seconds), playedTiming.endWholes)
  if (!cursor?.element.isConnected) {
    const element = document.createElementNS("http://www.w3.org/2000/svg", "rect")
    element.setAttribute("class", "playback-cursor")
    element.setAttribute("width", String(CURSOR_WIDTH))
    cursor = { element, system: null }
  }
  const { element } = cursor
  element.setAttribute("x", String(x - CURSOR_WIDTH / 2))
  if (cursor.system !== system) {
    cursor.system = system
    system.svg.append(element)
    element.setAttribute("y", String(system.top - CURSOR_OVERHANG))
    element.setAttribute("height", String(system.bottom - system.top + 2 * CURSOR_OVERHANG))
    element.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "nearest" })
  }
}

// ---------------------------------------------------------------------
// Preview

let zoom = settings.zoom ?? null // null: fit to width

crop.checked = settings.crop ?? true
crop.addEventListener("change", () => {
  settings.crop = crop.checked
  saveSettings()
  renderPages()
})

function setZoom(value) {
  zoom = value
  settings.zoom = value
  saveSettings()
  applyZoom()
}

$("zoom-in").addEventListener("click", () => setZoom(Math.min(4, currentZoom() * 1.25)))
$("zoom-out").addEventListener("click", () => setZoom(Math.max(0.25, currentZoom() / 1.25)))
$("zoom-fit").addEventListener("click", () => setZoom(null))
new ResizeObserver(() => zoom === null && applyZoom()).observe(pages)

/** The scale of the pages relative to their natural size (1 mm = 1 mm). */
function currentZoom() {
  if (zoom !== null) return zoom
  const widest = Math.max(...[...pages.querySelectorAll("svg")].map((svg) => Number(svg.dataset.width)), 0)
  if (!widest) return 1
  const available = pages.clientWidth - 36 - (pages.querySelector(".cropped") ? 32 : 0)
  return Math.min(2.5, available / mmToPx(widest))
}

function mmToPx(mm) {
  return (mm * 96) / 25.4
}

function applyZoom() {
  const scale = currentZoom()
  for (const svg of pages.querySelectorAll("svg")) {
    svg.style.width = `${mmToPx(Number(svg.dataset.width)) * scale}px`
    svg.style.height = `${mmToPx(Number(svg.dataset.height)) * scale}px`
  }
  markSelection()
}

/** The point-and-click link of a grob: `textedit://FILE:LINE:CHAR:END`,
 * with LINE 1-based and CHAR the 0-based offset in code points. */
const SOURCE_LINK = /^textedit:\/\/(.*):(\d+):(\d+):\d+$/
const sourceLinkHref = (a) => a.getAttribute("xlink:href") ?? a.getAttribute("href") ?? ""

/** The attributes that lilytub.js's SVG_PATCH gives links, for the
 * playback cursor. */
const CURSOR_ATTRIBUTES = ["data-when", "data-system", "data-score"]

/** Parses an SVG page and removes what could run code: the page shows
 * the output of shared, untrusted scores.  The point-and-click links
 * into the score become `data-line` and `data-char` attributes. */
function sanitizedSvg(text) {
  const doc = new DOMParser().parseFromString(text, "image/svg+xml")
  const svg = doc.documentElement
  if (svg.nodeName !== "svg") return null
  for (const element of [...svg.querySelectorAll("*")]) {
    const name = element.localName.toLowerCase()
    const link = name === "a" && SOURCE_LINK.exec(sourceLinkHref(element))
    if (link) {
      for (const attribute of [...element.attributes]) {
        if (!CURSOR_ATTRIBUTES.includes(attribute.name)) element.removeAttribute(attribute.name)
      }
      if (decodeURIComponent(link[1]) === "/work/score.ly") {
        element.setAttribute("class", "source-link")
        element.dataset.line = link[2]
        element.dataset.char = link[3]
      }
      continue
    }
    if (["script", "foreignobject", "iframe", "object", "embed", "use", "animate", "set"].includes(name)) {
      element.remove()
      continue
    }
    for (const attribute of [...element.attributes]) {
      const attr = attribute.name.toLowerCase()
      if (attr.startsWith("on")) element.removeAttribute(attribute.name)
      else if (attr === "href" || attr === "xlink:href") {
        if (!/^(https?:|mailto:|#)/i.test(attribute.value.trim())) element.removeAttribute(attribute.name)
      }
    }
    if (name === "a") {
      element.setAttribute("target", "_blank")
      element.setAttribute("rel", "noopener noreferrer")
    }
  }
  return document.importNode(svg, true)
}

/** An SVG file without the point-and-click links, which point into the
 * playground's in-memory file system, and without the groups around the
 * staves that are there for the playback cursor. */
function withoutSourceLinks(bytes) {
  const text = new TextDecoder().decode(bytes)
  if (!text.includes("textedit://") && !text.includes("lilytub-staff")) return bytes
  const doc = new DOMParser().parseFromString(text, "image/svg+xml")
  if (doc.documentElement.nodeName !== "svg") return bytes
  for (const a of [...doc.getElementsByTagNameNS("http://www.w3.org/2000/svg", "a")]) {
    if (SOURCE_LINK.test(sourceLinkHref(a))) a.replaceWith(...a.childNodes)
  }
  for (const g of [...doc.getElementsByTagNameNS("http://www.w3.org/2000/svg", "g")]) {
    if (g.getAttribute("class") === "lilytub-staff") g.replaceWith(...g.childNodes)
  }
  return new XMLSerializer().serializeToString(doc)
}

function downloadSvg(name, bytes) {
  download(name, withoutSourceLinks(bytes), "image/svg+xml")
}

/** Selects the source of a clicked grob in the editor, which in turn
 * highlights the grob. */
pages.addEventListener("click", (event) => {
  const link = event.target.closest?.(".source-link")
  clickedLink = link
  if (link) source.select(Number(link.dataset.line), Number(link.dataset.char))
})

/** The grob last clicked in the pages, which playback starts from while
 * it is selected: of a note repeated with `\repeat unfold`, all copies
 * are selected, but one was clicked. */
let clickedLink = null

/** The editor's main selection after the cursor last moved, or null
 * after an edit: the grobs follow the cursor, not the typing. */
let selection = null
/** The edit count of the text the shown pages were engraved from. */
let renderedVersion = -1
/** The shown pages' links with the text they stand for, made on first
 * use: `[{ link, from, to }]`. */
let linkRanges = null

/** Highlights the grobs whose source is selected, or, with an empty
 * selection, at the cursor.  Not while the pages were engraved from
 * another text, where the links point to the wrong places. */
function highlightSelection() {
  for (const link of pages.querySelectorAll(".source-link.selected")) link.classList.remove("selected")
  if (!selection || sourceVersion !== renderedVersion) return
  linkRanges ??= [...pages.querySelectorAll(".source-link")]
    .map((link) => ({ link, range: source.linkRange(Number(link.dataset.line), Number(link.dataset.char)) }))
    .filter(({ range }) => range)
    .map(({ link, range }) => ({ link, ...range }))
  const { from, to } = selection
  let hits
  if (from < to) {
    hits = linkRanges.filter((r) => r.from < to && r.to > from)
  } else {
    // In a token, or else just after one (as after typing it).
    hits = linkRanges.filter((r) => r.from <= from && from < r.to)
    if (!hits.length) hits = linkRanges.filter((r) => r.to === from)
  }
  for (const { link } of hits) link.classList.add("selected")
  markSelection()
}

/** Scrolls the pages to the first highlighted grob, unless one is in
 * view already. */
function scrollToSelection() {
  const view = pages.getBoundingClientRect()
  const shown = [...pages.querySelectorAll(".source-link.selected")]
    .map((link) => ({ link, rect: link.getBoundingClientRect() }))
    .filter(({ rect }) => rect.width || rect.height) // Drawn.
  const inView = ({ rect }) =>
    rect.top >= view.top && rect.bottom <= view.bottom && rect.left >= view.left && rect.right <= view.right
  if (!shown.length || shown.some(inView)) return
  shown[0].link.scrollIntoView({ behavior: "smooth", block: "center", inline: "center" })
}

/** Marks beside each page where its highlighted grobs are, which are
 * hard to spot on a full page: a bar per stretch of the page's height
 * they cover. */
function markSelection() {
  for (const marker of pages.querySelectorAll(".selection-marker")) marker.remove()
  const spans = new Map() // page -> [[top, bottom]] in px from its top
  for (const link of pages.querySelectorAll(".source-link.selected")) {
    const { top, bottom, width, height } = link.getBoundingClientRect()
    if (!width && !height) continue // Not drawn.
    const page = link.closest(".page")
    const pageTop = page.getBoundingClientRect().top
    if (!spans.has(page)) spans.set(page, [])
    spans.get(page).push([top - pageTop, bottom - pageTop])
  }
  const PAD = 3
  for (const [page, list] of spans) {
    list.sort((a, b) => a[0] - b[0])
    const merged = []
    for (const [top, bottom] of list) {
      const last = merged.at(-1)
      if (last && top - PAD <= last[1] + PAD) last[1] = Math.max(last[1], bottom)
      else merged.push([top, bottom])
    }
    for (const [top, bottom] of merged) {
      const marker = document.createElement("div")
      marker.className = "selection-marker"
      marker.style.top = `${top - PAD}px`
      marker.style.height = `${bottom - top + 2 * PAD}px`
      page.append(marker)
    }
  }
}

function lengthInMm(value) {
  const match = /^([\d.]+)(mm|pt|px)?$/.exec(value ?? "")
  if (!match) return null
  const n = Number(match[1])
  return match[2] === "pt" ? (n * 25.4) / 72 : match[2] === "px" ? (n * 25.4) / 96 : n
}

/** The SVG files to show and download: the cropped systems or the pages. */
function shownPages() {
  return crop.checked && output.cropped.length ? output.cropped : output.pages
}

function renderPages() {
  pages.replaceChildren()
  pages.classList.remove("stale")
  renderedVersion = output.version ?? -1
  linkRanges = null
  layout = undefined
  cursor = null
  if (!output.pages.length) {
    const p = document.createElement("p")
    p.className = "placeholder"
    p.textContent = output.done ? "No pages: the score has no \\layout output." : ""
    pages.append(p)
    return
  }
  for (const { name, bytes } of shownPages()) {
    const svg = sanitizedSvg(new TextDecoder().decode(bytes))
    if (!svg) continue
    const page = document.createElement("div")
    page.className = name.endsWith(".cropped.svg") ? "page cropped" : "page"
    page.append(svg)
    const link = document.createElement("a")
    link.className = "page-download"
    link.textContent = `↓ ${name}`
    link.href = "#"
    link.addEventListener("click", (event) => {
      event.preventDefault()
      downloadSvg(name, bytes)
    })
    page.append(link)
    pages.append(page)

    const [, , w, h] = (svg.getAttribute("viewBox") ?? "0 0 100 100").split(/[\s,]+/).map(Number)
    svg.dataset.width = String(lengthInMm(svg.getAttribute("width")) ?? w)
    svg.dataset.height = String(lengthInMm(svg.getAttribute("height")) ?? h)
    svg.removeAttribute("width")
    svg.removeAttribute("height")
  }
  applyZoom()
  highlightSelection()
}

// ---------------------------------------------------------------------
// Visual debugging (see debug.js)

const debugMenu = $("debug")
const debugKeys = new Set((settings.debug ?? []).filter((key) => DEBUG_OPTIONS.some((o) => o.key === key)))

function updateDebugSummary() {
  const count = debugKeys.size
  debugMenu.querySelector("summary").textContent = count ? `Debug (${count})` : "Debug"
  debugMenu.classList.toggle("active", count > 0)
}

for (const { key, label, title } of DEBUG_OPTIONS) {
  const item = document.createElement("label")
  item.className = "check"
  item.title = title
  const box = document.createElement("input")
  box.type = "checkbox"
  box.checked = debugKeys.has(key)
  box.addEventListener("change", () => {
    if (box.checked) debugKeys.add(key)
    else debugKeys.delete(key)
    settings.debug = [...debugKeys]
    saveSettings()
    updateDebugSummary()
    engrave()
  })
  item.append(box, ` ${label}`)
  debugMenu.querySelector(".menu-items").append(item)
}
updateDebugSummary()

// Closed by a click elsewhere or Escape, as menus are.
document.addEventListener("click", (event) => {
  if (!debugMenu.contains(event.target)) debugMenu.open = false
})
debugMenu.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return
  debugMenu.open = false
  debugMenu.querySelector("summary").focus()
})

updateArticulate(source.value)
articulate.addEventListener("change", () => {
  settings.articulate = articulate.checked
  saveSettings()
  engrave()
})

/** The LilyPond code that the aids chosen, and \articulate, need included
 * before the score. */
const currentSettings = () => debugSettings([...debugKeys]) + (articulate.checked && !articulatedInSource ? ARTICULATE_CODE : "")

// ---------------------------------------------------------------------
// Log

function appendLog(stream, line) {
  if (/^Changing working directory to/.test(line)) return
  const text = line.replaceAll("/work/", "")
  const div = document.createElement("div")
  div.className = "line"
  if (/\berror:/.test(text)) div.classList.add("error")
  else if (/\bwarning:/.test(text)) div.classList.add("warning")
  else if (/^(Processing|Parsing|Interpreting|Preprocessing|Finding|Fitting|Drawing|Layout|Converting|MIDI output|Success)/.test(text)) {
    div.classList.add("progress")
  }
  let last = 0
  for (const match of text.matchAll(/score\.ly:(\d+):(\d+)/g)) {
    div.append(text.slice(last, match.index))
    const a = document.createElement("a")
    a.textContent = match[0]
    const [lineNumber, column] = [Number(match[1]), Number(match[2])]
    a.addEventListener("click", () => goTo(lineNumber, column))
    div.append(a)
    last = match.index + match[0].length
  }
  div.append(text.slice(last))
  log.append(div)
  log.scrollTop = log.scrollHeight
}

/** A message of LilyPond about the score, as `score.ly:LINE:COLUMN:
 * error: MESSAGE`; messages about other files have no place in the editor. */
const MESSAGE = /^(?:\/work\/)?score\.ly:(\d+):(\d+): (programming error|fatal error|error|warning): (.*)$/

function parseMessage(line) {
  const match = MESSAGE.exec(line)
  if (!match) return null
  const [, lineNumber, column, kind, message] = match
  return {
    line: Number(lineNumber),
    column: Number(column),
    severity: kind === "warning" ? "warning" : "error",
    message: kind === "error" || kind === "warning" ? message : `${kind}: ${message}`,
  }
}

function setStatus(text, isError = false) {
  status.textContent = text
  status.title = text
  status.classList.toggle("error", isError)
}

// ---------------------------------------------------------------------
// The worker

let worker = null
let workerReady = false
let nextId = 1
let running = null // { id, timer }
let queued = false
let autoTimer = null

function startWorker() {
  workerReady = false
  engraveButton.disabled = true
  updatePdfButton()
  worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" })
  worker.onmessage = ({ data: message }) => {
    switch (message.type) {
      case "ready":
        workerReady = true
        engraveButton.disabled = false
        updatePdfButton()
        $("version").textContent = `v${message.version}`
        registerFonts(message.fonts)
        setStatus("Ready")
        engrave()
        break
      case "failed":
        setStatus(`Cannot start LilyTub: ${message.message}`, true)
        break
      case "log":
        if (running?.id === message.id) {
          appendLog(message.stream, message.line)
          const parsed = parseMessage(message.line)
          if (parsed) running.messages.push(parsed)
        }
        else if (pdfJob?.id === message.id && /error/.test(message.line)) pdfJob.errors.push(message.line)
        break
      case "result":
        if (running?.id === message.id) finish(message)
        else if (pdfJob?.id === message.id) finishPdf(message)
        break
    }
  }
  worker.onerror = (event) => {
    setStatus(`LilyTub crashed: ${event.message ?? "unknown error"}`, true)
  }
}

let fontsRegistered = false

function registerFonts(fonts) {
  if (fontsRegistered) return
  fontsRegistered = true
  for (const { family, weight, style, data } of fonts) {
    const face = new FontFace(family, data, { weight, style })
    document.fonts.add(face)
    face.load().catch(() => {})
  }
}

function scheduleEngrave() {
  clearTimeout(autoTimer)
  autoTimer = setTimeout(engrave, AUTO_DELAY_MS)
}

function engrave() {
  clearTimeout(autoTimer)
  if (!workerReady) return
  if (running) {
    queued = true
    return
  }
  const id = nextId++
  const timer = setTimeout(() => {
    worker.terminate()
    source.release(running.mark)
    running = null
    if (pdfJob) {
      clearTimeout(pdfJob.timer)
      pdfJob = null
    }
    appendLog("stderr", `fatal error: no result after ${TIMEOUT_MS / 1000} s; stopped`)
    setStatus("Stopped: the score took too long", true)
    startWorker()
  }, TIMEOUT_MS)
  running = { id, timer, stem: fileStem(source.value), version: sourceVersion, mark: source.mark(), messages: [] }
  log.replaceChildren()
  pages.classList.add("stale")
  setStatus("Engraving…")
  worker.postMessage({ type: "compile", id, source: source.value, settings: currentSettings() })
}

const byNumber = (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true })

function finish(message) {
  clearTimeout(running.timer)
  const { stem, version, mark, messages } = running
  running = null
  source.showDiagnostics(mark, messages)
  // LilyTub writes score.svg, score-2.midi, …; downloads use the title.
  const files = Object.entries(message.files).map(([name, bytes]) => ({ name: name.replace(/^score/, stem), bytes }))
  output = {
    pages: files.filter((f) => f.name.endsWith(".svg") && !f.name.endsWith(".cropped.svg")).sort(byNumber),
    cropped: files.filter((f) => f.name.endsWith(".cropped.svg")).sort(byNumber),
    midi: files.filter((f) => /\.midi?$/.test(f.name)).sort(byNumber),
    done: true,
    version,
  }
  const ms = Math.round(message.milliseconds)
  const errors = log.querySelectorAll(".line.error").length
  if (message.exitCode === 0) {
    const pageCount = `${output.pages.length} page${output.pages.length === 1 ? "" : "s"}`
    setStatus(`Engraved ${pageCount} in ${ms} ms`)
  } else {
    const count = errors ? ` (${errors} error${errors === 1 ? "" : "s"})` : ""
    setStatus(`Failed${count} after ${ms} ms`, true)
  }
  log.querySelector(".line.error")?.scrollIntoView({ block: "nearest" })
  if (output.pages.length || message.exitCode === 0) renderPages()
  $("download-svg").disabled = !output.pages.length
  updatePdfButton()
  $("download-midi").disabled = !output.midi.length
  updateWavButton()
  playButton.disabled = !output.midi.length
  if (player.playing) {
    player.stop()
    setPlayState("stopped")
  }
  if (queued) {
    queued = false
    engrave()
  }
}

engraveButton.addEventListener("click", engrave)

auto.checked = settings.auto ?? true
auto.addEventListener("change", () => {
  settings.auto = auto.checked
  saveSettings()
})

// ---------------------------------------------------------------------
// Resizing the panes

const split = $("split")
const divider = $("divider")
if (settings.split) split.style.setProperty("--split", settings.split)

divider.addEventListener("pointerdown", (event) => {
  divider.setPointerCapture(event.pointerId)
  divider.classList.add("dragging")
  const move = (e) => {
    const rect = split.getBoundingClientRect()
    const percent = Math.min(80, Math.max(20, ((e.clientX - rect.left) / rect.width) * 100))
    settings.split = `${percent.toFixed(1)}%`
    split.style.setProperty("--split", settings.split)
  }
  const up = () => {
    divider.classList.remove("dragging")
    divider.removeEventListener("pointermove", move)
    divider.removeEventListener("pointerup", up)
    saveSettings()
  }
  divider.addEventListener("pointermove", move)
  divider.addEventListener("pointerup", up)
})

divider.addEventListener("keydown", (event) => {
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return
  const current = parseFloat(getComputedStyle(split).getPropertyValue("--split")) || 45
  const percent = Math.min(80, Math.max(20, current + (event.key === "ArrowLeft" ? -2 : 2)))
  settings.split = `${percent}%`
  split.style.setProperty("--split", settings.split)
  saveSettings()
})

// ---------------------------------------------------------------------
// Start

setSource((await sourceFromHash()) ?? localStorage.getItem(`${STORAGE_KEY}:source`) ?? examples[0].source)
startWorker()
