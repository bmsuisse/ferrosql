//! Port of tests/test_tokens.py (the cases that need no parser).

use ferrosql_core::errors::TokenError;
use ferrosql_core::time::subsecond_precision;
use ferrosql_core::tokenizer_core::{TokenizerCore, tokenize};
use ferrosql_core::tokens::{Token, TokenType, TokenizerConfig};

fn tokens_of(sql: &str) -> Vec<Token> {
    tokenize(sql, &TokenizerConfig::default()).expect("tokenizes")
}

fn pairs(tokens: &[Token]) -> Vec<(TokenType, String)> {
    tokens
        .iter()
        .map(|t| (t.token_type, t.text.to_string()))
        .collect()
}

// py: tests/test_tokens.py::TestTokens::test_space_keywords
#[test]
fn test_space_keywords() {
    for (string, length) in [
        ("group bys", 2),
        (" group bys", 2),
        (" group bys ", 2),
        ("group by)", 2),
        ("group bys)", 3),
        ("group \r", 1),
    ] {
        let tokens = tokens_of(string);
        assert!(tokens[0].text.to_uppercase().contains("GROUP"));
        assert_eq!(tokens.len(), length, "{string:?}");
    }
}

// py: tests/test_tokens.py::TestTokens::test_comment_attachment
#[test]
fn test_comment_attachment() {
    let sql_comment: [(&str, Vec<&str>); 9] = [
        ("/*comment*/ foo", vec!["comment"]),
        ("/*comment*/ foo --test", vec!["comment", "test"]),
        ("--comment\nfoo --test", vec!["comment", "test"]),
        ("foo --comment", vec!["comment"]),
        ("foo", vec![]),
        (
            "foo /*comment 1*/ /*comment 2*/",
            vec!["comment 1", "comment 2"],
        ),
        ("foo\n-- comment", vec![" comment"]),
        ("1 /*/2 */", vec!["/2 "]),
        ("1\n/*comment*/;", vec!["comment"]),
    ];

    for (sql, comment) in sql_comment {
        assert_eq!(tokens_of(sql)[0].comments, comment, "{sql:?}");
    }
}

// py: tests/test_tokens.py::TestTokens::test_comment_inside_space_keywords
#[test]
fn test_comment_inside_space_keywords() {
    for (sql, token_type, comments) in [
        ("GROUP /* c */ BY a", TokenType::GROUP_BY, vec![" c "]),
        ("GROUP/*c*/BY a", TokenType::GROUP_BY, vec!["c"]),
        ("GROUP -- c\nBY a", TokenType::GROUP_BY, vec![" c"]),
        ("GROUP\n-- c\nBY a", TokenType::GROUP_BY, vec![" c"]),
        (
            "GROUP /* c1 */ /* c2 */ BY a",
            TokenType::GROUP_BY,
            vec![" c1 ", " c2 "],
        ),
        ("ORDER /* c */ BY a", TokenType::ORDER_BY, vec![" c "]),
        (
            "PARTITION /* c */ BY a",
            TokenType::PARTITION_BY,
            vec![" c "],
        ),
    ] {
        let tokens = tokens_of(sql);
        assert_eq!(
            tokens.iter().map(|t| t.token_type).collect::<Vec<_>>(),
            vec![token_type, TokenType::VAR],
            "{sql:?}"
        );
        assert_eq!(tokens[0].comments, comments, "{sql:?}");
    }

    let tokens = tokens_of("GROUP /* c */ x");
    assert_eq!(
        tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        vec!["GROUP", "x"]
    );
    assert_eq!(tokens[0].comments, vec![" c "]);
}

// py: tests/test_tokens.py::TestTokens::test_token_line_col
#[test]
fn test_token_line_col() {
    let tokens = tokens_of(
        "SELECT /*
line break
*/
'x
 y',
x",
    );

    assert_eq!(tokens[0].line, 1);
    assert_eq!(tokens[0].col, 6);
    assert_eq!(tokens[1].line, 5);
    assert_eq!(tokens[1].col, 3);
    assert_eq!(tokens[2].line, 5);
    assert_eq!(tokens[2].col, 4);
    assert_eq!(tokens[3].line, 6);
    assert_eq!(tokens[3].col, 1);

    let tokens = tokens_of("SELECT .");

    assert_eq!(tokens[1].line, 1);
    assert_eq!(tokens[1].col, 8);

    assert_eq!(tokens_of("'''abc'")[0].start, 0);
    assert_eq!(tokens_of("'''abc'")[0].end, 6);
    assert_eq!(tokens_of("'abc'")[0].start, 0);

    let tokens = tokens_of("SELECT\r\n  1,\r\n  2");

    assert_eq!(tokens[0].line, 1);
    assert_eq!(tokens[0].col, 6);
    assert_eq!(tokens[1].line, 2);
    assert_eq!(tokens[1].col, 3);
    assert_eq!(tokens[2].line, 2);
    assert_eq!(tokens[2].col, 4);
    assert_eq!(tokens[3].line, 3);
    assert_eq!(tokens[3].col, 3);

    let tokens = tokens_of("  SELECT\n    100");
    assert_eq!(tokens[0].line, 1);
    assert_eq!(tokens[0].col, 8);
    assert_eq!(tokens[1].line, 2);
    assert_eq!(tokens[1].col, 7);
}

// py: tests/test_tokens.py::TestTokens::test_crlf
#[test]
fn test_crlf() {
    let tokens = pairs(&tokens_of("SELECT a\r\nFROM b"));

    assert_eq!(
        tokens,
        vec![
            (TokenType::SELECT, "SELECT".to_owned()),
            (TokenType::VAR, "a".to_owned()),
            (TokenType::FROM, "FROM".to_owned()),
            (TokenType::VAR, "b".to_owned()),
        ]
    );

    for simple_query in ["SELECT 1\r\n", "\r\nSELECT 1"] {
        assert_eq!(
            pairs(&tokens_of(simple_query)),
            vec![
                (TokenType::SELECT, "SELECT".to_owned()),
                (TokenType::NUMBER, "1".to_owned()),
            ]
        );
    }
}

// py: tests/test_tokens.py::TestTokens::test_command
#[test]
fn test_command() {
    let tokens = tokens_of("SHOW;");
    assert_eq!(tokens[0].token_type, TokenType::SHOW);
    assert_eq!(tokens[1].token_type, TokenType::SEMICOLON);

    let tokens = tokens_of("EXECUTE");
    assert_eq!(tokens[0].token_type, TokenType::EXECUTE);
    assert_eq!(tokens.len(), 1);

    let tokens = tokens_of("FETCH;SHOW;");
    assert_eq!(tokens[0].token_type, TokenType::FETCH);
    assert_eq!(tokens[1].token_type, TokenType::SEMICOLON);
    assert_eq!(tokens[2].token_type, TokenType::SHOW);
    assert_eq!(tokens[3].token_type, TokenType::SEMICOLON);
}

// py: tests/test_tokens.py::TestTokens::test_error_msg
#[test]
fn test_error_msg() {
    let sql = "select /*";
    let err: TokenError = tokenize(sql, &TokenizerConfig::default()).unwrap_err();
    assert!(
        err.message.contains("Error tokenizing 'select /'"),
        "{}",
        err.message
    );

    // The quoted context snippet is also exposed through structured offsets
    let chars: Vec<char> = sql.chars().collect();
    let (start, end) = (err.start.unwrap_or(-1), err.end.unwrap_or(-1));
    let snippet: String = chars[start as usize..end as usize].iter().collect();
    assert_eq!(snippet, "select /");
}

// py: tests/test_tokens.py::TestTokens::test_jinja
// Deviation: sqlglot's BigQuery.Tokenizer is not ported yet. This uses the default config with
// BigQuery's COMMENTS, the setting the test is about; the input and assertions are unchanged.
#[test]
fn test_jinja() {
    let config = TokenizerConfig {
        comments: vec![
            ("--".into(), None),
            ("#".into(), None),
            ("/*".into(), Some("*/".into())),
        ],
        ..TokenizerConfig::default()
    };

    let tokens = tokenize(
        "
            SELECT
               {{ x }},
               {{- x -}},
               {# it's a comment #}
               {% for x in y -%}
               a {{+ b }}
               {% endfor %};
        ",
        &config,
    )
    .expect("tokenizes");

    assert_eq!(
        pairs(&tokens),
        vec![
            (TokenType::SELECT, "SELECT".to_owned()),
            (TokenType::L_BRACE, "{".to_owned()),
            (TokenType::L_BRACE, "{".to_owned()),
            (TokenType::VAR, "x".to_owned()),
            (TokenType::R_BRACE, "}".to_owned()),
            (TokenType::R_BRACE, "}".to_owned()),
            (TokenType::COMMA, ",".to_owned()),
            (TokenType::BLOCK_START, "{{-".to_owned()),
            (TokenType::VAR, "x".to_owned()),
            (TokenType::BLOCK_END, "-}}".to_owned()),
            (TokenType::COMMA, ",".to_owned()),
            (TokenType::BLOCK_START, "{%".to_owned()),
            (TokenType::FOR, "for".to_owned()),
            (TokenType::VAR, "x".to_owned()),
            (TokenType::IN, "in".to_owned()),
            (TokenType::VAR, "y".to_owned()),
            (TokenType::BLOCK_END, "-%}".to_owned()),
            (TokenType::VAR, "a".to_owned()),
            (TokenType::BLOCK_START, "{{+".to_owned()),
            (TokenType::VAR, "b".to_owned()),
            (TokenType::R_BRACE, "}".to_owned()),
            (TokenType::R_BRACE, "}".to_owned()),
            (TokenType::BLOCK_START, "{%".to_owned()),
            (TokenType::VAR, "endfor".to_owned()),
            (TokenType::BLOCK_END, "%}".to_owned()),
            (TokenType::SEMICOLON, ";".to_owned()),
        ]
    );

    let tokens = tokenize("'{{ var('x') }}'", &config).expect("tokenizes");
    assert_eq!(
        pairs(&tokens),
        vec![
            (TokenType::STRING, "{{ var(".to_owned()),
            (TokenType::VAR, "x".to_owned()),
            (TokenType::STRING, ") }}".to_owned()),
        ]
    );
}

// py: tests/test_tokens.py::TestTokens::test_partial_token_list
#[test]
fn test_partial_token_list() {
    let mut tokenizer = TokenizerCore::_init_core(&TokenizerConfig::default());

    // This is expected to fail due to the unbalanced string quotes
    let err = tokenizer.tokenize("foo 'bar").unwrap_err();
    assert!(
        err.message.contains("Error tokenizing 'foo 'ba'"),
        "{}",
        err.message
    );

    let partial_tokens = tokenizer.tokens();

    assert_eq!(partial_tokens.len(), 1);
    assert_eq!(partial_tokens[0].token_type, TokenType::VAR);
    assert_eq!(partial_tokens[0].text, "foo");
}

// py: tests/test_tokens.py::TestTokens::test_unicode_identifiers
#[test]
fn test_unicode_identifiers() {
    let tokens = tokens_of("SELECT café FROM t");
    assert_eq!(
        tokens
            .iter()
            .find(|t| t.token_type == TokenType::VAR)
            .map(|t| t.text.as_str()),
        Some("café")
    );
}

// Not in the Python suite: expected values recorded from sqlglot.
#[test]
fn partial_tokens_of_unterminated_comments_and_fractions_without_seconds() {
    for (sql, texts) in [("@/*", vec!["@"]), ("show /*", vec!["show"])] {
        let mut tokenizer = TokenizerCore::_init_core(&TokenizerConfig::default());
        assert!(tokenizer.tokenize(sql).is_err());
        let found: Vec<_> = tokenizer.tokens().iter().map(|t| &t.text).collect();
        assert_eq!(found, texts);
        assert!(tokenizer.tokens().iter().all(|t| t.comments.is_empty()));
    }
    // Python 3.13, the reference; 3.14 rejects the literal and gives 0
    assert_eq!(subsecond_precision("2023-01-01 12:13.5"), 3);
}

// `Tokenizer.tokens` reads the core after a run.
#[test]
fn core_keeps_its_tokens_after_a_successful_run() {
    let mut core = TokenizerCore::_init_core(&TokenizerConfig::default());
    let tokens = core.tokenize("SELECT 1").expect("tokenizes");
    assert_eq!(core.tokens(), tokens);
}
