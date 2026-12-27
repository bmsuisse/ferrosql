//! qualify and the optimizer rules, over a small schema.
#![no_main]

mod input;

use ferrosql_core::optimizer::schema::{Mapping, MappingSchema};
use ferrosql_core::optimizer::{Options, optimize};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((read, write, sql)) = input::split(data) else {
        return;
    };
    let Ok((mut ast, root)) = read.parse_one(sql, Default::default()) else {
        return;
    };
    let columns = |names: [&str; 3]| Mapping::from_iter(names.map(|name| (name, "INT".into())));
    let tables = Mapping::from_iter([
        ("t", columns(["a", "b", "x"])),
        ("u", columns(["a", "c", "x"])),
    ]);
    let Ok(mut schema) = MappingSchema::from_mapping(tables, read.clone(), true) else {
        return;
    };
    if let Ok(root) = optimize(&mut ast, root, &read, &mut schema, Options::default()) {
        let _ = write.generate(&mut ast, root, Default::default());
    }
});
