"""`ferrosql.schema` and `ferrosql.optimizer`, over the functions of `ferrosql.expressions`."""

ferrosql, exp = _parent, _parent.expressions


# schema
class Schema:
    pass


class MappingSchema(exp._MappingSchema, Schema):
    @property
    def dialect(self):
        return ferrosql.Dialect.get_or_raise(self._dialect_name)


def ensure_schema(schema, **kwargs):
    if isinstance(schema, Schema):
        return schema
    return MappingSchema(schema, **kwargs)


_module("schema", Schema=Schema, MappingSchema=MappingSchema, ensure_schema=ensure_schema)


# optimizer
def annotate_types(
    expression,
    schema=None,
    expression_metadata=None,
    coerces_to=None,
    dialect=None,
    overwrite_types=True,
):
    if expression_metadata is not None or coerces_to is not None:
        raise NotImplementedError("annotate_types(expression_metadata=, coerces_to=)")
    schema = ensure_schema(schema, dialect=dialect)
    return exp._annotate_types(expression, schema, overwrite_types)


def simplify(expression, constant_propagation=False, coalesce_simplification=False, dialect=None):
    return exp._simplify(expression, constant_propagation, coalesce_simplification, dialect)


def normalize(expression, dnf=False, max_distance=128):
    return exp._normalize(expression, dnf, max_distance)


def normalized(expression, dnf=False):
    return exp.normalized_(expression, dnf)


def normalization_distance(expression, dnf=False, max_=float("inf")):
    return exp._normalization_distance(expression, dnf, max_)


def normalize_identifiers(expression, dialect=None, store_original_column_identifiers=False):
    return exp._normalize_identifiers(expression, dialect, store_original_column_identifiers)


def optimize_joins(expression):
    return exp._optimize_joins(expression)


for _name, _functions in (
    ("annotate_types", (annotate_types,)),
    ("simplify", (simplify,)),
    ("normalize", (normalize, normalized, normalization_distance)),
    ("normalize_identifiers", (normalize_identifiers,)),
    ("optimize_joins", (optimize_joins,)),
):
    _module(f"optimizer.{_name}", *_functions)
