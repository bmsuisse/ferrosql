//! Class attributes a user's subclass of a `Generator` sets.

use std::collections::HashSet;
use std::hash::Hash;
use std::ops::Deref;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use super::{Dialect, GeneratorClass, GeneratorFlags};
use crate::ast::{DType, Kind};
use crate::errors::SqlglotError as Error;
use crate::generator::Generator;

/// The value of a `Generator` class attribute.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum FlagValue {
    None,
    Bool(bool),
    Str(String),
    /// A tuple of strings, such as `STRUCT_DELIMITER`.
    Strs(Vec<String>),
    /// A mapping such as `TYPE_MAPPING`.
    DTypes(Vec<(DType, String)>),
    /// A set of expression kinds, such as `EXPRESSIONS_WITHOUT_NESTED_CTES`.
    Kinds(Vec<Kind>),
}

/// A field of [`GeneratorFlags`] as a [`FlagValue`].
pub(super) trait ClassFlag {
    fn value(&self) -> FlagValue;
    /// Whether the value is one of the field's type, which it then holds.
    fn set(&mut self, value: &FlagValue) -> bool;
}

// ponytail: `GeneratorFlags` borrows for `'static`, so each distinct string and slice stays for the
// life of the process, and past this many a new one is refused. Owned fields would free them.
const MAX_KEPT: usize = 1 << 16;

type Kept<T> = LazyLock<Mutex<HashSet<&'static T>>>;

/// The one `'static` copy of `value`.
fn keep<T>(kept: &'static Kept<T>, value: &T) -> Option<&'static T>
where
    T: ?Sized + Eq + Hash,
    Box<T>: for<'a> From<&'a T>,
{
    let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&found) = kept.get(value) {
        return Some(found);
    }
    if kept.len() >= MAX_KEPT {
        return None;
    }
    let found: &'static T = Box::leak(Box::from(value));
    kept.insert(found);
    Some(found)
}

fn text(value: &str) -> Option<&'static str> {
    static KEPT: Kept<str> = LazyLock::new(Mutex::default);
    keep(&KEPT, value)
}

fn texts(value: &[String]) -> Option<&'static [&'static str]> {
    static KEPT: Kept<[&'static str]> = LazyLock::new(Mutex::default);
    let value: Option<Vec<_>> = value.iter().map(|item| text(item)).collect();
    keep(&KEPT, &value?)
}

fn mapping(value: &[(DType, String)]) -> Option<&'static [(DType, &'static str)]> {
    static KEPT: Kept<[(DType, &'static str)]> = LazyLock::new(Mutex::default);
    let value: Option<Vec<_>> = value
        .iter()
        .map(|(dtype, name)| Some((*dtype, text(name)?)))
        .collect();
    keep(&KEPT, &value?)
}

fn kinds(value: &[Kind]) -> Option<&'static [Kind]> {
    static KEPT: Kept<[Kind]> = LazyLock::new(Mutex::default);
    keep(&KEPT, value)
}

fn flag_mut_ext<'a>(flags: &'a mut GeneratorFlags, name: &str) -> Option<&'a mut dyn ClassFlag> {
    match name {
        "EXPRESSIONS_WITHOUT_NESTED_CTES" => Some(&mut flags.expressions_without_nested_ctes),
        _ => flags.flag_mut(name),
    }
}

macro_rules! class_flag {
    ($type:ty, $value:ident => $get:expr, $found:pat => $set:expr) => {
        impl ClassFlag for $type {
            fn value(&self) -> FlagValue {
                let $value = self;
                $get
            }

            fn set(&mut self, value: &FlagValue) -> bool {
                match value {
                    $found => *self = $set,
                    _ => return false,
                }
                true
            }
        }
    };
}

class_flag!(bool, v => FlagValue::Bool(*v), FlagValue::Bool(v) => *v);
class_flag!(&'static str, v => FlagValue::Str((*v).to_owned()), FlagValue::Str(v) => match text(v) {
    Some(found) => found,
    None => return false,
});
class_flag!(
    &'static [&'static str],
    v => FlagValue::Strs(v.iter().map(|&item| item.to_owned()).collect()),
    FlagValue::Strs(v) => match texts(v) {
        Some(found) => found,
        None => return false,
    }
);
class_flag!(
    &'static [(DType, &'static str)],
    v => FlagValue::DTypes(v.iter().map(|&(dtype, name)| (dtype, name.to_owned())).collect()),
    FlagValue::DTypes(v) => match mapping(v) {
        Some(found) => found,
        None => return false,
    }
);
class_flag!(
    &'static [Kind],
    v => FlagValue::Kinds(v.to_vec()),
    FlagValue::Kinds(v) => match kinds(v) {
        Some(found) => found,
        None => return false,
    }
);

impl<T> ClassFlag for Option<T>
where
    T: ClassFlag + Default + Copy,
{
    fn value(&self) -> FlagValue {
        self.map_or(FlagValue::None, |found| found.value())
    }

    fn set(&mut self, value: &FlagValue) -> bool {
        let mut found = T::default();
        match value {
            FlagValue::None => *self = None,
            value if found.set(value) => *self = Some(found),
            _ => return false,
        }
        true
    }
}

/// The flags of a generator class as a user's subclass changed them.
#[derive(Debug)]
pub(crate) struct CustomGenerator {
    class: GeneratorClass,
    /// What was set, the last value of each name.
    set: Vec<(String, FlagValue)>,
    pub(crate) flags: Arc<GeneratorFlags>,
}

/// The flags a generator reads: its class's, or those of a subclass, which go with their last user.
#[derive(Clone, Debug)]
pub enum Flags {
    Class(&'static GeneratorFlags),
    Custom(Arc<GeneratorFlags>),
}

impl Deref for Flags {
    type Target = GeneratorFlags;

    fn deref(&self) -> &GeneratorFlags {
        match self {
            Self::Class(flags) => flags,
            Self::Custom(flags) => flags,
        }
    }
}

fn custom(
    class: GeneratorClass,
    set: Vec<(String, FlagValue)>,
) -> Result<Arc<CustomGenerator>, Error> {
    let mut flags = class.flags().clone();
    for (name, value) in &set {
        if !flag_mut_ext(&mut flags, name).is_some_and(|flag| flag.set(value)) {
            return Err(crate::not_ported(&format!("a generator's own {name}")));
        }
    }
    let flags = Arc::new(flags);
    Ok(Arc::new(CustomGenerator { class, set, flags }))
}

impl Dialect {
    /// The `Generator` class attribute `name`; `None` for one that a subclass cannot set.
    pub fn generator_flag(&self, name: &str) -> Option<FlagValue> {
        let mut flags = GeneratorFlags::clone(&self.generator_flags());
        flag_mut_ext(&mut flags, name).map(|flag| flag.value())
    }

    pub(crate) fn generator_flags(&self) -> Flags {
        match &self.custom_generator {
            Some(custom) => Flags::Custom(custom.flags.clone()),
            None => Flags::Class(self.data.generator.flags()),
        }
    }

    /// Sets `Generator` class attributes, as the body of a subclass does.
    ///
    /// ```
    /// # use ferrosql_sql::dialects::{Dialect, FlagValue};
    /// let mut dialect = Dialect::get_or_raise("postgres")?;
    /// let fetch = FlagValue::Str("FETCH".to_owned());
    /// dialect.set_generator_flags([("LIMIT_FETCH".to_owned(), fetch.clone())])?;
    /// assert_eq!(dialect.generator_flag("LIMIT_FETCH"), Some(fetch));
    /// # Ok::<(), ferrosql_base::errors::SqlglotError>(())
    /// ```
    // py: generator.py::Generator
    pub fn set_generator_flags(
        &mut self,
        values: impl IntoIterator<Item = (String, FlagValue)>,
    ) -> Result<(), Error> {
        self.merge_generator_flags(values.into_iter().collect())
    }

    /// Kept apart so that the work is compiled once, whatever the iterator.
    fn merge_generator_flags(&mut self, values: Vec<(String, FlagValue)>) -> Result<(), Error> {
        if values.is_empty() {
            return Ok(());
        }
        let (class, mut set) = match &self.custom_generator {
            Some(found) => (found.class, found.set.clone()),
            None => (self.data.generator, Vec::new()),
        };
        for (name, value) in values {
            set.retain(|(found, _)| *found != name);
            set.push((name, value));
        }
        self.custom_generator = Some(custom(class, set)?);
        Ok(())
    }
}

impl Generator {
    /// `self.<NAME> = value` in a method of a user's generator.
    ///
    /// ```
    /// # use ferrosql_sql::ast::Ast;
    /// # use ferrosql_sql::dialects::{Dialect, FlagValue};
    /// # use ferrosql_sql::generator::Generator;
    /// let dialect = Dialect::get_or_raise("duckdb")?;
    /// let mut generator = Generator::new(dialect, Default::default(), Ast::new())?;
    /// generator.set_class_attribute("JOIN_HINTS", FlagValue::Bool(false))?;
    /// assert!(!generator.flags.join_hints);
    /// # Ok::<(), ferrosql_base::errors::SqlglotError>(())
    /// ```
    pub fn set_class_attribute(&mut self, name: &str, value: FlagValue) -> Result<(), Error> {
        self.dialect
            .set_generator_flags([(name.to_owned(), value)])?;
        self.flags = self.dialect.generator_flags();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_expressions_without_nested_ctes() {
        let mut dialect = Dialect::get_or_raise("databricks").unwrap();
        let kinds = FlagValue::Kinds(vec![Kind::Insert, Kind::Union]);
        dialect
            .set_generator_flags([("EXPRESSIONS_WITHOUT_NESTED_CTES".to_owned(), kinds.clone())])
            .unwrap();
        assert_eq!(
            dialect.generator_flag("EXPRESSIONS_WITHOUT_NESTED_CTES"),
            Some(kinds)
        );
    }
}
