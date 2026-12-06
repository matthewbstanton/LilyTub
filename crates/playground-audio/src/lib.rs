//! [rumpl](https://github.com/ad-si/rumpl) built for the web playground
//! (`wasm32-unknown-unknown`): renders the MIDI files LilyTub writes to
//! audio, a block at a time, so that the page can play the beginning while
//! the rest is still to be rendered, or at once to a WAV file.
//!
//! The interface is a few C functions on pointers into the module's
//! memory; `playground/src/rumpl.js` wraps them.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

use rumpl::midi::{Event, Sequence};
use rumpl::output::render::{RenderOptions, render_to_writer};
use rumpl::sequencer::Sequencer;
use rumpl::synth::Synth;

/// The master gain and the seconds of sound after the last event, as in
/// `lilytub audio`.
const GAIN: f32 = 0.8;
const TAIL_SECONDS: f32 = 3.0;

/// The sample rate of WAV files, as in `lilytub audio`.
const WAV_SAMPLE_RATE: u32 = 44_100;

/// How much earlier than the start an event may be and still be played
/// from the start: the page computes the start from the MIDI file's tempo
/// map on its own, so a note there can come out a rounding error earlier.
const START_TOLERANCE_SECONDS: f64 = 1e-3;

thread_local! {
    /// Why the last `player_new` or `wav_render` failed.
    static ERROR: RefCell<String> = const { RefCell::new(String::new()) };
    /// The WAV file `wav_render` wrote last.
    static WAV: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// The MIDI file `midi` as a WAV file, as `lilytub audio` writes it:
/// dithered 16-bit stereo at 44.1 kHz.
fn wav(midi: &[u8]) -> Result<Vec<u8>, String> {
    let sequence = rumpl::midi::parse(midi).map_err(|error| format!("{error:#}"))?;
    let options = RenderOptions { sample_rate: WAV_SAMPLE_RATE, gain: GAIN, tail_seconds: TAIL_SECONDS, ..RenderOptions::default() };
    let mut bytes = Vec::new();
    render_to_writer(&sequence, &mut bytes, &options).map_err(|error| format!("{error:#}"))?;
    Ok(bytes)
}

/// A MIDI file being rendered.
pub struct Player {
    /// Borrows `sequence`, so it is dropped first.
    sequencer: ManuallyDrop<Sequencer<'static>>,
    sequence: *mut Sequence,
    synth: Synth,
    /// Frames still to be rendered.
    remaining: u64,
    /// The sequencer's interleaved stereo output, split into `left` and
    /// `right` for the page's `AudioBuffer`s.
    interleaved: Vec<f32>,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl Player {
    /// Renders `midi` from `start` seconds on.
    fn new(midi: &[u8], sample_rate: u32, start: f64) -> Result<Self, String> {
        if sample_rate == 0 {
            return Err("the sample rate is 0".into());
        }
        let mut sequence = rumpl::midi::parse(midi).map_err(|error| format!("{error:#}"))?;
        start_at(&mut sequence, start);
        let sequence = Box::into_raw(Box::new(sequence));
        // SAFETY: `sequence` stays allocated until `drop`, which drops the
        // sequencer before freeing it.
        let sequencer = Sequencer::new(unsafe { &*sequence }, sample_rate, TAIL_SECONDS);
        let mut synth = Synth::new(sample_rate as f32);
        synth.master_gain = GAIN;
        Ok(Self {
            remaining: sequencer.total_samples(),
            sequencer: ManuallyDrop::new(sequencer),
            sequence,
            synth,
            interleaved: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
        })
    }

    /// Renders the next `frames` frames, or fewer at the end, into `left`
    /// and `right`, and returns how many.
    fn render(&mut self, frames: usize) -> usize {
        let frames = frames.min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        self.interleaved.resize(frames * 2, 0.0);
        self.sequencer.render_block(&mut self.synth, &mut self.interleaved);
        self.left.clear();
        self.right.clear();
        for &[left, right] in self.interleaved.as_chunks::<2>().0 {
            self.left.push(left);
            self.right.push(right);
        }
        self.remaining -= frames as u64;
        frames
    }
}

/// Makes `sequence` begin `start` seconds in.  The notes before then are
/// left out, also those still sounding, and the program changes,
/// controllers and pitch bends before then all take effect at once.
fn start_at(sequence: &mut Sequence, start: f64) {
    if start.is_nan() || start <= 0.0 {
        return;
    }
    let from = start - START_TOLERANCE_SECONDS;
    sequence.events.retain_mut(|event| {
        if event.time >= from {
            event.time = (event.time - start).max(0.0);
            true
        } else {
            event.time = 0.0;
            matches!(event.event, Event::Cc { .. } | Event::Program { .. } | Event::PitchBend { .. })
        }
    });
    sequence.duration = (sequence.duration - start).max(0.0);
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: the sequencer is not used after this, and nothing else
        // borrows the sequence.
        unsafe {
            ManuallyDrop::drop(&mut self.sequencer);
            drop(Box::from_raw(self.sequence));
        }
    }
}

/// Allocates `len` bytes for the page to copy a MIDI file into.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()).cast()
}

/// Frees what `alloc` returned.
///
/// # Safety
///
/// `ptr` and `len` are a pointer `alloc` returned and the length it was
/// given, not freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

/// Starts rendering the MIDI file in the `len` bytes at `midi` at
/// `sample_rate` frames a second, from `start` seconds into it.  Returns
/// null if it cannot be read; then `error_ptr` and `error_len` give the
/// reason.
///
/// # Safety
///
/// `midi` points to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn player_new(midi: *const u8, len: usize, sample_rate: u32, start: f64) -> *mut Player {
    let midi = unsafe { std::slice::from_raw_parts(midi, len) };
    match Player::new(midi, sample_rate, start) {
        Ok(player) => Box::into_raw(Box::new(player)),
        Err(error) => {
            ERROR.with_borrow_mut(|e| *e = error);
            std::ptr::null_mut()
        }
    }
}

/// Renders the MIDI file in the `len` bytes at `midi` to a WAV file, which
/// `wav_ptr` and `wav_len` then give until `wav_free`.  Returns whether
/// it could be read; if not, `error_ptr` and `error_len` give the reason.
///
/// # Safety
///
/// `midi` points to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wav_render(midi: *const u8, len: usize) -> bool {
    let midi = unsafe { std::slice::from_raw_parts(midi, len) };
    let result = wav(midi);
    let ok = result.is_ok();
    match result {
        Ok(bytes) => WAV.with_borrow_mut(|wav| *wav = bytes),
        Err(error) => ERROR.with_borrow_mut(|e| *e = error),
    }
    ok
}

/// The WAV file `wav_render` wrote.
#[unsafe(no_mangle)]
pub extern "C" fn wav_ptr() -> *const u8 {
    WAV.with_borrow(|wav| wav.as_ptr())
}

/// The length in bytes of the WAV file `wav_render` wrote.
#[unsafe(no_mangle)]
pub extern "C" fn wav_len() -> usize {
    WAV.with_borrow(|wav| wav.len())
}

/// Frees the WAV file `wav_render` wrote.
#[unsafe(no_mangle)]
pub extern "C" fn wav_free() {
    WAV.with_borrow_mut(|wav| *wav = Vec::new());
}

/// The UTF-8 text of the last `player_new` or `wav_render` error.
#[unsafe(no_mangle)]
pub extern "C" fn error_ptr() -> *const u8 {
    ERROR.with_borrow(|e| e.as_ptr())
}

/// The length in bytes of the last `player_new` error.
#[unsafe(no_mangle)]
pub extern "C" fn error_len() -> usize {
    ERROR.with_borrow(|e| e.len())
}

/// Renders the next `frames` frames and returns how many it rendered:
/// fewer at the end, and 0 once all have been.  `player_left` and
/// `player_right` point to them until the next call.
///
/// # Safety
///
/// `player` is a pointer `player_new` returned, not freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn player_render(player: *mut Player, frames: usize) -> usize {
    unsafe { &mut *player }.render(frames)
}

/// The left channel of what `player_render` rendered.
///
/// # Safety
///
/// As for `player_render`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn player_left(player: *const Player) -> *const f32 {
    unsafe { &*player }.left.as_ptr()
}

/// The right channel of what `player_render` rendered.
///
/// # Safety
///
/// As for `player_render`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn player_right(player: *const Player) -> *const f32 {
    unsafe { &*player }.right.as_ptr()
}

/// Frees a player.
///
/// # Safety
///
/// As for `player_render`; the pointer is not used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn player_free(player: *mut Player) {
    drop(unsafe { Box::from_raw(player) });
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIDI: &[u8] = include_bytes!("../../lilytub/tests/midi/many-staves.midi");

    #[test]
    fn renders_the_whole_file_with_its_tail() {
        let sample_rate = 8000;
        let mut player = Player::new(MIDI, sample_rate, 0.0).unwrap();
        let expected = player.remaining;
        let (mut frames, mut peak) = (0, 0f32);
        loop {
            let n = player.render(1000);
            assert_eq!((player.left.len(), player.right.len()), (n, n));
            peak = player.left.iter().chain(&player.right).fold(peak, |p, s| p.max(s.abs()));
            frames += n as u64;
            if n < 1000 {
                break;
            }
        }
        assert_eq!(frames, expected);
        assert_eq!(player.render(1000), 0);
        // The notes are heard, and the tail is three seconds.
        assert!(peak > 0.01, "peak {peak}");
        let seconds = frames as f64 / f64::from(sample_rate);
        assert!(seconds > TAIL_SECONDS as f64 + 1.0, "{seconds} s");
    }

    #[test]
    fn reports_what_is_not_a_midi_file() {
        assert!(Player::new(b"not MIDI", 44_100, 0.0).is_err_and(|e| e.contains("MIDI")));
        assert!(Player::new(MIDI, 0, 0.0).is_err());
        assert!(wav(b"not MIDI").is_err_and(|e| e.contains("MIDI")));
    }

    #[test]
    fn writes_the_whole_file_with_its_tail_as_wav() {
        let bytes = wav(MIDI).unwrap();
        let frames = Player::new(MIDI, WAV_SAMPLE_RATE, 0.0).unwrap().remaining;
        // A 44-byte header and 16-bit stereo frames.
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), WAV_SAMPLE_RATE);
        assert_eq!(bytes.len() as u64, 44 + frames * 4);
        assert!(bytes[44..].iter().any(|&b| b != 0));
    }

    #[test]
    fn starts_later_in_the_file() {
        let whole = rumpl::midi::parse(MIDI).unwrap();
        let start = whole.duration / 2.0;
        let mut later = rumpl::midi::parse(MIDI).unwrap();
        start_at(&mut later, start);
        assert!((later.duration - (whole.duration - start)).abs() < 1e-9);
        let note_times = |sequence: &Sequence| -> Vec<f64> {
            (sequence.events.iter()).filter(|e| matches!(e.event, Event::NoteOn { .. })).map(|e| e.time).collect()
        };
        // The notes from the start on, all of them and only them, shifted.
        let expected: Vec<f64> = (note_times(&whole).into_iter())
            .filter(|&time| time >= start - START_TOLERANCE_SECONDS)
            .map(|time| (time - start).max(0.0))
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(note_times(&later), expected);
        let player = Player::new(MIDI, 8000, start).unwrap();
        let frames = ((whole.duration - start + f64::from(TAIL_SECONDS)) * 8000.0).ceil() as u64;
        assert_eq!(player.remaining, frames);
    }
}
