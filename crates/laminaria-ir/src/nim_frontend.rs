//! Lowers a declared subset of real Nim source into [`crate::types::Program`].
//!
//! Nim has no off-the-shelf Rust-side syntax-parsing library the way Rust
//! has `syn`, and Nim's own compiler is not invocable as a library. Per
//! `docs/01-foundations/compiler-ownership-contract.md`'s lexical/syntactic-parsing-reuse
//! boundary, this hand-written tokenizer + recursive-descent parser is
//! grounded directly in the real Nim compiler's own lexer/parser (studied
//! from this repo's existing shallow clone at `.reference/Nim/compiler/
//! lexer.nim`/`parser.nim` before writing a single line here), not invented
//! from memory of "how Nim generally looks":
//!
//! - **Indentation has no INDENT/DEDENT tokens.** Real Nim tags every
//!   token with the column of the first token on its line (`-1`/none for a
//!   continuation token on the same line as a prior one:
//!   `lexer.nim`'s `tok.indent` field and the `skip` proc that sets it),
//!   and the parser keeps one integer "current expected indent"
//!   (`Parser.currInd`), pushed/popped exactly like a stack frame across
//!   recursive calls (`parser.nim`'s `withInd` template) and compared with
//!   `realInd`/`sameInd`/`sameOrNoInd`. This module's [`Lexer`]/[`Parser`]
//!   mirror that shape directly (`Token::indent: Option<u32>`,
//!   `Parser::cur_indent`, `real_indent`/`same_indent`).
//! - **Operators are a generic maximal run over an operator-character
//!   set**, not individually hard-coded: real Nim's `getOperator`
//!   (`lexer.nim`) greedily consumes a run of `OpChars`
//!   (`+-*/\\<>!?^.|=%&$@~:`) into one token, then only special-cases the
//!   exact text `"="`/`":"` (and a couple of others this subset never
//!   needs); everything else, including `+%`/`-%`/`*%`/`==`/`!=`, is a
//!   plain operator token whose *text* determines its meaning. This
//!   module's [`TokenKind::Operator`] does the same.
//! - **`funcName(...)` vs. `funcName (...)`** are genuinely distinct
//!   grammar productions in real Nim (call vs. command syntax), gated
//!   purely on whether whitespace precedes `(` (`parser.nim`'s
//!   `primarySuffix`, checking the lexer's `tsLeading` spacing flag). This
//!   module only implements the no-space call form, which is a real,
//!   unambiguous subset of Nim's own grammar, not an arbitrary limitation.
//! - **A shared `ident, ident: Type` parameter-list rule** (real Nim's
//!   `parseIdentColonEquals`, reused for both proc parameters and `let`
//!   bindings) is mirrored by [`Parser::parse_ident_list_with_type`].
//!
//! Known, deliberate restrictions beyond the declared subset (documented
//! rather than silently assumed): only the block form of `if`/`else` (colon
//! then an indented body on the following line) is supported, not the
//! same-line form (`if x: y else: z` all on one line); only signed/unsigned
//! decimal integer literals with an optional `'i32` suffix; no `elif`
//! (not needed by this task's declared subset, though the grounding above
//! would extend directly). Top-level content that is not a `proc`
//! declaration (a `let`, a `for` loop, ...) is skipped rather than
//! rejected, mirroring `rust_frontend`'s "only lower the requested
//! functions" contract -- exactly what lets this frontend parse the
//! *existing* `nim-src/add_or_double.nim` file for real even though its
//! trailing driver code (a `let testInputs = [...]` array and a `for`
//! loop) is well outside this declared subset.

use std::path::Path;

use crate::diagnostics::{Diagnostic, LoweringError};
use crate::types::{
    Expr, FnFact, FnId, IntWidth, LocalId, Program, Provenance, SourceLanguage, SourcePosition,
    SourceSpan, Stmt, ValueType,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    IntLit(i64, Option<String>),
    /// `(` `)` `,` -- structural symbols outside Nim's generic operator
    /// character run.
    LParen,
    RParen,
    Comma,
    /// The generic operator-character-run token, real Nim's `tkOpr`. Its
    /// exact text (`+%`, `-%`, `*%`, `!=`, `==`, ...) determines meaning
    /// downstream, exactly as in `getPrecedence`/`endOperator`.
    Operator(String),
    /// The one specific operator-run text real Nim special-cases,
    /// `endOperator`'s `tkEquals` case.
    Equals,
    /// Likewise for `:`.
    Colon,
    /// A character this tokenizer does not recognize at all (outside this
    /// subset's structural symbols, operator-character set, identifiers,
    /// and digits) -- kept as an opaque, skippable token rather than a
    /// hard tokenizer failure, so unrelated top-level content this crate
    /// never intends to parse (a `let`/`for` driver, array literals, ...)
    /// doesn't prevent tokenizing -- and therefore skipping -- the rest of
    /// the file to find the requested `proc` declarations.
    Unknown(char),
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    /// `Some(column)` (1-indexed) when this is the first token on its
    /// line -- real Nim's `tok.indent`. `None` for a continuation token,
    /// real Nim's `indent == -1`.
    indent: Option<u32>,
    line: u32,
    column: u32,
}

const OP_CHARS: &str = "+-*/\\<>!?^.|=%&$@~:";

struct Lexer<'a> {
    chars: Vec<char>,
    pos: usize,
    line: u32,
    column: u32,
    at_line_start: bool,
    _source: &'a str,
}

impl<'a> Lexer<'a> {
    fn new(source: &'a str) -> Self {
        Lexer {
            chars: source.chars().collect(),
            pos: 0,
            line: 1,
            column: 1,
            at_line_start: true,
            _source: source,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
            self.at_line_start = true;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn tokenize(mut self) -> Result<Vec<Token>, LoweringError> {
        let mut tokens = Vec::new();
        loop {
            // Skip spaces/blank lines/comments -- real Nim's `skip` proc.
            // Only a genuine content character sets this line's indent;
            // a blank or comment-only line is transparent, matching
            // real Nim exactly (`skip` never assigns `tok.indent` for
            // those lines).
            loop {
                match self.peek() {
                    Some(' ') | Some('\r') => {
                        self.advance();
                    }
                    Some('\n') => {
                        self.advance();
                    }
                    Some('#') => {
                        while !matches!(self.peek(), None | Some('\n')) {
                            self.advance();
                        }
                    }
                    _ => break,
                }
            }
            let Some(c) = self.peek() else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    indent: None,
                    line: self.line,
                    column: self.column,
                });
                break;
            };

            let indent = if self.at_line_start {
                Some(self.column)
            } else {
                None
            };
            let (line, column) = (self.line, self.column);
            self.at_line_start = false;

            let kind = if c.is_ascii_digit()
                || (c == '-'
                    && self.peek_at(1).is_some_and(|d| d.is_ascii_digit())
                    && Self::allows_leading_minus(tokens.last()))
            {
                self.lex_number()?
            } else if c.is_alphabetic() || c == '_' {
                self.lex_ident()
            } else if c == '(' {
                self.advance();
                TokenKind::LParen
            } else if c == ')' {
                self.advance();
                TokenKind::RParen
            } else if c == ',' {
                self.advance();
                TokenKind::Comma
            } else if OP_CHARS.contains(c) {
                self.lex_operator()
            } else {
                // Not a hard tokenizer error: this crate's top-level
                // lowering loop skips any content that isn't a `proc`
                // declaration (an unrelated `let`/`for` driver, array
                // literals, ...), which may use syntax well outside this
                // subset (`[`, `]`, string literals, ...). Producing an
                // opaque token here -- rather than failing the whole
                // file's tokenization -- is what lets that skip actually
                // work; a genuinely unsupported character reached while
                // parsing a *requested* proc's body still surfaces as a
                // clean `UnsupportedConstruct` diagnostic from the parser
                // (see `parse_atom_expr`'s fallback arm), not a panic.
                self.advance();
                TokenKind::Unknown(c)
            };
            tokens.push(Token {
                kind,
                indent,
                line,
                column,
            });
        }
        Ok(tokens)
    }

    /// A `-` starts a negative-number literal only in a "prefix" position
    /// -- real Nim's `UnaryMinusWhitelist` gate (checked against whichever
    /// token precedes it). Approximated here for this subset's actual
    /// call shapes: allowed after nothing (start of input), `(`, `,`,
    /// `:`, `=`, or another operator -- never immediately after an
    /// identifier/number/`)`, which would make `-` a binary/infix use
    /// instead. A documented simplification of real Nim's fuller rule,
    /// sufficient for this subset (no infix subtraction is supported at
    /// all, so there is no real ambiguity to resolve beyond this).
    fn allows_leading_minus(prev: Option<&Token>) -> bool {
        match prev {
            None => true,
            Some(t) => matches!(
                t.kind,
                TokenKind::LParen
                    | TokenKind::Comma
                    | TokenKind::Colon
                    | TokenKind::Equals
                    | TokenKind::Operator(_)
            ),
        }
    }

    fn lex_number(&mut self) -> Result<TokenKind, LoweringError> {
        let start_line = self.line;
        let start_col = self.column;
        let mut text = String::new();
        if self.peek() == Some('-') {
            text.push(self.advance().unwrap());
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            text.push(self.advance().unwrap());
        }
        let value: i64 = text.parse().map_err(|_| LoweringError::ParseError {
            detail: format!("malformed integer literal '{text}'"),
            span: point_span(start_line, start_col),
        })?;
        let suffix = if self.peek() == Some('\'') {
            self.advance();
            let mut s = String::new();
            while self.peek().is_some_and(|c| c.is_alphanumeric()) {
                s.push(self.advance().unwrap());
            }
            Some(s)
        } else {
            None
        };
        Ok(TokenKind::IntLit(value, suffix))
    }

    fn lex_ident(&mut self) -> TokenKind {
        let mut text = String::new();
        while self.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            text.push(self.advance().unwrap());
        }
        TokenKind::Ident(text)
    }

    fn lex_operator(&mut self) -> TokenKind {
        let mut text = String::new();
        while self.peek().is_some_and(|c| OP_CHARS.contains(c)) {
            text.push(self.advance().unwrap());
        }
        match text.as_str() {
            "=" => TokenKind::Equals,
            ":" => TokenKind::Colon,
            _ => TokenKind::Operator(text),
        }
    }
}

fn point_span(line: u32, column: u32) -> SourceSpan {
    let p = SourcePosition { line, column };
    SourceSpan { start: p, end: p }
}

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    source_file: &'a Path,
    requested_functions: &'a [&'a str],
    external_functions: &'a std::collections::BTreeMap<String, usize>,
    params: std::collections::BTreeMap<String, usize>,
    locals: std::collections::BTreeMap<String, LocalId>,
    next_local: u32,
    cur_indent: u32,
}

type PResult<T> = Result<T, Vec<LoweringError>>;

impl<'a> Parser<'a> {
    fn tok(&self) -> &Token {
        &self.tokens[self.pos]
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn span_here(&self) -> SourceSpan {
        point_span(self.tok().line, self.tok().column)
    }

    fn provenance_here(&self) -> Provenance {
        Provenance {
            source_file: self.source_file.to_path_buf(),
            span: self.span_here(),
            language: SourceLanguage::Nim,
        }
    }

    fn real_indent(&self) -> bool {
        matches!(self.tok().indent, Some(c) if c > self.cur_indent)
    }

    fn same_indent(&self) -> bool {
        self.tok().indent == Some(self.cur_indent)
    }

    fn is_ident(&self, name: &str) -> bool {
        matches!(&self.tok().kind, TokenKind::Ident(s) if s == name)
    }

    fn is_op(&self, text: &str) -> bool {
        matches!(&self.tok().kind, TokenKind::Operator(s) if s == text)
    }

    fn expect_colon(&mut self) -> PResult<()> {
        if matches!(self.tok().kind, TokenKind::Colon) {
            self.bump();
            Ok(())
        } else {
            Err(vec![LoweringError::ParseError {
                detail: "expected ':'".to_string(),
                span: self.span_here(),
            }])
        }
    }

    /// Real Nim's shared `ident, ident: Type` rule (`parseIdentColonEquals`
    /// in `parser.nim`), used for both a proc's parameter list and a
    /// `let` binding's identifier(s) -- one type annotation covers every
    /// identifier collected before the `:`.
    fn parse_ident_list_with_type(&mut self) -> PResult<Vec<String>> {
        let mut names = Vec::new();
        loop {
            let TokenKind::Ident(name) = self.tok().kind.clone() else {
                return Err(vec![LoweringError::ParseError {
                    detail: "expected identifier".to_string(),
                    span: self.span_here(),
                }]);
            };
            names.push(name);
            self.bump();
            if matches!(self.tok().kind, TokenKind::Comma) {
                self.bump();
                continue;
            }
            break;
        }
        Ok(names)
    }

    fn expect_type_i32(&mut self) -> PResult<()> {
        if matches!(self.tok().kind, TokenKind::Colon) {
            self.bump();
        } else {
            return Err(vec![LoweringError::ParseError {
                detail: "expected ':' before type".to_string(),
                span: self.span_here(),
            }]);
        }
        match &self.tok().kind {
            TokenKind::Ident(t) if t == "int32" => {
                self.bump();
                Ok(())
            }
            TokenKind::Ident(t) => Err(vec![LoweringError::UnsupportedConstruct {
                construct: format!("type '{t}' (only int32 is supported)"),
                span: self.span_here(),
            }]),
            _ => Err(vec![LoweringError::ParseError {
                detail: "expected a type name".to_string(),
                span: self.span_here(),
            }]),
        }
    }
}

/// Lowers exactly the named top-level `proc`s from `source_text` into a
/// [`Program`]. Non-`proc` top-level content is skipped, not rejected --
/// see this module's own doc comment for why.
pub fn lower_nim_source(
    source_file: &Path,
    source_text: &str,
    requested_functions: &[&str],
) -> Result<Program, Vec<Diagnostic>> {
    lower_nim_source_with_externals(
        source_file,
        source_text,
        requested_functions,
        &std::collections::BTreeMap::new(),
    )
}

/// Lowers the requested definitions and permits calls to separately owned symbols.
pub fn lower_nim_source_with_externals(
    source_file: &Path,
    source_text: &str,
    requested_functions: &[&str],
    external_functions: &std::collections::BTreeMap<String, usize>,
) -> Result<Program, Vec<Diagnostic>> {
    let tokens = Lexer::new(source_text)
        .tokenize()
        .map_err(|e| vec![Diagnostic::from_lowering_error(e, SourceLanguage::Nim)])?;

    let declared_functions: std::collections::BTreeSet<String> = requested_functions
        .iter()
        .map(|s| s.to_string())
        .chain(external_functions.keys().cloned())
        .collect();

    let mut parser = Parser {
        tokens,
        pos: 0,
        source_file,
        requested_functions,
        external_functions,
        params: std::collections::BTreeMap::new(),
        locals: std::collections::BTreeMap::new(),
        next_local: 0,
        cur_indent: 0,
    };

    let mut program = Program::default();
    let mut diagnostics = Vec::new();
    let mut found: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    while !matches!(parser.tok().kind, TokenKind::Eof) {
        if parser.is_ident("proc") && parser.tok().indent == Some(1) {
            match parse_proc(&mut parser) {
                Ok(fact) => {
                    if requested_functions.contains(&fact.name.as_str()) {
                        found.insert(fact.name.clone());
                        program.insert(fact);
                    }
                }
                Err(errors) => diagnostics.extend(
                    errors
                        .into_iter()
                        .map(|e| Diagnostic::from_lowering_error(e, SourceLanguage::Nim)),
                ),
            }
        } else if is_top_level_macro_or_template(&parser) {
            if let Some(name) =
                reject_macro_or_template(&mut parser, &declared_functions, &mut diagnostics)
            {
                // A requested name was declared via `macro`/`template`
                // rather than `proc` -- mark it found so the generic
                // "not declared in this file" pass below (which fires for
                // every requested name `found` never reached) doesn't also
                // fire and produce a second, misleading diagnostic for the
                // same name. The real, explicit reason is already pushed
                // into `diagnostics` by `reject_macro_or_template`.
                found.insert(name);
            }
        } else {
            parser.bump();
        }
    }

    for name in requested_functions {
        if !found.contains(*name) {
            diagnostics.push(Diagnostic::from_lowering_error(
                LoweringError::UnsupportedShape {
                    detail: format!("requested function '{name}' is not declared in this file"),
                    span: point_span(1, 1),
                },
                SourceLanguage::Nim,
            ));
        }
    }

    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }

    // A live postcondition (issue #27 A2: "検証はlowering後...で行う"),
    // not merely a comment claiming this lowering's output is
    // well-formed -- see `validate::validate_program`'s own doc comment.
    if let Err(e) = crate::validate::validate_module(
        &program,
        &crate::types::PublicInterface::legacy_i32(external_functions).functions,
    ) {
        return Err(vec![Diagnostic::from_lowering_error(
            LoweringError::PostconditionViolated {
                detail: e.to_string(),
                span: point_span(1, 1),
            },
            SourceLanguage::Nim,
        )]);
    }

    Ok(program)
}

/// True when the parser is positioned at a top-level (`indent == Some(1)`)
/// `macro` or `template` keyword -- real Nim's other two routine kinds
/// (`parser.nim`'s `parseRoutine` handles `proc`/`func`/`macro`/`template`/
/// `iterator`/`converter`/`method` alike as one grammar production; this
/// subset's own `parse_proc` only ever implements the `proc` case). Issue
/// #72 (compile-time metaprogramming, out of `compiler-ownership-contract.md`'s
/// "just parsing" boundary): this frontend does not expand macros/templates
/// at all, so detecting one by name here is strictly about diagnosing it
/// correctly -- reporting "this construct is a macro/template, unsupported"
/// -- rather than letting it fall through to the generic "sibling
/// declarations get skipped" path and later, if the caller happened to
/// request that exact name, produce the misleading "not declared in this
/// file" diagnostic (issue #72's own finding: that used to be this
/// frontend's actual behavior for a `template`).
fn is_top_level_macro_or_template(p: &Parser) -> bool {
    (p.is_ident("macro") || p.is_ident("template")) && p.tok().indent == Some(1)
}

/// Consumes a top-level `macro`/`template` declaration this frontend does
/// not support (its full body, however many lines, since neither this
/// function nor its caller has any use for that text once rejected).
/// Returns `Some(name)` when the declared name is one the caller actually
/// requested -- in which case a real [`LoweringError::UnsupportedConstruct`]
/// diagnostic explaining exactly why (it's a macro/template, not a proc) is
/// pushed onto `diagnostics` -- and `None` for an irrelevant declaration,
/// silently skipped exactly like any other unrequested top-level content
/// this subset was never asked to lower (this module's own stated
/// "top-level content that is not a `proc` declaration...is skipped rather
/// than rejected" policy, applied consistently here: a macro/template this
/// caller never asked about is not this frontend's business to reject).
fn reject_macro_or_template(
    p: &mut Parser,
    declared_functions: &std::collections::BTreeSet<String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    let start = p.span_here();
    let TokenKind::Ident(keyword) = p.tok().kind.clone() else {
        unreachable!("caller only calls this when is_top_level_macro_or_template() is true");
    };
    p.bump(); // "macro" or "template"

    let name = match p.tok().kind.clone() {
        TokenKind::Ident(n) => {
            p.bump();
            Some(n)
        }
        _ => None,
    };

    // Consume the rest of this declaration (everything up to, but not
    // including, the next token whose own indent places it back at column
    // 1 -- the same "this declaration is over" signal `parse_proc`'s own
    // body relies on via `cur_indent`, applied here directly against raw
    // indent rather than through the full statement grammar this subset
    // never needs for a construct it will not lower).
    while !matches!(p.tok().kind, TokenKind::Eof) {
        if let Some(indent) = p.tok().indent {
            if indent == 1 {
                break;
            }
        }
        p.bump();
    }

    let requested = name
        .as_ref()
        .is_some_and(|n| declared_functions.contains(n));
    if requested {
        let n = name.clone().unwrap();
        diagnostics.push(Diagnostic::from_lowering_error(
            LoweringError::UnsupportedConstruct {
                construct: format!(
                    "'{n}' is declared with '{keyword}', not 'proc' -- compile-time \
                     metaprogramming (macro/template expansion) is not supported"
                ),
                span: start,
            },
            SourceLanguage::Nim,
        ));
        Some(n)
    } else {
        None
    }
}

/// `proc name(params): int32 = <body>` -- real Nim's `parseRoutine`
/// (grammar: `routine = identVis paramListColon ('=' stmt)?`). The `=`
/// before the body is a literal `tkEquals` check, exactly matching real
/// Nim's own `p.tok.tokType != tkEquals` gate.
fn parse_proc(p: &mut Parser) -> PResult<FnFact> {
    let start = p.span_here();
    p.bump(); // "proc"
    let TokenKind::Ident(name) = p.tok().kind.clone() else {
        return Err(vec![LoweringError::ParseError {
            detail: "expected proc name".to_string(),
            span: p.span_here(),
        }]);
    };
    p.bump();

    if !matches!(p.tok().kind, TokenKind::LParen) {
        return Err(vec![LoweringError::ParseError {
            detail: "expected '(' after proc name".to_string(),
            span: p.span_here(),
        }]);
    }
    p.bump();

    let mut params: Vec<(String, ValueType)> = Vec::new();
    p.params.clear();
    if !matches!(p.tok().kind, TokenKind::RParen) {
        loop {
            let names = p.parse_ident_list_with_type()?;
            p.expect_type_i32()?;
            for n in names {
                p.params.insert(n.clone(), params.len());
                params.push((n, ValueType::I32));
            }
            if matches!(p.tok().kind, TokenKind::Comma) {
                p.bump();
                continue;
            }
            break;
        }
    }
    if !matches!(p.tok().kind, TokenKind::RParen) {
        return Err(vec![LoweringError::ParseError {
            detail: "expected ')'".to_string(),
            span: p.span_here(),
        }]);
    }
    p.bump();
    p.expect_type_i32()?;

    if !matches!(p.tok().kind, TokenKind::Equals) {
        return Err(vec![LoweringError::ParseError {
            detail: "expected '=' before proc body".to_string(),
            span: p.span_here(),
        }]);
    }
    p.bump();

    p.locals.clear();
    p.next_local = 0;
    let body = parse_body_block(p)?;

    Ok(FnFact {
        name,
        params,
        return_type: ValueType::I32,
        body,
        provenance: Provenance {
            source_file: p.source_file.to_path_buf(),
            span: start,
            language: SourceLanguage::Nim,
        },
    })
}

/// Parses one indented block as a function/branch body: zero or more
/// `let NAME = EXPR` lines followed by exactly one tail form (a plain
/// expression, or an `if`/`else`). Mirrors `rust_frontend::lower_block`'s
/// contract, adapted to indentation instead of braces -- real Nim's
/// `withInd`/`sameInd` bookkeeping (see this module's own doc comment).
fn parse_body_block(p: &mut Parser) -> PResult<Stmt> {
    if !p.real_indent() {
        return Err(vec![LoweringError::ParseError {
            detail: "expected an indented block".to_string(),
            span: p.span_here(),
        }]);
    }
    let old_indent = p.cur_indent;
    p.cur_indent = p.tok().indent.expect("real_indent() checked Some");

    // Binds each let into `p.locals` immediately after lowering its value
    // (forward/source order) -- a later let's initializer, and the tail,
    // must be able to see every earlier let's binding. `shadowed` records
    // whatever `p.locals` held for that name before, if anything, so it
    // can be restored once this block's own scope ends; the nested
    // `Stmt::Let` tree itself is only built afterward, in reverse (see
    // below), since the first let must end up as the *outermost* node.
    struct PendingLet {
        name: String,
        id: LocalId,
        value: Expr,
        span: SourceSpan,
        shadowed: Option<LocalId>,
    }
    let mut lets: Vec<PendingLet> = Vec::new();
    let result = loop {
        if p.is_ident("let") && p.same_indent() {
            let let_span = p.span_here();
            p.bump();
            let names = match p.parse_ident_list_with_type() {
                Ok(n) => n,
                Err(e) => break Err(e),
            };
            if names.len() != 1 {
                break Err(vec![LoweringError::UnsupportedConstruct {
                    construct: "tuple-destructuring let".to_string(),
                    span: let_span,
                }]);
            }
            if !matches!(p.tok().kind, TokenKind::Equals) {
                break Err(vec![LoweringError::ParseError {
                    detail: "expected '=' in let binding".to_string(),
                    span: p.span_here(),
                }]);
            }
            p.bump();
            match parse_expr(p) {
                Ok(value) => {
                    let name = names.into_iter().next().unwrap();
                    let id = LocalId(p.next_local);
                    p.next_local += 1;
                    let shadowed = p.locals.insert(name.clone(), id);
                    lets.push(PendingLet {
                        name,
                        id,
                        value,
                        span: let_span,
                        shadowed,
                    });
                }
                Err(e) => break Err(e),
            }
            continue;
        }
        if p.is_ident("if") && p.same_indent() {
            match parse_if(p) {
                Ok(stmt) => break Ok(stmt),
                Err(e) => break Err(e),
            }
        }
        if p.same_indent() {
            match parse_expr(p) {
                Ok(e) => {
                    let prov = e.provenance().clone();
                    break Ok(Stmt::Return(e, prov));
                }
                Err(e) => break Err(e),
            }
        }
        break Err(vec![LoweringError::ParseError {
            detail: "expected a let binding, if, or tail expression at this indentation"
                .to_string(),
            span: p.span_here(),
        }]);
    };

    // A review caught two real bugs here, both now covered by one check:
    // once the tail form (an `if` or a plain expression) was successfully
    // parsed, this function returned immediately without verifying it had
    // actually reached a genuine block boundary. The first fix only
    // checked for *another statement at the same indentation* -- but a
    // review reproduced two gaps that check still missed: (1) leftover
    // tokens on the *same source line* as the tail (e.g. a body of `x div
    // 2`, where `div` isn't a supported operator: `parse_expr` silently
    // returns just `x`, leaving ` div 2` unconsumed on that same line --
    // a continuation token, `indent: None`, which never equals
    // `Some(cur_indent)` and so slipped past the same-indent-only check
    // entirely); (2) leftover content at a *deeper* indent than this
    // block's own (`Some(c) if c > cur_indent`), also never equal to
    // `Some(cur_indent)`. The real fix is a genuine block-boundary check,
    // not "same indent specifically": after the tail, the only tokens
    // that legitimately follow are EOF, or a token starting a new line at
    // *less* indentation than this block's own (a sibling/enclosing
    // construct correctly dedenting out of this block). A continuation
    // token (same line, `indent: None`) or anything at this block's own
    // indent or deeper is unconsumed content this parse silently dropped.
    let result = match result {
        Ok(stmt) => {
            let at_a_real_boundary = matches!(p.tok().kind, TokenKind::Eof)
                || matches!(p.tok().indent, Some(c) if c < p.cur_indent);
            if at_a_real_boundary {
                Ok(stmt)
            } else {
                Err(vec![LoweringError::UnsupportedShape {
                    detail: "unconsumed content follows this block's tail form (either on the \
                             same line, or at this block's own indentation or deeper) -- only a \
                             let-prefix followed by exactly one tail expression/if is supported"
                        .to_string(),
                    span: p.span_here(),
                }])
            }
        }
        other => other,
    };
    p.cur_indent = old_indent;

    let mut inner = result?;
    for p_let in lets.into_iter().rev() {
        match p_let.shadowed {
            Some(prev) => {
                p.locals.insert(p_let.name, prev);
            }
            None => {
                p.locals.remove(&p_let.name);
            }
        }
        inner = Stmt::Let {
            local: p_let.id,
            value: p_let.value,
            body: Box::new(inner),
            provenance: Provenance {
                source_file: p.source_file.to_path_buf(),
                span: p_let.span,
                language: SourceLanguage::Nim,
            },
        };
    }
    Ok(inner)
}

/// `if cond:` then an indented then-block, then `else:` at the *same*
/// indent as `if` (real Nim: `(IND{=} 'else' colcom stmt)?`), then an
/// indented else-block. Block form only -- see this module's own doc
/// comment for the same-line-form restriction.
fn parse_if(p: &mut Parser) -> PResult<Stmt> {
    let if_span = p.span_here();
    p.bump(); // "if"
    let cond_expr = parse_condition(p)?;
    p.expect_colon()?;
    let then = parse_body_block(p)?;
    if !(p.is_ident("else") && p.same_indent()) {
        return Err(vec![LoweringError::UnsupportedShape {
            detail: "if with no else (every path must return)".to_string(),
            span: if_span,
        }]);
    }
    p.bump();
    p.expect_colon()?;
    let els = parse_body_block(p)?;
    Ok(Stmt::If {
        cond: cond_expr,
        then: Box::new(then),
        els: Box::new(els),
        provenance: Provenance {
            source_file: p.source_file.to_path_buf(),
            span: if_span,
            language: SourceLanguage::Nim,
        },
    })
}

/// This subset's only condition form: `EXPR != 0` / `EXPR == 0` (and the
/// literal-first mirror). `== 0` is rejected here (unlike in
/// `rust_frontend`'s if-condition path) purely to keep the two frontends'
/// scope symmetric for this task; extending it to swap `then`/`else`
/// (matching `rust_frontend::lower_condition`) is a direct, mechanical
/// follow-up, not a design gap.
fn parse_condition(p: &mut Parser) -> PResult<Expr> {
    // Full `parse_expr` on both sides, not `parse_atom_expr` -- a
    // condition like `a +% b != 0` (a real expression on the left, not
    // just a single atom) must be supported the same way `rust_frontend`'s
    // own `lower_condition` already lowers its inner expression with the
    // general `lower_expr`, not a restricted atom-only parser.
    let lhs = parse_expr(p)?;
    if p.is_op("!=") {
        p.bump();
        let rhs = parse_expr(p)?;
        return combine_zero_comparison(lhs, rhs, p);
    }
    Err(vec![LoweringError::UnsupportedShape {
        detail: "if condition must be 'EXPR != 0'".to_string(),
        span: p.span_here(),
    }])
}

fn combine_zero_comparison(lhs: Expr, rhs: Expr, p: &Parser) -> PResult<Expr> {
    let is_zero = |e: &Expr| matches!(e, Expr::IntLit(0, _, _));
    let inner = if is_zero(&rhs) {
        lhs
    } else if is_zero(&lhs) {
        rhs
    } else {
        return Err(vec![LoweringError::UnsupportedShape {
            detail: "comparison must be against a literal 0".to_string(),
            span: p.span_here(),
        }]);
    };
    let provenance = inner.provenance().clone();
    Ok(Expr::NotEqZero(Box::new(inner), provenance))
}

/// A full expression: `term (('+%'|'-%') term)*`, left-associative.
///
/// A review caught a real bug in an earlier version that parsed `+%`,
/// `-%`, and `*%` in one same-precedence loop: real Nim's own
/// `getPrecedence` (`lexer.nim`, studied directly rather than assumed)
/// gives `*%` (and `*`/`/`/`\`) `MulPred = 9`, strictly higher than `+%`/
/// `-%` (and `|`) at `PlusPred = 8` -- i.e. multiplication binds tighter
/// than addition/subtraction, the same as ordinary arithmetic and as
/// Rust's own `+`/`*` (which this subset's Rust frontend never has to
/// parse at all, since it only sees `.wrapping_add/sub/mul(...)` method
/// calls, an unambiguous syntax with no precedence question). A single
/// same-precedence loop parsed `a +% b *% c` as `(a +% b) *% c` instead of
/// the correct `a +% (b *% c)`. Fixed with the standard two-level
/// precedence-climbing split below; this subset needs no more than two
/// levels since it has exactly these three infix operators.
fn parse_expr(p: &mut Parser) -> PResult<Expr> {
    let mut lhs = parse_term(p)?;
    loop {
        let op = match &p.tok().kind {
            TokenKind::Operator(s) if s == "+%" => 0,
            TokenKind::Operator(s) if s == "-%" => 1,
            _ => break,
        };
        let provenance = p.provenance_here();
        p.bump();
        let rhs = parse_term(p)?;
        lhs = match op {
            0 => Expr::WrappingAdd(Box::new(lhs), Box::new(rhs), provenance),
            _ => Expr::WrappingSub(Box::new(lhs), Box::new(rhs), provenance),
        };
    }
    Ok(lhs)
}

/// `*%`'s level -- real Nim's `MulPred`, strictly higher than `parse_expr`'s
/// `PlusPred`. See `parse_expr`'s own doc comment for the bug this fixes.
fn parse_term(p: &mut Parser) -> PResult<Expr> {
    let mut lhs = parse_atom_expr(p)?;
    while p.is_op("*%") {
        let provenance = p.provenance_here();
        p.bump();
        let rhs = parse_atom_expr(p)?;
        lhs = Expr::WrappingMul(Box::new(lhs), Box::new(rhs), provenance);
    }
    Ok(lhs)
}

fn parse_atom_expr(p: &mut Parser) -> PResult<Expr> {
    let provenance = p.provenance_here();
    match p.tok().kind.clone() {
        TokenKind::IntLit(value, suffix) => {
            if let Some(s) = &suffix {
                if s != "i32" {
                    return Err(vec![LoweringError::UnsupportedConstruct {
                        construct: format!("integer literal suffix '{s}' (only i32 is supported)"),
                        span: p.span_here(),
                    }]);
                }
            }
            // A review caught a real gap here: `lex_number` parses the
            // digit sequence into `i64` (wide enough to represent any
            // value the digits could name), but nothing checked the
            // *result* actually fits `int32` even when the `'i32` suffix
            // explicitly claims it does -- so e.g. `9999999999'i32` (well
            // outside `i32`'s range) was accepted as-is, which real Nim
            // would reject.
            if !(i32::MIN as i64..=i32::MAX as i64).contains(&value) {
                return Err(vec![LoweringError::UnsupportedShape {
                    detail: format!("integer literal {value} does not fit in int32"),
                    span: p.span_here(),
                }]);
            }
            p.bump();
            Ok(Expr::IntLit(value, IntWidth::I32, provenance))
        }
        TokenKind::Ident(name) => {
            p.bump();
            // No whitespace before `(` is checked implicitly: this
            // tokenizer does not record inter-token whitespace at all, so
            // it always takes the call form when `(` follows -- real
            // Nim's `funcName (x)` command-call syntax is out of scope
            // for this subset (see this module's own doc comment).
            if matches!(p.tok().kind, TokenKind::LParen) {
                p.bump();
                let mut args = Vec::new();
                if !matches!(p.tok().kind, TokenKind::RParen) {
                    loop {
                        args.push(parse_expr(p)?);
                        if matches!(p.tok().kind, TokenKind::Comma) {
                            p.bump();
                            continue;
                        }
                        break;
                    }
                }
                if !matches!(p.tok().kind, TokenKind::RParen) {
                    return Err(vec![LoweringError::ParseError {
                        detail: "expected ')'".to_string(),
                        span: p.span_here(),
                    }]);
                }
                p.bump();
                let symbol = if p.requested_functions.contains(&name.as_str()) {
                    name
                } else {
                    let mut candidates = p
                        .external_functions
                        .keys()
                        .filter(|symbol| symbol.rsplit("::").next() == Some(name.as_str()));
                    let error = |detail| {
                        vec![LoweringError::UnsupportedShape {
                            detail,
                            span: provenance.span,
                        }]
                    };
                    let symbol = candidates.next().ok_or_else(|| {
                        error(format!(
                            "call to '{name}', which is not in this lowering request"
                        ))
                    })?;
                    if let Some(other) = candidates.next() {
                        return Err(error(format!(
                            "ambiguous name '{name}': '{symbol}' and '{other}'"
                        )));
                    }
                    symbol.clone()
                };
                return Ok(Expr::Call(FnId(symbol), args, provenance));
            }
            if let Some(local) = p.locals.get(&name) {
                return Ok(Expr::Local(*local, provenance));
            }
            if let Some(index) = p.params.get(&name) {
                return Ok(Expr::Param(*index, provenance));
            }
            Err(vec![LoweringError::UnsupportedShape {
                detail: format!("reference to undeclared identifier '{name}'"),
                span: provenance.span,
            }])
        }
        TokenKind::LParen => {
            p.bump();
            let inner = parse_expr(p)?;
            if !matches!(p.tok().kind, TokenKind::RParen) {
                return Err(vec![LoweringError::ParseError {
                    detail: "expected ')'".to_string(),
                    span: p.span_here(),
                }]);
            }
            p.bump();
            Ok(inner)
        }
        other => Err(vec![LoweringError::UnsupportedConstruct {
            construct: format!("{other:?}"),
            span: p.span_here(),
        }]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::eval_function;
    use std::path::PathBuf;

    fn path() -> PathBuf {
        PathBuf::from("test.nim")
    }

    /// Issue #72: a requested name declared via `template` must be
    /// rejected with an explicit, correct reason (it's a template, not a
    /// proc) -- not the generic "not declared in this file" diagnostic
    /// this frontend produced before this change, which was misleading
    /// (the name *is* declared, just not via a construct this frontend
    /// lowers).
    #[test]
    fn a_requested_template_is_rejected_with_an_explicit_reason() {
        let source = "template foo(x: int): int = x + 1";
        let err = lower_nim_source(&path(), source, &["foo"]).unwrap_err();
        assert_eq!(err.len(), 1);
        assert!(
            err[0].message.contains("'foo'")
                && err[0].message.contains("template")
                && err[0].message.contains("not supported"),
            "unexpected diagnostic: {:?}",
            err[0].message
        );
    }

    /// Same as above for `macro`, real Nim's other compile-time-metaprogramming
    /// routine kind (AST-rewriting, distinct from `template`'s
    /// syntactic-substitution model, but this subset rejects both the same
    /// way since it expands neither).
    #[test]
    fn a_requested_macro_is_rejected_with_an_explicit_reason() {
        let source = "macro foo(x: untyped): untyped =\n  x";
        let err = lower_nim_source(&path(), source, &["foo"]).unwrap_err();
        assert_eq!(err.len(), 1);
        assert!(
            err[0].message.contains("'foo'")
                && err[0].message.contains("macro")
                && err[0].message.contains("not supported"),
            "unexpected diagnostic: {:?}",
            err[0].message
        );
    }

    /// A `template`/`macro` the caller never requested must be silently
    /// skipped, exactly like any other irrelevant top-level declaration --
    /// this frontend's own stated "top-level content that is not a `proc`
    /// declaration...is skipped rather than rejected" policy, preserved
    /// for macro/template as much as for a `let`/`for` this subset already
    /// skips.
    #[test]
    fn an_unrequested_template_is_silently_skipped_not_rejected() {
        let source =
            "template unrelated(x: int): int = x + 1\n\nproc double(x: int32): int32 =\n  x +% x\n";
        let program = lower_nim_source(&path(), source, &["double"]).unwrap();
        assert_eq!(program.functions.len(), 1);
    }

    /// A `proc` declared after an unrequested `template` must still lower
    /// normally -- the macro/template detour must not desynchronize the
    /// parser's position or indentation tracking for what follows.
    #[test]
    fn a_proc_after_an_unrequested_macro_still_lowers_and_evaluates() {
        let source = "macro helper(x: untyped): untyped =\n  x\n\nproc triple(x: int32): int32 =\n  x +% x +% x\n";
        let program = lower_nim_source(&path(), source, &["triple"]).unwrap();
        let outcome = eval_function(&program, "triple", &[5]).unwrap();
        assert_eq!(outcome.value, 15);
    }

    #[test]
    fn lowers_the_existing_workload_functions_and_matches_real_semantics() {
        let source = "proc double(x: int32): int32 =\n  x +% x\n\nproc addOrDouble(a, b, useDouble: int32): int32 =\n  if useDouble != 0'i32:\n    double(a)\n  else:\n    a +% b\n";
        let program = lower_nim_source(&path(), source, &["double", "addOrDouble"]).unwrap();
        assert_eq!(program.functions.len(), 2);

        let cases: &[((i32, i32, i32), i32)] = &[
            ((3, 4, 0), 7),
            ((3, 4, 1), 6),
            ((i32::MAX, 1, 0), i32::MIN),
            ((-5, 10, 1), -10),
        ];
        for &((a, b, u), expected) in cases {
            let outcome =
                eval_function(&program, "addOrDouble", &[a as i64, b as i64, u as i64]).unwrap();
            assert_eq!(outcome.value as i32, expected, "inputs ({a},{b},{u})");
        }
    }

    #[test]
    fn lowers_let_bindings_and_multiple_wrapping_ops() {
        let source = "proc combo(a, b, c: int32): int32 =\n  let x = a +% b\n  let y = x -% c\n  y *% 2'i32\n";
        let program = lower_nim_source(&path(), source, &["combo"]).unwrap();
        let outcome = eval_function(&program, "combo", &[10, 3, 2]).unwrap();
        assert_eq!(outcome.value, 22);
    }

    #[test]
    fn ignores_unrelated_trailing_driver_code() {
        // The exact shape of the real nim-src/add_or_double.nim fixture:
        // a `let testInputs = [...]` array literal and a `for` loop after
        // the requested procs -- both well outside this subset, and never
        // inspected because they aren't among the requested functions.
        let source = "proc double(x: int32): int32 =\n  x +% x\n\nlet testInputs = [(3'i32, 4'i32, 0'i32)]\n\nfor t in testInputs:\n  echo t\n";
        let result = lower_nim_source(&path(), source, &["double"]);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn rejects_a_request_for_an_undeclared_function() {
        let source = "proc double(x: int32): int32 =\n  x +% x\n";
        let result = lower_nim_source(&path(), source, &["missing"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_a_type_other_than_int32() {
        let source = "proc f(x: float): float =\n  x\n";
        let result = lower_nim_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    /// Regression test for the exact bug a review reproduced: the `'i32`
    /// suffix was checked for its *name*, but nothing verified the
    /// literal's actual *value* fits `int32` -- so a literal well outside
    /// `int32`'s range, despite explicitly claiming to be one, was
    /// accepted as-is.
    #[test]
    fn rejects_an_int32_literal_outside_int32_range() {
        let source = "proc f(): int32 =\n  9999999999'i32\n";
        let result = lower_nim_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "an out-of-range int32 literal must be rejected"
        );
    }

    #[test]
    fn accepts_int32_min_as_a_literal() {
        let source = "proc f(): int32 =\n  -2147483648'i32\n";
        let program = lower_nim_source(&path(), source, &["f"]).unwrap();
        let outcome = eval_function(&program, "f", &[]).unwrap();
        assert_eq!(outcome.value as i32, i32::MIN);
    }

    #[test]
    fn rejects_an_if_with_no_else() {
        let source = "proc f(x: int32): int32 =\n  if x != 0'i32:\n    x\n";
        let result = lower_nim_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn every_node_in_a_lowered_program_carries_real_source_provenance() {
        let source = "proc f(x: int32): int32 =\n  x +% 1'i32\n";
        let program = lower_nim_source(&path(), source, &["f"]).unwrap();
        let fact = &program.functions["f"];
        assert_eq!(fact.provenance.language, SourceLanguage::Nim);
        assert!(fact.provenance.span.start.line >= 1);
    }

    /// Regression test for the exact bug a review reproduced: `+%`, `-%`,
    /// and `*%` used to be parsed in one same-precedence, left-to-right
    /// loop, so `a +% b *% c` lowered as `(a +% b) *% c` instead of the
    /// real Nim semantics `a +% (b *% c)` (`*%` binds tighter -- real
    /// Nim's own `MulPred = 9` vs. `PlusPred = 8`, confirmed directly
    /// against `lexer.nim`'s `getPrecedence`). Chosen values make the two
    /// groupings produce different, distinguishable results: `(a +% b) *%
    /// c` = `(2+3)*4` = `20`; the correct `a +% (b *% c)` = `2+(3*4)` =
    /// `14`.
    #[test]
    fn multiplication_binds_tighter_than_addition() {
        let source = "proc mix(a, b, c: int32): int32 =\n  a +% b *% c\n";
        let program = lower_nim_source(&path(), source, &["mix"]).unwrap();
        let outcome = eval_function(&program, "mix", &[2, 3, 4]).unwrap();
        assert_eq!(
            outcome.value, 14,
            "expected a +% (b *% c), got (a +% b) *% c"
        );
    }

    /// Mirror in the other operand order, so a fix that merely swapped
    /// which side binds tighter (rather than genuinely separating the two
    /// precedence levels) would still be caught.
    #[test]
    fn multiplication_binds_tighter_than_addition_reversed() {
        let source = "proc mix(a, b, c: int32): int32 =\n  a *% b +% c\n";
        let program = lower_nim_source(&path(), source, &["mix"]).unwrap();
        let outcome = eval_function(&program, "mix", &[2, 3, 4]).unwrap();
        assert_eq!(
            outcome.value, 10,
            "expected (a *% b) +% c = 6+4, got a *% (b +% c) = 2*7"
        );
    }

    /// Regression test for the exact bug a review reproduced: once a
    /// block's tail form (an `if` or a plain expression) was successfully
    /// parsed, `parse_body_block` returned immediately without checking
    /// whether another statement follows at the same indentation --
    /// a genuinely malformed body (two same-indent tail-shaped lines) was
    /// read only part way through, with the second line silently left
    /// unconsumed and then skipped by the top-level "not a `proc`" loop,
    /// so the whole file still reported success using only the first
    /// line's semantics.
    #[test]
    fn rejects_a_statement_following_the_tail_form_instead_of_silently_ignoring_it() {
        let source = "proc bad(x: int32): int32 =\n  x +% 1'i32\n  x +% 2'i32\n";
        let result = lower_nim_source(&path(), source, &["bad"]);
        assert!(
            result.is_err(),
            "a second same-indent line after the tail must be rejected, not silently dropped"
        );
    }

    /// Regression test for the exact bug a review reproduced: `div` isn't
    /// a supported operator, so `parse_expr` on `x div 2` silently
    /// returned just `x`, leaving ` div 2` unconsumed *on the same
    /// source line* -- a continuation token (`indent: None`), which the
    /// first, same-indent-only trailing check never compared against
    /// (`None != Some(cur_indent)`), so this was accepted, returning only
    /// `x` (`8` for input `8`, silently discarding `div 2` entirely).
    #[test]
    fn rejects_unsupported_trailing_syntax_on_the_same_line_as_the_tail() {
        let source = "proc f(x: int32): int32 =\n  x div 2'i32\n";
        let result = lower_nim_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "unsupported trailing syntax on the same line as the tail must be rejected, not \
             silently truncated"
        );
    }

    /// Regression test for the second gap in the same review comment:
    /// content left at a *deeper* indent than the block's own is also
    /// never equal to `Some(cur_indent)`, so the first, same-indent-only
    /// check missed it too.
    #[test]
    fn rejects_unconsumed_content_at_a_deeper_indent_than_the_tail() {
        let source = "proc f(x: int32): int32 =\n  x +% 1'i32\n    x +% 2'i32\n";
        let result = lower_nim_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "content left at a deeper indent than the tail must be rejected"
        );
    }

    // The following close named gaps in SUBSET.md's acceptance table
    // (issue #27 A1) -- each pairs a table row that previously had no
    // dedicated test with one.

    #[test]
    fn rejects_a_tuple_destructuring_let() {
        let source = "proc f(): int32 =\n  let (a, b) = 1'i32\n  a\n";
        assert!(lower_nim_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_reference_to_an_undeclared_identifier() {
        let source = "proc f(x: int32): int32 =\n  y\n";
        assert!(lower_nim_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_call_to_a_function_not_in_the_lowering_request() {
        let source =
            "proc helper(x: int32): int32 =\n  x\n\nproc f(x: int32): int32 =\n  helper(x)\n";
        // Only "f" is requested -- "helper" is declared in the file but
        // not part of this lowering request.
        assert!(lower_nim_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_an_unrecognized_character_inside_a_requested_procs_body() {
        let source = "proc f(x: int32): int32 =\n  [x]\n";
        assert!(lower_nim_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_pragma_between_the_return_type_and_the_body() {
        let source = "proc f(x: int32): int32 {.inline.} =\n  x\n";
        assert!(lower_nim_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn accepts_the_literal_first_zero_comparison_form() {
        let source = "proc f(x: int32): int32 =\n  if 0'i32 != x:\n    1'i32\n  else:\n    2'i32\n";
        let program = lower_nim_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[5]).unwrap().value, 1);
        assert_eq!(eval_function(&program, "f", &[0]).unwrap().value, 2);
    }
}
