#include "tree_sitter/parser.h"
#include <stdlib.h>
#include <string.h>
#include <wctype.h>

enum TokenType {
  DOLLAR_QUOTED_STRING_START_TAG,
  DOLLAR_QUOTED_STRING_END_TAG,
  DOLLAR_QUOTED_STRING
};

#define INITIAL_TAG_SIZE 64
#define MAX_TAG_SIZE (64 * 1024)
#define EOF_FAIL_BUDGET 16

typedef struct LexerState {
  char* start_tag;
  // Tags that ran to the end of the file unclosed: [0] the others, [1] those
  // that begin with a digit. `$1,$2` reads as the tag `$1,$`, so numbered
  // parameters must not use up the budget of real tags.
  unsigned eof_fail_count[2];
} LexerState;

void *tree_sitter_sql_external_scanner_create() {
  LexerState *state = calloc(1, sizeof(LexerState));
  return state;
}

void tree_sitter_sql_external_scanner_destroy(void *payload) {
  LexerState *state = (LexerState*)payload;
  if (state == NULL) {
    return;
  }
  if (state->start_tag != NULL) {
    free(state->start_tag);
    state->start_tag = NULL;
  }
  free(payload);
}

static char* add_char(char* text, size_t* text_size, char c, size_t index) {
  if (index + 1 >= MAX_TAG_SIZE) {
    free(text);
    *text_size = 0;
    return NULL;
  }

  if (text == NULL) {
    text = malloc(INITIAL_TAG_SIZE);
    if (text == NULL) {
      *text_size = 0;
      return NULL;
    }
    *text_size = INITIAL_TAG_SIZE;
  }

  if (index + 1 >= *text_size) {
    size_t new_size = *text_size * 2;
    if (new_size > MAX_TAG_SIZE) {
      new_size = MAX_TAG_SIZE;
    }
    if (index + 1 >= new_size) {
      free(text);
      *text_size = 0;
      return NULL;
    }
    char* tmp = realloc(text, new_size);
    if (tmp == NULL) {
      free(text);
      *text_size = 0;
      return NULL;
    }
    text = tmp;
    *text_size = new_size;
  }

  text[index] = c;
  text[index + 1] = '\0';
  return text;
}

static char* scan_dollar_string_tag(TSLexer *lexer) {
  char* tag = NULL;
  size_t index = 0;
  size_t text_size = 0;
  if (lexer->lookahead == '$') {
    tag = add_char(tag, &text_size, '$', index);
    if (tag == NULL) {
      return NULL;
    }
    lexer->advance(lexer, false);
  } else {
    return NULL;
  }

  while (lexer->lookahead != '$' && lexer->lookahead != '\0' && !iswspace(lexer->lookahead) && !lexer->eof(lexer)) {
    tag = add_char(tag, &text_size, (char)lexer->lookahead, ++index);
    if (tag == NULL) {
      return NULL;
    }
    lexer->advance(lexer, false);
  }

  if (lexer->lookahead == '$') {
    tag = add_char(tag, &text_size, '$', ++index);
    if (tag == NULL) {
      return NULL;
    }
    lexer->advance(lexer, false);
    return tag;
  } else {
    free(tag);
    return NULL;
  }
}

bool tree_sitter_sql_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
  LexerState *state = (LexerState*)payload;
  if (state == NULL) {
    return false;
  }
  if (valid_symbols[DOLLAR_QUOTED_STRING_START_TAG] && state->start_tag == NULL) {
    while (iswspace(lexer->lookahead) && !lexer->eof(lexer)) lexer->advance(lexer, true);

    char* start_tag = scan_dollar_string_tag(lexer);
    if (start_tag == NULL) {
      return false;
    }
    if (state->start_tag != NULL) {
      free(state->start_tag);
      state->start_tag = NULL;
    }
    state->start_tag = start_tag;
    lexer->result_symbol = DOLLAR_QUOTED_STRING_START_TAG;
    return true;
  }

  if (valid_symbols[DOLLAR_QUOTED_STRING_END_TAG] && state->start_tag != NULL) {
    while (iswspace(lexer->lookahead) && !lexer->eof(lexer)) lexer->advance(lexer, true);

    char* end_tag = scan_dollar_string_tag(lexer);
    if (end_tag != NULL && strcmp(end_tag, state->start_tag) == 0) {
      free(state->start_tag);
      state->start_tag = NULL;
      lexer->result_symbol = DOLLAR_QUOTED_STRING_END_TAG;
      free(end_tag);
      return true;
    }
    if (end_tag != NULL) {
      free(end_tag);
    }
    return false;
  }

  if (valid_symbols[DOLLAR_QUOTED_STRING]) {
    lexer->mark_end(lexer);
    while (iswspace(lexer->lookahead) && !lexer->eof(lexer)) lexer->advance(lexer, true);

    char* start_tag = scan_dollar_string_tag(lexer);
    if (start_tag == NULL) {
      return false;
    }

    if (state->start_tag != NULL && strcmp(state->start_tag, start_tag) == 0) {
      free(start_tag);
      return false;
    }

    unsigned* eof_fail_count = &state->eof_fail_count[start_tag[1] >= '0' && start_tag[1] <= '9'];
    if (*eof_fail_count >= EOF_FAIL_BUDGET) {
      free(start_tag);
      return false;
    }

    char* end_tag = NULL;
    while (true) {
      if (lexer->eof(lexer)) {
        free(start_tag);
        free(end_tag);
        (*eof_fail_count)++;
        return false;
      }

      end_tag = scan_dollar_string_tag(lexer);
      if (end_tag == NULL) {
        lexer->advance(lexer, false);
        continue;
      }

      if (strcmp(end_tag, start_tag) == 0) {
        free(start_tag);
        free(end_tag);
        *eof_fail_count = 0;
        lexer->mark_end(lexer);
        lexer->result_symbol = DOLLAR_QUOTED_STRING;
        return true;
      }

      free(end_tag);
      end_tag = NULL;
    }
  }

  return false;
}

unsigned tree_sitter_sql_external_scanner_serialize(void *payload, char *buffer) {
  LexerState *state = (LexerState *)payload;
  if (state == NULL || state->start_tag == NULL) {
    return 0;
  }
  // + 1 for the '\0'
  size_t tag_length = strlen(state->start_tag) + 1;
  if (tag_length >= TREE_SITTER_SERIALIZATION_BUFFER_SIZE) {
    return 0;
  }

  memcpy(buffer, state->start_tag, tag_length);
  return (unsigned)tag_length;
}

void tree_sitter_sql_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
  LexerState *state = (LexerState *)payload;
  if (state == NULL) {
    return;
  }
  if (state->start_tag != NULL) {
    free(state->start_tag);
    state->start_tag = NULL;
  }
  // A length of 1 can't exist.
  if (length > 1 && length <= TREE_SITTER_SERIALIZATION_BUFFER_SIZE && buffer != NULL && buffer[length - 1] == '\0') {
    state->start_tag = malloc(length);
    if (state->start_tag != NULL) {
      memcpy(state->start_tag, buffer, length);
    }
  }
}
