//! Port of `sqlglot/expressions/properties.py`.

use super::Convert;
use crate::ast::{Ast, Kind, NodeId};

// py: expressions/properties.py::Properties.NAME_TO_PROPERTY
const NAME_TO_PROPERTY: [(&str, Kind); 23] = [
    ("ALGORITHM", Kind::AlgorithmProperty),
    ("AUTO_INCREMENT", Kind::AutoIncrementProperty),
    ("CHARACTER SET", Kind::CharacterSetProperty),
    ("CLUSTERED_BY", Kind::ClusteredByProperty),
    ("COLLATE", Kind::CollateProperty),
    ("COMMENT", Kind::SchemaCommentProperty),
    ("CREDENTIALS", Kind::CredentialsProperty),
    ("DEFINER", Kind::DefinerProperty),
    ("DISTKEY", Kind::DistKeyProperty),
    ("DISTRIBUTED_BY", Kind::DistributedByProperty),
    ("DISTSTYLE", Kind::DistStyleProperty),
    ("ENGINE", Kind::EngineProperty),
    ("EXECUTE AS", Kind::ExecuteAsProperty),
    ("FORMAT", Kind::FileFormatProperty),
    ("LANGUAGE", Kind::LanguageProperty),
    ("LOCATION", Kind::LocationProperty),
    ("LOCK", Kind::LockProperty),
    ("PARTITIONED_BY", Kind::PartitionedByProperty),
    ("RETURNS", Kind::ReturnsProperty),
    ("ROW_FORMAT", Kind::RowFormatProperty),
    ("SORTKEY", Kind::SortKeyProperty),
    ("ENCODE", Kind::EncodeProperty),
    ("INCLUDE", Kind::IncludeProperty),
];

impl Ast {
    // py: expressions/properties.py::Properties.from_dict
    pub fn properties_from_dict(&mut self, properties: &[(&str, Convert)]) -> NodeId {
        let expressions: Vec<_> = properties
            .iter()
            .map(|(key, value)| {
                let upper = key.to_uppercase();
                match NAME_TO_PROPERTY.iter().find(|(name, _)| *name == upper) {
                    Some((_, kind)) => {
                        let this = self.convert(value, false);
                        self.create(*kind, [("this", this.into())])
                    }
                    None => {
                        let this = self.literal_string(key);
                        let value = self.convert(value, false);
                        let args = [("this", this.into()), ("value", value.into())];
                        self.create(Kind::Property, args)
                    }
                }
            })
            .collect();
        self.create(Kind::Properties, [("expressions", Ast::list(&expressions))])
    }
}
