//! LilyTub: a Rust implementation of the LilyPond music engraver.
//!
//! The architecture follows GNU LilyPond: a Guile-compatible Scheme
//! interpreter (`lilytub-scheme`) hosts the initialisation files and user
//! extensions, while this crate provides the engine that upstream
//! implements in C++ and exposes to Scheme as `ly:` procedures.

// Objects visible to Scheme are allocated in the interpreter's arena, so
// their constructors return the arena reference or the Scheme value.
#![allow(clippy::new_ret_no_self)]

#[cfg(all(feature = "audio", not(target_family = "wasm")))]
pub mod audio;
pub mod bezier;
pub mod book;
pub mod boot;
pub mod cairo;
pub mod cli;
pub mod context;
pub mod context_def;
pub mod context_property;
pub mod cxx_sort;
pub mod dimensions;
pub mod dispatcher;
pub mod duration;
pub mod engraver;
pub mod engravers;
pub mod file_name;
pub mod file_path;
pub mod font;
pub mod general;
pub mod geometry;
pub mod getopt_long;
pub mod global;
pub mod grob;
pub mod grob_interface;
pub mod grob_interface_data;
pub mod input;
pub mod interval_set;
pub mod iterators;
pub mod krilla_backend;
pub mod layout;
pub mod lily_random;
pub mod listener;
pub mod ly;
pub mod ly_module;
pub mod mark_engraver;
pub mod mark_tracking_translator;
pub mod midi;
pub mod misc;
pub mod moment;
pub mod music_function;
pub mod music_iterator;
pub mod music_output;
pub mod music_sequence;
pub mod nested_property;
pub mod output_def;
pub mod paper_book;
pub mod paper_outputter;
pub mod paper_score;
pub mod parser;
pub mod pdf_object_streams;
pub mod performer;
pub mod performers;
pub mod pitch;
pub mod polynomial;
pub mod prob;
pub mod profile;
pub mod program_option;
pub mod rational;
pub mod regex;
pub mod scheme_engraver;
pub mod scm;
pub mod score;
pub mod simple_event_listener;
pub mod simple_spacer;
pub mod skyline;
pub mod span_event_listener;
pub mod spring;
pub mod stencil;
pub mod stencil_integral;
pub mod time_tracer;
pub mod timing_translator;
pub mod transform;
pub mod translator;
pub mod translator_ctors;
pub mod translator_data;
pub mod translator_group;
pub mod type_check;
pub mod unpure_pure;
pub mod warn;

/// Version of GNU LilyPond whose behaviour and data files LilyTub tracks.
pub const LILYPOND_VERSION: (u32, u32, u32) = (2, 26, 0);

/// The allocator the `lilytub` binary uses.  Engraving makes millions of
/// short-lived allocations (vectors of grobs, skylines, formatted numbers)
/// on top of the Scheme arena; mimalloc serves them faster than the
/// system allocator.  A library cannot choose the allocator, so a binary
/// that runs LilyTub through [`main`] should declare it as well:
///
/// ```ignore
/// #[global_allocator]
/// static GLOBAL: lilytub::Allocator = lilytub::Allocator;
/// ```
#[cfg(not(target_family = "wasm"))]
pub use mimalloc::MiMalloc as Allocator;

/// Runs the `lilytub` command line with the process's arguments and
/// returns its exit status, so that another crate can build a binary
/// that does what `lilytub` does:
///
/// ```ignore
/// #[global_allocator]
/// static GLOBAL: lilytub::Allocator = lilytub::Allocator;
///
/// fn main() -> std::process::ExitCode {
///     lilytub::main()
/// }
/// ```
///
/// Like `lilytub`, it finds its data files through `$LILYTUB_DATADIR`
/// (see [`boot::data_dir`]).  It must be called only once per process.
pub fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(all(feature = "audio", not(target_family = "wasm")))]
    if let Some(command) = args.get(1).and_then(|a| audio::Command::from_name(a)) {
        return audio::main(command, args);
    }
    std::process::ExitCode::from(lilytub_scheme::run(move || cli::run(args)))
}
