//! The LilyPond lexer: a port of upstream's flex scanner (lily/lexer.ll)
//! and its supporting classes (lily/lily-lexer.cc,
//! lily/includable-lexer.cc).
//!
//! flex picks the longest match and, among equally long ones, the rule
//! listed first.  The hand-written scanner below reproduces that rule by
//! rule; comments name the upstream patterns.

use std::cell::{Cell, RefCell};

use lilytub_scheme::hashtable::{self, Mode};
use lilytub_scheme::value::Variable;
use lilytub_scheme::{Object, R, Value, apply, display_string, intern, module, number, sym};

use super::parse_scm::{evaluate_embedded_scheme, parse_embedded_scheme};
use super::tables::{CHAR_TOKENS, tok};
use super::{LilyParser, parser_of};
use crate::book::as_book;
use crate::context_def::{as_context_def, as_context_mod};
use crate::duration::Duration;
use crate::input::{Input, SourceFile};
use crate::music_function::MusicFunction;
use crate::output_def::as_output_def;
use crate::pitch::Pitch;
use crate::prob::as_music;
use crate::score::as_score;
use crate::{file_path, lily, ly_module, program_option, warn};

/// flex start conditions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LexState {
    Initial,
    Chords,
    Figures,
    Incl,
    Lyrics,
    LongComment,
    MainInput,
    Markup,
    Notes,
    Quote,
    CommandQuote,
    SourceFileLine,
    SourceFileName,
    Version,
}

const KEYWORDS: [(&str, u16); 45] = [
    ("accepts", tok::ACCEPTS),
    ("addlyrics", tok::ADDLYRICS),
    ("alias", tok::ALIAS),
    ("alternative", tok::ALTERNATIVE),
    ("book", tok::BOOK),
    ("bookpart", tok::BOOKPART),
    ("change", tok::CHANGE),
    ("chordmode", tok::CHORDMODE),
    ("chords", tok::CHORDS),
    ("consists", tok::CONSISTS),
    ("context", tok::CONTEXT),
    ("default", tok::DEFAULT),
    ("defaultchild", tok::DEFAULTCHILD),
    ("denies", tok::DENIES),
    ("description", tok::DESCRIPTION),
    ("drummode", tok::DRUMMODE),
    ("drums", tok::DRUMS),
    ("etc", tok::ETC),
    ("figuremode", tok::FIGUREMODE),
    ("figures", tok::FIGURES),
    ("header", tok::HEADER),
    ("layout", tok::LAYOUT),
    ("lyricmode", tok::LYRICMODE),
    ("lyrics", tok::LYRICS),
    ("lyricsto", tok::LYRICSTO),
    ("markup", tok::MARKUP),
    ("markuplist", tok::MARKUPLIST),
    ("midi", tok::MIDI),
    ("name", tok::NAME),
    ("new", tok::NEWCONTEXT),
    ("notemode", tok::NOTEMODE),
    ("override", tok::OVERRIDE),
    ("paper", tok::PAPER),
    ("remove", tok::REMOVE),
    ("repeat", tok::REPEAT),
    ("rest", tok::REST),
    ("revert", tok::REVERT),
    ("score", tok::SCORE),
    ("sequential", tok::SEQUENTIAL),
    ("set", tok::SET),
    ("simultaneous", tok::SIMULTANEOUS),
    ("tempo", tok::TEMPO),
    ("type", tok::TYPE),
    ("unset", tok::UNSET),
    ("with", tok::WITH),
];

/// Names and token numbers of the keywords, for `ly:lexer-keywords`.
pub fn keywords() -> &'static [(&'static str, u16)] {
    &KEYWORDS
}

fn lookup_keyword(name: &str) -> Option<u16> {
    KEYWORDS.iter().find(|(k, _)| *k == name).map(|(_, t)| *t)
}

// ---- character classes -----------------------------------------------------

/// `A`: `[a-zA-Z\200-\377]`
fn is_alpha(b: u8) -> bool {
    b.is_ascii_alphabetic() || b >= 0x80
}

/// `WHITE`: `[ \n\t\f\r]`
fn is_white(b: u8) -> bool {
    matches!(b, b' ' | b'\n' | b'\t' | 0x0c | b'\r')
}

/// `SPECIAL`: characters passed to the parser as themselves.
fn is_special(b: u8) -> bool {
    b"-+*/=<>{}!?_^',.:".contains(&b)
}

/// Length of a `SYMBOL` (`{A}([-_]{A}|{A})*`) at the start of `s`.
fn symbol_len(s: &[u8]) -> usize {
    if s.is_empty() || !is_alpha(s[0]) {
        return 0;
    }
    let mut i = 1;
    loop {
        if i < s.len() && is_alpha(s[i]) {
            i += 1;
        } else if i + 1 < s.len() && matches!(s[i], b'-' | b'_') && is_alpha(s[i + 1]) {
            i += 2;
        } else {
            return i;
        }
    }
}

fn digits_len(s: &[u8]) -> usize {
    s.iter().take_while(|b| b.is_ascii_digit()).count()
}

/// Length of a `FRACTION` (`{N}+\/{N}+`).
fn fraction_len(s: &[u8]) -> usize {
    let n = digits_len(s);
    if n == 0 || s.get(n) != Some(&b'/') {
        return 0;
    }
    let d = digits_len(&s[n + 1..]);
    if d == 0 { 0 } else { n + 1 + d }
}

/// Length of a `STRICTREAL` (`{UNSIGNED}\.{UNSIGNED}`).
fn strict_real_len(s: &[u8]) -> usize {
    let n = digits_len(s);
    if n == 0 || s.get(n) != Some(&b'.') {
        return 0;
    }
    let d = digits_len(&s[n + 1..]);
    if d == 0 { 0 } else { n + 1 + d }
}

/// Length of a `REAL` (`({INT}\.{N}*)|(-?\.{N}+)`), or of the backup
/// rule `-{UNSIGNED}`, which also yields a REAL token.
fn real_len(s: &[u8]) -> usize {
    let sign = usize::from(s.first() == Some(&b'-'));
    let n = digits_len(&s[sign..]);
    if n > 0 {
        if s.get(sign + n) == Some(&b'.') {
            return sign + n + 1 + digits_len(&s[sign + n + 1..]);
        }
        // -{UNSIGNED}
        return if sign == 1 { 1 + n } else { 0 };
    }
    if s.get(sign) == Some(&b'.') {
        let d = digits_len(&s[sign + 1..]);
        if d > 0 {
            return sign + 1 + d;
        }
    }
    0
}

/// Length of a `FIG_ALT_EXPR`: `{WHITE}*{FIG_ALT_SYMB}({FIG_ALT_SYMB}|{WHITE})*`.
fn fig_alt_expr_len(s: &[u8]) -> usize {
    let is_symb = |b: u8| matches!(b, b'+' | b'-' | b'!');
    let lead = s.iter().take_while(|b| is_white(**b)).count();
    if !s.get(lead).is_some_and(|b| is_symb(*b)) {
        return 0;
    }
    lead + s[lead..].iter().take_while(|b| is_symb(**b) || is_white(**b)).count()
}

/// Reads a number the way `scm_c_read_string` does.
fn read_number(text: &[u8]) -> Value {
    let text = String::from_utf8_lossy(text);
    number::parse(&text, 10).unwrap_or(Value::fixnum(0))
}

/// `"NUM/DEN"` as `(NUM . DEN)`.
fn scan_fraction(text: &[u8]) -> Value {
    let slash = text.iter().position(|b| *b == b'/').unwrap_or(text.len());
    Value::cons(read_number(&text[..slash]), read_number(&text[(slash + 1).min(text.len())..]))
}

/// Replaces `_` by spaces in a lyric word.
fn lyric_fudge(s: &str) -> String {
    s.replace('_', " ")
}

enum Step {
    Token(u16, Value),
    /// A rule without a token: keep scanning.
    Continue,
    /// `yyterminate ()`
    Terminate,
}

pub struct LilyLexer {
    include_stack: RefCell<Vec<&'static SourceFile>>,
    char_count_stack: RefCell<Vec<usize>>,
    pub main_input_name: RefCell<String>,
    pub file_name_strings: RefCell<Vec<String>>,
    state: Cell<LexState>,
    state_stack: RefCell<Vec<LexState>>,
    parser: Cell<Value>,
    scopes: Cell<Value>,
    start_module: Cell<Value>,
    override_input: Cell<Input>,
    /// Tokens to deliver before scanning further: a list of
    /// `(location token . value)`.
    pub extra_tokens: Cell<Value>,
    lexval: Cell<Value>,
    lexloc: Cell<Input>,
    pub is_main_input: Cell<bool>,
    pub main_input_level: Cell<usize>,
    chordmodifier_tab: Cell<Value>,
    /// A stack of `(alist . hash table)` pairs of pitch names.
    pitchname_tab_stack: Cell<Value>,
    pub error_level: Cell<i32>,
    pub last_input: Cell<Input>,
    /// Pieces of the string being read in the quote states.
    quote: RefCell<String>,
    this: Cell<Value>,
}

impl Object for LilyLexer {
    fn type_name(&self) -> &'static str {
        "Lily_lexer"
    }
    fn print(&self, out: &mut String, _write: bool) {
        out.push_str(&format!("#<Lily_lexer {} >", display_string(self.scopes.get())));
    }
}

impl LilyLexer {
    fn alloc(parser: Value) -> &'static LilyLexer {
        let value = Value::foreign(LilyLexer {
            include_stack: RefCell::new(Vec::new()),
            char_count_stack: RefCell::new(Vec::new()),
            main_input_name: RefCell::new(String::new()),
            file_name_strings: RefCell::new(Vec::new()),
            state: Cell::new(LexState::Initial),
            state_stack: RefCell::new(Vec::new()),
            parser: Cell::new(parser),
            scopes: Cell::new(Value::NIL),
            start_module: Cell::new(Value::NIL),
            override_input: Cell::new(Input::default()),
            extra_tokens: Cell::new(Value::NIL),
            lexval: Cell::new(Value::UNSPECIFIED),
            lexloc: Cell::new(Input::default()),
            is_main_input: Cell::new(false),
            main_input_level: Cell::new(0),
            chordmodifier_tab: Cell::new(Value::NIL),
            pitchname_tab_stack: Cell::new(Value::NIL),
            error_level: Cell::new(0),
            last_input: Cell::new(Input::default()),
            quote: RefCell::new(String::new()),
            this: Cell::new(Value::FALSE),
        });
        let lexer = value.downcast::<LilyLexer>().expect("lexer");
        lexer.this.set(value);
        lexer
    }

    /// A lexer for a new parser.
    pub fn new(parser: Value) -> &'static LilyLexer {
        let lexer = LilyLexer::alloc(parser);
        lexer.add_scope(ly_module::make_module());
        lexer.push_note_state();
        lexer.chordmodifier_tab.set(hashtable::make_table());
        lexer
    }

    /// A lexer for a parser cloned from another, sharing its scopes.
    pub fn new_from(src: &LilyLexer, parser: Value, override_input: Value) -> &'static LilyLexer {
        let lexer = LilyLexer::alloc(parser);
        lexer.chordmodifier_tab.set(src.chordmodifier_tab.get());
        lexer.pitchname_tab_stack.set(src.pitchname_tab_stack.get());
        lexer.scopes.set(src.scopes.get());
        lexer.is_main_input.set(src.is_main_input.get());
        if let Some(input) = Input::from_value(override_input) {
            lexer.override_input.set(input);
        }
        lexer.push_note_state();
        lexer
    }

    pub fn value(&self) -> Value {
        self.this.get()
    }

    fn parser(&self) -> Option<&'static LilyParser> {
        parser_of(self.parser.get())
    }

    pub fn chordmodifier_tab(&self) -> Value {
        self.chordmodifier_tab.get()
    }

    pub fn set_chordmodifier_tab(&self, table: Value) {
        self.chordmodifier_tab.set(table);
    }

    // ---- scopes ----------------------------------------------------------

    pub fn scopes(&self) -> Value {
        self.scopes.get()
    }

    pub fn add_scope(&self, scope: Value) {
        if !self.scopes.get().is_pair() {
            self.start_module.set(module::current_module());
        } else {
            ly_module::reexport_module(module::current_module());
        }
        for outer in self.scopes.get().iter() {
            ly_module::use_module(scope, outer);
        }
        self.scopes.set(Value::cons(scope, self.scopes.get()));
        self.set_current_scope();
    }

    pub fn has_scope(&self) -> bool {
        self.scopes.get().is_pair()
    }

    pub fn remove_scope(&self) -> Value {
        let scopes = self.scopes.get();
        let Some(p) = scopes.as_pair() else { return Value::FALSE };
        self.scopes.set(p.cdr());
        self.set_current_scope();
        p.car()
    }

    /// Makes the innermost scope the current module; returns the old one.
    pub fn set_current_scope(&self) -> Value {
        let target = match self.scopes.get().as_pair() {
            Some(p) => p.car(),
            None => self.start_module.get(),
        };
        if module::as_module(target).is_some() { module::set_current_module(target) } else { module::current_module() }
    }

    /// Value of an identifier in the scopes, innermost first.
    pub fn lookup_identifier_symbol(&self, symbol: Value) -> Option<Value> {
        for scope in self.scopes.get().iter() {
            if let Some(var) = module::module_variable(scope, symbol).and_then(|v| v.get::<Variable>()) {
                let value = var.value.get();
                return if value.is_undefined() { None } else { Some(value) };
            }
        }
        None
    }

    pub fn lookup_identifier(&self, name: &str) -> Option<Value> {
        self.lookup_identifier_symbol(intern(name))
    }

    /// Defines an identifier in the innermost scope.  `path` is a symbol,
    /// a string, or a list whose tail addresses a nested alist entry.
    pub fn set_identifier(&self, path: Value, val: Value) -> R<()> {
        let mut symbol = path;
        let mut rest = Value::NIL;
        if let Some(s) = path.as_string() {
            symbol = intern(&s);
        } else if let Some(p) = path.as_pair() {
            symbol = p.car();
            rest = p.cdr();
        }
        let Some(name) = symbol.symbol_name() else {
            warn::programming_error("identifier is not a symbol", "");
            return Ok(());
        };
        if lookup_keyword(name).is_some() {
            warn::warning(&format!("identifier name is a keyword: `{name}'"), "");
        }
        let Some(scope) = self.scopes.get().as_pair().map(|p| p.car()) else { return Ok(()) };
        let mut val = val;
        if rest.is_pair() {
            let previous = module::module_variable(scope, symbol).and_then(|v| v.get::<Variable>()).map(|v| v.value.get());
            val = match previous.filter(|v| !v.is_undefined()) {
                Some(prev) => crate::nested_property::nested_property_alist(prev, rest, val)?,
                None => crate::nested_property::nested_create_alist(rest, val),
            };
        }
        module::module_define_observed(scope, symbol, val)
    }

    // ---- input stack -------------------------------------------------------

    pub fn source_file(&self) -> Option<&'static SourceFile> {
        self.include_stack.borrow().last().copied()
    }

    pub fn include_depth(&self) -> usize {
        self.include_stack.borrow().len()
    }

    /// No input left to read.
    pub fn is_clean(&self) -> bool {
        self.include_stack.borrow().is_empty()
    }

    pub fn top_input(&self) -> bool {
        self.include_stack.borrow().len() < 2
    }

    fn pos(&self) -> usize {
        self.char_count_stack.borrow().last().copied().unwrap_or(0)
    }

    fn set_pos(&self, pos: usize) {
        if let Some(top) = self.char_count_stack.borrow_mut().last_mut() {
            *top = pos;
        }
    }

    fn push_input(&self, name: &str, file: &'static SourceFile) {
        warn::debug_output(&format!("[{name}"), false, "");
        self.file_name_strings.borrow_mut().push(name.to_owned());
        self.char_count_stack.borrow_mut().push(0);
        self.include_stack.borrow_mut().push(file);
    }

    /// Starts reading the file `name`, looked up relative to the including
    /// file and then on the search path.
    pub fn new_input(&self, name: &str) {
        let main_dir = dir_name(&self.main_input_name.borrow());
        let current_dir = if program_option::RELATIVE_INCLUDES.with(Cell::get) {
            self.source_file().map_or(String::new(), |f| dir_name(&f.name))
        } else {
            main_dir
        };
        let mut full = name.to_owned();
        if name != "-" {
            if !current_dir.is_empty() && !name.is_empty() && !std::path::Path::new(name).is_absolute() {
                let candidate = format!("{current_dir}/{name}");
                if file_path::is_file(&candidate) {
                    full = candidate;
                }
            }
            full = file_path::find(&full);
        }
        if full.is_empty() {
            let prefix = if current_dir.is_empty() { String::new() } else { format!("{current_dir}{}", file_path::PATHSEP) };
            let msg = format!("cannot find file: `{name}'\n(search path: `{prefix}{}')", file_path::to_string());
            self.lexer_error(&msg);
            return;
        }
        let file = SourceFile::open(&full);
        self.push_input(&full, file);
    }

    /// Starts reading from a string.
    pub fn new_input_string(&self, name: &str, data: &str) {
        let file = SourceFile::from_data(name, data.as_bytes().to_vec());
        self.push_input(name, file);
    }

    fn close_input(&self) {
        self.include_stack.borrow_mut().pop();
        self.char_count_stack.borrow_mut().pop();
        warn::debug_output("]", false, "");
    }

    pub fn start_main_input(&self) {
        let name = self.main_input_name.borrow().clone();
        self.new_input(&name);
        if let Some(scope) = self.scopes.get().as_pair().map(|p| p.car()) {
            module::module_define(scope, intern("input-file-name"), Value::str(&name));
        }
    }

    // ---- locations and diagnostics ---------------------------------------

    pub fn here_input(&self) -> Input {
        self.lexloc.get()
    }

    pub fn override_input(&self, input: Input) -> Input {
        let over = self.override_input.get();
        if over.source_file().is_some() { over } else { input }
    }

    pub fn lexer_error(&self, s: &str) {
        if self.is_clean() {
            warn::non_fatal_error(s, &format!("{s}:EOF"));
        } else {
            self.error_level.set(self.error_level.get() | 1);
            self.lexloc.get().non_fatal_error(s);
        }
    }

    pub fn lexer_warning(&self, s: &str) {
        if self.is_clean() {
            warn::warning(s, &format!("{s}:EOF"));
        } else {
            self.lexloc.get().warning(s);
        }
    }

    // ---- start conditions --------------------------------------------------

    pub fn state(&self) -> LexState {
        self.state.get()
    }

    fn yy_push_state(&self, state: LexState) {
        self.state_stack.borrow_mut().push(self.state.get());
        self.state.set(state);
    }

    fn yy_pop_state(&self) {
        if let Some(previous) = self.state_stack.borrow_mut().pop() {
            self.state.set(previous);
        }
    }

    fn push_pitch_names(&self, alist: Value) {
        let existing = self.pitchname_tab_stack.get().iter().find(|entry| entry.as_pair().is_some_and(|p| p.car() == alist));
        let entry = existing.unwrap_or_else(|| {
            let table = hashtable::make_table();
            // Earlier entries take precedence, as with assq.
            for item in alist.iter() {
                if let Some(p) = item.as_pair()
                    && hashtable::table_ref(table, p.car(), Mode::Eq).is_none()
                {
                    hashtable::table_set(table, p.car(), p.cdr(), Mode::Eq);
                }
            }
            Value::cons(alist, table)
        });
        self.pitchname_tab_stack.set(Value::cons(entry, self.pitchname_tab_stack.get()));
    }

    pub fn push_chord_state(&self) {
        self.push_pitch_names(lily!("pitchnames"));
        self.yy_push_state(LexState::Chords);
    }

    pub fn push_figuredbass_state(&self) {
        self.yy_push_state(LexState::Figures);
    }

    pub fn push_initial_state(&self) {
        self.yy_push_state(LexState::Initial);
    }

    pub fn push_lyric_state(&self) {
        self.yy_push_state(LexState::Lyrics);
    }

    pub fn push_markup_state(&self) {
        self.yy_push_state(LexState::Markup);
    }

    pub fn push_note_state(&self) {
        let alist = lily!("pitchnames");
        self.push_pitch_names(if alist.is_undefined() { Value::NIL } else { alist });
        self.yy_push_state(LexState::Notes);
    }

    pub fn push_drum_state(&self) {
        self.push_pitch_names(self.lookup_identifier("drumPitchNames").unwrap_or(Value::NIL));
        self.yy_push_state(LexState::Notes);
    }

    pub fn pop_state(&self) {
        if matches!(self.state.get(), LexState::Notes | LexState::Chords)
            && let Some(p) = self.pitchname_tab_stack.get().as_pair()
        {
            self.pitchname_tab_stack.set(p.cdr());
        }
        // Do not cross the main input threshold.
        if self.state.get() != LexState::MainInput {
            self.yy_pop_state();
        }
    }

    pub fn is_note_state(&self) -> bool {
        self.state.get() == LexState::Notes
    }

    pub fn is_chord_state(&self) -> bool {
        self.state.get() == LexState::Chords
    }

    pub fn is_lyric_state(&self) -> bool {
        self.state.get() == LexState::Lyrics
    }

    // ---- extra tokens --------------------------------------------------------

    /// Makes the lexer deliver the given token next.
    pub fn push_extra_token(&self, location: Input, token: u16, value: Value) {
        let entry = Value::cons(location.to_value(), Value::cons(Value::int(token as i64), value));
        self.extra_tokens.set(Value::cons(entry, self.extra_tokens.get()));
    }

    fn pop_extra_token(&self) -> Option<u16> {
        let p = self.extra_tokens.get().as_pair()?;
        let entry = p.car().as_pair()?;
        let rest = entry.cdr().as_pair()?;
        self.lexloc.set(Input::from_value(entry.car()).unwrap_or_default());
        self.lexval.set(rest.cdr());
        self.extra_tokens.set(p.cdr());
        Some(rest.car().as_fixnum().unwrap_or(0) as u16)
    }

    /// Announces the arguments a markup command expects.
    pub fn push_markup_predicates(&self, signature: Value) {
        let here = self.here_input();
        self.push_extra_token(here, tok::EXPECT_NO_MORE_ARGS, Value::UNSPECIFIED);
        let (markup_list_p, markup_p) = (lily!("markup-list?"), lily!("markup?"));
        for predicate in signature.iter() {
            if predicate == markup_list_p {
                self.push_extra_token(here, tok::EXPECT_MARKUP_LIST, Value::UNSPECIFIED);
            } else if predicate == markup_p {
                self.push_extra_token(here, tok::EXPECT_MARKUP, Value::UNSPECIFIED);
            } else {
                self.push_extra_token(here, tok::EXPECT_SCM, predicate);
            }
        }
    }

    // ---- identifiers ---------------------------------------------------------

    /// Classifies an identifier value.  Objects that are modified while
    /// being used (music, books, ...) are copied.
    pub fn try_special_identifiers(&self, sid: Value) -> Option<(u16, Value)> {
        if let Some(book) = as_book(sid) {
            return Some((tok::BOOK_IDENTIFIER, book.clone_book().value()));
        }
        if number::is_number(sid) {
            return Some((tok::NUMBER_IDENTIFIER, sid));
        }
        if let Some(def) = as_context_def(sid) {
            return Some((tok::SCM_IDENTIFIER, def.clone_def().value()));
        }
        if let Some(cm) = as_context_mod(sid) {
            return Some((tok::SCM_IDENTIFIER, cm.copy()));
        }
        if let Some(mus) = as_music(sid) {
            let copy = mus.clone_prob();
            let is_event = mus.is_mus_type("post-event");
            return Some((if is_event { tok::EVENT_IDENTIFIER } else { tok::MUSIC_IDENTIFIER }, copy));
        }
        if let Some(p) = sid.downcast::<Pitch>() {
            return Some((tok::PITCH_IDENTIFIER, p.to_value()));
        }
        if let Some(d) = sid.downcast::<Duration>() {
            return Some((tok::DURATION_IDENTIFIER, d.to_value()));
        }
        if let Some(od) = as_output_def(sid) {
            return Some((tok::SCM_IDENTIFIER, od.clone_def().value()));
        }
        if let Some(score) = as_score(sid) {
            return Some((tok::SCM_IDENTIFIER, score.clone_score().value()));
        }
        if let Some(first) = sid.as_pair().and_then(|p| p.car().as_pair())
            && apply(lily!("key?"), &[first.car()]).is_ok_and(|v| v.is_true())
        {
            return Some((tok::LOOKUP_IDENTIFIER, sid));
        }
        if module::as_module(sid).is_some() {
            return Some((tok::MODULE_IDENTIFIER, sid));
        }
        None
    }

    fn identifier_type(&self, sid: Value) -> (u16, Value) {
        self.try_special_identifiers(sid).unwrap_or((tok::SCM_IDENTIFIER, sid))
    }

    /// Token for an identifier's value.  For music functions this also
    /// announces the expected arguments.
    pub fn scan_scm_id(&self, sid: Value) -> (u16, Value) {
        let Some(fun) = sid.downcast::<MusicFunction>() else { return self.identifier_type(sid) };
        let signature = fun.signature();
        let mut funtype = tok::SCM_FUNCTION;
        let result = signature.as_pair().map_or(Value::FALSE, |p| p.car());
        let result_pred = result.as_pair().map_or(result, |p| p.car());
        if result_pred == lily!("ly:music?") {
            funtype = tok::MUSIC_FUNCTION;
        } else if result_pred == lily!("ly:event?") {
            funtype = tok::EVENT_FUNCTION;
        } else if !result_pred.is_procedure() {
            warn::programming_error("Bad syntax function predicate", "");
        }
        let here = self.here_input();
        self.push_extra_token(here, tok::EXPECT_NO_MORE_ARGS, Value::UNSPECIFIED);
        for entry in signature.iter().skip(1) {
            let (pred, optional) = match entry.as_pair() {
                Some(p) => (p.car(), Some(p.cdr())),
                None => (entry, None),
            };
            if !pred.is_procedure() {
                warn::programming_error("Function parameter without type-checking predicate", "");
                continue;
            }
            self.push_extra_token(here, tok::EXPECT_SCM, pred);
            if let Some(default) = optional {
                self.push_extra_token(here, tok::EXPECT_OPTIONAL, default);
            }
        }
        (funtype, sid)
    }

    /// Looks a word up as a pitch name, drum name or chord modifier in
    /// the current mode.
    pub fn scan_word(&self, symbol: Value) -> Option<(u16, Value)> {
        let state = self.state.get();
        if !matches!(state, LexState::Notes | LexState::Chords) {
            return None;
        }
        let table = self.pitchname_tab_stack.get().as_pair().and_then(|p| p.car().as_pair()).map(|entry| entry.cdr());
        if let Some(value) = table.and_then(|t| hashtable::table_ref(t, symbol, Mode::Eq)) {
            // Upstream tests the previous token value here, which makes
            // the result depend on what was lexed before; the intent is
            // clearly the type of the value just found.
            if value.downcast::<Pitch>().is_some() {
                return Some((if state == LexState::Notes { tok::NOTENAME_PITCH } else { tok::TONICNAME_PITCH }, value));
            }
            if value.is_symbol() {
                return Some((tok::DRUM_PITCH, value));
            }
            return None;
        }
        if state == LexState::Chords
            && let Some(value) = hashtable::table_ref(self.chordmodifier_tab.get(), symbol, Mode::Eq)
        {
            return Some((tok::CHORD_MODIFIER, value));
        }
        None
    }

    fn scan_bare_word(&self, text: &str) -> (u16, Value) {
        match self.scan_word(intern(text)) {
            Some(result) => result,
            None => (tok::SYMBOL, Value::str(text)),
        }
    }

    fn scan_escaped_word(&self, text: &str) -> (u16, Value) {
        if let Some(keyword) = lookup_keyword(text) {
            return (keyword, Value::UNSPECIFIED);
        }
        match self.lookup_identifier_symbol(intern(text)) {
            Some(sid) => {
                if let Some(m) = as_music(sid) {
                    m.set_spot(self.override_input(self.here_input()));
                }
                self.scan_scm_id(sid)
            }
            None => {
                self.lexer_error(&format!("unknown command: `\\{text}'"));
                // SYMBOL would cause additional processing.
                (tok::STRING, Value::str(text))
            }
        }
    }

    fn scan_shorthand(&self, text: &str) -> (u16, Value) {
        match self.lookup_identifier_symbol(intern(text)) {
            Some(sid) => {
                if let Some(m) = as_music(sid) {
                    m.set_spot(self.override_input(self.here_input()));
                }
                self.scan_scm_id(sid)
            }
            None => {
                self.lexer_error(&format!("undefined character or shorthand: {text}"));
                (tok::STRING, Value::str(text))
            }
        }
    }

    // ---- embedded Scheme -------------------------------------------------------

    /// Evaluates a Scheme form read from the input.  With `extra_token`
    /// (`#` or `$`), all but the first of multiple values are pushed back
    /// as tokens.  Returns `None` if evaluation failed.
    fn eval_scm(&self, readerdata: Option<Value>, location: Input, extra_token: Option<u8>) -> R<Value> {
        let Some(parser) = self.parser() else { return Ok(Value::UNSPECIFIED) };
        let sval = match readerdata {
            Some(form) => evaluate_embedded_scheme(form, location, parser)?,
            None => None,
        };
        let Some(mut sval) = sval else {
            self.error_level.set(1);
            return Ok(Value::UNSPECIFIED);
        };
        let stamp = |v: Value| {
            if let Some(m) = as_music(v)
                && Input::from_value(m.get_property(sym!("origin"))).is_none()
            {
                m.set_spot(self.override_input(self.here_input()));
            }
        };
        if let Some(kind) = extra_token
            && let Some(values) = sval.get::<lilytub_scheme::value::Values>()
        {
            let vals = values.vals;
            if vals.is_empty() {
                sval = Value::UNSPECIFIED;
            } else {
                for &v in vals[1..].iter().rev() {
                    stamp(v);
                    match kind {
                        b'$' => {
                            let (token, value) = self.scan_scm_id(v);
                            if !value.is_unspecified() {
                                self.push_extra_token(self.here_input(), token, value);
                            }
                        }
                        _ => self.push_extra_token(self.here_input(), tok::SCM_IDENTIFIER, v),
                    }
                }
                sval = vals[0];
            }
        }
        stamp(sval);
        Ok(sval)
    }

    /// Evaluates the value of a `SCM_TOKEN` at location `w`.
    pub fn eval_scm_token(&self, sval: Value, mut w: Input) -> R<Value> {
        w.step_forward();
        self.eval_scm(if sval.is_undefined() { None } else { Some(sval) }, w, Some(b'#'))
    }

    // ---- scanning --------------------------------------------------------------

    /// Marks `len` bytes at the cursor as the current token.
    fn advance(&self, len: usize) -> (usize, usize) {
        let start = self.pos();
        if let Some(file) = self.source_file() {
            self.lexloc.set(Input::new(file, start, start + len));
        }
        self.set_pos(start + len);
        (start, start + len)
    }

    /// Checks token text for valid UTF-8, warning at the offending bytes.
    fn text_utf8(&self, start: usize, end: usize) -> String {
        let Some(file) = self.source_file() else { return String::new() };
        let bytes = &file.data()[start..end];
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => {
                let mut offset = 0;
                for chunk in bytes.utf8_chunks() {
                    offset += chunk.valid().len();
                    let invalid = chunk.invalid().len();
                    if invalid > 0 {
                        Input::new(file, start + offset, start + offset + invalid).warning("non-UTF-8 input");
                        offset += invalid;
                    }
                }
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    }

    /// The parser's `yylex`: pending extra tokens first, then the scanner.
    pub fn lex(&self) -> R<(u16, Value, Input)> {
        if let Some(token) = self.pop_extra_token() {
            return Ok((token, self.lexval.get(), self.lexloc.get()));
        }
        self.last_input.set(self.here_input());
        loop {
            match self.scan()? {
                Step::Token(token, value) => return Ok((token, value, self.lexloc.get())),
                Step::Continue => {}
                Step::Terminate => return Ok((tok::END_OF_FILE, Value::UNSPECIFIED, self.lexloc.get())),
            }
        }
    }

    fn end_of_file(&self) -> Step {
        match self.state.get() {
            LexState::LongComment => {
                self.lexer_error("EOF found inside a comment");
                self.yy_pop_state();
                return Step::Continue;
            }
            LexState::Quote | LexState::CommandQuote => {
                self.lexer_error("EOF found inside string");
                self.yy_pop_state();
                return Step::Continue;
            }
            _ => {}
        }
        if self.is_main_input.get() {
            self.is_main_input.set(self.include_depth() > self.main_input_level.get());
            if !self.is_main_input.get() {
                self.main_input_level.set(0);
                self.pop_state();
                if self.state.get() != LexState::MainInput {
                    self.lexer_error("Unfinished main input");
                    while self.state.get() != LexState::MainInput && !self.state_stack.borrow().is_empty() {
                        self.yy_pop_state();
                    }
                }
                self.extra_tokens.set(Value::NIL);
                self.yy_pop_state();
            }
            if !self.is_clean() {
                self.close_input();
            }
            if self.is_clean() || !self.is_main_input.get() {
                return Step::Terminate;
            }
        } else {
            if !self.is_clean() {
                self.close_input();
            }
            if self.is_clean() {
                return Step::Terminate;
            }
        }
        Step::Continue
    }

    /// Reads an embedded Scheme expression after `#` or `$`.
    fn read_scheme(&self) -> R<(Option<Value>, Input)> {
        let mut here = self.here_input();
        here.step_forward();
        let Some(parser) = self.parser() else { return Ok((None, here)) };
        let (sval, parsed) = parse_embedded_scheme(here, parser)?;
        // skip_chars
        self.set_pos(self.pos() + parsed.len());
        Ok((sval, here))
    }

    fn scan(&self) -> R<Step> {
        let Some(file) = self.source_file() else { return Ok(Step::Terminate) };
        let data = file.data();
        let pos = self.pos();
        if pos >= data.len() {
            return Ok(self.end_of_file());
        }
        let s = &data[pos..];
        let c = s[0];
        let state = self.state.get();

        // <*>\r
        if c == b'\r' {
            self.advance(1);
            return Ok(Step::Continue);
        }

        match state {
            LexState::LongComment => {
                // [^\%]* | \%*[^}%]* | "%"+"}"
                let percents = s.iter().take_while(|b| **b == b'%').count();
                if percents > 0 && s.get(percents) == Some(&b'}') {
                    self.advance(percents + 1);
                    self.yy_pop_state();
                } else {
                    let rest = s[percents..].iter().take_while(|b| !matches!(**b, b'}' | b'%')).count();
                    let len = (percents + rest).max(1);
                    let (start, end) = self.advance(len);
                    self.text_utf8(start, end);
                }
                return Ok(Step::Continue);
            }
            LexState::Quote | LexState::CommandQuote => return self.scan_quote(s),
            LexState::Version | LexState::SourceFileName => {
                // \"[^""]*\"
                if c == b'"' {
                    return Ok(match s[1..].iter().position(|b| *b == b'"') {
                        Some(close) => {
                            let (start, end) = self.advance(close + 2);
                            let text = self.text_utf8(start + 1, end - 1);
                            self.yy_pop_state();
                            if state == LexState::Version { self.version_seen(&text)? } else { self.rename_input(&text) }
                        }
                        None => {
                            // backup rule: \"[^""]*
                            self.advance(s.len());
                            self.lexer_error("end quote missing");
                            self.yy_pop_state();
                            Step::Continue
                        }
                    });
                }
                self.advance(1);
                self.lexer_error(if state == LexState::Version {
                    "quoted string expected after \\version"
                } else {
                    "quoted string expected after \\sourcefilename"
                });
                self.yy_pop_state();
                return Ok(Step::Continue);
            }
            LexState::SourceFileLine => {
                // {INT}
                let sign = usize::from(c == b'-');
                let n = digits_len(&s[sign..]);
                if n > 0 {
                    let (start, end) = self.advance(sign + n);
                    let line: isize = String::from_utf8_lossy(&data[start..end]).parse().unwrap_or(0);
                    self.yy_pop_state();
                    file.set_line(Some(self.here_input().start()), line);
                } else {
                    self.advance(1);
                    self.lexer_error("integer expected after \\sourcefileline");
                    self.yy_pop_state();
                }
                return Ok(Step::Continue);
            }
            LexState::MainInput => {
                // {ANY_CHAR}: leave the main input.
                self.advance(1);
                while self.include_depth() > self.main_input_level.get() {
                    self.close_input();
                    if self.is_clean() {
                        break;
                    }
                }
                return Ok(Step::Terminate);
            }
            _ => {}
        }

        // Rules shared by INITIAL, chords, figures, incl, lyrics, markup, notes.
        if c == b'%' {
            if s.get(1) == Some(&b'{') {
                self.advance(2);
                self.yy_push_state(LexState::LongComment);
            } else {
                // %[^{\n\r][^\n\r]*[\n\r]? | %[\n\r]?
                let mut len = 1 + s[1..].iter().take_while(|b| !matches!(**b, b'\n' | b'\r')).count();
                if matches!(s.get(len), Some(b'\n' | b'\r')) {
                    len += 1;
                }
                let (start, end) = self.advance(len);
                self.text_utf8(start, end);
            }
            return Ok(Step::Continue);
        }
        if is_white(c) {
            let white = s.iter().take_while(|b| is_white(**b)).count();
            if state == LexState::Figures {
                let alt = fig_alt_expr_len(s);
                if alt > white {
                    let (start, end) = self.advance(alt);
                    return Ok(Step::Token(
                        tok::FIGURE_ALTERATION_EXPR,
                        Value::string(String::from_utf8_lossy(&data[start..end]).into_owned()),
                    ));
                }
            }
            self.advance(white);
            return Ok(Step::Continue);
        }

        if state == LexState::Incl {
            return self.scan_include(s);
        }

        // {BOM_UTF8}/.*
        if state != LexState::Markup && s.starts_with(&[0xef, 0xbb, 0xbf]) {
            self.advance(3);
            let here = self.here_input();
            if here.line_number() != 1 || here.column_number() != 0 {
                self.lexer_warning("stray UTF-8 BOM encountered");
            }
            warn::debug_output("Skipping UTF-8 BOM", true, "");
            return Ok(Step::Continue);
        }

        // \" in INITIAL, notes, figures, chords, markup; lyrics has its own.
        if c == b'"' {
            self.advance(1);
            self.yy_push_state(LexState::Quote);
            self.quote.borrow_mut().clear();
            return Ok(Step::Continue);
        }

        // # and $: embedded Scheme.
        if c == b'#' {
            self.advance(1);
            let (sval, _) = self.read_scheme()?;
            if sval.is_none() {
                self.error_level.set(1);
            }
            return Ok(Step::Token(tok::SCM_TOKEN, sval.unwrap_or(Value::UNDEFINED)));
        }
        if c == b'$' {
            self.advance(1);
            let (sval, here) = self.read_scheme()?;
            let value = self.eval_scm(sval, here, Some(b'$'))?;
            if state == LexState::Markup && value.is_procedure() {
                let signature = apply(lily!("markup-command-signature"), &[value])?;
                if signature.is_true() {
                    let is_list = apply(lily!("markup-list-function?"), &[value])?.is_true();
                    self.push_markup_predicates(signature);
                    return Ok(Step::Token(if is_list { tok::MARKUP_LIST_FUNCTION } else { tok::MARKUP_FUNCTION }, value));
                }
            }
            let (token, value) = self.scan_scm_id(value);
            return Ok(if value.is_unspecified() { Step::Continue } else { Step::Token(token, value) });
        }

        match state {
            LexState::Markup => self.scan_markup(s),
            LexState::Lyrics => self.scan_lyrics(s),
            _ => self.scan_music(s, state),
        }
    }

    /// Handles a command name that the lexer itself interprets.  Returns
    /// `None` if `name` is an ordinary command.
    fn scan_lexer_command(&self, s: &[u8], name: &str, len: usize) -> R<Option<Step>> {
        match name {
            "version" | "sourcefilename" | "sourcefileline" => {
                // \\version{WHITE}*
                let white = s[len..].iter().take_while(|b| is_white(**b)).count();
                self.advance(len + white);
                self.yy_push_state(match name {
                    "version" => LexState::Version,
                    "sourcefilename" => LexState::SourceFileName,
                    _ => LexState::SourceFileLine,
                });
                Ok(Some(Step::Continue))
            }
            "maininput" => {
                self.advance(len);
                if !self.is_main_input.get() {
                    self.start_main_input();
                    self.main_input_level.set(self.include_depth());
                    self.is_main_input.set(true);
                    let state = self.state.get();
                    self.yy_push_state(LexState::MainInput);
                    self.yy_push_state(state);
                } else {
                    self.lexer_error("\\maininput not allowed outside init files");
                }
                Ok(Some(Step::Continue))
            }
            "include" => {
                self.advance(len);
                self.yy_push_state(LexState::Incl);
                Ok(Some(Step::Continue))
            }
            _ => Ok(None),
        }
    }

    fn version_seen(&self, version: &str) -> R<Step> {
        let parsed = apply(lily!("parse-and-check-version"), &[Value::str(version)])?;
        let valid = parsed.is_true();
        if self.is_main_input.get() && self.include_depth() == self.main_input_level.get() {
            // #f: no \version found; #t: found but unparsable; otherwise
            // the version as a list.
            if let Some(top) = self.scopes.get().iter().last() {
                module::module_define(top, intern("version-seen"), if valid { parsed } else { Value::TRUE });
            }
        }
        Ok(if valid { Step::Continue } else { Step::Token(tok::INVALID, Value::UNSPECIFIED) })
    }

    fn rename_input(&self, name: &str) -> Step {
        // Source files are immutable here; record the new name for
        // `input-file-name` and tell the user, as upstream does.
        warn::message(&format!("Renaming input to: `{name}'"), true, "");
        if let Some(scope) = self.scopes.get().as_pair().map(|p| p.car()) {
            module::module_define(scope, intern("input-file-name"), Value::str(name));
        }
        Step::Continue
    }

    fn scan_include(&self, s: &[u8]) -> R<Step> {
        let c = s[0];
        if c == b'"' {
            return Ok(match s[1..].iter().position(|b| *b == b'"') {
                Some(close) => {
                    let (start, end) = self.advance(close + 2);
                    let name = self.text_utf8(start + 1, end - 1);
                    self.yy_pop_state();
                    self.new_input(&name);
                    Step::Continue
                }
                None => {
                    self.advance(s.len());
                    self.lexer_error("end quote missing");
                    self.yy_pop_state();
                    Step::Continue
                }
            });
        }
        if c == b'\\' {
            let len = symbol_len(&s[1..]);
            if len > 0 {
                let (start, end) = self.advance(len + 1);
                let name = self.text_utf8(start + 1, end);
                match self.lookup_identifier_symbol(intern(&name)) {
                    Some(sid) if sid.is_string() => {
                        self.yy_pop_state();
                        self.new_input(&sid.as_string().unwrap_or_default());
                    }
                    other => {
                        self.lexer_error(&format!("wrong or undefined identifier: `{name}'"));
                        if let Some(sid) = other {
                            eprintln!("This value was found in the table: {}", display_string(sid));
                        }
                    }
                }
                return Ok(Step::Continue);
            }
        }
        if c == b'$' || c == b'#' {
            self.advance(1);
            let (sval, here) = self.read_scheme()?;
            let value = self.eval_scm(sval, here, None)?;
            match value.as_string() {
                Some(name) => {
                    self.yy_pop_state();
                    self.new_input(&name);
                }
                None => {
                    self.lexer_error("string expected after \\include");
                    eprintln!("This value was found instead: {}", display_string(value));
                }
            }
            return Ok(Step::Continue);
        }
        Ok(self.invalid_character(s))
    }

    /// `<*>.[\200-\277]*`
    fn invalid_character(&self, s: &[u8]) -> Step {
        let len = 1 + s[1..].iter().take_while(|b| (0x80..=0xbf).contains(*b)).count();
        let (start, end) = self.advance(len);
        let text = self.text_utf8(start, end);
        self.lexer_error(&format!("invalid character: `{text}'"));
        // Better not to return half a UTF-8 character.
        Step::Token(CHAR_TOKENS[b'%' as usize], Value::UNSPECIFIED)
    }

    fn scan_quote(&self, s: &[u8]) -> R<Step> {
        let c = s[0];
        match c {
            b'"' => {
                self.advance(1);
                let text = std::mem::take(&mut *self.quote.borrow_mut());
                let was_command = self.state.get() == LexState::CommandQuote;
                self.yy_pop_state();
                if was_command {
                    let (token, value) = self.scan_escaped_word(&text);
                    return Ok(Step::Token(token, value));
                }
                Ok(Step::Token(tok::STRING, Value::string(text)))
            }
            b'\\' => {
                // \\{ESCAPED} or a lone backslash
                match s.get(1) {
                    Some(&e) if matches!(e, b'n' | b't' | b'\\' | b'\'' | b'"') => {
                        self.advance(2);
                        self.quote.borrow_mut().push(match e {
                            b'n' => '\n',
                            b't' => '\t',
                            other => other as char,
                        });
                    }
                    _ => {
                        self.advance(1);
                        self.quote.borrow_mut().push('\\');
                    }
                }
                Ok(Step::Continue)
            }
            _ => {
                // [^\\""]+
                let len = s.iter().take_while(|b| !matches!(**b, b'\\' | b'"')).count();
                let (start, end) = self.advance(len);
                let text = self.text_utf8(start, end);
                self.quote.borrow_mut().push_str(&text);
                Ok(Step::Continue)
            }
        }
    }

    fn start_command_quote(&self) -> Step {
        self.advance(2);
        self.yy_push_state(LexState::CommandQuote);
        self.quote.borrow_mut().clear();
        Step::Continue
    }

    fn char_token(&self, c: u8) -> Step {
        self.advance(1);
        Step::Token(CHAR_TOKENS[c as usize], Value::UNSPECIFIED)
    }

    fn scan_markup(&self, s: &[u8]) -> R<Step> {
        let c = s[0];
        if c == b'\\' {
            if s.get(1) == Some(&b'"') {
                return Ok(self.start_command_quote());
            }
            let len = symbol_len(&s[1..]);
            if len > 0 {
                let (start, end) = self.advance(len + 1);
                let name = self.text_utf8(start + 1, end);
                match name.as_str() {
                    "score" => return Ok(Step::Token(tok::SCORE, Value::UNSPECIFIED)),
                    "score-lines" => return Ok(Step::Token(tok::SCORELINES, Value::UNSPECIFIED)),
                    _ => {}
                }
                // The lookup functions return (function . signature).
                let name_value = Value::str(&name);
                let mut token = tok::MARKUP_FUNCTION;
                let mut found = apply(lily!("lookup-markup-command"), &[name_value])?;
                if !found.is_pair() {
                    found = apply(lily!("lookup-markup-list-command"), &[name_value])?;
                    if !found.is_pair() {
                        let (token, value) = self.scan_escaped_word(&name);
                        return Ok(Step::Token(token, value));
                    }
                    token = tok::MARKUP_LIST_FUNCTION;
                }
                let pair = found.as_pair().expect("pair");
                self.push_markup_predicates(pair.cdr());
                return Ok(Step::Token(token, pair.car()));
            }
            return Ok(self.invalid_character(s));
        }
        if c == b'{' || c == b'}' {
            return Ok(self.char_token(c));
        }
        // [^$#{}\"\\ \t\n\r\f]+
        let len = s.iter().take_while(|b| !matches!(**b, b'$' | b'#' | b'{' | b'}' | b'"' | b'\\') && !is_white(**b)).count();
        if len == 0 {
            return Ok(self.invalid_character(s));
        }
        let (start, end) = self.advance(len);
        Ok(Step::Token(tok::SYMBOL, Value::string(self.text_utf8(start, end))))
    }

    fn scan_lyrics(&self, s: &[u8]) -> R<Step> {
        let c = s[0];
        let data_number = |len: usize| {
            let (start, end) = self.advance(len);
            let file = self.source_file().expect("source file");
            (start, end, file)
        };
        if c.is_ascii_digit() {
            let frac = fraction_len(s);
            if frac > 0 {
                let (start, end, file) = data_number(frac);
                return Ok(Step::Token(tok::FRACTION, scan_fraction(&file.data()[start..end])));
            }
            let real = strict_real_len(s);
            if real > 0 {
                let (start, end, file) = data_number(real);
                return Ok(Step::Token(tok::REAL, read_number(&file.data()[start..end])));
            }
            let (start, end, file) = data_number(digits_len(s));
            return Ok(Step::Token(tok::UNSIGNED, read_number(&file.data()[start..end])));
        }
        if c == b'\\' {
            if s.get(1) == Some(&b'"') {
                return Ok(self.start_command_quote());
            }
            let len = symbol_len(&s[1..]);
            if len > 0 {
                let (start, end) = self.advance(len + 1);
                let name = self.text_utf8(start + 1, end);
                if let Some(step) = self.unadvance_for_lexer_command(s, &name, len + 1)? {
                    return Ok(step);
                }
                let (token, value) = self.scan_escaped_word(&name);
                return Ok(Step::Token(token, value));
            }
            // {SHORTHAND}: `\\.`, or `.` matching the backslash alone
            // before a newline or the end of the input.
            let len = if s.len() > 1 && s[1] != b'\n' { 2 } else { 1 };
            let (start, end) = self.advance(len);
            let text = self.text_utf8(start, end);
            let (token, value) = self.scan_shorthand(&text);
            return Ok(Step::Token(token, value));
        }
        if c == b'|' {
            self.advance(1);
            let (token, value) = self.scan_shorthand("|");
            return Ok(Step::Token(token, value));
        }
        if matches!(c, b'*' | b'.' | b'=' | b'{' | b'}') {
            return Ok(self.char_token(c));
        }
        // [^|*.=$#{}\"\\ \t\n\r\f0-9][^$#{}\"\\ \t\n\r\f0-9]*
        let word = s
            .iter()
            .take_while(|b| !matches!(**b, b'$' | b'#' | b'{' | b'}' | b'"' | b'\\') && !is_white(**b) && !b.is_ascii_digit())
            .count();
        // << and >> come first among matches of equal length.
        if word == 2 && (s.starts_with(b"<<") || s.starts_with(b">>")) {
            self.advance(2);
            return Ok(Step::Token(if c == b'<' { tok::DOUBLE_ANGLE_OPEN } else { tok::DOUBLE_ANGLE_CLOSE }, Value::UNSPECIFIED));
        }
        if word == 0 {
            return Ok(self.invalid_character(s));
        }
        let (start, end) = self.advance(word);
        let text = self.text_utf8(start, end);
        Ok(match text.as_str() {
            "__" => Step::Token(tok::EXTENDER, Value::UNSPECIFIED),
            "--" => Step::Token(tok::HYPHEN, Value::UNSPECIFIED),
            _ => Step::Token(tok::SYMBOL, Value::string(lyric_fudge(&text))),
        })
    }

    /// After a command name has been consumed: if it is one the lexer
    /// interprets, rewinds and handles it.
    fn unadvance_for_lexer_command(&self, s: &[u8], name: &str, len: usize) -> R<Option<Step>> {
        if !matches!(name, "version" | "sourcefilename" | "sourcefileline" | "maininput" | "include") {
            return Ok(None);
        }
        self.set_pos(self.pos() - len);
        self.scan_lexer_command(s, name, len)
    }

    /// INITIAL, notes, chords and figures.
    fn scan_music(&self, s: &[u8], state: LexState) -> R<Step> {
        let c = s[0];
        let file = self.source_file().expect("source file");
        let data = file.data();
        let token_text = |len: usize| {
            let (start, end) = self.advance(len);
            &data[start..end]
        };

        // << >> < >
        if c == b'<' || c == b'>' {
            if state != LexState::Figures && s.get(1) == Some(&c) {
                self.advance(2);
                return Ok(Step::Token(if c == b'<' { tok::DOUBLE_ANGLE_OPEN } else { tok::DOUBLE_ANGLE_CLOSE }, Value::UNSPECIFIED));
            }
            self.advance(1);
            let token = match (state, c) {
                (LexState::Figures, b'<') => tok::FIGURE_OPEN,
                (LexState::Figures, _) => tok::FIGURE_CLOSE,
                (_, b'<') => tok::ANGLE_OPEN,
                _ => tok::ANGLE_CLOSE,
            };
            return Ok(Step::Token(token, Value::UNSPECIFIED));
        }

        if state == LexState::Figures {
            match c {
                b'_' => {
                    self.advance(1);
                    return Ok(Step::Token(tok::FIGURE_SPACE, Value::UNSPECIFIED));
                }
                b'\\' if matches!(s.get(1), Some(b'+' | b'!' | b'\\')) => {
                    self.advance(2);
                    let token = match s[1] {
                        b'+' => tok::E_PLUS,
                        b'!' => tok::E_EXCLAMATION,
                        _ => tok::E_BACKSLASH,
                    };
                    return Ok(Step::Token(token, Value::UNSPECIFIED));
                }
                b'[' => {
                    // \[{FIG_ALT_EXPR}\]
                    let inner = fig_alt_expr_len(&s[1..]);
                    if inner > 0 && s.get(1 + inner) == Some(&b']') {
                        let text = token_text(inner + 2);
                        return Ok(Step::Token(tok::FIGURE_ALTERATION_EXPR, Value::string(String::from_utf8_lossy(text).into_owned())));
                    }
                    return Ok(self.char_token(c));
                }
                b']' => return Ok(self.char_token(c)),
                b'+' | b'-' | b'!' => {
                    let len = fig_alt_expr_len(s);
                    let text = token_text(len);
                    return Ok(Step::Token(tok::FIGURE_ALTERATION_EXPR, Value::string(String::from_utf8_lossy(text).into_owned())));
                }
                _ => {}
            }
        }

        // {SYMBOL}
        let sym_len = symbol_len(s);
        if sym_len > 0 {
            let (start, end) = self.advance(sym_len);
            if state != LexState::Initial && sym_len == 1 {
                match c {
                    b'r' | b's' => return Ok(Step::Token(tok::RESTNAME, Value::str(if c == b'r' { "r" } else { "s" }))),
                    b'q' => return Ok(Step::Token(tok::CHORD_REPETITION, Value::UNSPECIFIED)),
                    b'R' => return Ok(Step::Token(tok::MULTI_MEASURE_REST, Value::UNSPECIFIED)),
                    _ => {}
                }
            }
            let text = self.text_utf8(start, end);
            let (token, value) = self.scan_bare_word(&text);
            return Ok(Step::Token(token, value));
        }

        if c == b'\\' {
            if s.get(1) == Some(&b'"') {
                return Ok(self.start_command_quote());
            }
            let len = symbol_len(&s[1..]);
            if len > 0 {
                let name = String::from_utf8_lossy(&s[1..len + 1]).into_owned();
                if let Some(step) = self.scan_lexer_command(s, &name, len + 1)? {
                    return Ok(step);
                }
                let (start, end) = self.advance(len + 1);
                let name = self.text_utf8(start + 1, end);
                let (token, value) = self.scan_escaped_word(&name);
                return Ok(Step::Token(token, value));
            }
            // {E_UNSIGNED}
            if matches!(state, LexState::Notes | LexState::Figures) {
                let n = digits_len(&s[1..]);
                if n > 0 {
                    let text = token_text(n + 1);
                    return Ok(Step::Token(tok::E_UNSIGNED, read_number(&text[1..])));
                }
            }
            // {SHORTHAND}: `\\.`, or `.` matching the backslash alone
            // before a newline or the end of the input.
            let len = if s.len() > 1 && s[1] != b'\n' { 2 } else { 1 };
            let (start, end) = self.advance(len);
            let text = self.text_utf8(start, end);
            let (token, value) = self.scan_shorthand(&text);
            return Ok(Step::Token(token, value));
        }

        // Numbers.
        if c.is_ascii_digit() || (state == LexState::Initial && matches!(c, b'-' | b'.')) {
            let frac = fraction_len(s);
            if frac > 0 {
                return Ok(Step::Token(tok::FRACTION, scan_fraction(token_text(frac))));
            }
            let real = match state {
                LexState::Initial => real_len(s),
                LexState::Notes | LexState::Figures => strict_real_len(s),
                _ => 0,
            };
            if real > 0 {
                return Ok(Step::Token(tok::REAL, read_number(token_text(real))));
            }
            let n = digits_len(s);
            if n > 0 {
                return Ok(Step::Token(tok::UNSIGNED, read_number(token_text(n))));
            }
        }

        if state == LexState::Chords {
            let token = match c {
                b'-' => Some(tok::CHORD_MINUS),
                b':' => Some(tok::CHORD_COLON),
                b'^' => Some(tok::CHORD_CARET),
                b'/' => {
                    if s.get(1) == Some(&b'+') {
                        self.advance(2);
                        return Ok(Step::Token(tok::CHORD_BASS, Value::UNSPECIFIED));
                    }
                    Some(tok::CHORD_SLASH)
                }
                _ => None,
            };
            if let Some(token) = token {
                self.advance(1);
                return Ok(Step::Token(token, Value::UNSPECIFIED));
            }
        }

        // {SPECIAL}
        if is_special(c) {
            return Ok(self.char_token(c));
        }
        // {SHORTHAND}: any single character
        if c != b'\n' && c < 0x80 {
            self.advance(1);
            let (token, value) = self.scan_shorthand(&(c as char).to_string());
            return Ok(Step::Token(token, value));
        }
        Ok(self.invalid_character(s))
    }
}

/// Directory part of a file name, without the trailing slash.
fn dir_name(file_name: &str) -> String {
    match file_name.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(i) => file_name[..i].to_owned(),
        None => String::new(),
    }
}

pub fn as_lexer(v: Value) -> Option<&'static LilyLexer> {
    v.downcast::<LilyLexer>()
}
