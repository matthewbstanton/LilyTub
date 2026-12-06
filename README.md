<p align="center">
  <img src="icon.png" alt="LilyTub icon: a water lily in a tub engraved with musical notes" width="240">
</p>

# LilyTub

A Rust implementation of the [LilyPond](https://lilypond.org) music engraver,
tracking GNU LilyPond 2.26.0.

**Status: beta.** LilyTub compiles scores to MIDI, PDF, PostScript and SVG.
Of the 2097 regression tests in LilyPond's source tree, all 2075 that
LilyPond renders to SVG give byte-identical SVG files in LilyTub, and their
MIDI files are byte-identical too (`make regression-diff`). Not
ported: the Cairo backend (`-dbackend=cairo`, `ly:png->eps-dump`).

Output can only be identical to that of the same LilyPond build on the same
platform: LilyTub follows the reference build (Homebrew LilyPond 2.26.0 on
arm64 macOS), whose compiler fuses floating-point multiply-adds, and whose
`std::sort` is libc++'s; LilyTub reproduces both (see `misc::contract` and
`cxx_sort.rs`), and uses the system's fonts through the same Fontconfig
rules.

## PDF output

LilyTub writes PDF files with [krilla](https://github.com/LaurenzV/krilla),
in a backend of its own (`-dbackend=krilla`), instead of having
Ghostscript convert PostScript as LilyPond does, so `gs` need not be
installed unless the score has EPS images or `\postscript`. The backend is
a port of LilyPond's Cairo outputter (`lily/cairo.cc`) on top of krilla
and supports the same features for PDF: point-and-click and URL links,
page links, the outline (`\tocItem`), metadata from `\header` and PNG
images. Unlike Cairo, it also embeds EPS images and `\postscript` in PDF
files, which Ghostscript converts to PDF. krilla writes no object streams,
so LilyTub packs the objects that are not streams (mostly the
point-and-click links) into compressed object streams afterwards
(`pdf_object_streams.rs`).

It is used when PDF is the only output format and no backend is chosen
with `-dbackend`. Otherwise, and with `-dpreview`, `-dcrop`,
`-dclip-systems` or the lilypond-book page formats, LilyTub uses LilyPond's
PS backend and Ghostscript, whose output is byte-identical to LilyPond's
up to Ghostscript:

```sh
lilytub score.ly                # score.pdf through krilla
lilytub -dbackend=ps score.ly   # score.pdf through PostScript and Ghostscript
```

The pages look the same either way, but the files differ:

- EPS images (`\epsfile`) and `\postscript` are embedded as PDF forms,
  each distinct image only once. If `gs` cannot be run, the file fails
  and no PDF is written, as with LilyPond.
- Landscape pages are landscape pages, not rotated portrait pages.
- Point-and-click links cover the whole of rotated or scaled grobs.
- The outline has a bookmark for every `\tocItem`, also in scores without
  a `\table-of-contents` and in other bookparts than the table, and none
  for plain `\label`s.
- The files are smaller: about half the size with point-and-click.

## Playing scores

`lilytub play` typesets a score to MIDI in a temporary directory and plays
it with [rumpl](https://github.com/ad-si/rumpl), a sample-free General MIDI
synthesizer. `lilytub audio` writes the sound to WAV files in the current
directory instead, one for each MIDI file the score produces (`score.wav`,
`score-1.wav`, …). Neither prints pages, and scores without a `\midi`
block get one. Both take the same options as `lilytub`:

```sh
lilytub play score.ly     # play it
lilytub audio score.ly    # write score.wav
```

On Linux, building them needs the ALSA headers (`libasound2-dev` on Debian
and Ubuntu, `alsa-lib-devel` on Fedora). Build without the default `audio`
feature to leave them out. The WebAssembly build never includes them.

## Playground

**[ad-si.github.io/LilyTub](https://ad-si.github.io/LilyTub/)** runs LilyTub
in the browser: the `lilytub` binary built for `wasm32-wasip1`, executed in a
Web Worker on an in-memory file system. It shows SVG output, can play and
download the MIDI files and render them to WAV for download, engraves the score as PDF for download (with the
krilla backend, see [PDF output](#pdf-output)), and puts a score into a
share link. It plays MIDI files with rumpl built for
`wasm32-unknown-unknown` (`crates/playground-audio`), which is loaded at
the first playback, and while playing, a cursor on the pages shows where
the music is. Errors and warnings are marked in the editor, and the Debug
menu draws skylines, Bézier control points, paper columns, the vertical
spacing and the polyphonic voices in colours, from LilyPond code included
with `-dinclude-settings` (`playground/src/debug.js`).

```sh
make playground-serve   # build it and serve it on http://localhost:8000/
make playground-test    # typeset the examples with the WebAssembly build
```

Differences from the native binary: no PostScript or PNG output, no
system fonts (the generic families `serif`, `sans-serif` and `monospace`
are LilyPond's own C059, Nimbus Sans and Nimbus Mono PS), and Scheme code
that recurses (without tail calls) more than about 1500 calls deep
exhausts the browser's stack.

## Installation

```sh
cargo install lilytub
```

The binary carries its Scheme, `.ly`, font and PostScript files and, on
first run, extracts them to the user's cache directory
(`~/Library/Caches/lilytub` on macOS, `$XDG_CACHE_HOME/lilytub` or
`~/.cache/lilytub` elsewhere). Build with `--no-default-features` to leave
them out of the binary.

From a checkout:

```sh
make install                    # into ~/.local
make release && sudo make install PREFIX=/usr/local   # system-wide
                                # DESTDIR is honoured for staging
```

This installs `lilytub` and `lilytub-scheme` into `PREFIX/bin` and the
Scheme, `.ly`, font and PostScript files into `PREFIX/share/lilytub`, where
the binary finds them (relative to its resolved location; `LILYTUB_DATADIR`
overrides it, and the embedded copy is the last resort). `make uninstall`
removes them.

### As a dependency

To build the `lilytub` binary as part of another Cargo project, for
example to pin it in that project's `Cargo.lock`, add a binary crate that
depends on `lilytub` and calls `lilytub::main`:

```rust
#[global_allocator]
static GLOBAL: lilytub::Allocator = lilytub::Allocator;

fn main() -> std::process::ExitCode {
    lilytub::main()
}
```

The allocator is optional, but engraving is slower without it.

With the default `embedded-data` feature, the binary carries its data
files and extracts them to the user's cache directory when it finds no
installed copy. To install them yourself instead, for example into an
application bundle, call `lilytub::boot::write_data(dir)`, e.g. from a
command of your binary that your packaging step runs, and put `dir` next to
the binary as `../share/lilytub` or point `LILYTUB_DATADIR` at it.

With `default-features = false`, the data files are not compiled in:
install `crates/lilytub/data` from the crate's package next to the binary
as `../share/lilytub`, or point `LILYTUB_DATADIR` at it.

## Architecture

GNU LilyPond consists of about 130k lines of C++, 59k lines of Guile Scheme,
and 16k lines of `.ly` initialisation files. The Scheme layer is not glue:
grob properties, music functions, markup, and most defaults live there, and
user scores embed Scheme. LilyTub therefore mirrors that split:

| Crate | Role |
| --- | --- |
| `crates/scheme` (`lilytub-scheme`) | A Guile-compatible Scheme interpreter: the subset of Guile 3 that LilyPond relies on. |
| `crates/lalr` (`lilytub-lalr`) | A bison-compatible LALR(1) table generator, so the upstream grammar is used unchanged. |
| `crates/lilytub` | The engine upstream implements in C++, exposed to Scheme as `ly:` procedures, and the `lilytub` binary. |

`crates/lilytub/data/scm` and `crates/lilytub/data/ly` are LilyPond's own
Scheme and initialisation files, loaded unmodified, except for
`scm/lily/framework-krilla.scm`, which belongs to the krilla backend.
`crates/lilytub/data/fonts`
and `crates/lilytub/data/ps` are the fonts and PostScript resources of a LilyPond
2.26.0 installation (the Emmentaler music fonts are generated from
MetaFont sources when LilyPond is built), as is
`scm/lily/font-encodings.scm`.

### Scheme interpreter

- Values are one tagged machine word (fixnums and immediates unboxed).
  Heap objects live in an arena that is not collected during a run: a
  measurement on LilyPond showed Guile's total allocation stays within 2× of
  its live heap, and never freeing makes every handle a plain `'static`
  reference.
- Source is compiled to a tree with flat closures and executed with proper
  tail calls. Only escaping continuations are supported (LilyPond uses no
  others).
- Macros: `syntax-rules`, `syntax-case` (with fenders, `with-syntax`,
  `quasisyntax`), `define-macro`. Identifiers introduced by a macro carry
  the macro's module and are unique per expansion, which is what lets
  LilyPond's `syntax-case`-based replacement of `define` work across modules.
- Guile modules, `(ice-9 match)`, the GOOPS subset LilyPond uses, records,
  the numeric tower (bignums, exact rationals), ports with encodings,
  `format`. The built-ins are split between `(guile)` and the library
  modules as in Guile (`scripts/extract-guile-modules.py`), so code sees
  SRFI-1, `(ice-9 regex)`, GOOPS and the like only once it imports them,
  in `\layout` blocks as at the top level of a file.

### Parser

The grammar is extracted from upstream's `parser.yy`
(`scripts/extract-grammar.py`) into `crates/lilytub/grammar/`, together with
the text of every C++ semantic action as a porting reference. The build
script generates the parser tables and fails if the grammar has any conflict
that precedence does not resolve (upstream has none). The lexer and the
479 semantic actions are ports of upstream's, including error recovery, so
that diagnostics come out the same.

### Engine

The C++ code is ported class by class and file by file, keeping upstream's
names (in snake case), algorithms, order of floating-point operations and
message texts, so that results can be compared exactly. Objects the C++
code exposes to Scheme ("smobs") are Rust types implementing
`lilytub_scheme::Object`; like all Scheme objects they live for the whole
run and refer to each other with `&'static` references, with mutable state
in `Cell`s. Class hierarchies become one Scheme-visible type owning a trait
object for the subclass (`Translator`/`TranslatorImpl`,
`MusicIterator`/`IteratorImpl`, …) or carrying the subclass data in an
enum or option (`Context` and the global context).

Tables that upstream declares with macros in its C++ sources (the `ly:`
procedures, grob interfaces, translator documentation) are extracted by
scripts in `scripts/` (`make generate`).

## Testing

Everything is tested differentially against the reference implementations,
whose output is recorded and checked in:

- `crates/scheme/tests/guile/*.scm`: Scheme programs compared with GNU Guile 3.
- `crates/lilytub/tests/ly/*.scm`: engine procedures compared with GNU
  LilyPond 2.26.
- `crates/lilytub/tests/parse/*.ly`: what the parser produces
  (`display-scheme-music` and friends) and its diagnostics.
- `crates/lilytub/tests/trace/*.ly`: the stream events and contexts the
  music iterators produce.
- `crates/lilytub/tests/midi/`: MIDI files compared byte for byte.
- `crates/lilytub/tests/engravers/*.ly`: the grobs engravers make, before
  typesetting.
- `crates/lilytub/tests/pages/*.ly`: page breaking and page layout.
- `crates/lilytub/tests/layout/*.ly`: position and size of every grob after
  page layout.
- `crates/lilytub/tests/typeset/*.ly`: beams, stems, rests and tuplets after
  typesetting, including randomly generated scores.
- `crates/lilytub/tests/cxx/`: scenarios replayed through upstream's own
  C++ code (skylines, springs, simple spacer, line breaking) and compared
  bit for bit.

```sh
make test            # run everything
make guile-diff      # show differences from Guile
make ly-diff         # show differences from LilyPond (ly: procedures)
make file-diff       # show differences from LilyPond (.ly programs)
make guile-expected  # re-record expected output (needs guile)
make ly-expected     # re-record expected output (needs lilypond)
make file-expected   # re-record expected output (needs lilypond)
make regression-ref  # render LilyPond's regression tests with lilypond
make regression-diff # ... with lilytub, and compare the SVG files
```

`lilytub --lilytub-coverage` reports how many of upstream's `ly:`
procedures (including grob callbacks) are implemented; with
`--loglevel=DEBUG` it lists the missing ones.

## Performance

Measured against Homebrew LilyPond 2.26.0 on an Apple M4 Max (release
build, median of 3 runs; `scripts/bench.py` reproduces the table and checks
that the outputs are identical, except PDF files, which LilyTub writes with
krilla and LilyPond with Ghostscript, see [PDF output](#pdf-output)):

| Score | LilyPond | LilyTub | Speedup | Peak RSS (LilyPond / LilyTub) |
| --- | ---: | ---: | ---: | ---: |
| `{ c'4 }`, PDF | 0.22 s | 0.05 s | 4.7× | 73 / 42 MB |
| `morgenlied.ly`, PDF | 0.45 s | 0.10 s | 4.4× | 89 / 57 MB |
| `morgenlied.ly`, SVG | 2.89 s | 0.13 s | 23.0× | 114 / 65 MB |
| 200 bars × 8 staves, PDF | 5.37 s | 1.41 s | 3.8× | 468 / 377 MB |
| 200 bars × 8 staves, SVG | 72.4 s | 1.41 s | 51.2× | 530 / 469 MB |
| 800 bars × 8 staves, PDF | 22.8 s | 6.42 s | 3.5× | 1883 / 1515 MB |

LilyTub is faster than LilyPond on every one of LilyPond's 2097
regression tests, rendered one after the other:

| Output | LilyPond | LilyTub | Median speedup | Slowest test | Mean peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| PDF (wall time) | 511 s | 112 s | 4.5× | 1.74× | 74 / 44 MB |
| SVG (CPU time) | 821 s | 133 s | 4.5× | 1.38× | 78 / 46 MB |

- PDF output is typically 3.5–5× faster. Writing PDF with krilla instead
  of PostScript and Ghostscript contributes a factor of 1.3–1.6; with
  `-dbackend=ps`, LilyTub is 2.8–3× faster than LilyPond. SVG speedups are
  larger mainly because LilyPond's SVG backend is slow (13× slower than its
  PDF output on the 200-bar score), not because LilyTub's engraving is.
- LilyTub uses less memory than LilyPond on all but one test, even though
  its Scheme heap is never collected (see [Scheme
  interpreter](#scheme-interpreter)). The exception is
  `qr-code-version.ly` (146 MB against 95 MB), which builds a QR code in
  Scheme and so produces mostly garbage.
- On macOS and Windows, LilyTub caches what the system's font files
  contain, as Fontconfig does (in `$XDG_CACHE_HOME/lilytub`, by default
  `~/.cache/lilytub`), so the first run that needs system fonts is slower
  than later ones.

## Credits

LilyTub exists because of the work of the authors of
[GNU LilyPond](https://lilypond.org), above all Han-Wen Nienhuys and Jan
Nieuwenhuizen: its Scheme and `.ly` files in `crates/lilytub/data/` are
theirs, and the Rust code ports their C++ code. They are listed in
[AUTHORS.md](AUTHORS.md). LilyTub also ports code from GNU Guile, GNU
Bison, Pango, Fontconfig and LLVM's libc++; [NOTICE.md](NOTICE.md) says
what comes from where, under which copyright and licence.

## Licence

GPL-3.0-or-later, like GNU LilyPond. Exceptions are LilyPond's
`ly/articulate.ly` (GPL-3.0-only) and the bundled fonts, whose licences
are listed in [`crates/lilytub/data/fonts/README.md`](crates/lilytub/data/fonts/README.md).
