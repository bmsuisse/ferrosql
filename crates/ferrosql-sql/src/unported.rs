//! Dialect methods that have no implementation; reaching one fails the call instead of answering wrongly.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;

use crate::errors::SqlglotError;

pub(crate) struct Unported<C> {
    /// Each method name and the class whose version is missing, sorted by name.
    pub(crate) missing: Arc<[(&'static str, C)]>,
    reached: Cell<Option<(C, &'static str)>>,
}

impl<C: Copy + Debug> Unported<C> {
    pub fn of(missing: Arc<[(&'static str, C)]>) -> Self {
        Self {
            missing,
            reached: Cell::new(None),
        }
    }

    /// `lineage` is root first; the most derived class that overrides a name decides.
    pub fn new(
        lineage: &[C],
        overrides: fn(C) -> &'static [&'static str],
        ported: impl Fn(C, &str) -> bool,
    ) -> Self {
        let mut names = BTreeMap::new();
        for &class in lineage.iter().rev() {
            for &name in overrides(class) {
                names
                    .entry(name)
                    .or_insert_with(|| (!ported(class, name)).then_some(class));
            }
        }
        let missing = names.into_iter();
        Self {
            missing: missing
                .filter_map(|(name, class)| Some((name, class?)))
                .collect(),
            reached: Cell::new(None),
        }
    }

    #[inline]
    pub fn reach(&self, name: &str) {
        if !self.missing.is_empty() {
            self.record(name);
        }
    }

    fn record(&self, name: &str) {
        let found = self.missing.binary_search_by_key(&name, |(name, _)| name);
        if let Ok(at) = found
            && self.reached.get().is_none()
        {
            let (name, class) = self.missing[at];
            self.reached.set(Some((class, name)));
        }
    }

    /// `result`, unless a missing method was reached on the way to it.
    pub fn finish<T>(
        &self,
        suffix: &str,
        result: Result<T, SqlglotError>,
    ) -> Result<T, SqlglotError> {
        match self.reached.take() {
            Some((class, name)) => Err(crate::not_ported(&format!("{class:?}{suffix}.{name}"))),
            None => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overrides(class: u8) -> &'static [&'static str] {
        match class {
            0 => &["a_sql", "b_sql"],
            _ => &["b_sql"],
        }
    }

    #[test]
    fn the_first_missing_method_fails_the_call() {
        let unported = Unported::new(&[0, 1], overrides, |class, _| class == 1);
        unported.reach("b_sql");
        assert!(unported.finish("Generator", Ok(1)).is_ok());
        unported.reach("a_sql");
        unported.reach("a_sql");
        let found = unported.finish("Generator", Ok(1));
        let message = found.map_err(|error| error.to_string());
        assert!(message.is_err_and(|message| message.contains("0Generator.a_sql")));
    }
}
