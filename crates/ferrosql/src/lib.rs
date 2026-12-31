//! ferrosql: a SQL parser and transpiler.
//!
//! This crate is the public API. It is built from the `ferrosql-*` crates, which are internal and
//! may change in any release: depend on this one only.
//!
//! ```
//! let sql = ferrosql::transpile("SELECT TOP 1 a FROM t", "tsql", "postgres", Default::default(), Default::default());
//! assert_eq!(sql.ok(), Some(vec!["SELECT a FROM t LIMIT 1".to_owned()]));
//! ```

pub use ferrosql_core::{
    blocks, check, diff, errors, expressions, facts, format, join_lineage, jsonpath, lineage,
    output_schema, partial_lineage, planner, redact, split, template, transforms, transpile,
};

#[cfg(not(feature = "macros"))]
pub use ferrosql_core::{bind, fragment, render, sql};
#[cfg(feature = "macros")]
pub use ferrosql_macros::{bind, fragment, render, sql};

#[cfg(feature = "tokio")]
pub use ferrosql_core::tokio;

/// Literals and identifiers replaced, for sharing a query without its data.
pub mod anonymize {
    pub use ferrosql_core::anonymize::{anonymize, anonymize_tokens, is_function, render};
}

/// The syntax tree.
pub mod ast {
    pub use ferrosql_core::ast::{
        Args, ArgsChanged, Ast, ChildCursor, DTYPES, DType, Dict, FUNCTION_BY_NAME, Host,
        KIND_INFO, Kind, KindInfo, Meta, Node, NodeId, Signature, Slot, Subclass,
        UNABBREVIATED_UNIT_NAME, UnexpectedKeyword, Value, Walk, nodes,
    };
}

/// Parallel batches and opt-in result caches.
pub mod batch {
    pub use ferrosql_core::batch::{Optimizer, Outcome, Transpiler, parallel_arc};
}

/// Dialects, looked up by name.
pub mod dialects {
    pub use ferrosql_core::dialects::{
        DIALECTS, Dialect, Identify, NormalizationStrategy, Setting,
    };
}

/// Running queries against tables in memory.
pub mod executor {
    pub use ferrosql_core::executor::{
        Clock, Data, ExecuteError, ExecuteOptions, Function, PyError, PyErrorKind, PythonExecutor,
        Row, StepError, Table, Tables, Temporal, Value, execute, execute_expression,
    };
}

/// SQL from a syntax tree.
pub mod generator {
    pub use ferrosql_core::generator::{Expressions, Generator, GeneratorOptions, Sql};
}

/// Warnings logged per thread.
pub mod log {
    pub use ferrosql_core::log::{Source, quietly, take};
}

/// The optimizer and its rules.
pub mod optimizer {
    pub use ferrosql_core::optimizer::{
        Options, RULES, Rule, annotate_types, canonicalize, canonicalize_internal_names,
        eliminate_ctes, eliminate_joins, eliminate_subqueries, isolate_table_selects,
        merge_subqueries, normalize, normalize_identifiers, optimize, optimize_joins,
        pushdown_predicates, pushdown_projections, qualify, qualify_columns, qualify_tables,
        resolver, schema, scope, simplify, unnest_subqueries,
    };
}

/// What a custom dialect replaces.
pub mod overrides {
    pub use ferrosql_core::overrides::Overrides;
}

/// Syntax trees from SQL.
pub mod parser {
    pub use ferrosql_core::parser::{Parser, ParserOptions, Res};
}

/// A tree as a list of payloads, and back.
pub mod serde {
    pub use ferrosql_core::serde::{
        Content, DATA_TYPE, Payload, SerdeError, class_name, dump, load,
    };
}

/// The tokenizer a custom dialect's [`Overrides`](overrides::Overrides) may be given.
pub mod tokenizer_core {
    pub use ferrosql_core::tokenizer_core::TokenizerCore;
}

/// Tokens.
pub mod tokens {
    pub use ferrosql_core::tokens::*;
}
