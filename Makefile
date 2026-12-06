.DEFAULT_GOAL := help

GUILE ?= guile

# Installation layout: the binaries look for their data in
# ../share/lilytub relative to their own directory.
PREFIX ?= $(HOME)/.local
BINDIR = $(abspath $(DESTDIR)$(PREFIX)/bin)
DATADIR = $(abspath $(DESTDIR)$(PREFIX)/share/lilytub)
DOCDIR = $(abspath $(DESTDIR)$(PREFIX)/share/doc/lilytub)
DOCS := README.md LICENSE NOTICE.md AUTHORS.md crates/lilytub/LICENSE-LLVM.txt
BINARIES := lilytub lilytub-scheme

.PHONY: help
help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN {FS = ":.*?## "}; {printf "  %-18s %s\n", $$1, $$2}'

.PHONY: build
build: ## Build all crates (debug)
	cargo build --workspace

.PHONY: release
release: ## Build all crates (release)
	cargo build --workspace --release

RELEASE_BINARIES := $(addprefix target/release/,$(BINARIES))
SOURCES := Cargo.toml Cargo.lock $(shell find crates -type f)

# Only rebuild when sources changed, so `sudo make install` after
# `make release` doesn't run cargo as root. One cargo invocation builds
# all binaries, so the first one stands in for the rest.
RELEASE_STAMP := $(firstword $(RELEASE_BINARIES))
$(RELEASE_STAMP): $(SOURCES)
	cargo build --workspace --release
	touch $(RELEASE_BINARIES)

.PHONY: install
install: $(RELEASE_STAMP) ## Install the binaries and data files under PREFIX (default ~/.local; DESTDIR supported)
	install -d '$(BINDIR)'
	install -m 755 $(RELEASE_BINARIES) '$(BINDIR)'
	rm -rf '$(DATADIR)'
	cd crates/lilytub/data && find . -type d -exec install -d '$(DATADIR)/{}' \;
	cd crates/lilytub/data && find . -type f ! -name GNUmakefile -exec install -m 644 {} '$(DATADIR)/{}' \;
	install -d '$(DOCDIR)'
	install -m 644 $(DOCS) '$(DOCDIR)'

.PHONY: uninstall
uninstall: ## Remove what install put under PREFIX
	rm -f $(foreach b,$(BINARIES),'$(BINDIR)/$(b)')
	rm -rf '$(DATADIR)' '$(DOCDIR)'

PLAYGROUND_WASM := target/wasm32-wasip1/wasm/lilytub.wasm

.PHONY: playground-wasm
playground-wasm: ## Build lilytub for WebAssembly (wasm32-wasip1)
	cargo build --profile wasm --target wasm32-wasip1 -p lilytub --no-default-features

PLAYGROUND_AUDIO_WASM := target/wasm32-unknown-unknown/wasm/lilytub_playground_audio.wasm

.PHONY: playground-audio-wasm
playground-audio-wasm: ## Build rumpl for the playground's playback (wasm32-unknown-unknown)
	cargo build --profile wasm --target wasm32-unknown-unknown -p lilytub-playground-audio

playground/node_modules: playground/package.json playground/package-lock.json
	cd playground && npm ci
	touch $@

.PHONY: playground
playground: playground-wasm playground-audio-wasm playground/node_modules ## Build the web playground into target/playground
	node playground/build.mjs $(PLAYGROUND_WASM) target/playground $(PLAYGROUND_AUDIO_WASM)

.PHONY: playground-test
playground-test: playground ## Typeset the playground's examples with the WebAssembly build
	node playground/smoke-test.mjs target/playground

.PHONY: playground-serve
playground-serve: playground ## Serve the web playground on http://localhost:8000/
	node playground/serve.mjs target/playground 8000

.PHONY: test
test: ## Run all tests
	cargo test --workspace

.PHONY: lint
lint: ## Run clippy and check formatting
	cargo clippy --workspace --all-targets -- -D warnings
	cargo fmt --all -- --check

.PHONY: fmt
fmt: ## Format the code
	cargo fmt --all

.PHONY: guile-expected
guile-expected: ## Regenerate expected Scheme test output with the reference Guile
	GUILE=$(GUILE) scripts/guile-tests.sh record

.PHONY: guile-modules
guile-modules: build ## Regenerate which built-ins Guile keeps out of (guile), with the reference Guile (needs upstream/guile)
	GUILE=$(GUILE) uv run --no-project python scripts/extract-guile-modules.py upstream/guile/module target/debug/lilytub-scheme crates/scheme/src/module_data.rs

.PHONY: guile-diff
guile-diff: build ## Compare LilyTub's Scheme with the expected Guile output
	scripts/guile-tests.sh diff

.PHONY: ly-expected
ly-expected: ## Regenerate expected engine test output with the reference LilyPond
	scripts/ly-tests.sh record

.PHONY: ly-diff
ly-diff: build ## Compare LilyTub's ly: procedures with the expected LilyPond output
	scripts/ly-tests.sh diff

.PHONY: file-expected
file-expected: ## Regenerate expected parser and trace test output with the reference LilyPond
	scripts/parse-tests.sh record

.PHONY: file-diff
file-diff: build ## Compare LilyTub's parser output and event traces with the expected LilyPond output
	scripts/parse-tests.sh diff

.PHONY: regression-ref
regression-ref: ## Render LilyPond's regression tests with the reference LilyPond (needs upstream/lilypond)
	scripts/regression.sh ref

.PHONY: regression-diff
regression-diff: build ## Render LilyPond's regression tests with LilyTub and compare the SVGs
	scripts/regression.sh ours
	scripts/regression.sh compare numeric numeric-big different ours-failed

.PHONY: generate
generate: ## Regenerate the tables extracted from the upstream sources (needs upstream/lilypond and upstream/fontconfig)
	uv run --no-project python scripts/extract-grammar.py upstream/lilypond/lily/parser.yy crates/lilytub/grammar
	uv run --no-project python scripts/extract-defines.py upstream/lilypond crates/lilytub/src/ly/defines.rs
	uv run --no-project python scripts/extract-interfaces.py upstream/lilypond crates/lilytub/src/grob_interface_data.rs
	uv run --no-project python scripts/extract-translators.py upstream/lilypond crates/lilytub/src/translator_data.rs
	uv run --no-project python scripts/extract-orth.py upstream/fontconfig crates/lilytub/src/font/fc_lang_data.rs
	uv run --no-project python scripts/extract-generic.py upstream/fontconfig crates/lilytub/src/font/fc_generic_data.rs
	uv run --no-project python scripts/extract-aliases.py upstream/fontconfig crates/lilytub/src/font/fc_aliases.rs
	uv run --no-project python scripts/extract-authors.py upstream/lilypond AUTHORS.md
