//! Class attributes a user's subclass of a `Generator` sets.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::{Dialect, GeneratorClass, GeneratorFlags};
use crate::ast::DType;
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
}

/// A field of [`GeneratorFlags`] as a [`FlagValue`].
pub(super) trait ClassFlag {
    fn value(&self) -> FlagValue;
    /// Whether the value is one of the field's type, which it then holds.
    fn set(&mut self, value: &FlagValue) -> bool;
}

// The strings and slices are leaked, once per distinct class: see `custom`.
fn text(value: &str) -> &'static str {
    String::leak(value.to_owned())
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
class_flag!(&'static str, v => FlagValue::Str((*v).to_owned()), FlagValue::Str(v) => text(v));
class_flag!(
    &'static [&'static str],
    v => FlagValue::Strs(v.iter().map(|&item| item.to_owned()).collect()),
    FlagValue::Strs(v) => Vec::leak(v.iter().map(|item| text(item)).collect())
);
class_flag!(
    &'static [(DType, &'static str)],
    v => FlagValue::DTypes(v.iter().map(|&(dtype, name)| (dtype, name.to_owned())).collect()),
    FlagValue::DTypes(v) => Vec::leak(v.iter().map(|(dtype, name)| (*dtype, text(name))).collect())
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
    set: BTreeMap<String, FlagValue>,
    pub(crate) flags: GeneratorFlags,
}

type Classes = HashMap<(usize, BTreeMap<String, FlagValue>), &'static CustomGenerator>;

/// One per class and set of values, for ever, as a Python class would be.
fn custom(
    class: GeneratorClass,
    set: BTreeMap<String, FlagValue>,
) -> Result<&'static CustomGenerator, Error> {
    static CLASSES: OnceLock<Mutex<Classes>> = OnceLock::new();
    let classes = CLASSES.get_or_init(Mutex::default);
    let mut classes = classes.lock().unwrap_or_else(PoisonError::into_inner);
    // `flags` is one static per class, so its address names the class
    let key = (std::ptr::from_ref(class.flags()) as usize, set);
    if let Some(&found) = classes.get(&key) {
        return Ok(found);
    }
    let mut flags = class.flags().clone();
    for (name, value) in &key.1 {
        if !flags.flag_mut(name).is_some_and(|flag| flag.set(value)) {
            return Err(crate::not_ported(&format!("a generator's own {name}")));
        }
    }
    let set = key.1.clone();
    let found: &'static CustomGenerator =
        Box::leak(Box::new(CustomGenerator { class, set, flags }));
    classes.insert(key, found);
    Ok(found)
}

impl Dialect {
    /// The `Generator` class attribute `name`; `None` for one that a subclass cannot set.
    pub fn generator_flag(&self, name: &str) -> Option<FlagValue> {
        let mut flags = self.generator_flags().clone();
        flags.flag_mut(name).map(|flag| flag.value())
    }

    pub(crate) fn generator_flags(&self) -> &'static GeneratorFlags {
        match self.custom_generator {
            Some(custom) => &custom.flags,
            None => self.data.generator.flags(),
        }
    }

    /// Sets `Generator` class attributes, as the body of a subclass does. The classes made this
    /// way are kept for ever, one per distinct set of values.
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
        let (class, mut set) = match self.custom_generator {
            Some(found) => (found.class, found.set.clone()),
            None => (self.data.generator, BTreeMap::new()),
        };
        set.extend(values);
        if !set.is_empty() {
            self.custom_generator = Some(custom(class, set)?);
        }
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
