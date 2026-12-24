//! Behaviour supplied from outside the crate: what Python users do by subclassing `Parser` and
//! `Generator` or by editing `FUNCTIONS` and `TRANSFORMS`. Both sides are asked before the
//! generated tables, and cost one `Option` test when nothing is overridden.

use crate::ast::NodeId;
use crate::errors::SqlglotError;
use crate::generator::Generator;
use crate::parser::{Parser, Res};

pub trait Overrides {
    /// Whether `FUNCTIONS[name]` is replaced.
    fn has_function(&self, name: &str) -> bool;

    /// The replaced `FUNCTIONS[name]` builder. The result is not validated yet.
    fn function(&self, parser: &mut Parser, name: &str, args: &[NodeId]) -> Res<NodeId>;

    /// The `TRANSFORMS` entry or `<key>_sql` method for a node, if it is overridden.
    fn sql(&self, generator: &mut Generator, id: NodeId) -> Option<Result<String, SqlglotError>>;
}
