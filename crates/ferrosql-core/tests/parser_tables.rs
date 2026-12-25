//! The generated parser tables against the ports of the dialect classes.

use std::collections::BTreeSet;

use ferrosql_core::ast::Kind;
use ferrosql_core::dialects::{DIALECTS, Entry, ParserClass};
use ferrosql_core::parsers::{Key, Table, listed, port, ported};
use ferrosql_core::tokens::TokenType;

/// Every parser class a dialect runs, with its bases.
fn classes() -> Vec<ParserClass> {
    let mut classes: Vec<ParserClass> = Vec::new();
    for dialect in &DIALECTS {
        for &class in dialect.parser.lineage() {
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
    }
    classes
}

/// The entries of a table which name hand written code.
fn hand_ported<K: Copy>(
    table: &'static [(K, Option<Entry<ParserClass>>)],
) -> impl Iterator<Item = (K, ParserClass)> {
    table.iter().filter_map(|&(key, entry)| match entry {
        Some(Entry::Ported(class)) => Some((key, class)),
        _ => None,
    })
}

#[test]
fn every_table_entry_has_a_port() {
    for class in classes() {
        let flags = class.flags();
        for (table, entries) in [
            (Table::Statement, flags.statement_parsers),
            (Table::Unary, flags.unary_parsers),
            (Table::Placeholder, flags.placeholder_parsers),
        ] {
            for (token, owner) in hand_ported(entries) {
                let found = (port(owner).parser)(table, Key::Token(token));
                assert!(found.is_some(), "{table:?}[{token:?}] of {owner:?}");
            }
        }
        for (table, entries) in [
            (Table::NoParenFunction, flags.no_paren_function_parsers),
            (Table::FunctionParser, flags.function_parsers),
        ] {
            for (name, owner) in hand_ported(entries) {
                let found = (port(owner).parser)(table, Key::Str(name));
                assert!(found.is_some(), "{table:?}[{name}] of {owner:?}");
            }
        }
        // `parser.py`'s own entries of these are matched by name where they are run
        for (table, entries) in [
            (Table::Property, flags.property_parsers),
            (Table::Constraint, flags.constraint_parsers),
            (Table::Alter, flags.alter_parsers),
            (Table::AlterAlter, flags.alter_alter_parsers),
        ] {
            for (name, owner) in hand_ported(entries) {
                let inline = owner == ParserClass::Root
                    || (owner == ParserClass::BigQuery && name == "OPTIONS")
                    || (owner == ParserClass::Snowflake && matches!(name, "ALTER" | "MODIFY"))
                    // `mysql::list_property`, for the entries which answer with a list
                    || matches!(name, "PROPERTIES" | "PARTITION BY");
                let found = (port(owner).parser)(table, Key::Str(name));
                assert!(inline || found.is_some(), "{table:?}[{name}] of {owner:?}");
            }
        }
        for (kind, owner) in hand_ported(flags.expression_parsers) {
            let found = (port(owner).parser)(Table::Expression, Key::Kind(kind));
            assert!(found.is_some(), "expression {kind:?} of {owner:?}");
        }
        for (table, entries) in [
            (Table::Primary, flags.primary_parsers),
            (Table::String, flags.string_parsers),
            (Table::Numeric, flags.numeric_parsers),
        ] {
            for (token, owner) in hand_ported(entries) {
                let found = (port(owner).token)(table, token);
                assert!(found.is_some(), "{table:?}[{token:?}] of {owner:?}");
            }
        }
        for (name, owner) in
            hand_ported(flags.functions).chain(hand_ported(flags.extract_functions))
        {
            assert!(
                (port(owner).function)(name).is_some(),
                "{name} of {owner:?}"
            );
        }
        for (token, owner) in hand_ported(flags.range_parsers) {
            assert!(
                (port(owner).range)(token).is_some(),
                "{token:?} of {owner:?}"
            );
        }
        for (token, owner) in hand_ported(flags.query_modifier_parsers) {
            assert!(
                (port(owner).modifier)(token).is_some(),
                "{token:?} of {owner:?}"
            );
        }
        for (token, owner) in hand_ported(flags.column_operators) {
            assert!(
                (port(owner).column_operator)(token).is_some(),
                "{token:?} of {owner:?}"
            );
        }
        for (token, owner) in hand_ported(flags.lambdas) {
            assert!(
                (port(owner).lambda)(token).is_some(),
                "{token:?} of {owner:?}"
            );
        }
        for (dtype, owner) in hand_ported(flags.type_converters) {
            let known = matches!(owner, ParserClass::DuckDB | ParserClass::Snowflake);
            assert!(known, "converter of {dtype:?} in {owner:?}");
        }
    }
}

#[test]
fn an_unknown_key_has_no_port() {
    let tables = [
        Table::Statement,
        Table::Expression,
        Table::Unary,
        Table::Placeholder,
        Table::NoParenFunction,
        Table::FunctionParser,
        Table::Primary,
        Table::String,
        Table::Numeric,
        Table::Property,
        Table::Constraint,
        Table::Alter,
        Table::AlterAlter,
    ];
    let tokens: BTreeSet<TokenType> = TokenType::VARIANTS.iter().copied().collect();
    for class in classes() {
        let found = port(class);
        for table in tables {
            assert!((found.parser)(table, Key::Str("\0")).is_none(), "{class:?}");
            assert!(
                (found.parser)(table, Key::Kind(Kind::Null)).is_none(),
                "{class:?}"
            );
            // Every token, so that each arm and the fallback of each match runs
            for &token in &tokens {
                (found.parser)(table, Key::Token(token));
                (found.token)(table, token);
            }
        }
        assert!((found.function)("\0").is_none(), "{class:?}");
        assert!((found.range)(TokenType::L_PAREN).is_none(), "{class:?}");
        assert!((found.modifier)(TokenType::L_PAREN).is_none(), "{class:?}");
        assert!(
            (found.column_operator)(TokenType::L_PAREN).is_none(),
            "{class:?}"
        );
        assert!((found.lambda)(TokenType::L_PAREN).is_none(), "{class:?}");
    }
}

#[test]
fn a_missing_entry_is_an_error() {
    let key = Key::Token(TokenType::L_PAREN);
    for entry in [None, Some(Entry::Ported(ParserClass::Root))] {
        let found = ported(entry, Table::Range, key, |port| {
            (port.range)(TokenType::L_PAREN)
        });
        let message = found.err().map(|error| error.to_string());
        assert!(message.is_some_and(|message| message.contains("parser table Range[L_PAREN]")));
    }
    for key in [Key::Str("NAME"), Key::Kind(Kind::Null)] {
        assert!(ported(None, Table::Range, key, |_| None::<()>).is_err());
    }
    assert!(listed("ALTER_PARSERS", "SWAP", true).is_ok());
    assert!(listed("ALTER_PARSERS", "NEW", false).is_err());
}
