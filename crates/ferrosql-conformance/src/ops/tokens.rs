//! Ops: tokenize.

use ferrosql_core::athena::athena_tokenize;
use ferrosql_core::dialect_tokenizers::{jsonpath_tokenizer_config, tokenizer_config};
use ferrosql_core::errors::{SqlglotError, TokenError};
use ferrosql_core::tokenizer_core::TokenizerCore;
use ferrosql_core::tokens::Token;
use serde_json::{Value, json};

use super::token_error;
use crate::{Case, Outcome};

pub fn run(case: &Case) -> Outcome {
    let (Some(input), None) = (case.input.as_str(), &case.env) else {
        return Outcome::NotImplemented;
    };
    let dialect = case.read.as_deref().unwrap_or("");
    let jsonpath = match case.opts.get("tokenizer").map(Value::as_str) {
        None => false,
        Some(Some("jsonpath")) => true,
        Some(_) => return Outcome::NotImplemented,
    };
    let lookup = if jsonpath {
        jsonpath_tokenizer_config
    } else {
        tokenizer_config
    };
    let Some(config) = lookup(dialect) else {
        return Outcome::Fail(format!("unknown dialect {dialect}"));
    };

    let mut core = TokenizerCore::_init_core(&config);
    let result = if dialect == "athena" && !jsonpath {
        match athena_tokenize(&mut core, input, None) {
            Ok(tokens) => Ok(tokens),
            Err(SqlglotError::Token(error)) => Err(error),
            Err(other) => return Outcome::Fail(other.to_string()),
        }
    } else {
        core.tokenize(input)
    };
    let got = match result {
        Ok(tokens) => json!({"tokens": dicts(&tokens)}),
        Err(error) => failure(&error, core.tokens()),
    };
    super::compare(&got, &case.expect)
}

fn failure(error: &TokenError, partial: &[Token]) -> Value {
    let mut expect = token_error(error);
    expect["tokens"] = dicts(partial);
    expect
}

fn dicts(tokens: &[Token]) -> Value {
    tokens
        .iter()
        .map(|token| {
            json!({
                "token_type": format!("{:?}", token.token_type),
                "text": token.text.as_str(),
                "line": token.line,
                "col": token.col,
                "start": token.start,
                "end": token.end,
                "comments": token.comments,
            })
        })
        .collect()
}
