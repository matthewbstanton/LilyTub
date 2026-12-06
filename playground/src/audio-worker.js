// Renders the MIDI file the page plays with rumpl, a chunk at a time as
// the page asks for them, or a MIDI file to a WAV file at once.  The
// module is loaded at the first request, so a visit that plays nothing
// does not download it.  The page renders WAV files in a worker of its
// own, so that playback does not wait for them.
//
// Messages from the page, each with the `id` of a playback:
//   { type: "start", id, midi, sampleRate, start }
//                                            begins rendering `midi`,
//                                            `start` seconds into it
//   { type: "render", id, frames }           asks for the next chunk
//   { type: "stop", id }                     ends it
//   { type: "wav", id, midi }                renders `midi` to a WAV file
// and to the page:
//   { type: "chunk", id, left, right, done } the chunk's two channels
//   { type: "wav", id, wav }                 the WAV file's bytes
//   { type: "error", id, message }

import { loadManifest, loadWasm } from "./load.js"
import { Rumpl } from "./rumpl.js"

let rumpl = null

function loadRumpl() {
  rumpl ??= (async () => new Rumpl(await loadWasm((await loadManifest()).audio)))().catch((error) => {
    // Tried again at the next playback.
    rumpl = null
    throw error
  })
  return rumpl
}

/** The playback being rendered: its id and a promise of its player. */
let current = null

function end() {
  current?.player.then(
    (player) => player.free(),
    () => {},
  )
  current = null
}

const fail = (id, error) => postMessage({ type: "error", id, message: error?.message ?? String(error) })

onmessage = async ({ data: message }) => {
  if (message.type === "start") {
    end()
    const { id, midi, sampleRate, start } = message
    current = { id, player: loadRumpl().then((rumpl) => rumpl.player(midi, sampleRate, start)) }
    current.player.catch((error) => fail(id, error))
  } else if (message.type === "render") {
    const playback = current
    if (playback?.id !== message.id) return
    let player
    try {
      player = await playback.player
    } catch {
      return // Reported when it failed.
    }
    // Stopped while the player was loading.
    if (current !== playback) return
    try {
      const { left, right } = player.render(message.frames)
      const done = left.length < message.frames
      postMessage({ type: "chunk", id: message.id, left, right, done }, [left.buffer, right.buffer])
    } catch (error) {
      end()
      fail(message.id, error)
    }
  } else if (message.type === "stop") {
    if (current?.id === message.id) end()
  } else if (message.type === "wav") {
    try {
      const wav = (await loadRumpl()).wav(message.midi)
      postMessage({ type: "wav", id: message.id, wav }, [wav.buffer])
    } catch (error) {
      fail(message.id, error)
    }
  }
}
