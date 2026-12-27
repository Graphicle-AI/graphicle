#include <assert.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include "tree_sitter/parser.h"
#include <wctype.h>

#define MAX(a, b) ((a) > (b) ? (a) : (b))
#define MAX_HCL_STACK 4096
#define MAX_HCL_STRING 4096

#define VEC_POP(vec)                                                           \
    do {                                                                       \
        if ((vec).len > 0) {                                                   \
            STRING_FREE(VEC_BACK((vec)).heredoc_identifier);                   \
            (vec).len--;                                                       \
        }                                                                      \
    } while (0)

#define VEC_BACK(vec) ((vec).data[(vec).len - 1])

#define VEC_FREE(vec)                                                          \
    do {                                                                       \
        if ((vec).data != NULL)                                                \
            free((vec).data);                                                  \
        (vec).data = NULL;                                                     \
        (vec).len = 0;                                                         \
        (vec).cap = 0;                                                         \
    } while (0)

#define VEC_CLEAR(vec)                                                         \
    do {                                                                       \
        for (uint32_t i = 0; i < (vec).len; i++) {                             \
            STRING_FREE((vec).data[i].heredoc_identifier);                     \
        }                                                                      \
        (vec).len = 0;                                                         \
    } while (0)

#define STRING_FREE(vec)                                                       \
    do {                                                                       \
        if ((vec).data != NULL)                                                \
            free((vec).data);                                                  \
        (vec).data = NULL;                                                     \
        (vec).len = 0;                                                         \
        (vec).cap = 0;                                                         \
    } while (0)

enum TokenType {
    QUOTED_TEMPLATE_START,
    QUOTED_TEMPLATE_END,
    TEMPLATE_LITERAL_CHUNK,
    TEMPLATE_INTERPOLATION_START,
    TEMPLATE_INTERPOLATION_END,
    TEMPLATE_DIRECTIVE_START,
    TEMPLATE_DIRECTIVE_END,
    HEREDOC_IDENTIFIER,
};

typedef enum ContextType {
    TEMPLATE_INTERPOLATION,
    TEMPLATE_DIRECTIVE,
    QUOTED_TEMPLATE,
    HEREDOC_TEMPLATE,
} ContextType;

typedef struct {
    uint32_t cap;
    uint32_t len;
    char *data;
} String;

static String string_new() {
    char *data = calloc(1, sizeof(char) * 17);
    if (data == NULL) {
        return (String){.cap = 0, .len = 0, .data = NULL};
    }
    return (String){.cap = 16, .len = 0, .data = data};
}

typedef struct {
    ContextType type;

    // valid if type == HEREDOC_TEMPLATE
    String heredoc_identifier;
} Context;

typedef struct {
    uint32_t len;
    uint32_t cap;
    Context *data;
} context_vec;

static inline bool string_resize(String *vec, uint32_t new_cap) {
    if (new_cap > MAX_HCL_STRING || (size_t)(new_cap + 1) > SIZE_MAX / sizeof(char)) {
        return false;
    }
    char *tmp = realloc(vec->data, (size_t)(new_cap + 1) * sizeof(char));
    if (tmp == NULL) {
        return false;
    }
    vec->data = tmp;
    if (new_cap >= vec->len) {
        memset(vec->data + vec->len, 0, ((size_t)(new_cap + 1) - vec->len) * sizeof(char));
    }
    vec->cap = new_cap;
    return true;
}

static inline bool string_grow(String *vec, uint32_t cap) {
    return vec->cap < cap ? string_resize(vec, cap) : (vec->data != NULL);
}

static inline bool string_push(String *vec, char el) {
    if (vec->data == NULL || vec->cap == vec->len) {
        uint32_t next = vec->len == 0 ? 16 : vec->len * 2;
        if (next > MAX_HCL_STRING) {
            next = MAX_HCL_STRING;
        }
        if (vec->len >= next || !string_resize(vec, next)) {
            return false;
        }
    }
    vec->data[vec->len++] = el;
    return true;
}

static inline bool vec_resize(context_vec *vec, uint32_t new_cap) {
    if (new_cap > MAX_HCL_STACK || (size_t)new_cap > SIZE_MAX / sizeof(Context)) {
        return false;
    }
    Context *tmp = realloc(vec->data, (size_t)new_cap * sizeof(Context));
    if (tmp == NULL) {
        return false;
    }
    vec->data = tmp;
    vec->cap = new_cap;
    return true;
}

static inline bool vec_push(context_vec *vec, Context el) {
    if (vec->cap == vec->len) {
        uint32_t next = vec->len == 0 ? 16 : vec->len * 2;
        if (next > MAX_HCL_STACK) {
            next = MAX_HCL_STACK;
        }
        if (vec->len >= next || !vec_resize(vec, next)) {
            return false;
        }
    }
    vec->data[vec->len++] = el;
    return true;
}

#define STRING_GROW(vec, _cap) string_grow(&(vec), (_cap))
#define STRING_PUSH(vec, el) string_push(&(vec), (el))
#define VEC_PUSH(vec, el) vec_push(&(vec), (el))

typedef struct {
    context_vec context_stack;
} Scanner;

static inline void advance(TSLexer *lexer) { lexer->advance(lexer, false); }

static inline void skip(TSLexer *lexer) { lexer->advance(lexer, true); }

static unsigned serialize(Scanner *scanner, char *buf) {
    unsigned size = 0;

    if (scanner->context_stack.len > CHAR_MAX) {
        return 0;
    }

    memcpy(&buf[size], &(scanner->context_stack.len), sizeof(uint32_t));
    size += sizeof(uint32_t);
    for (uint32_t i = 0; i < scanner->context_stack.len; i++) {
        Context *context = &scanner->context_stack.data[i];
        if (size + sizeof(ContextType) + sizeof(uint32_t) + context->heredoc_identifier.len >= TREE_SITTER_SERIALIZATION_BUFFER_SIZE) {
            return 0;
        }
        if (context->heredoc_identifier.len > CHAR_MAX) {
            return 0;
        }
        if (context->heredoc_identifier.len > 0 && context->heredoc_identifier.data == NULL) {
            return 0;
        }
        memcpy(&buf[size], &(context->type), sizeof(ContextType));
        size += sizeof(ContextType);
        memcpy(&buf[size], &(context->heredoc_identifier.len), sizeof(uint32_t));
        size += sizeof(uint32_t);
        if (context->heredoc_identifier.len > 0 && context->heredoc_identifier.data != NULL) {
            memcpy(&buf[size], context->heredoc_identifier.data, context->heredoc_identifier.len);
            size += context->heredoc_identifier.len;
        }
    }
    return size;
}

static void deserialize(Scanner *scanner, const char *buffer, unsigned length) {
    if (scanner == NULL) {
        return;
    }
    VEC_CLEAR(scanner->context_stack);

    if (length == 0 || buffer == NULL || length < sizeof(uint32_t)) {
        return;
    }

    unsigned size = 0;
    uint32_t context_stack_size;
    memcpy(&context_stack_size, &buffer[size], sizeof(uint32_t));
    size += sizeof(uint32_t);
    if (context_stack_size > CHAR_MAX) {
        return;
    }
    for (uint32_t j = 0; j < context_stack_size; j++) {
        if (length - size < sizeof(ContextType) + sizeof(uint32_t)) {
            VEC_CLEAR(scanner->context_stack);
            return;
        }
        Context ctx;
        ctx.heredoc_identifier = string_new();

        memcpy(&(ctx.type), &buffer[size], sizeof(ContextType));
        size += sizeof(ContextType);

        uint32_t heredoc_identifier_size;
        memcpy(&heredoc_identifier_size, &buffer[size], sizeof(uint32_t));
        size += sizeof(uint32_t);
        if (heredoc_identifier_size > CHAR_MAX || heredoc_identifier_size > length - size) {
            STRING_FREE(ctx.heredoc_identifier);
            VEC_CLEAR(scanner->context_stack);
            return;
        }
        if (heredoc_identifier_size > 0) {
          if (!STRING_GROW(ctx.heredoc_identifier, heredoc_identifier_size)) {
              STRING_FREE(ctx.heredoc_identifier);
              VEC_CLEAR(scanner->context_stack);
              return;
          }
          memcpy(ctx.heredoc_identifier.data, buffer + size, heredoc_identifier_size);
          ctx.heredoc_identifier.len = heredoc_identifier_size;
          size += heredoc_identifier_size;
        }
        if (!VEC_PUSH(scanner->context_stack, ctx)) {
            STRING_FREE(ctx.heredoc_identifier);
            VEC_CLEAR(scanner->context_stack);
            return;
        }
    }
    if (size != length) {
        VEC_CLEAR(scanner->context_stack);
    }
}

static inline bool accept_inplace(TSLexer *lexer, enum TokenType token) {
    lexer->result_symbol = token;
    return true;
}

static inline bool accept_and_advance(TSLexer *lexer, enum TokenType token) {
    advance(lexer);
    return accept_inplace(lexer, token);
}

static inline bool consume_wxdigit(TSLexer *lexer) {
    advance(lexer);
    return iswxdigit(lexer->lookahead);
}

static inline bool skip_comment(TSLexer *lexer) {
    while (iswspace(lexer->lookahead)) {
        skip(lexer);
    }
    if (lexer->lookahead != '#') {
        return false;
    }
    skip(lexer);
    while (lexer->lookahead != '\n') {
        skip(lexer);
        if (lexer->eof(lexer)) {
            return false;
        }
    }
    return true;
}

static inline bool in_context_type(Scanner *scanner, enum ContextType type) {
    if (scanner->context_stack.len == 0) {
        return false;
    }
    return VEC_BACK(scanner->context_stack).type == type;
}

static inline bool in_quoted_context(Scanner *scanner) { return in_context_type(scanner, QUOTED_TEMPLATE); }

static inline bool in_heredoc_context(Scanner *scanner) { return in_context_type(scanner, HEREDOC_TEMPLATE); }

static inline bool in_template_context(Scanner *scanner) {
    return in_quoted_context(scanner) || in_heredoc_context(scanner);
}

static inline bool in_interpolation_context(Scanner *scanner) {
    return in_context_type(scanner, TEMPLATE_INTERPOLATION);
}

static inline bool in_directive_context(Scanner *scanner) { return in_context_type(scanner, TEMPLATE_DIRECTIVE); }

static bool scan(Scanner *scanner, TSLexer *lexer, const bool *valid_symbols) {
    bool has_leading_whitespace_with_newline = false;
    while (iswspace(lexer->lookahead)) {
        if (lexer->lookahead == '\n') {
            has_leading_whitespace_with_newline = true;
        }
        skip(lexer);
    }
    if (lexer->lookahead == '\0') {
        return false;
    }
    // manage quoted context
    if (valid_symbols[QUOTED_TEMPLATE_START] && !in_quoted_context(scanner) && lexer->lookahead == '"') {
        Context ctx;
        ctx.type = QUOTED_TEMPLATE;
        ctx.heredoc_identifier = string_new();
        if (!VEC_PUSH(scanner->context_stack, ctx)) {
            STRING_FREE(ctx.heredoc_identifier);
            return false;
        }
        return accept_and_advance(lexer, QUOTED_TEMPLATE_START);
    }
    if (valid_symbols[QUOTED_TEMPLATE_END] && in_quoted_context(scanner) && lexer->lookahead == '"') {
        VEC_POP(scanner->context_stack);
        return accept_and_advance(lexer, QUOTED_TEMPLATE_END);
    }

    // manage template interpolations
    if (valid_symbols[TEMPLATE_INTERPOLATION_START] && valid_symbols[TEMPLATE_LITERAL_CHUNK] &&
        !in_interpolation_context(scanner) && lexer->lookahead == '$') {
        advance(lexer);
        if (lexer->lookahead == '{') {
            Context ctx;
            ctx.type = TEMPLATE_INTERPOLATION;
            ctx.heredoc_identifier = string_new();
            if (!VEC_PUSH(scanner->context_stack, ctx)) {
                STRING_FREE(ctx.heredoc_identifier);
                return false;
            }
            return accept_and_advance(lexer, TEMPLATE_INTERPOLATION_START);
        }
        // try to scan escape sequence
        if (lexer->lookahead == '$') {
            advance(lexer);
            if (lexer->lookahead == '{') {
                // $${
                return accept_and_advance(lexer, TEMPLATE_LITERAL_CHUNK);
            }
        }
        return accept_inplace(lexer, TEMPLATE_LITERAL_CHUNK);
    }
    if (valid_symbols[TEMPLATE_INTERPOLATION_END] && in_interpolation_context(scanner) && lexer->lookahead == '}') {
        VEC_POP(scanner->context_stack);
        return accept_and_advance(lexer, TEMPLATE_INTERPOLATION_END);
    }

    // manage template directives
    if (valid_symbols[TEMPLATE_DIRECTIVE_START] && valid_symbols[TEMPLATE_LITERAL_CHUNK] &&
        !in_directive_context(scanner) && lexer->lookahead == '%') {
        advance(lexer);
        if (lexer->lookahead == '{') {
            Context ctx;
            ctx.type = TEMPLATE_DIRECTIVE;
            ctx.heredoc_identifier = string_new();
            if (!VEC_PUSH(scanner->context_stack, ctx)) {
                STRING_FREE(ctx.heredoc_identifier);
                return false;
            }
            return accept_and_advance(lexer, TEMPLATE_DIRECTIVE_START);
        }
        // try to scan escape sequence
        if (lexer->lookahead == '%') {
            advance(lexer);
            if (lexer->lookahead == '{') {
                // $${
                return accept_and_advance(lexer, TEMPLATE_LITERAL_CHUNK);
            }
        }
        return accept_inplace(lexer, TEMPLATE_LITERAL_CHUNK);
    }
    if (valid_symbols[TEMPLATE_DIRECTIVE_END] && in_directive_context(scanner) && lexer->lookahead == '}') {
        VEC_POP(scanner->context_stack);
        return accept_and_advance(lexer, TEMPLATE_DIRECTIVE_END);
    }

    // manage heredoc context
    if (valid_symbols[HEREDOC_IDENTIFIER] && !in_heredoc_context(scanner)) {
        String identifier = string_new();
        // TODO: check that this is a valid identifier
        while ((iswalnum(lexer->lookahead) || lexer->lookahead == '_' || lexer->lookahead == '-') && !lexer->eof(lexer)) {
            if (!STRING_PUSH(identifier, (char)lexer->lookahead)) {
                STRING_FREE(identifier);
                return false;
            }
            advance(lexer);
        }
        Context ctx;
        ctx.type = HEREDOC_TEMPLATE;
        ctx.heredoc_identifier = identifier;
        if (!VEC_PUSH(scanner->context_stack, ctx)) {
            STRING_FREE(ctx.heredoc_identifier);
            return false;
        }
        return accept_inplace(lexer, HEREDOC_IDENTIFIER);
    }
    if (valid_symbols[HEREDOC_IDENTIFIER] && in_heredoc_context(scanner) && has_leading_whitespace_with_newline) {
        String expected_identifier = VEC_BACK(scanner->context_stack).heredoc_identifier;

        for (size_t i = 0; i < expected_identifier.len; i++) {
            if (lexer->lookahead == expected_identifier.data[i]) {
                advance(lexer);
            } else {
                return accept_inplace(lexer, TEMPLATE_LITERAL_CHUNK);
            }
        }
        // check if the identifier is on a line of its own
        lexer->mark_end(lexer);
        while (iswspace(lexer->lookahead) && lexer->lookahead != '\n') {
            advance(lexer);
        }
        if (lexer->lookahead == '\n') {
            VEC_POP(scanner->context_stack);
            return accept_inplace(lexer, HEREDOC_IDENTIFIER);
        }
        advance(lexer);
        lexer->mark_end(lexer);
        return accept_inplace(lexer, TEMPLATE_LITERAL_CHUNK);
    }
    // manage template literal chunks

    // handle template literal chunks in quoted contexts
    //
    // they may not contain newlines and may contain escape sequences
    if (valid_symbols[TEMPLATE_LITERAL_CHUNK] && in_quoted_context(scanner)) {
        switch (lexer->lookahead) {
            case '\\':
                advance(lexer);
                switch (lexer->lookahead) {
                    case '"':
                    case 'n':
                    case 'r':
                    case 't':
                    case '\\':
                        return accept_and_advance(lexer, TEMPLATE_LITERAL_CHUNK);
                    case 'u':
                        for (int i = 0; i < 4; i++) {
                            if (!consume_wxdigit(lexer)) {
                                return false;
                            }
                        }
                        return accept_and_advance(lexer, TEMPLATE_LITERAL_CHUNK);
                    case 'U':
                        for (int i = 0; i < 8; i++) {
                            if (!consume_wxdigit(lexer)) {
                                return false;
                            }
                        }
                        return accept_and_advance(lexer, TEMPLATE_LITERAL_CHUNK);
                    default:
                        return false;
                }
        }
    }

    // handle all other quoted template or string literal characters
    if (valid_symbols[TEMPLATE_LITERAL_CHUNK] && in_template_context(scanner)) {
        return accept_and_advance(lexer, TEMPLATE_LITERAL_CHUNK);
    }

    // probably not handled by the external scanner
    return false;
}

void *tree_sitter_hcl_external_scanner_create() {
    Scanner *scanner = calloc(1, sizeof(Scanner));
    return scanner;
}

unsigned tree_sitter_hcl_external_scanner_serialize(void *payload, char *buffer) {
    Scanner *scanner = (Scanner *)payload;
    if (scanner == NULL) {
        return 0;
    }
    return serialize(scanner, buffer);
}

void tree_sitter_hcl_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
    Scanner *scanner = (Scanner *)payload;
    if (scanner == NULL) {
        return;
    }
    deserialize(scanner, buffer, length);
}

bool tree_sitter_hcl_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
    Scanner *scanner = (Scanner *)payload;
    if (scanner == NULL) {
        return false;
    }
    return scan(scanner, lexer, valid_symbols);
}

void tree_sitter_hcl_external_scanner_destroy(void *payload) {
    Scanner *scanner = (Scanner *)payload;
    if (scanner == NULL) {
        return;
    }
    for (uint32_t i = 0; i < scanner->context_stack.len; i++) {
        STRING_FREE(scanner->context_stack.data[i].heredoc_identifier);
    }
    VEC_FREE(scanner->context_stack);
    free(scanner);
}
