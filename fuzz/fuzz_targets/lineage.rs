//! Column lineage, output schema, diagnostics and join lineage.
#![no_main]

mod input;

use ferrosql_core::check::check;
use ferrosql_core::join_lineage::join_lineage;
use ferrosql_core::lineage::{Options, lineage};
use ferrosql_core::optimizer::schema::MappingSchema;
use ferrosql_core::output_schema::output_schema;
use ferrosql_core::partial_lineage::partial_lineage;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((read, _, sql)) = input::split(data) else {
        return;
    };
    let _ = partial_lineage(sql, &read, |_, _, _| None);
    let _ = output_schema(sql, &read, |_, _, _| None);
    let _ = check(sql, &read, &[], |_, _, _| None);
    let _ = join_lineage(&[sql], &read, |_, _, _| None);
    if let Ok(mut schema) = MappingSchema::empty(read.clone()) {
        let _ = lineage(Some("a"), sql, &mut schema, &read, Options::default());
    }
});
