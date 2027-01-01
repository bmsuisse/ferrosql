//! Building nodes with sqlglot's keyword-argument look.

/// `[("key", Value), ..]` from `key = value, ..`; a lone `key` takes the variable of that name.
macro_rules! args {
    ($($key:ident $(= $value:expr)?),* $(,)?) => {
        [$((stringify!($key), $crate::ast::Value::from(args!(@ $key $($value)?)))),*]
    };
    (@ $key:ident) => { $key };
    (@ $key:ident $value:expr) => { $value };
}

/// `kind(key=value, ..)`: `ast.create` with the arguments of [`args!`].
macro_rules! make {
    ($ast:expr, $kind:expr $(, $key:ident $(= $value:expr)?)* $(,)?) => {{
        let kind = $kind;
        let mut args = args!($($key $(= $value)?),*);
        $ast.create_from_slice(kind, &mut args)
    }};
}

/// `self.expression(kind(key=value, ..))`: like [`make!`], but attaches comments and validates.
macro_rules! node {
    ($parser:expr, $kind:expr $(, $key:ident $(= $value:expr)?)* $(,)?) => {{
        let kind = $kind;
        let mut args = args!($($key $(= $value)?),*);
        $parser.expression_from_slice(kind, &mut args)
    }};
}
