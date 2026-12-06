//! The subcommands that turn a score into sound with
//! [rumpl](https://github.com/ad-si/rumpl), a sample-free General MIDI
//! synthesizer: they typeset the files to MIDI in a temporary directory,
//! without printing pages and with a `\midi` block added to each score
//! that has none, and then
//!
//! * `lilytub play [OPTION]... FILE...` plays the MIDI files;
//! * `lilytub audio [OPTION]... FILE...` writes them to WAV files in the
//!   current directory, named after them (`score.wav`, `score-1.wav`, …).
//!
//! Not built for WebAssembly, which has no audio device.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The master gain, the seconds of sound after the last event and the
/// sample rate of WAV files, as in rumpl.
const GAIN: f32 = 0.8;
const TAIL_SECONDS: f32 = 3.0;
const SAMPLE_RATE: u32 = 44_100;

/// LilyPond code, included before the score with `-dinclude-settings`,
/// that adds a `\midi` block to each score that has none.  The score
/// handlers get the scores of `\score` blocks; the music handlers make
/// scores of bare music themselves (with `collect-music-aux`), so they are
/// replaced by ones that pass those to the score handlers.  A score with
/// no output definitions gets only the `\midi` block, so it is not laid
/// out, as no pages are printed.
const MIDI_SETTINGS: &str = r#"#(let ()
   (define (midi-def? def)
     (eq? (ly:output-def-lookup def 'output-def-kind) 'midi))
   (define (add-midi! score)
     (if (and (ly:score? score)
              (not (ly:score-error? score))
              (not (any midi-def? (ly:score-output-defs score))))
         (ly:score-add-output-def! score (ly:output-def-clone $defaultmidi))))
   (for-each
    (lambda (name)
      (let ((handler (ly:parser-lookup name)))
        (ly:parser-define! name
          (lambda args
            (add-midi! (last args))
            (apply handler args)))))
    '(toplevel-score-handler book-score-handler bookpart-score-handler))
   (ly:parser-define! 'toplevel-music-handler
     (lambda (music)
       (collect-music-aux (ly:parser-lookup 'toplevel-score-handler) music)))
   (for-each
    (lambda (pair)
      (ly:parser-define! (car pair)
        (lambda (book music)
          (collect-music-aux
           (lambda (score) ((ly:parser-lookup (cdr pair)) book score))
           music))))
    '((book-music-handler . book-score-handler)
      (bookpart-music-handler . bookpart-score-handler))))
"#;

/// What to do with the MIDI files.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Play,
    Audio,
}

impl Command {
    /// The command for a subcommand name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "play" => Some(Self::Play),
            "audio" => Some(Self::Audio),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Audio => "audio",
        }
    }
}

fn usage(command: Command) {
    let what = match command {
        Command::Play => "play it",
        Command::Audio => "write it to WAV files in the current\ndirectory, named after the MIDI files (FILE.wav, FILE-1.wav, ...)",
    };
    print!(
        "Usage: lilytub {} [OPTION]... FILE...\n\n\
         Typeset FILE to MIDI and {what}.\n\
         Scores without a \\midi block get one.  The OPTIONs are those of\n\
         `lilytub', except that no pages are printed and the MIDI files go to\n\
         a temporary directory.\n",
        command.name()
    );
}

/// Runs `lilytub play` or `lilytub audio`; `args` are the process's
/// arguments, with the subcommand as the first after the program name.
pub fn main(command: Command, mut args: Vec<String>) -> ExitCode {
    args.remove(1);
    if args.len() < 2 {
        usage(command);
        return ExitCode::from(2);
    }
    if args[1..].iter().take_while(|a| *a != "--").any(|a| a == "-h" || a == "--help") {
        usage(command);
        return ExitCode::SUCCESS;
    }
    // Typesetting changes to the temporary directory.
    let out_dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("lilytub: cannot get the current directory: {e}");
            return ExitCode::FAILURE;
        }
    };

    let dir = std::env::temp_dir().join(format!("lilytub-{}-{}", command.name(), std::process::id()));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("lilytub: cannot create {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    let code = run_in(command, &dir, &out_dir, args);
    let _ = std::fs::remove_dir_all(&dir);
    code
}

fn run_in(command: Command, dir: &Path, out_dir: &Path, mut args: Vec<String>) -> ExitCode {
    // Options end at the first file, so these go first, where the user's
    // own options can still override them.
    let settings = dir.join("midi.ly");
    if let Err(e) = std::fs::write(&settings, MIDI_SETTINGS) {
        eprintln!("lilytub: cannot write {}: {e}", settings.display());
        return ExitCode::FAILURE;
    }
    let dir_str = dir.to_string_lossy().into_owned();
    args.splice(
        1..1,
        ["-dno-print-pages".to_owned(), format!("-dinclude-settings={}", settings.to_string_lossy()), "-o".to_owned(), dir_str],
    );

    let status = lilytub_scheme::run(move || crate::cli::run(args));
    if status != 0 {
        return ExitCode::from(status);
    }

    let midis = midi_files(dir);
    if midis.is_empty() {
        eprintln!("lilytub: no MIDI output to {}", command.name());
        return ExitCode::FAILURE;
    }
    for midi in &midis {
        let name = midi.file_name().unwrap_or_default().to_string_lossy();
        let result = rumpl::midi::load(midi).and_then(|seq| match command {
            Command::Play => {
                eprintln!("Playing {name}...");
                rumpl::output::play::play(seq, GAIN, TAIL_SECONDS)
            }
            Command::Audio => {
                let wav = out_dir.join(Path::new(midi.file_name().unwrap_or_default()).with_extension("wav"));
                eprintln!("Audio output to `{}'...", wav.display());
                rumpl::output::render::render_to_wav(&seq, &wav, SAMPLE_RATE, GAIN, TAIL_SECONDS)
            }
        });
        if let Err(e) = result {
            eprintln!("lilytub: cannot {} {name}: {e:#}", command.name());
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// The MIDI files in `dir` in the order they were written: by base name,
/// and for each base name `NAME.midi` before `NAME-1.midi`,
/// `NAME-2.midi`, ….
fn midi_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(String, u64, PathBuf)> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "midi" || ext == "mid"))
        .map(|p| {
            let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let (base, count) = match stem.rsplit_once('-') {
                Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => (base.to_owned(), n.parse().unwrap_or(0)),
                _ => (stem, 0),
            };
            (base, count, p)
        })
        .collect();
    files.sort();
    files.into_iter().map(|(_, _, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi_files_in_output_order() {
        let dir = std::env::temp_dir().join(format!("lilytub-play-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.midi", "a-10.midi", "a-2.midi", "a.midi", "a.pdf", "a-1.midi"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let names: Vec<String> = midi_files(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["a.midi", "a-1.midi", "a-2.midi", "a-10.midi", "b.midi"]);
    }
}
