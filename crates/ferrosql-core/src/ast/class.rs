//! User classes: what `class Custom(Expression)` declares, found again by qualified name.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{Kind, Signature, Subclass};

/// Every registered class, indexed by [`Subclass::id`]. They live as long as the process.
static CLASSES: Mutex<Vec<&'static Subclass>> = Mutex::new(Vec::new());

fn classes() -> MutexGuard<'static, Vec<&'static Subclass>> {
    CLASSES.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Subclass {
    /// Distinct for every registration.
    pub fn id(&self) -> usize {
        self.id
    }

    /// `class <name>(<base>): ...` as `path`, its module and qualified name. It takes the args of
    /// `base` and is named after the last part of `path`; change the fields before
    /// [`Subclass::register`] for a class that declares its own.
    ///
    /// ```
    /// use ferrosql_core::ast::{Ast, Kind, Subclass};
    ///
    /// let class = Subclass::new(Kind::Expression, "my_app.Custom").register();
    /// let mut ast = Ast::new();
    /// let node = ast.create(class.base, []);
    /// ast[node].subclass = Some(class);
    /// assert_eq!(ast.repr(node), "Custom()");
    /// assert_eq!(Subclass::find("my_app.Custom"), Some(class));
    /// ```
    pub fn new(base: Kind, path: &str) -> Self {
        let name = path.rsplit_once('.').map_or(path, |(_, name)| name);
        let Signature {
            arg_types,
            var_len_arg_key,
        } = base.signature();
        Self {
            id: 0,
            base,
            name: name.to_owned(),
            key: name.to_lowercase(),
            path: path.to_owned(),
            arg_types: arg_types.to_vec(),
            var_len_arg_key,
            sql_name: None,
        }
    }

    /// Gives the class its identity. Two classes of the same `path` stay different classes, and
    /// [`Subclass::find`] returns the later one, as a redefinition in a Python module would.
    pub fn register(mut self) -> &'static Self {
        let mut classes = classes();
        self.id = classes.len();
        let class: &'static Self = Box::leak(Box::new(self));
        classes.push(class);
        class
    }

    /// The registered class of this module and qualified name.
    pub fn find(path: &str) -> Option<&'static Self> {
        classes()
            .iter()
            .rev()
            .find(|class| class.path == path)
            .copied()
    }
}
