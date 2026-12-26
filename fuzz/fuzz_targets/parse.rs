//! tokenize, parse, generate (also read back), format and redact.
#![no_main]

mod input;

use ferrosql_core::format::{Options, format_sql};
use ferrosql_core::redact::redact;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((read, write, sql)) = input::split(data) else {
        return;
    };
    let _ = read.tokenize(sql);
    let _ = format_sql(sql, &read, &Options::default());
    let _ = redact(sql, &read);
    let Ok((mut ast, statements)) = read.parse(sql, Default::default()) else {
        return;
    };
    if let Ok(written) = write.generate_all(&mut ast, &statements, &Default::default()) {
        for sql in written {
            let _ = write.parse(&sql, Default::default());
        }
    }
});
