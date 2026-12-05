//! The command line (lily/main.cc).

use std::io::IsTerminal;

use lilytub_scheme::{Value, apply, error, eval, port, prim, sym};

use crate::file_name::{FileName, get_working_directory};
use crate::getopt_long::{GetoptLong, LongOption, table_string};
use crate::global::Globals;
use crate::{boot, file_path, global, program_option, warn};

const PROGRAM_NAME: &str = "lilytub";
const PROGRAM_URL: &str = "https://lilypond.org";

const NOTICE: &str = "This program is free software.  It is covered by the GNU General Public\n\
License and you are welcome to change it and/or distribute copies of it\n\
under certain conditions.  Invoke as `lilytub --warranty' for more\n\
information.\n";

const WARRANTY: &str = "    This program is free software; you can redistribute it and/or\n\
modify it under the terms of the GNU General Public License as\n\
published by the Free Software Foundation, either version 3 of\n\
the License, or (at your option) any later version.\n\
\n\
    This program is distributed in the hope that it will be useful,\n\
but WITHOUT ANY WARRANTY; without even the implied warranty of\n\
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU\n\
General Public License for more details.\n\
\n\
    You should have received a copy of the GNU General Public\n\
License along with this program.  If not, see\n\
https://www.gnu.org/licenses/.\n";

const fn opt(take_arg: Option<&'static str>, longname: &'static str, shortname: Option<char>, help: &'static str) -> LongOption {
    LongOption::new(take_arg, Some(longname), shortname, help)
}

/// The options, in the order `--help` shows them.
const OPTIONS: &[LongOption] = &[
    opt(Some("FORMATs"), "formats", Some('f'), "dump FORMAT,...  Also as separate options:"),
    opt(None, "pdf", None, "generate PDF files (default)"),
    opt(None, "svg", None, "generate SVG files "),
    opt(None, "png", None, "generate PNG files "),
    opt(None, "ps", None, "generate PostScript files"),
    opt(None, "eps", Some('E'), "generate Encapsulated PostScript files"),
    opt(Some("KEY"), "pspdfopt", Some('O'), "set ps/pdf optimization to KEY, which is\neither 'size' (default), 'TeX', or\n'TeX-GS'"),
    opt(Some("SYM[=VAL]"), "define-default", Some('d'), "set Scheme option SYM to VAL (default:\n'#t')"),
    opt(Some("no-SYM"), "define-default", Some('d'), "set Scheme option SYM to '#f'"),
    opt(Some("help"), "define-default", Some('d'), "show help for Scheme options"),
    opt(Some("EXPR"), "evaluate", Some('e'), "evaluate scheme code"),
    opt(None, "help", Some('h'), "show this help and exit"),
    opt(Some("FIELD"), "header", Some('H'), "dump \\header field FIELD to file named\nBASENAME.FIELD"),
    opt(Some("DIR"), "include", Some('I'), "append DIR to search path"),
    opt(Some("FILE"), "init", Some('i'), "use FILE as init file"),
    opt(
        Some("LOGLEVEL"),
        "loglevel",
        Some('l'),
        "print log messages according to LOGLEVEL,\nwhich is either NONE, ERROR, WARN,\nBASIC, PROGRESS, INFO (default), or DEBUG",
    ),
    opt(
        Some("FILE"),
        "output",
        Some('o'),
        "write output to FILE (suffix will be added)\nor to FOLDER, in which case the file name\nwill be taken from the input file.",
    ),
    opt(None, "relocate", None, "(ignored)"),
    opt(None, "silent", Some('s'), "no progress, only error messages\n(equivalent to --loglevel=ERROR)"),
    opt(None, "version", Some('v'), "show version number and exit"),
    opt(None, "verbose", Some('V'), "be verbose (equivalent to --loglevel=DEBUG)"),
    opt(None, "warranty", Some('w'), "show warranty and copyright"),
];

pub fn version_string() -> String {
    let (major, minor, patch) = crate::LILYPOND_VERSION;
    format!("LilyTub {} (compatible with GNU LilyPond {major}.{minor}.{patch})", env!("CARGO_PKG_VERSION"))
}

fn copyright() -> String {
    "LilyTub is a Rust port of GNU LilyPond, which is\n\
     Copyright (c) 1996--2026 by\n  Han-Wen Nienhuys <hanwen@xs4all.nl>\n  Jan Nieuwenhuizen <janneke@gnu.org>\n  and others.\n"
        .to_owned()
}

fn notice() {
    println!("{}\n\n{}\n{NOTICE}", version_string(), copyright());
}

fn warranty() {
    print!("{}\n\n{}\n{WARRANTY}", version_string(), copyright());
}

fn usage() {
    // No version number or newline here; it confuses help2man.
    println!("Usage: {PROGRAM_NAME} [OPTION]... FILE...");
    #[cfg(all(feature = "audio", not(target_family = "wasm")))]
    {
        println!("       {PROGRAM_NAME} play [OPTION]... FILE...");
        println!("       {PROGRAM_NAME} audio [OPTION]... FILE...");
    }
    println!();
    println!("Typeset music and/or produce MIDI from FILE.");
    #[cfg(all(feature = "audio", not(target_family = "wasm")))]
    println!("With `play', play the MIDI output of FILE; with `audio', write it\nto WAV files.");
    println!();
    println!("LilyTub produces beautiful music notation.");
    print!("For more information, see {PROGRAM_URL}\n\n");
    println!("Options:");
    println!("{}", table_string(OPTIONS));
}

fn dir_info(datadir: &str, to_stderr: bool) {
    let text = format!("\nTop-level directory of LilyTub's data tree:\n  '{datadir}'\n\n");
    if to_stderr { eprint!("{text}") } else { print!("{text}") }
}

/// Development switches, not part of the LilyPond-compatible interface:
///
/// * `--lilytub-no-init`: do not load the Scheme runtime (`lily.scm`).
/// * `--lilytub-load FILE`: evaluate a Scheme file after start-up and exit.
/// * `--lilytub-coverage`: report how many `ly:` procedures are implemented.
/// * `--lilytub-snapshot`: start up as usual, then exit just before
///   typesetting the files, leaving the process ready to be resumed by
///   [`resume`] (the web playground's start-up snapshot).
#[derive(Default)]
struct DevOptions {
    no_init: bool,
    load: Option<String>,
    coverage: bool,
    snapshot: bool,
}

/// What a run started with `--lilytub-snapshot` left for [`resume`]: its
/// arguments (without the switch) and the files to typeset.
struct Snapshot {
    args: Vec<String>,
    files: Vec<Value>,
}

thread_local! {
    static SNAPSHOT: std::cell::RefCell<Option<Snapshot>> = const { std::cell::RefCell::new(None) };
}

/// Finishes a run whose start-up was done by an earlier run with
/// `--lilytub-snapshot`, or returns `None` if there was none.
///
/// The web playground runs `lilytub --lilytub-snapshot ARGS…` once, copies
/// the WebAssembly instance's memory when it exits, and for each later run
/// starts a fresh instance on a copy of that memory and calls the
/// `lilytub_resume` export (in main.rs) with ARGS.  Everything the
/// start-up built (the interpreter, the loaded Scheme runtime, the
/// options, the working directory) is in that memory, so the run goes on
/// with `lilypond-main`.  `args` must be the snapshot's arguments: they
/// were applied during the start-up.
pub fn resume(args: &[String]) -> Option<u8> {
    let snapshot = SNAPSHOT.with(|s| s.borrow_mut().take())?;
    if snapshot.args != args {
        eprintln!("{PROGRAM_NAME}: the start-up snapshot was made with other arguments");
        return Some(1);
    }
    Some(typeset(&snapshot.files))
}

/// Runs `lilypond-main` on `files`.
fn typeset(files: &[Value]) -> u8 {
    let result = apply(crate::lily!("lilypond-main"), &[Value::list(files)]);
    port::flush_all();
    // lilypond-main leaves through (exit); returning from it is an error.
    match result {
        Ok(_) => 0,
        Err(_) => report_scheme_error(),
    }
}

struct CommandLine {
    globals: Globals,
    /// `-dKEY[=VALUE]` settings in order.
    scheme_variables: Vec<(String, String)>,
    /// Code given with `-e`.
    scheme_code: String,
    include_dirs: Vec<String>,
    show_help: bool,
    files: Vec<String>,
}

fn parse_argv(args: &[String]) -> CommandLine {
    let mut cl = CommandLine {
        globals: Globals::default(),
        scheme_variables: Vec::new(),
        scheme_code: String::new(),
        include_dirs: Vec::new(),
        show_help: false,
        files: Vec::new(),
    };
    fn add_output_format(formats: &mut Vec<String>, format: &str) {
        if !formats.iter().any(|f| f == format) {
            formats.push(format.to_owned());
        }
    }
    let define = |vars: &mut Vec<(String, String)>, key: &str, val: &str| vars.push((key.to_owned(), val.to_owned()));

    let mut getopt = GetoptLong::new(args, OPTIONS);
    while let Some(result) = getopt.next_option() {
        let (option, argument) = match result {
            Ok(found) => found,
            Err(e) => {
                eprintln!("{}: {e}", args.first().map_or(PROGRAM_NAME, String::as_str));
                std::process::exit(2);
            }
        };
        let argument = argument.unwrap_or_default();
        let longname = option.longname.unwrap_or("");
        match option.shortname {
            Some('f') => {
                for format in argument.split(',') {
                    add_output_format(&mut cl.globals.output_formats, format);
                }
            }
            None => match longname {
                "pdf" | "png" | "ps" | "svg" => add_output_format(&mut cl.globals.output_formats, longname),
                "relocate" => warn::warning("The --relocate option is no longer relevant.", ""),
                _ => {}
            },
            Some('E') => {
                define(&mut cl.scheme_variables, "separate-page-formats", "eps");
                define(&mut cl.scheme_variables, "tall-page-formats", "eps");
            }
            Some('O') => {
                let settings = match argument.as_str() {
                    "size" => Some(("#f", "#f")),
                    "TeX-GS" => Some(("#t", "#t")),
                    "TeX" => Some(("#t", "#f")),
                    _ => None,
                };
                match settings {
                    Some((encodings, never_embed)) => {
                        define(&mut cl.scheme_variables, "music-font-encodings", encodings);
                        define(&mut cl.scheme_variables, "gs-never-embed-fonts", never_embed);
                    }
                    None => warn::programming_error("Ignoring unknown optimization key", ""),
                }
            }
            Some('d') => match argument.split_once('=') {
                Some((key, val)) => define(&mut cl.scheme_variables, key, val),
                None => define(&mut cl.scheme_variables, &argument, "#t"),
            },
            Some('v') => {
                notice();
                std::process::exit(0);
            }
            Some('o') => cl.globals.output_name = FileName::new(&argument).to_string(),
            Some('e') => {
                cl.scheme_code.push_str(&argument);
                cl.scheme_code.push(' ');
            }
            Some('w') => {
                warranty();
                std::process::exit(0);
            }
            Some('H') => cl.globals.dump_header_fieldnames.push(argument),
            Some('I') => cl.include_dirs.push(argument),
            Some('i') => cl.globals.init_name = argument,
            Some('h') => cl.show_help = true,
            Some('V') => warn::set_loglevel(warn::LOGLEVEL_DEBUG),
            Some('s') => warn::set_loglevel(warn::LOGLEVEL_ERROR),
            Some('l') => warn::set_loglevel_by_name(&argument),
            Some(c) => warn::programming_error(&format!("unhandled short option: {c}"), ""),
        }
    }

    if cl.globals.output_formats.is_empty() {
        cl.globals.output_formats.push("pdf".to_owned());
    }
    if cl.globals.output_formats == ["svg"] && !cl.scheme_variables.iter().any(|(key, _)| key == "backend") {
        define(&mut cl.scheme_variables, "backend", "svg");
    }
    // LilyTub extension: PDF output goes through the krilla backend instead
    // of PostScript and Ghostscript, unless the options ask for something
    // only the PS backend writes (PostScript, PNG or EPS files).
    if cl.globals.output_formats == ["pdf"] && !cl.scheme_variables.iter().any(|(key, val)| needs_ps_backend(key, val)) {
        define(&mut cl.scheme_variables, "backend", "krilla");
    }
    while let Some(arg) = getopt.get_next_arg() {
        cl.files.push(arg);
    }
    cl
}

/// Whether a `-d` option rules out the krilla backend as the default for
/// PDF output: a backend chosen explicitly, or output of files that only
/// the PS backend writes (the PNG images of `-dpreview` and `-dcrop`, the
/// EPS files of `-dclip-systems` and of the lilypond-book page formats).
fn needs_ps_backend(key: &str, val: &str) -> bool {
    match key {
        "backend" => true,
        "preview" | "crop" | "clip-systems" | "separate-page-formats" | "tall-page-formats" => val != "#f",
        _ => false,
    }
}

/// Reports an uncaught throw and returns the exit status for it.
fn report_scheme_error() -> u8 {
    port::flush_all();
    let (key, args) = error::pending();
    if key == sym!("quit") {
        return match args.as_pair().map(|p| p.car()) {
            None => 0,
            Some(v) if v == Value::FALSE => 1,
            Some(v) => v.as_fixnum().map_or(0, |n| n as u8),
        };
    }
    eprint!("{}", lilytub_scheme::report_error());
    1
}

/// Runs the program with the given arguments (including the program
/// name) and returns the exit status.  Must run on the interpreter thread.
pub fn run(mut args: Vec<String>) -> u8 {
    crate::time_tracer::log_first_begin_event("lilypond");
    let mut dev = DevOptions::default();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--lilytub-no-init" => dev.no_init = true,
            "--lilytub-coverage" => dev.coverage = true,
            "--lilytub-snapshot" => dev.snapshot = true,
            "--lilytub-load" if i + 1 < args.len() => dev.load = Some(args.remove(i + 1)),
            _ => {
                i += 1;
                continue;
            }
        }
        args.remove(i);
    }

    // The old-style equivalents of --verbose and --loglevel.
    if std::env::var_os("LILYPOND_VERBOSE").is_some() {
        warn::set_loglevel(warn::LOGLEVEL_DEBUG);
    }
    if let Ok(level) = std::env::var("LILYPOND_LOGLEVEL") {
        warn::set_loglevel_by_name(&level);
    }

    let mut cl = parse_argv(&args);
    if std::io::stdin().is_terminal() && warn::is_loglevel(warn::LOG_BASIC) {
        eprintln!("{}", version_string());
    }

    let Some(data_dir) = boot::data_dir() else {
        eprintln!("{PROGRAM_NAME}: cannot find the data directory (set LILYTUB_DATADIR)");
        return 1;
    };
    let datadir = data_dir.to_string_lossy().into_owned();
    if cl.show_help {
        usage();
        dir_info(&datadir, false);
        return 0;
    }
    for dir in &cl.include_dirs {
        file_path::append(dir);
    }
    file_path::setup(&datadir);

    // Change to the directory given with --output (after `setup_paths`,
    // so that the working directory comes first in the search path).
    if !cl.globals.output_name.is_empty() {
        let output_name = cl.globals.output_name.clone();
        // An existing directory is used as such; anything else is split.
        let (dir, file) = if file_path::is_dir(&output_name) {
            (output_name, String::new())
        } else {
            let name = FileName::new(&output_name);
            (name.dir_part(), name.file_part())
        };
        if !dir.is_empty() && dir != "." {
            let wdir = get_working_directory();
            if dir != wdir {
                file_path::prepend(&wdir);
                warn::message(&format!("Changing working directory to: `{dir}'"), true, "");
                if std::env::set_current_dir(&dir).is_err() {
                    warn::error(&format!("unable to change directory to: `{dir}'"), "");
                }
            }
        }
        cl.globals.output_name = file;
    }

    // Ghostscript is never linked in.
    cl.scheme_variables.push(("gs-api".to_owned(), "#f".to_owned()));

    if warn::is_loglevel(warn::LOG_DEBUG) {
        dir_info(&datadir, true);
    }
    global::install(cl.globals);
    program_option::set_command_line_options(cl.scheme_variables);
    program_option::set_command_line_code(format!("(begin {})", cl.scheme_code));

    crate::time_tracer::log_begin_event("Boot Guile", "");
    let started = if dev.no_init { boot::init_engine(&data_dir) } else { boot::init(&data_dir) };
    if started.is_err() {
        return report_scheme_error();
    }
    crate::time_tracer::log_end_event("");
    if dev.coverage {
        let missing = crate::ly::unimplemented();
        let total = crate::ly::all_procedures().len();
        println!("{} of {total} ly: procedures implemented", total - missing.len());
        if warn::is_loglevel(warn::LOG_DEBUG) {
            for (name, file) in &missing {
                println!("  {name}  ({file})");
            }
        }
    }
    if let Some(file) = &dev.load {
        // Like `#(load FILE)` in a score: evaluated in the (lily) module.
        let saved = (!dev.no_init).then(|| lilytub_scheme::module::set_current_module(crate::scm::lily_module()));
        let result = eval::load_file(file);
        if let Some(saved) = saved {
            lilytub_scheme::module::set_current_module(saved);
        }
        port::flush_all();
        return if result.is_ok() { 0 } else { report_scheme_error() };
    }
    if dev.coverage || dev.no_init {
        return 0;
    }

    let files: Vec<Value> = cl.files.iter().map(|f| Value::str(f)).collect();
    if dev.snapshot {
        port::flush_all();
        SNAPSHOT.with(|s| *s.borrow_mut() = Some(Snapshot { args, files }));
        return 0;
    }
    typeset(&files)
}

pub(crate) fn init() {
    prim!("ly:usage", 0, 0, false, |_| {
        port::flush_all();
        usage();
        Ok(Value::UNSPECIFIED)
    });
}
