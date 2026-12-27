//! An input is two bytes that pick the dialects, then the SQL. `seed.py` writes the same form.

use ferrosql_core::dialects::{DIALECTS, Dialect};

pub fn split(data: &[u8]) -> Option<(Dialect, Dialect, &str)> {
    let [read, write, sql @ ..] = data else {
        return None;
    };
    let dialect =
        |n: u8| Dialect::get_or_raise(DIALECTS[usize::from(n) % DIALECTS.len()].name).ok();
    Some((
        dialect(*read)?,
        dialect(*write)?,
        std::str::from_utf8(sql).ok()?,
    ))
}
