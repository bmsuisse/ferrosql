/* C interface of ferrosql, a SQL parser and transpiler.
 *
 * Every function takes a request, a NUL terminated UTF-8 JSON object, and returns a response of the
 * same kind, which the caller frees with ferrosql_free (not with free):
 *
 *   {"ok": <result>}
 *   {"error": {"kind": "...", "message": "...", "line": 1, "col": 2, "errors": [...]}}
 *
 * kind is parse, tokenize, unsupported, value, other, request (null, bad JSON or an unknown field)
 * or panic; line, col and errors come with parse only. A dialect left out is the base dialect.
 * The functions are thread safe. No panic unwinds into the caller.
 */
#ifndef FERROSQL_H
#define FERROSQL_H

#ifdef __cplusplus
extern "C" {
#endif

/* {sql, read?, write?, pretty?, identify?, strict?} -> one string per statement */
char *ferrosql_transpile(const char *request);

/* {sql, dialect?, pretty? (default true), identify?, strict?} -> one string per statement */
char *ferrosql_format(const char *request);

/* {sql, dialect?} -> per statement the list of sqlglot's Expression.dump(), or null if empty */
char *ferrosql_parse(const char *request);

/* {sql, dialect?, schema?: [{name, columns: [..] | null, incomplete?}]}
 * -> [{kind, start, end (bytes), utf16Start, utf16End, message, suggestions}] */
char *ferrosql_check(const char *request);

/* {sql, dialect?, schema? as above} -> [{name, sources, unresolved, complete}] */
char *ferrosql_partial_lineage(const char *request);

/* {sql, dialect?, redact? (default true), knownFunctions?}
 * -> [{kind, reads, writes, columns, predicates, complete, incomplete}] */
char *ferrosql_query_facts(const char *request);

/* {texts, slots, args, dialect?, pretty?, identify?} -> SQL string */
char *ferrosql_template_render(const char *request);

/* {texts, slots, args, dialect?, pretty?, identify?, paramStyle?}
 * -> {sql, paramOrder: [usize, ...]} */
char *ferrosql_template_bind(const char *request);

/* {parts: [{texts, slots, argIndices}], sep, prefix, wrap}
 * -> {texts, slots, argIndices} */
char *ferrosql_template_join(const char *request);

/* Frees a response; null is ignored. */
void ferrosql_free(char *response);

#ifdef __cplusplus
}
#endif

#endif
