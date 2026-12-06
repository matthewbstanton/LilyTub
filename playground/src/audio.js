// Plays MIDI files with rumpl, which renders them in a worker
// (audio-worker.js).  The page asks for half a second of sound at a time
// and keeps two seconds queued, each chunk an AudioBuffer started where the
// one before ends, so playback starts after the first chunk and the whole
// file is never held in memory at once.

const CHUNK_SECONDS = 0.5
const AHEAD_SECONDS = 2
/** How long after the first chunk arrives it is played. */
const START_DELAY_SECONDS = 0.05

export class AudioPlayer {
  constructor() {
    this.context = null
    this.worker = null
    this.playback = null
    this.lastId = 0
    /** Whether a chunk has arrived, so the synthesizer is loaded. */
    this.loaded = false
    /** Called when a playback's first chunk is scheduled. */
    this.onStart = null
    this.onEnded = null
    this.onError = null
  }

  get playing() {
    return this.playback !== null
  }

  /** The time in the file, in seconds, of the sound heard now, or null
   * before the first sound.  It stays at the end of the sound scheduled
   * while the worker has fallen behind. */
  get position() {
    const playback = this.playback
    if (!playback || playback.origin === null) return null
    const context = this.context
    const seconds = context.currentTime - (context.outputLatency || 0) - playback.origin
    return playback.start + Math.min(Math.max(seconds, 0), playback.scheduled / context.sampleRate)
  }

  /** Plays the MIDI file in `midi`, a Uint8Array, from `start` seconds
   * into it. */
  play(midi, start = 0) {
    this.stop()
    this.context ??= new AudioContext()
    const context = this.context
    context.resume()
    if (!this.worker) {
      this.worker = new Worker(new URL("./audio-worker.js", import.meta.url), { type: "module" })
      this.worker.onmessage = ({ data }) => this.#receive(data)
      this.worker.onerror = (event) => {
        event.preventDefault()
        this.#fail(event.message || "the audio worker failed to start")
      }
    }
    const output = context.createGain()
    output.connect(context.destination)
    const sampleRate = context.sampleRate
    this.playback = {
      id: ++this.lastId,
      start,
      output,
      chunkFrames: Math.round(sampleRate * CHUNK_SECONDS),
      // The context time of the first frame, set when it arrives, and the
      // number of frames scheduled since.
      origin: null,
      scheduled: 0,
      requested: 0,
      done: false,
      sources: new Set(),
    }
    const bytes = midi.slice()
    this.worker.postMessage({ type: "start", id: this.playback.id, midi: bytes, sampleRate, start }, [bytes.buffer])
    this.#request()
  }

  stop() {
    const playback = this.playback
    if (!playback) return
    this.playback = null
    this.worker.postMessage({ type: "stop", id: playback.id })
    playback.output.gain.setTargetAtTime(0, this.context.currentTime, 0.02)
    setTimeout(() => {
      for (const source of playback.sources) source.stop()
      playback.output.disconnect()
    }, 150)
  }

  /** The context time at which the next chunk starts. */
  #end(playback) {
    return playback.origin + playback.scheduled / this.context.sampleRate
  }

  /** Asks for chunks until `AHEAD_SECONDS` are queued or requested. */
  #request() {
    const playback = this.playback
    if (!playback || playback.done) return
    const queued = playback.origin === null ? 0 : this.#end(playback) - this.context.currentTime
    let ahead = queued + playback.requested * CHUNK_SECONDS
    while (ahead < AHEAD_SECONDS) {
      this.worker.postMessage({ type: "render", id: playback.id, frames: playback.chunkFrames })
      playback.requested++
      ahead += CHUNK_SECONDS
    }
  }

  #receive(message) {
    const playback = this.playback
    if (playback?.id !== message.id) return
    if (message.type === "error") {
      this.#fail(message.message)
      return
    }
    playback.requested--
    this.loaded = true
    playback.done ||= message.done
    if (message.left.length) this.#schedule(playback, message.left, message.right)
    this.#request()
    this.#finishIfDone(playback)
  }

  #schedule(playback, left, right) {
    const context = this.context
    const sampleRate = context.sampleRate
    const earliest = context.currentTime + START_DELAY_SECONDS
    const first = playback.origin === null
    // At the start, or after the worker fell behind, which leaves a gap:
    // frame 0 is put where the chunk then starts on a whole frame.
    if (first || this.#end(playback) < earliest) {
      playback.origin = Math.ceil(earliest * sampleRate) / sampleRate - playback.scheduled / sampleRate
    }
    const buffer = context.createBuffer(2, left.length, sampleRate)
    buffer.copyToChannel(left, 0)
    buffer.copyToChannel(right, 1)
    const source = context.createBufferSource()
    source.buffer = buffer
    source.connect(playback.output)
    source.start(this.#end(playback))
    playback.scheduled += left.length
    playback.sources.add(source)
    source.onended = () => {
      playback.sources.delete(source)
      if (this.playback !== playback) return
      this.#request()
      this.#finishIfDone(playback)
    }
    if (first) this.onStart?.()
  }

  #finishIfDone(playback) {
    if (playback.done && !playback.requested && !playback.sources.size) {
      this.stop()
      this.onEnded?.()
    }
  }

  #fail(message) {
    if (!this.playback) return
    this.stop()
    this.onError?.(message)
  }
}
