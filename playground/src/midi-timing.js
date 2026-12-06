// Reads the tempo map of a MIDI file, to tell where in the score (in whole
// notes, as LilyPond's moments) the music is after a number of seconds.

const DEFAULT_TEMPO = 500_000 // µs per quarter note: 120 BPM

/** The timing of the standard MIDI file in `bytes` (a Uint8Array):
 * `{ wholes(seconds), seconds(wholes), endWholes }`, or null for a file it cannot read or
 * one timed in SMPTE frames, which LilyPond never writes. */
export function midiTiming(bytes) {
  try {
    return readTiming(bytes)
  } catch {
    return null
  }
}

function readTiming(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const text = (at) => String.fromCharCode(...bytes.subarray(at, at + 4))
  if (text(0) !== "MThd") return null
  const headerLength = view.getUint32(4)
  const trackCount = view.getUint16(10)
  const division = view.getUint16(12)
  if (division & 0x8000 || !division) return null

  const tempos = [] // [{ tick, tempo }]
  let endTick = 0
  let at = 8 + headerLength
  for (let track = 0; track < trackCount && at + 8 <= bytes.length; track++) {
    const length = view.getUint32(at + 4)
    const isTrack = text(at) === "MTrk"
    at += 8
    const end = Math.min(at + length, bytes.length)
    if (isTrack) endTick = Math.max(endTick, readTrack(bytes, at, end, tempos))
    at = end
  }

  // A stable sort keeps the order of tempo changes on the same tick.
  tempos.sort((a, b) => a.tick - b.tick)
  // Segments of constant tempo: `{ tick, seconds, tempo }` from `tick`,
  // which is `seconds` from the start.
  const segments = [{ tick: 0, seconds: 0, tempo: DEFAULT_TEMPO }]
  for (const { tick, tempo } of tempos) {
    const last = segments.at(-1)
    const seconds = last.seconds + ((tick - last.tick) * last.tempo) / division / 1e6
    if (tick === last.tick) last.tempo = tempo
    else segments.push({ tick, seconds, tempo })
  }

  const ticksPerWhole = 4 * division
  return {
    endWholes: endTick / ticksPerWhole,
    wholes(seconds) {
      let i = segments.length - 1
      while (i > 0 && segments[i].seconds > seconds) i--
      const { tick, seconds: start, tempo } = segments[i]
      return (tick + ((seconds - start) * 1e6 * division) / tempo) / ticksPerWhole
    },
    seconds(wholes) {
      const ticks = wholes * ticksPerWhole
      let i = segments.length - 1
      while (i > 0 && segments[i].tick > ticks) i--
      const { tick, seconds, tempo } = segments[i]
      return seconds + ((ticks - tick) * tempo) / division / 1e6
    },
  }
}

/** Collects the tempo changes of the track in `bytes[at..end]` and
 * returns its length in ticks. */
function readTrack(bytes, at, end, tempos) {
  let tick = 0
  let status = 0
  const vlq = () => {
    let value = 0
    for (let i = 0; i < 4 && at < end; i++) {
      const byte = bytes[at++]
      value = value * 128 + (byte & 0x7f)
      if (!(byte & 0x80)) break
    }
    return value
  }
  while (at < end) {
    tick += vlq()
    if (at >= end) break
    let byte = bytes[at]
    if (byte & 0x80) {
      at++
      if (byte < 0xf0) status = byte
    } else {
      byte = status // Running status: the data byte is read below.
    }
    if (byte === 0xff) {
      const type = bytes[at++]
      const length = vlq()
      if (type === 0x51 && length === 3) {
        tempos.push({ tick, tempo: (bytes[at] << 16) | (bytes[at + 1] << 8) | bytes[at + 2] })
      }
      at += length
      if (type === 0x2f) break
    } else if (byte === 0xf0 || byte === 0xf7) {
      at += vlq()
    } else if (byte >= 0x80) {
      // Program change and channel pressure have one data byte.
      at += (byte & 0xf0) === 0xc0 || (byte & 0xf0) === 0xd0 ? 1 : 2
    } else {
      break // Data without a status.
    }
  }
  return tick
}
