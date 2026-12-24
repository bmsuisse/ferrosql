//! The Athena tokenizer, which routes between Trino's and Hive's, port of
//! `sqlglot/dialects/athena.py`.

use crate::dialect_tokenizers::tokenizer_config;
use crate::errors::SqlglotError;
use crate::overrides::Overrides;
use crate::tokenizer_core::{TokenizerCore, cached};
use crate::tokens::{Token, TokenType};

// py: dialects/athena.py::_may_be_hive
fn may_be_hive(tokens: &[Token]) -> bool {
    use TokenType::{ALTER, CREATE, DESCRIBE, DROP, SHOW};
    tokens.first().is_some_and(|first| {
        matches!(first.token_type, ALTER | CREATE | DESCRIBE | DROP | SHOW)
            || first.text.to_uppercase() == "MSCK"
    })
}

// py: dialects/athena.py::_tokenize_as_hive
fn tokenize_as_hive(tokens: &[Token]) -> bool {
    use TokenType::{ALTER, CREATE, DESCRIBE, DROP, SELECT, SHOW, VIEW};
    let [first, second, rest @ ..] = tokens else {
        return false;
    };
    if matches!(first.token_type, DESCRIBE | SHOW) || first.text.to_uppercase() == "MSCK REPAIR" {
        return true;
    }
    if matches!(first.token_type, ALTER | CREATE | DROP) {
        if matches!(
            second.text.to_uppercase().as_str(),
            "DATABASE" | "EXTERNAL" | "SCHEMA"
        ) {
            return true;
        }
        if second.token_type == VIEW {
            return false;
        }
        return rest.iter().all(|token| token.token_type != SELECT);
    }
    false
}

/// `core` holds the `"athena"` settings; like Python's `self.tokens`, its tokens are what
/// remains of a failed run. `user` may replace `Tokenizer.tokenize` of each run.
// py: dialects/athena.py::Athena.Tokenizer.tokenize
pub fn athena_tokenize(
    core: &mut TokenizerCore,
    sql: &str,
    user: Option<&dyn Overrides>,
) -> Result<Vec<Token>, SqlglotError> {
    let scan = |core: &mut TokenizerCore| match user.and_then(|user| user.tokenize(core, sql)) {
        Some(found) => found,
        None => Ok(core.tokenize(sql)?),
    };
    let run = |dialect: &str| {
        // Every name used here is in the generated table.
        let config = || tokenizer_config(dialect).unwrap_or_default();
        cached(dialect, config, scan)
    };

    // DML only needs Trino's tokenizer; possible Hive statements need disambiguation.
    let trino = match run("athena_trino") {
        Ok(tokens) => Some(tokens),
        Err(SqlglotError::Token(_)) => None,
        Err(other) => return Err(other),
    };
    if let Some(tokens) = &trino
        && !may_be_hive(tokens)
    {
        return Ok(tokens.clone());
    }

    let hive_marker = |tokens: Vec<Token>| {
        let marker = Token {
            token_type: TokenType::HIVE_TOKEN_STREAM,
            text: String::new(),
            line: 1,
            col: 1,
            start: 0,
            end: 0,
            comments: Vec::new(),
        };
        std::iter::once(marker).chain(tokens).collect()
    };

    let tokens = match scan(core) {
        Ok(tokens) => tokens,
        Err(error @ SqlglotError::Token(_)) => {
            // Combined rules can reject literals valid in only one engine.
            if let Some(tokens) = trino
                && !tokenize_as_hive(&tokens)
            {
                return Ok(tokens);
            }
            return match run("hive") {
                Ok(tokens) if tokenize_as_hive(&tokens) => Ok(hive_marker(tokens)),
                Ok(_) | Err(SqlglotError::Token(_)) => Err(error),
                Err(other) => Err(other),
            };
        }
        Err(other) => return Err(other),
    };

    if tokenize_as_hive(&tokens) {
        return run("hive").map(hive_marker);
    }
    trino.map_or_else(|| run("athena_trino"), Ok)
}

// sqlglot's two tests of this count calls of Python's `Tokenizer.tokenize`; this pins what
// the routing yields.
// py: tests/dialects/test_athena.py::TestAthena.test_tokenize_dml_once
// py: tests/dialects/test_athena.py::TestAthena.test_tokenize_trino_fallback
#[cfg(test)]
mod tests {
    use crate::dialects::Dialect;
    use crate::errors::SqlglotError;
    use crate::tokens::TokenType;

    #[test]
    fn routes_between_trino_and_hive() -> Result<(), SqlglotError> {
        let athena = Dialect::get_or_raise("athena")?;
        let hive = |sql: &str| -> Result<bool, SqlglotError> {
            let tokens = athena.tokenize(sql)?;
            Ok(tokens
                .first()
                .is_some_and(|token| token.token_type == TokenType::HIVE_TOKEN_STREAM))
        };
        for sql in [
            "SELECT 1",
            "DELETE FROM foo WHERE id > 10",
            r"CREATE TABLE t AS SELECT '\' AS x",
            r"CREATE VIEW v AS SELECT '\' AS x",
        ] {
            assert!(!hive(sql)?, "{sql}");
        }
        assert!(hive("CREATE EXTERNAL TABLE t (a INT)")?);
        Ok(())
    }
}
