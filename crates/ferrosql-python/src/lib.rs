//! Python module `ferrosql` over `ferrosql-core`.

mod analysis;
mod anonymize;
mod api;
mod batch;
mod check;
mod code;
mod errors;
mod expressions;
mod facts;
mod format;
mod lineage_app;
mod output_schema;
mod split;
mod time;
mod tokens;

use pyo3::prelude::*;

// The tree is many small allocations, made on every core at once by the batches.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[pymodule]
mod ferrosql {
    use super::*;

    #[pymodule_export]
    use super::anonymize::{
        _anonymize, _anonymize_tokens, _render, public_anonymize, public_render,
    };

    #[pymodule_export]
    use super::errors::highlight_sql;

    #[pymodule_export]
    use super::time::{format_time, subsecond_precision};

    #[pymodule_export]
    use super::tokens::Tokenizer;

    #[pymodule_init]
    fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
        m.add("__version__", env!("CARGO_PKG_VERSION"))?;
        super::expressions::install(m)?;
        super::api::register(m)?;
        super::expressions::redact::register(m)?;
        super::check::register(m)?;
        super::facts::register(m)?;
        super::format::register(m)?;
        super::lineage_app::register(m)?;
        super::output_schema::register(m)?;
        super::batch::register(m)?;
        super::analysis::register(m)?;
        super::split::register(m)?;
        let optimizer = m.py().import("ferrosql._wrappers_optimizer")?;
        optimizer.call_method1("_install_alias_flags", (m.getattr("Dialect")?,))?;
        m.add("TokenType", super::tokens::token_types(m.py())?)?;
        m.add_class::<super::tokens::Token>()?;
        m.add_class::<super::tokens::TokenList>()?;
        m.py()
            .import("collections.abc")?
            .getattr("MutableSequence")?
            .call_method1("register", (m.py().get_type::<super::tokens::TokenList>(),))?;
        let modules = m.py().import("ferrosql._wrappers_modules")?;
        modules.call_method0("_aliases").map(drop)
    }
}
