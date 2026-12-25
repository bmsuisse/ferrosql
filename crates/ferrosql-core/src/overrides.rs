//! Behaviour supplied from outside the crate: what Python users do by subclassing `Parser` and
//! `Generator` or by editing `FUNCTIONS` and `TRANSFORMS`. Both sides are asked before the
//! generated tables, and cost one `Option` test when nothing is overridden.

use std::fmt;

use crate::ast::{Kind, NodeId};
use crate::errors::SqlglotError;
use crate::generator::{Generator, Sql};
use crate::parser::{Parser, Res};
use crate::tokenizer_core::TokenizerCore;
use crate::tokens::Token;

pub trait Overrides: fmt::Debug + Send + Sync {
    /// Whether `FUNCTIONS[name]` is replaced.
    fn has_function(&self, name: &str) -> bool;

    /// The replaced `FUNCTIONS[name]` builder. The result is not validated yet.
    fn function(&self, parser: &mut Parser, name: &str, args: &[NodeId]) -> Res<NodeId>;

    /// The replaced `TRANSFORMS` entry for a node, if there is one.
    fn transform(&self, generator: &mut Generator, id: NodeId) -> Option<Sql>;

    /// The overridden `<key>_sql` method for a node, if there is one. A built in `TRANSFORMS`
    /// entry wins over it, as in Python.
    fn method(&self, generator: &mut Generator, id: NodeId) -> Option<Sql>;

    /// The replaced `Tokenizer.tokenize`, if there is one, for one run of `core`. Only Athena,
    /// which routes between several tokenizers, asks.
    fn tokenize(
        &self,
        _core: &TokenizerCore,
        _sql: &str,
    ) -> Option<Result<Vec<Token>, SqlglotError>> {
        None
    }
}

impl Generator {
    /// `self.<key>_sql(node)` as the generator class defines it, which is what `super()` reaches.
    pub fn class_sql(&mut self, kind: Kind, id: NodeId) -> Option<Sql> {
        self.class_method_sql(kind, id)
    }
}
