#include "tree_sitter/parser.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

/// External tokens for Blood (matching `compiler/syntax/parse/`):
/// - `STRING_CONTENT`: plain fragment of `"..."`, stopping at `"`, `\`, or `$`
///   (newlines are allowed in ordinary strings per `parse/string/scan.blood`).
///   External so `//` / `///` extras cannot swallow text inside a string.
/// - `RAW_STRING`: `r"..."`, `r#"..."#`, ... with matching `#` counts (verbatim,
///   no escapes or interpolation, newlines allowed).
/// - `NO_NL_LBRACKET`: `[` not preceded by a line break, so a line-leading `[...]`
///   starts a list literal rather than indexing the prior expression.
/// - `NO_NL_LPAREN`: `(` not preceded by a line break, so a line-leading `(...)`
///   starts a tuple/match arm rather than calling the prior expression.
/// - `NO_NL_CLOSURE_LBRACE`: `{` not preceded by a line break that opens a
///   candidate brace-closure header (`{ =>`, `{ x =>`, `{ mut x: T =>`,
///   `{ (x) -> R =>`, modeled on `block_find_header_end` in
///   `parse/closure.blood`). Keeps paren-less trailing-closure calls disjoint
///   from `construct_expr` (`Foo.Bar { a: 1 }`) and from line-leading `{ ... }`
///   blocks without merging type and expression LR states; `grammar.js` stays
///   the sole owner of `_block_header` and `_type_nfa`.
/// - `MEMBER_DOT`: `.` continuing a postfix/path expression, matching
///   `expr_dot_literal_ahead` (`parse/expr.blood`): rejected after a line break
///   when the next token begins with `[A-Z]` or `{` (implicit variant `.Some` or
///   inferred struct `.{ ... }`), and never splitting `..`, `..=`, or `...`.
/// - `VIEW_EOL`: contextual `view` followed only by horizontal whitespace and a
///   line break or `//` line comment, so `view` stays a bare identifier instead
///   of opening `view T` across a newline (`eat_view_type` in `parse/type.blood`).
/// - `APPLIED_END`: zero-width guard after a standalone `applied_expr`'s
///   closing `>`, mirroring `type_scan_close_step`
///   (`parse/expr/type_args.blood`). Emitted when the next token is `)`, `]`,
///   `}`, `,`, `;`, EOF, or follows a newline without continuing a `MEMBER_DOT`
///   chain (so `\n.Variant`, `\n.{`, and `\n..` end the applied value while
///   `\n.method` stays a member access). Returns false on `//` so line/doc
///   comments are skipped as extras first.
/// - `APPLIED_LBRACE`: zero-width guard after a closing `>` when the next
///   token is a same-line `{`, emitted before `NO_NL_CLOSURE_LBRACE` so
///   `applied_expr`'s negative-precedence fallback is limited to same-line `{`
///   headers (`if f<T> { a }`, `match f<T> { ... }`) while `applied_head` still
///   accepts it for `T<U> { ... }` and `f<T> { x => ... }`.
/// - `TYPE_ARG_NL`: zero-width newline separator between items inside
///   `type_arguments`, mirroring `parse_expr_type_args`
///   (`parse/closure.blood`). Emitted only after a line break when the next
///   token can start a type argument (not `,`, `>`, `//`, or a type
///   continuation such as `.`, `->`, `=>`, `<`, `:`, `from {`, or same-line
///   `fails E` / `fails {`).
/// - `NO_POSTFIX_OPEN`: never emitted; valid immediately after contextual
///   prefix keywords (`assert`, `let assert`, `fail`, `try`, `defer`,
///   `errdefer`) so `(` and `[` stay plain literals/groups rather than
///   postfixing the keyword.
/// - `NO_POSTFIX_BRACE`: never emitted; valid immediately after `fail`, `try`,
///   `defer`, `errdefer`, and `let assert` (not bare `assert`, per
///   `assert_operand_start` in `parse/expr.blood` and `expr_head_forbids_brace`
///   in `parse/words.blood`) so `{` stays a plain block rather than a
///   paren-less trailing-closure call.
/// - `NO_DETACHED_DOT`: never emitted; valid immediately after `assert` and
///   `fail` so same-line whitespace-separated `.Variant` / `.{` stays a plain
///   `.` while attached `assert.member` / `fail.member` and indented
///   multiline chains like `assert\n  .foo()` / `fail\n  .foo()` stay member
///   accesses (`fail_is_name` and `assert_takes_operand` in
///   `parse/expr.blood`).
/// - `NO_MEMBER_DOT`: never emitted; valid immediately after `try` and
///   `let assert` so `.Variant` and `.{` always start the operand or pattern
///   (`parse_try_kind` and `let_assert_marker_follows` in
///   `parse/control.blood`).
/// - `ERROR_SENTINEL`: never emitted; lets the scanner back out cleanly during
///   Tree-sitter error recovery when all `valid_symbols` are enabled.

enum TokenType {
  STRING_CONTENT,
  RAW_STRING,
  NO_NL_LBRACKET,
  NO_NL_LPAREN,
  NO_NL_CLOSURE_LBRACE,
  MEMBER_DOT,
  VIEW_EOL,
  APPLIED_END,
  APPLIED_LBRACE,
  TYPE_ARG_NL,
  NO_POSTFIX_OPEN,
  NO_POSTFIX_BRACE,
  NO_DETACHED_DOT,
  NO_MEMBER_DOT,
  ERROR_SENTINEL,
};

enum { MAX_NEST_DEPTH = 64, MAX_LOOKAHEAD = 4096 };
enum RawStringResult { RAW_NONE, RAW_OK, RAW_ERR };
enum IdentKind { IDENT_NONE, IDENT_PLAIN, IDENT_RAW };
enum StringInterp { INTERP_NONE, INTERP_ALLOW };
enum HeaderLead { LEAD_BODY, LEAD_PAREN };

enum PrevToken {
  PREV_OTHER,
  PREV_DOT,
  PREV_BRACE_KW,
  PREV_PIPE_OPEN,
  PREV_PIPE_OPEN_LINE,
};

void *tree_sitter_blood_external_scanner_create(void) { return NULL; }

void tree_sitter_blood_external_scanner_destroy(void *payload) {
  (void)payload;
}

unsigned tree_sitter_blood_external_scanner_serialize(void *payload,
                                                      char *buffer) {
  (void)payload;
  (void)buffer;
  return 0;
}

void tree_sitter_blood_external_scanner_deserialize(void *payload,
                                                    const char *buffer,
                                                    unsigned length) {
  (void)payload;
  (void)buffer;
  (void)length;
}

static bool is_newline(int32_t c) { return c == '\n' || c == '\r'; }

static bool is_hspace(int32_t c) {
  return c == ' ' || c == '\t' || c == '\v' || c == '\f' || c == 0xFEFF ||
         c == 0x2060 || c == 0x200B;
}

static bool is_string_stop(int32_t c) {
  return c == '"' || c == '\\' || c == '$';
}

static bool is_digit(int32_t c) { return c >= '0' && c <= '9'; }

static bool is_ident_start(int32_t c) {
  return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || c == '_';
}

static bool is_ident_cont(int32_t c) {
  return is_ident_start(c) || is_digit(c);
}

/// Advances one code point without skipping. When `budget` is non-NULL,
/// decrements it first and returns false once exhausted so lookahead stays
/// bounded on unclosed input while typing.
static bool advance_bounded(TSLexer *lexer, size_t *budget) {
  if (budget != NULL) {
    if (*budget == 0) return false;
    (*budget)--;
  }
  lexer->advance(lexer, false);
  return true;
}

/// Scans `#*"..."#*` immediately after a leading `r`. Returns `RAW_OK` on a
/// terminated raw string, `RAW_NONE` when no `"` follows the `#` run (e.g.
/// `r#fn` or `row`), and `RAW_ERR` on `#` overflow, exhausted budget, or EOF.
static enum RawStringResult scan_raw_string_after_r(TSLexer *lexer,
                                                    size_t *budget) {
  uint32_t hashes = 0;
  while (!lexer->eof(lexer) && lexer->lookahead == '#') {
    if (hashes == UINT32_MAX) return RAW_ERR;
    hashes++;
    if (!advance_bounded(lexer, budget)) return RAW_ERR;
  }
  if (lexer->eof(lexer) || lexer->lookahead != '"') return RAW_NONE;
  if (!advance_bounded(lexer, budget)) return RAW_ERR;
  while (!lexer->eof(lexer)) {
    if (lexer->lookahead == '"') {
      if (!advance_bounded(lexer, budget)) return RAW_ERR;
      uint32_t k = 0;
      while (k < hashes && !lexer->eof(lexer) && lexer->lookahead == '#') {
        k++;
        if (!advance_bounded(lexer, budget)) return RAW_ERR;
      }
      if (k == hashes) return RAW_OK;
      continue;
    }
    if (!advance_bounded(lexer, budget)) return RAW_ERR;
  }
  return RAW_ERR;
}

/// Returns the first non-trivia lookahead code point (or 0 at EOF or exhausted
/// budget) without advancing `mark_end`. Sets `*saw_nl` (when non-NULL) if a
/// newline is crossed. On a lone `/` (not starting `//`), consumes `/` and
/// returns `'/'`.
static int32_t peek_next_token_char(TSLexer *lexer, size_t *budget,
                                    bool *saw_nl) {
  while (!lexer->eof(lexer)) {
    if (is_newline(lexer->lookahead)) {
      if (saw_nl != NULL) *saw_nl = true;
      if (!advance_bounded(lexer, budget)) return 0;
    } else if (is_hspace(lexer->lookahead)) {
      if (!advance_bounded(lexer, budget)) return 0;
    } else if (lexer->lookahead == '/') {
      if (!advance_bounded(lexer, budget)) return 0;
      if (!lexer->eof(lexer) && lexer->lookahead == '/') {
        while (!lexer->eof(lexer) && !is_newline(lexer->lookahead)) {
          if (!advance_bounded(lexer, budget)) return 0;
        }
      } else {
        return '/';
      }
    } else {
      return lexer->lookahead;
    }
  }
  return 0;
}

/// Skips whitespace and `//` line comments during lookahead (never calls
/// `mark_end`). Returns false on a lone `/`, NUL, exhausted budget, or EOF.
static bool skip_lookahead_trivia(TSLexer *lexer, size_t *budget,
                                  bool *saw_nl) {
  int32_t c = peek_next_token_char(lexer, budget, saw_nl);
  return c != 0 && c != '/';
}

static bool ident_eq(const char *buf, size_t cap, size_t len, const char *lit) {
  size_t n = strlen(lit);
  return n > 0 && len == n && n <= cap && memcmp(buf, lit, n) == 0;
}

/// Reads an identifier or `r#` raw identifier during lookahead. Stores up to
/// `cap` bytes in `buf` and saturates `*out_len` at `cap + 1` so `ident_eq`
/// never matches truncated names and cannot overflow.
static enum IdentKind scan_ident(TSLexer *lexer, size_t *budget, char *buf,
                                 size_t cap, size_t *out_len) {
  *out_len = 0;
  enum IdentKind kind = IDENT_PLAIN;
  if (lexer->eof(lexer) || !is_ident_start(lexer->lookahead)) return IDENT_NONE;
  if (lexer->lookahead == 'r') {
    if (!advance_bounded(lexer, budget)) return IDENT_NONE;
    if (!lexer->eof(lexer) && lexer->lookahead == '#') {
      if (!advance_bounded(lexer, budget)) return IDENT_NONE;
      if (lexer->eof(lexer) || !is_ident_start(lexer->lookahead)) {
        return IDENT_NONE;
      }
      kind = IDENT_RAW;
    } else {
      if (cap > 0) buf[0] = 'r';
      *out_len = 1;
    }
  }
  while (!lexer->eof(lexer) && is_ident_cont(lexer->lookahead)) {
    if (*out_len < cap) {
      buf[*out_len] = (char)lexer->lookahead;
      (*out_len)++;
    } else if (*out_len == cap) {
      (*out_len)++;
    }
    if (!advance_bounded(lexer, budget)) return IDENT_NONE;
  }
  return *out_len > 0 ? kind : IDENT_NONE;
}

static bool skip_char_literal(TSLexer *lexer, size_t *budget) {
  if (!advance_bounded(lexer, budget)) return false;
  while (!lexer->eof(lexer)) {
    if (lexer->lookahead == '\\') {
      if (!advance_bounded(lexer, budget)) return false;
      if (lexer->eof(lexer) || is_newline(lexer->lookahead)) return false;
      if (!advance_bounded(lexer, budget)) return false;
    } else if (lexer->lookahead == '\'') {
      return advance_bounded(lexer, budget);
    } else if (is_newline(lexer->lookahead)) {
      return false;
    } else {
      if (!advance_bounded(lexer, budget)) return false;
    }
  }
  return false;
}

static bool skip_balanced(TSLexer *lexer, size_t *budget, int32_t open,
                          size_t depth);

/// Skips `"..."` or (with `INTERP_ALLOW` only; `b"""` and `c"""` are rejected
/// per `bytes_scan_end` / `cstr_scan_end`) `"""..."""` starting at the opening
/// `"`. Handles `\` escapes and, with `INTERP_ALLOW`, skips `$$` and nested
/// `${...}` interpolation holes.
static bool skip_string_or_block_string(TSLexer *lexer, size_t *budget,
                                        size_t depth,
                                        enum StringInterp interp) {
  if (!advance_bounded(lexer, budget)) return false;
  bool is_block = false;
  if (!lexer->eof(lexer) && lexer->lookahead == '"') {
    if (!advance_bounded(lexer, budget)) return false;
    if (!lexer->eof(lexer) && lexer->lookahead == '"') {
      if (interp != INTERP_ALLOW) return false;
      if (!advance_bounded(lexer, budget)) return false;
      is_block = true;
    } else {
      return true;
    }
  }
  uint32_t quotes = 0;
  while (!lexer->eof(lexer)) {
    int32_t c = lexer->lookahead;
    if (c == '\\') {
      quotes = 0;
      if (!advance_bounded(lexer, budget)) return false;
      if (lexer->eof(lexer)) return false;
      if (!advance_bounded(lexer, budget)) return false;
    } else if (interp == INTERP_ALLOW && c == '$') {
      quotes = 0;
      if (!advance_bounded(lexer, budget)) return false;
      if (!lexer->eof(lexer) && lexer->lookahead == '$') {
        if (!advance_bounded(lexer, budget)) return false;
      } else if (!lexer->eof(lexer) && lexer->lookahead == '{') {
        if (!skip_balanced(lexer, budget, '{', depth + 1)) return false;
      }
    } else if (c == '"') {
      if (!advance_bounded(lexer, budget)) return false;
      if (!is_block) return true;
      quotes++;
      if (quotes == 3) return true;
    } else {
      quotes = 0;
      if (!advance_bounded(lexer, budget)) return false;
    }
  }
  return false;
}

/// Skips a balanced `(...)`, `[...]`, or `{...}` starting at `open`, ignoring
/// delimiters inside strings, raw strings, chars, and `//` line comments.
/// Used only for `$(...)` quote splices (and `${...}` inside their strings).
static bool skip_balanced(TSLexer *lexer, size_t *budget, int32_t open,
                          size_t depth) {
  if (depth >= MAX_NEST_DEPTH) return false;
  char stack[MAX_NEST_DEPTH];
  size_t sp = 1;
  stack[0] = (char)open;
  if (!advance_bounded(lexer, budget)) return false;
  while (!lexer->eof(lexer) && sp > 0) {
    int32_t c = lexer->lookahead;
    if (c == '/') {
      if (!advance_bounded(lexer, budget)) return false;
      if (!lexer->eof(lexer) && lexer->lookahead == '/') {
        while (!lexer->eof(lexer) && !is_newline(lexer->lookahead)) {
          if (!advance_bounded(lexer, budget)) return false;
        }
      }
    } else if (c == '"') {
      if (!skip_string_or_block_string(lexer, budget, depth + sp,
                                       INTERP_ALLOW)) {
        return false;
      }
    } else if (c == '\'') {
      if (!skip_char_literal(lexer, budget)) return false;
    } else if (c == 'r') {
      if (!advance_bounded(lexer, budget)) return false;
      enum RawStringResult r = scan_raw_string_after_r(lexer, budget);
      if (r == RAW_ERR) return false;
      if (r == RAW_NONE) {
        while (!lexer->eof(lexer) && is_ident_cont(lexer->lookahead)) {
          if (!advance_bounded(lexer, budget)) return false;
        }
      }
    } else if (c == 'b' || c == 'c') {
      if (!advance_bounded(lexer, budget)) return false;
      if (!lexer->eof(lexer) && lexer->lookahead == '"') {
        if (!skip_string_or_block_string(lexer, budget, depth + sp,
                                         INTERP_NONE)) {
          return false;
        }
      } else {
        while (!lexer->eof(lexer) && is_ident_cont(lexer->lookahead)) {
          if (!advance_bounded(lexer, budget)) return false;
        }
      }
    } else if (is_ident_start(c)) {
      while (!lexer->eof(lexer) && is_ident_cont(lexer->lookahead)) {
        if (!advance_bounded(lexer, budget)) return false;
      }
    } else if (c == '(' || c == '[' || c == '{') {
      if (depth + sp >= MAX_NEST_DEPTH) return false;
      stack[sp++] = (char)c;
      if (!advance_bounded(lexer, budget)) return false;
    } else if (c == ')' || c == ']' || c == '}') {
      char want = (c == ')') ? '(' : (c == ']') ? '[' : '{';
      if (stack[sp - 1] != want) return false;
      sp--;
      if (!advance_bounded(lexer, budget)) return false;
    } else {
      if (!advance_bounded(lexer, budget)) return false;
    }
  }
  return sp == 0;
}

/// Skips `{ a, b.c }` (`brace_list` in `from { ... }` / `fails { ... }`).
/// Rejects `=>` and `:` so `S { a: from { b => b } }` and struct literals stop
/// immediately.
static bool skip_brace_list(TSLexer *lexer, size_t *budget) {
  if (lexer->eof(lexer) || lexer->lookahead != '{') return false;
  if (!advance_bounded(lexer, budget)) return false;
  for (;;) {
    if (!skip_lookahead_trivia(lexer, budget, NULL)) return false;
    if (lexer->lookahead == '}') return advance_bounded(lexer, budget);
    char buf[8];
    size_t len = 0;
    if (scan_ident(lexer, budget, buf, sizeof(buf), &len) == IDENT_NONE) {
      return false;
    }
    for (;;) {
      if (!skip_lookahead_trivia(lexer, budget, NULL)) return false;
      if (lexer->lookahead != '.') break;
      if (!advance_bounded(lexer, budget)) return false;
      if (!skip_lookahead_trivia(lexer, budget, NULL)) return false;
      if (scan_ident(lexer, budget, buf, sizeof(buf), &len) == IDENT_NONE) {
        return false;
      }
    }
    if (lexer->lookahead == ',') {
      if (!advance_bounded(lexer, budget)) return false;
    }
  }
}

/// Returns true when the stream immediately after `{` looks like a candidate
/// `_block_header` (`=>`, `block_params =>`, or `(block_params?) -> R =>`),
/// modeled on `block_find_header_end` in `compiler/syntax/parse/closure.blood`.
/// Stops immediately on non-type tokens, non-`from`/`fails` `{`, strings,
/// chars, and digits outside `<...>` or post-`;` `[...]`; `grammar.js` owns
/// exact `_block_header` and `_type_nfa` validation.
static bool scan_closure_header(TSLexer *lexer) {
  size_t budget = MAX_LOOKAHEAD;
  if (!skip_lookahead_trivia(lexer, &budget, NULL)) return false;

  enum HeaderLead lead = LEAD_BODY;
  enum PrevToken prev = PREV_OTHER;
  char buf[8];
  size_t len = 0;

  if (lexer->lookahead == '=') {
    if (!advance_bounded(lexer, &budget)) return false;
    return !lexer->eof(lexer) && lexer->lookahead == '>';
  }
  if (lexer->lookahead == '(') {
    lead = LEAD_PAREN;
  } else {
    enum IdentKind kind = scan_ident(lexer, &budget, buf, sizeof(buf), &len);
    if (kind == IDENT_NONE) return false;
    if (kind == IDENT_PLAIN && (ident_eq(buf, sizeof(buf), len, "mut") ||
                                ident_eq(buf, sizeof(buf), len, "move"))) {
      if (!skip_lookahead_trivia(lexer, &budget, NULL)) return false;
      if (scan_ident(lexer, &budget, buf, sizeof(buf), &len) == IDENT_NONE) {
        return false;
      }
    }
    if (!skip_lookahead_trivia(lexer, &budget, NULL)) return false;
    int32_t sep = lexer->lookahead;
    if (sep == '=') {
      if (!advance_bounded(lexer, &budget)) return false;
      return !lexer->eof(lexer) && lexer->lookahead == '>';
    }
    if (sep != ',' && sep != ':') return false;
    if (!advance_bounded(lexer, &budget)) return false;
    if (sep == ':') {
      if (!lexer->eof(lexer) && lexer->lookahead == ':') return false;
      prev = PREV_PIPE_OPEN;
    }
  }

  // Tracks open `(`, `[` (flipped to `;` after the array-length semicolon), and
  // `<`. Outside `$(...)`, Blood types never contain unbalanced `<`/`>`.
  char stack[MAX_NEST_DEPTH];
  size_t sp = 0;
  uint32_t pipes = 0;

  for (;;) {
    bool saw_nl = false;
    if (!skip_lookahead_trivia(lexer, &budget, &saw_nl)) return false;
    if (saw_nl && prev == PREV_PIPE_OPEN_LINE) prev = PREV_OTHER;

    int32_t c = lexer->lookahead;
    if (c == '=') {
      if (!advance_bounded(lexer, &budget)) return false;
      if (lexer->eof(lexer) || lexer->lookahead != '>') return false;
      return sp == 0 && pipes == 0;
    }
    if (c == '{') {
      if (prev != PREV_BRACE_KW || !skip_brace_list(lexer, &budget)) {
        return false;
      }
      prev = PREV_OTHER;
    } else if (c == '$') {
      if (!advance_bounded(lexer, &budget)) return false;
      if (!skip_lookahead_trivia(lexer, &budget, NULL)) return false;
      if (lexer->lookahead == '(') {
        if (!skip_balanced(lexer, &budget, '(', sp)) return false;
      } else if (scan_ident(lexer, &budget, buf, sizeof(buf), &len) ==
                 IDENT_NONE) {
        return false;
      }
      prev = PREV_OTHER;
    } else if (c == '(' || c == '[' || c == '<') {
      if (sp >= MAX_NEST_DEPTH) return false;
      stack[sp++] = (char)c;
      if (!advance_bounded(lexer, &budget)) return false;
      prev = PREV_OTHER;
    } else if (c == ')' || c == ']' || c == '>') {
      if (sp == 0) return false;
      char top = stack[sp - 1];
      bool ok = (c == ')' && top == '(') ||
                (c == ']' && (top == '[' || top == ';')) ||
                (c == '>' && top == '<');
      if (!ok) return false;
      sp--;
      if (!advance_bounded(lexer, &budget)) return false;
      prev = PREV_OTHER;
      if (sp == 0 && lead == LEAD_PAREN) {
        if (!skip_lookahead_trivia(lexer, &budget, NULL)) return false;
        if (lexer->lookahead != '-') return false;
        if (!advance_bounded(lexer, &budget)) return false;
        if (lexer->eof(lexer) || lexer->lookahead != '>') return false;
        if (!advance_bounded(lexer, &budget)) return false;
        lead = LEAD_BODY;
        prev = PREV_PIPE_OPEN;
      }
    } else if (c == ';') {
      if (sp == 0 || stack[sp - 1] != '[') return false;
      stack[sp - 1] = ';';
      if (!advance_bounded(lexer, &budget)) return false;
      prev = PREV_OTHER;
    } else if (c == '|') {
      if (!advance_bounded(lexer, &budget)) return false;
      if (!lexer->eof(lexer) && lexer->lookahead == '|') {
        // `||` is a single zero-argument pipe-closure type atom.
        if (!advance_bounded(lexer, &budget)) return false;
      } else if (sp == 0) {
        if (prev == PREV_PIPE_OPEN || prev == PREV_PIPE_OPEN_LINE) {
          if (pipes >= MAX_NEST_DEPTH) return false;
          pipes++;
        } else if (pipes > 0) {
          pipes--;
        } else {
          return false;
        }
      }
      prev = PREV_OTHER;
    } else if (c == '-') {
      if (!advance_bounded(lexer, &budget)) return false;
      if (lexer->eof(lexer) || lexer->lookahead != '>') return false;
      if (!advance_bounded(lexer, &budget)) return false;
      prev = (sp == 0) ? PREV_PIPE_OPEN : PREV_OTHER;
    } else if (c == ':') {
      if (!advance_bounded(lexer, &budget)) return false;
      if (!lexer->eof(lexer) && lexer->lookahead == ':') return false;
      prev = (sp == 0) ? PREV_PIPE_OPEN : PREV_OTHER;
    } else if (c == '.') {
      if (!advance_bounded(lexer, &budget)) return false;
      if (!lexer->eof(lexer) && lexer->lookahead == '.') return false;
      prev = PREV_DOT;
    } else if (c == ',') {
      if (!advance_bounded(lexer, &budget)) return false;
      prev = PREV_OTHER;
    } else if (is_digit(c)) {
      if (sp == 0 || (stack[sp - 1] != '<' && stack[sp - 1] != ';')) {
        return false;
      }
      while (!lexer->eof(lexer) && is_ident_cont(lexer->lookahead)) {
        if (!advance_bounded(lexer, &budget)) return false;
      }
      prev = PREV_OTHER;
    } else if (is_ident_start(c)) {
      enum IdentKind kind = scan_ident(lexer, &budget, buf, sizeof(buf), &len);
      if (kind == IDENT_NONE) return false;
      enum PrevToken next = PREV_OTHER;
      if (kind == IDENT_PLAIN && prev != PREV_DOT &&
          (ident_eq(buf, sizeof(buf), len, "from") ||
           ident_eq(buf, sizeof(buf), len, "fails"))) {
        next = PREV_BRACE_KW;
      } else if (kind == IDENT_PLAIN && prev != PREV_DOT && sp == 0) {
        if (ident_eq(buf, sizeof(buf), len, "mut") ||
            ident_eq(buf, sizeof(buf), len, "move")) {
          next = PREV_PIPE_OPEN;
        } else if (ident_eq(buf, sizeof(buf), len, "view")) {
          next = PREV_PIPE_OPEN_LINE;
        }
      }
      prev = next;
    } else {
      return false;
    }
  }
}

bool tree_sitter_blood_external_scanner_scan(void *payload, TSLexer *lexer,
                                             const bool *valid_symbols) {
  (void)payload;
  if (valid_symbols[ERROR_SENTINEL]) return false;

  if (valid_symbols[STRING_CONTENT]) {
    if (lexer->eof(lexer) || is_string_stop(lexer->lookahead)) return false;
    lexer->advance(lexer, false);
    while (!lexer->eof(lexer) && !is_string_stop(lexer->lookahead)) {
      lexer->advance(lexer, false);
    }
    lexer->mark_end(lexer);
    lexer->result_symbol = STRING_CONTENT;
    return true;
  }

  if (!valid_symbols[RAW_STRING] && !valid_symbols[NO_NL_LBRACKET] &&
      !valid_symbols[NO_NL_LPAREN] && !valid_symbols[NO_NL_CLOSURE_LBRACE] &&
      !valid_symbols[MEMBER_DOT] && !valid_symbols[VIEW_EOL] &&
      !valid_symbols[APPLIED_END] && !valid_symbols[APPLIED_LBRACE] &&
      !valid_symbols[TYPE_ARG_NL]) {
    return false;
  }

  if (valid_symbols[APPLIED_END] || valid_symbols[APPLIED_LBRACE] ||
      valid_symbols[TYPE_ARG_NL]) {
    lexer->mark_end(lexer);
  }

  bool saw_newline = false;
  bool saw_hspace = false;
  while (!lexer->eof(lexer)) {
    if (is_newline(lexer->lookahead)) {
      saw_newline = true;
      lexer->advance(lexer, true);
    } else if (is_hspace(lexer->lookahead)) {
      saw_hspace = true;
      lexer->advance(lexer, true);
    } else {
      break;
    }
  }
  if (lexer->eof(lexer)) {
    if (valid_symbols[APPLIED_END]) {
      lexer->result_symbol = APPLIED_END;
      return true;
    }
    return false;
  }

  if (valid_symbols[APPLIED_END]) {
    int32_t c = lexer->lookahead;
    if (c == '/') {
      lexer->advance(lexer, false);
      if (!lexer->eof(lexer) && lexer->lookahead == '/') return false;
      if (saw_newline) {
        lexer->result_symbol = APPLIED_END;
        return true;
      }
      return false;
    }
    if (c == ')' || c == ']' || c == '}' || c == ',' || c == ';') {
      lexer->result_symbol = APPLIED_END;
      return true;
    }
    if (saw_newline) {
      if (c == '.') {
        lexer->advance(lexer, false);
        if (!lexer->eof(lexer) && lexer->lookahead == '.') {
          lexer->result_symbol = APPLIED_END;
          return true;
        }
        bool can_member_dot =
            valid_symbols[MEMBER_DOT] && !valid_symbols[NO_MEMBER_DOT];
        if (!can_member_dot) {
          lexer->result_symbol = APPLIED_END;
          return true;
        }
        int32_t next = lexer->eof(lexer) ? 0 : lexer->lookahead;
        if ((next >= 'A' && next <= 'Z') || next == '{') {
          lexer->result_symbol = APPLIED_END;
          return true;
        }
        lexer->mark_end(lexer);
        if (is_hspace(next) || is_newline(next) || next == '/') {
          next = peek_next_token_char(lexer, NULL, NULL);
          if ((next >= 'A' && next <= 'Z') || next == '{') return false;
        }
        lexer->result_symbol = MEMBER_DOT;
        return true;
      }
      // Checked before VIEW_EOL and RAW_STRING so a next-line `v...` or `r...`
      // does not return false early; the next lex step scans that token.
      lexer->result_symbol = APPLIED_END;
      return true;
    }
  }

  if (valid_symbols[APPLIED_LBRACE] && !saw_newline &&
      lexer->lookahead == '{') {
    lexer->result_symbol = APPLIED_LBRACE;
    return true;
  }

  if (valid_symbols[TYPE_ARG_NL] && saw_newline) {
    int32_t c = lexer->lookahead;
    if (c == 'f') {
      size_t budget = MAX_LOOKAHEAD;
      char buf[8];
      size_t len = 0;
      enum IdentKind kind = scan_ident(lexer, &budget, buf, sizeof(buf), &len);
      if (kind == IDENT_PLAIN && ident_eq(buf, sizeof(buf), len, "from")) {
        if (peek_next_token_char(lexer, &budget, NULL) == '{') return false;
      } else if (kind == IDENT_PLAIN &&
                 ident_eq(buf, sizeof(buf), len, "fails")) {
        bool after_nl = false;
        int32_t next = peek_next_token_char(lexer, &budget, &after_nl);
        if (next == '{' || (!after_nl && is_ident_start(next))) return false;
      }
      lexer->result_symbol = TYPE_ARG_NL;
      return true;
    }
    if (is_ident_start(c) || is_digit(c) || c == '(' || c == '[' ||
        c == '|' || c == '$') {
      lexer->result_symbol = TYPE_ARG_NL;
      return true;
    }
  }

  if (valid_symbols[VIEW_EOL] && lexer->lookahead == 'v') {
    for (const char *p = "view"; *p != '\0'; p++) {
      if (lexer->eof(lexer) || lexer->lookahead != *p) return false;
      lexer->advance(lexer, false);
    }
    if (!lexer->eof(lexer) && is_ident_cont(lexer->lookahead)) return false;
    lexer->mark_end(lexer);
    while (!lexer->eof(lexer) && is_hspace(lexer->lookahead)) lexer->advance(lexer, false);
    if (lexer->eof(lexer)) return false;
    bool eol = is_newline(lexer->lookahead);
    if (!eol && lexer->lookahead == '/') {
      lexer->advance(lexer, false);
      eol = !lexer->eof(lexer) && lexer->lookahead == '/';
    }
    if (eol) lexer->result_symbol = VIEW_EOL;
    return eol;
  }

  if (valid_symbols[RAW_STRING] && lexer->lookahead == 'r') {
    lexer->advance(lexer, false);
    if (scan_raw_string_after_r(lexer, NULL) != RAW_OK) return false;
    lexer->mark_end(lexer);
    lexer->result_symbol = RAW_STRING;
    return true;
  }

  if (valid_symbols[NO_NL_LBRACKET] && !valid_symbols[NO_POSTFIX_OPEN] &&
      !saw_newline && lexer->lookahead == '[') {
    lexer->advance(lexer, false);
    lexer->mark_end(lexer);
    lexer->result_symbol = NO_NL_LBRACKET;
    return true;
  }

  if (valid_symbols[NO_NL_LPAREN] && !valid_symbols[NO_POSTFIX_OPEN] &&
      !saw_newline && lexer->lookahead == '(') {
    lexer->advance(lexer, false);
    lexer->mark_end(lexer);
    lexer->result_symbol = NO_NL_LPAREN;
    return true;
  }

  if (valid_symbols[NO_NL_CLOSURE_LBRACE] && !valid_symbols[NO_POSTFIX_BRACE] &&
      !saw_newline && lexer->lookahead == '{') {
    lexer->advance(lexer, false);
    lexer->mark_end(lexer);
    if (scan_closure_header(lexer)) {
      lexer->result_symbol = NO_NL_CLOSURE_LBRACE;
      return true;
    }
    return false;
  }

  if (valid_symbols[MEMBER_DOT] && !valid_symbols[NO_MEMBER_DOT] &&
      !(valid_symbols[NO_DETACHED_DOT] && !saw_newline && saw_hspace) &&
      lexer->lookahead == '.') {
    lexer->advance(lexer, false);
    lexer->mark_end(lexer);
    if (!lexer->eof(lexer) && lexer->lookahead == '.') return false;
    if (saw_newline) {
      int32_t c = peek_next_token_char(lexer, NULL, NULL);
      if ((c >= 'A' && c <= 'Z') || c == '{') return false;
    }
    lexer->result_symbol = MEMBER_DOT;
    return true;
  }

  return false;
}
