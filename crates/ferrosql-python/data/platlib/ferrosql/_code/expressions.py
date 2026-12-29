"""`ferrosql.expressions`: sqlglot's expression classes over the Rust tree.

The tree and its operations live in Rust (`Node`, expressions.rs). This file only holds what has
to be Python: the live views of `args`, `meta` and lists, and the members that call class
attributes. expressions_classes.py, generated, is executed after it in the same namespace.
"""

import copy as _copy
import datetime
import weakref as _weakref
from collections.abc import MutableMapping
from enum import Enum

_LISTS = _weakref.WeakValueDictionary()


def _list_view(node, key):
    """The one live view of a list arg (`key=None`: the comments), so `a.x is a.x`."""
    view = _LISTS.get((id(node), key))
    if view is None:
        view = _LISTS[id(node), key] = _List(node, key)
    return view


def _detach(node, key, value=None):
    """Before an arg is replaced: a view of the old list keeps its items, as the list would."""
    view = _LISTS.get((id(node), key))
    if view is not None and view is not value:
        view.frozen = view._read()
        del _LISTS[id(node), key]


class _List:
    __slots__ = ("node", "key", "frozen", "__weakref__")
    __hash__ = None

    def __init__(self, node, key):
        self.node, self.key, self.frozen = node, key, None

    # isinstance(view, list) holds
    __class__ = property(lambda self: list)

    def _read(self):
        return self.node._read(self.key) if self.frozen is None else self.frozen

    def _write(self, items):
        if self.frozen is None:
            self.node._write(self.key, items)

    def __len__(self):
        return self.node._len(self.key) if self.frozen is None else len(self.frozen)

    def __getitem__(self, index):
        if self.frozen is None and type(index) is int:
            return self.node._item(self.key, index)
        return self._read()[index]

    def __iter__(self):
        # Reads the list on every step, like a list iterator
        index = 0
        while index < len(self):
            yield self[index]
            index += 1

    def __eq__(self, other):
        return self._read() == (other._read() if type(other) is _List else other)

    def __deepcopy__(self, memo):
        return _copy.deepcopy(self._read(), memo)

    def __reduce__(self):
        return list, (self._read(),)


def _reads(name):
    return lambda self, *args, **kwargs: getattr(self._read(), name)(*args, **kwargs)


def _writes(name):
    def method(self, *args, **kwargs):
        items = self._read()
        result = getattr(items, name)(*args, **kwargs)
        self._write(items)
        return self if name in ("__iadd__", "__imul__") else result

    return method


for _name in "__contains__ __reversed__ __repr__ __add__ __mul__ __rmul__ __lt__ __le__ __gt__ __ge__ count index copy".split():
    setattr(_List, _name, _reads(_name))
for _name in "__setitem__ __delitem__ __iadd__ __imul__ append extend insert pop remove reverse sort clear".split():
    setattr(_List, _name, _writes(_name))


class _Map(MutableMapping):
    """A live view of `node.args` or `node.meta`. Writes are raw dict writes: no parent links."""

    __slots__ = ("node", "space")
    __class__ = property(lambda self: dict)

    def __init__(self, node, space):
        self.node, self.space = node, space

    def __getitem__(self, key):
        found, value = self.node._lookup(self.space, key)
        if not found:
            raise KeyError(key)
        return _list_view(self.node, key) if value is _LIST else value

    def __setitem__(self, key, value):
        if self.space == "args":
            _detach(self.node, key, value)
        self.node._put(self.space, key, value)

    def __delitem__(self, key):
        if self.space == "args":
            _detach(self.node, key)
        if not self.node._del(self.space, key):
            raise KeyError(key)

    def __iter__(self):
        return iter(self.node._keys(self.space))

    def __len__(self):
        return len(self.node._keys(self.space))

    def copy(self):
        return {key: self[key] for key in self}

    # Snapshot views: unlike MutableMapping's, these can be reversed
    def keys(self):
        return self.copy().keys()

    def values(self):
        return self.copy().values()

    def items(self):
        return self.copy().items()

    def __repr__(self):
        return repr(self.copy())

    def __deepcopy__(self, memo):
        return _copy.deepcopy(self.copy(), memo)

    def __reduce__(self):
        return dict, (self.copy(),)


def _unported(name):
    def method(*args, **kwargs):
        raise NotImplementedError(f"{name} is not ported yet")

    return method


def _text(node):
    """`str(node)`, which is its SQL; `repr` while there is no printer."""
    try:
        return str(node)
    except NotImplementedError:
        return repr(node)


class Expr(Node):
    """The base class for all expressions in a syntax tree. Each Expr encapsulates any necessary
    context, such as its child expressions, their names (arg keys), and whether a given child expression
    is optional or not.

    Attributes:
        key: a unique key for each class in the Expr hierarchy. This is useful for hashing
            and representing expressions as strings.
        arg_types: determines the arguments (child nodes) supported by an expression. It maps
            arg keys to booleans that indicate whether the corresponding args are optional.
        parent: a reference to the parent expression (or None, in case of root expressions).
        arg_key: the arg key an expression is associated with, i.e. the name its parent expression
            uses to refer to it.
        index: the index of an expression if it is inside of a list argument in its parent.
        comments: a list of comments that are associated with a given expression. This is used in
            order to preserve comments when transpiling SQL code.
        type: the `sqlglot.expressions.DataType` type of an expression. This is inferred by the
            optimizer, in order to enable some transformations that require type information.
        meta: a dictionary that can be used to store useful metadata for a given expression.

    Example:
        >>> class Foo(Expr):
        ...     arg_types = {"this": True, "expression": False}

        The above definition informs us that Foo is an Expr that requires an argument called
        "this" and may also optionally receive an argument called "expression".

    Args:
        args: a mapping used for retrieving the arguments of an expression, given their arg keys.
    """

    key = "expression"
    arg_types = {"this": True}
    required_args = {"this"}
    is_var_len_args = False
    var_len_arg_key = "expressions"
    _hash_raw_args = False
    is_subquery = False
    is_cast = False
    is_data_type = False
    is_primitive = False

    def __init_subclass__(cls, **kwargs):
        super().__init_subclass__(**kwargs)
        cls.key = cls.__name__.lower()
        cls.required_args = {k for k, v in cls.arg_types.items() if v}
        cls.__doc__ = cls.__doc__ or ""

    def __init__(self, **args):
        self._init(args)

    @property
    def args(self):
        return _Map(self, "args")

    @args.setter
    def args(self, value):
        value = dict(value)
        view = self.args
        view.clear()
        view.update(value)

    def _get(self, key):
        found, value = self._lookup("args", key)
        return _list_view(self, key) if value is _LIST else value

    @property
    def this(self):
        return self._get("this")

    @property
    def expression(self):
        return self._get("expression")

    @property
    def expressions(self):
        return self._get("expressions") or []

    @property
    def comments(self):
        return _list_view(self, None) if self._has_comments() else None

    @comments.setter
    def comments(self, value):
        _detach(self, None, value)
        self._write(None, value)

    @property
    def meta(self):
        self._has_meta(True)
        return _Map(self, "meta")

    @property
    def _meta(self):
        return _Map(self, "meta") if self._has_meta() else None

    @_meta.setter
    def _meta(self, value):
        view = _Map(self, "meta")
        view.clear()
        view.update(value or {})
        self._has_meta(value is not None)

    def meta_get(self, key, default=None):
        meta = self._meta
        return meta.get(key, default) if meta is not None else default

    # py: expressions/core.py::Expression.type
    @property
    def type(self):
        if self.is_data_type:
            return self
        if self.is_cast:
            return self._type or self.to
        return self._type

    @type.setter
    def type(self, dtype):
        if dtype and type(dtype).__name__ != "DataType":
            dtype = DataType.build(dtype)
        self._type = dtype

    def is_type(self, *dtypes):
        return self._is_type(dtypes, False)

    def set(self, arg_key, value, index=None, overwrite=True):
        if index is None:
            _detach(self, arg_key, value)
        elif type(self._get(arg_key)) is tuple:
            raise TypeError("'tuple' object does not support item assignment")
        self._set(arg_key, value, index, overwrite)

    # py: expressions/core.py::Expression._set_parent
    def _set_parent(self, arg_key, value, index=None):
        if isinstance(value, Expr):
            value.parent, value.arg_key, value.index = self, arg_key, index
        elif isinstance(value, list):
            for i, v in enumerate(value):
                if isinstance(v, Expr):
                    v.parent, v.arg_key, v.index = self, arg_key, i

    def set_kwargs(self, kwargs):
        if kwargs:
            for k, v in kwargs.items():
                self.set(k, v)
        return self

    def iter_expressions(self, reverse=False):
        return self._iter_expressions(reverse)

    def __iter__(self):
        if "expressions" in self.arg_types:
            return iter(self.args.get("expressions") or [])
        raise TypeError(f"'{self.__class__.__name__}' object is not iterable")

    def __deepcopy__(self, memo):
        return self.copy()

    def __copy__(self):
        return self.copy()

    def to_py(self):
        return self._to_py()

    def assert_is(self, type_):
        """Assert that this `Expr` is an instance of `type_`.

        If it is NOT an instance of `type_`, this raises an assertion error.
        Otherwise, this returns this expression.

        Examples:
            This is useful for type security in chained expressions:

            >>> import sqlglot
            >>> sqlglot.parse_one("SELECT x from y").assert_is(sqlglot.exp.Select).select("z").sql()
            'SELECT x, z FROM y'
        """
        if not isinstance(self, type_):
            name = getattr(type_, "__name__", "")
            found = (module for module, names in _SQLGLOT_MODULES.items() if name in names.split())
            module = next(found, None) if globals().get(name) is type_ else None
            shown = f"<class '{module}.{name}'>" if module else type_
            raise AssertionError(f"{_text(self)} is not {shown}.")
        return self

    def update_positions(self, other=None, line=None, col=None, start=None, end=None):
        self._update_positions(other, (line, col, start, end))
        return self

    def pipe(self, func, *args, **kwargs):
        return func(self, *args, **kwargs)

    def apply(self, func, *args, **kwargs):
        func(self, *args, **kwargs)
        return self


class Expression(Expr):
    __slots__ = ()


# py: expressions/core.py::Expr, the operators: thin declarations over the Rust builders
for _name, _kind in {
    "is_": "Is", "like": "Like", "ilike": "ILike", "eq": "EQ", "neq": "NEQ", "rlike": "RegexpLike",
    "__lt__": "LT", "__le__": "LTE", "__gt__": "GT", "__ge__": "GTE", "__add__": "Add", "__sub__": "Sub",
    "__mul__": "Mul", "__truediv__": "Div", "__floordiv__": "IntDiv", "__mod__": "Mod", "__pow__": "Pow",
    "__and__": "And", "__or__": "Or",
}.items():
    setattr(Expr, _name, lambda self, other, kind=_kind: _binop(self, kind, other))

for _name, _kind in {
    "__radd__": "Add", "__rsub__": "Sub", "__rmul__": "Mul", "__rtruediv__": "Div",
    "__rfloordiv__": "IntDiv", "__rmod__": "Mod", "__rpow__": "Pow", "__rand__": "And", "__ror__": "Or",
}.items():
    setattr(Expr, _name, lambda self, other, kind=_kind: _binop(self, kind, other, True))

Expr.__neg__ = lambda self: _unary(self, "neg")
Expr.__invert__ = lambda self: _unary(self, "not")
Expr.asc = lambda self, nulls_first=True: _unary(self, "asc", nulls_first)
Expr.desc = lambda self, nulls_first=False: _unary(self, "desc", nulls_first)
Expr.div = lambda self, other, typed=False, safe=False: _div(self, typed, safe, other)
Expr.__getitem__ = lambda self, other: _getitem(self, other)
Expr.between = lambda self, *args, **kwargs: _between(self, *args, **kwargs)
Expr.isin = lambda self, *expressions, **kwargs: _isin(self, expressions, kwargs)
Expr.and_ = lambda self, *expressions, **kwargs: and_(self, *expressions, **kwargs)
Expr.or_ = lambda self, *expressions, **kwargs: or_(self, *expressions, **kwargs)
Expr.not_ = lambda self, copy=True: not_(self, copy=copy)
Expr.as_ = lambda self, alias, **kwargs: alias_(self, alias, **kwargs)

Expr.and_.__doc__ = """AND this condition with one or multiple expressions.

Example:
    >>> condition("x=1").and_("y=1").sql()
    'x = 1 AND y = 1'

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
    dialect: the dialect used to parse the input expression.
    copy: whether to copy the involved expressions (only applies to Exprs).
    wrap: whether to wrap the operands in `Paren`s. This is true by default to avoid
        precedence issues, but can be turned off when the produced AST is too deep and
        causes recursion-related issues.
    opts: other options to use to parse the input expressions.

Returns:
    The new And condition.
"""
Expr.not_.__doc__ = """Wrap this condition with NOT.

Example:
    >>> condition("x=1").not_().sql()
    'NOT x = 1'

Args:
    copy: whether to copy this object.

Returns:
    The new Not instance.
"""
Expr.or_.__doc__ = """OR this condition with one or multiple expressions.

Example:
    >>> condition("x=1").or_("y=1").sql()
    'x = 1 OR y = 1'

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
    dialect: the dialect used to parse the input expression.
    copy: whether to copy the involved expressions (only applies to Exprs).
    wrap: whether to wrap the operands in `Paren`s. This is true by default to avoid
        precedence issues, but can be turned off when the produced AST is too deep and
        causes recursion-related issues.
    opts: other options to use to parse the input expressions.

Returns:
    The new Or condition.
"""

Expr.dump = lambda self: _dump(self)
Expr.load = classmethod(lambda cls, obj: _load(obj))
Expr.__reduce__ = lambda self: (_load, (_dump(self),))
Expr.to_s = lambda self: self._text(True)


class _AutoName(Enum):
    def into_expr(self, **kwargs):
        return DataType(this=self).set_kwargs(kwargs)


DType = _AutoName("DType", _DTYPES, module=__name__, qualname="DType")


# py: expressions/core.py::Func.sql_names
def _sql_names(cls):
    if cls is Func:
        raise NotImplementedError("SQL name is only supported by concrete function implementations")
    return cls._sql_names or [_camel_to_snake_case(cls.__name__)]


# py: expressions/core.py::Func.sql_name
def _sql_name(cls):
    sql_names = cls.sql_names()
    assert sql_names, f"Expected non-empty 'sql_names' for Func: {cls.__name__}."
    return sql_names[0]


def _default_parser_mappings(cls):
    return {name: cls.from_arg_list for name in cls.sql_names()}


# py: expressions/query.py::SetOperation.selects
def _left_selects(self):
    # A loop: a long chain of unions is nested in `this`
    side = self.this.unnest()
    while isinstance(side, SetOperation):
        side = side.this.unnest()
    return side.selects if isinstance(side, Selectable) else []


def _finish():
    """Attaches what needs the generated classes to exist."""
    for cls in _CLASSES:
        Node._register(cls, cls.__name__)
    Node._freeze_registry()
    for cls, members in (
        (Literal, {"number": classmethod(_literal_number), "to_py": Expr.to_py,
                   # sqlglot returns the arg itself, not a bool
                   "is_string": property(lambda self: self.args["is_string"]),
                   "string": classmethod(lambda cls, string: cls(this=str(string), is_string=True))}),
        *((cls, {"to_py": Expr.to_py}) for cls in (Neg, Null, Boolean)),
        (Func, {"from_arg_list": classmethod(_from_arg_list), "sql_names": classmethod(_sql_names),
                "sql_name": classmethod(_sql_name), "_sql_names": [],
                "default_parser_mappings": classmethod(_default_parser_mappings)}),
        (Cast, {"is_type": Expr.is_type}),
        (DataType, {"build": classmethod(_build_data_type),
                    "is_type": lambda self, *dtypes, check_nullable=False: self._is_type(dtypes, check_nullable)}),
    ):
        for name, member in members.items():
            setattr(cls, name, member)
    classes = {cls.__name__: cls for cls in _CLASSES}
    queries = {
        "select", "from_", "group_by", "sort_by", "cluster_by", "order_by", "limit", "offset", "where",
        "having", "qualify", "lateral", "window", "distinct", "join", "with_", "subquery", "union",
        "intersect", "except_", "delete", "returning", "on", "using", "ctas", "lock", "hint",
        "when", "else_", "set_", "table", "to_dot",
    }
    for name, attr, form, key in _ACCESSORS:
        setattr(classes[name], attr, property(_accessor(form, key)))
    for name, members in _UNPORTED.items():
        for member in members:
            if member in vars(classes[name]):
                continue
            if member in queries:
                value = _query(member)
            elif member == "selects":
                value = property(_selects)
            elif member == "ctes":
                value = property(_ctes)
            elif member == "named_selects":
                value = property(_named_selects)
            else:
                value = _unported(f"{name}.{member}")
            setattr(classes[name], member, value)
    # The list of the query itself, so that assigning into it changes the tree
    SetOperation.selects = property(_left_selects)
    DerivedTable.selects = property(lambda self: self.this.selects if isinstance(self.this, Query) else [])
    DDL.selects = property(lambda self: self.expression.selects if isinstance(self.expression, Query) else [])
    # `table` of an update is a method, unlike the accessor of a column
    Update.table = _query("table")
    for cls in (Delete, Insert, Update):
        cls.returning = _query("returning")
    Update.where, Update.from_, Update.with_ = _query("where"), _query("from_"), _query("with_")
    Update.set_, Insert.with_, Delete.where = _query("set_"), _query("with_"), _query("where")
    Pivot.output_columns = lambda self, pre_pivot_columns: _output_columns(self, pre_pivot_columns)
    Tuple.isin = lambda self, *expressions, **kwargs: _isin(self, expressions, kwargs)
    Properties.from_dict = classmethod(lambda cls, properties_dict: properties_from_dict(properties_dict))
    Subquery.unwrap = lambda self: _unwrap(self)
    for cls in (Column, Table, Dot):
        cls.parts = property(_parts)
    Dot.build = classmethod(lambda cls, expressions: _dot_build(list(expressions)))
    DataType.from_str = classmethod(
        lambda cls, dtype, dialect=None, udt=False, **kwargs: cls.build(dtype, dialect, udt, **kwargs)
    )
    for name in _UNPORTED_FUNCTIONS:
        if name not in globals():
            globals()[name] = _unported(name)
    classes["IntervalOp"].interval = lambda self: _interval(self)
    classes["DML"].returning.__doc__ = """Set the RETURNING expression. Not supported by all dialects.

Example:
    >>> Delete().delete("tbl").returning("*", dialect="postgres").sql()
    'DELETE FROM tbl RETURNING *'

Args:
    expression: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    Delete: the modified expression.
"""
    classes["Delete"].delete.__doc__ = """Create a DELETE expression or replace the table on an existing DELETE expression.

Example:
    >>> Delete().delete("tbl").sql()
    'DELETE FROM tbl'

Args:
    table: the table from which to delete.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    Delete: the modified expression.
"""
    classes["Delete"].where.__doc__ = """Append to or set the WHERE expressions.

Example:
    >>> Delete().delete("tbl").where("x = 'a' OR x < 'b'").sql()
    "DELETE FROM tbl WHERE x = 'a' OR x < 'b'"

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
        Multiple expressions are combined with an AND operator.
    append: if `True`, AND the new expressions to any existing expression.
        Otherwise, this resets the expression.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    Delete: the modified expression.
"""
    classes["Insert"].with_.__doc__ = """Append to or set the common table expressions.

Example:
    >>> import sqlglot
    >>> sqlglot.parse_one("INSERT INTO t SELECT x FROM cte").with_("cte", as_="SELECT * FROM tbl").sql()
    'WITH cte AS (SELECT * FROM tbl) INSERT INTO t SELECT x FROM cte'

Args:
    alias: the SQL code string to parse as the table name.
        If an `Expr` instance is passed, this is used as-is.
    as_: the SQL code string to parse as the table expression.
        If an `Expr` instance is passed, it will be used as-is.
    recursive: set the RECURSIVE part of the expression. Defaults to `False`.
    materialized: set the MATERIALIZED part of the expression.
    append: if `True`, add to any existing expressions.
        Otherwise, this resets the expressions.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified expression.
"""
    classes["Update"].from_.__doc__ = """Set the FROM expression.

Example:
    >>> Update().table("my_table").set_("x = 1").from_("baz").sql()
    'UPDATE my_table SET x = 1 FROM baz'

Args:
    expression : the SQL code strings to parse.
        If a `From` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `From`.
        If nothing is passed in then a from is not applied to the expression
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Update expression.
"""
    classes["Update"].set_.__doc__ = """Append to or set the SET expressions.

Example:
    >>> Update().table("my_table").set_("x = 1").sql()
    'UPDATE my_table SET x = 1'

Args:
    *expressions: the SQL code strings to parse.
        If `Expr` instance(s) are passed, they will be used as-is.
        Multiple expressions are combined with a comma.
    append: if `True`, add the new expressions to any existing SET expressions.
        Otherwise, this resets the expressions.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.
"""
    classes["Update"].table.__doc__ = """Set the table to update.

Example:
    >>> Update().table("my_table").set_("x = 1").sql()
    'UPDATE my_table SET x = 1'

Args:
    expression : the SQL code strings to parse.
        If a `Table` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `Table`.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Update expression.
"""
    classes["Update"].where.__doc__ = """Append to or set the WHERE expressions.

Example:
    >>> Update().table("tbl").set_("x = 1").where("x = 'a' OR x < 'b'").sql()
    "UPDATE tbl SET x = 1 WHERE x = 'a' OR x < 'b'"

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
        Multiple expressions are combined with an AND operator.
    append: if `True`, AND the new expressions to any existing expression.
        Otherwise, this resets the expression.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    Update: the modified expression.
"""
    classes["Update"].with_.__doc__ = """Append to or set the common table expressions.

Example:
    >>> Update().table("my_table").set_("x = 1").from_("baz").with_("baz", "SELECT id FROM foo").sql()
    'WITH baz AS (SELECT id FROM foo) UPDATE my_table SET x = 1 FROM baz'

Args:
    alias: the SQL code string to parse as the table name.
        If an `Expr` instance is passed, this is used as-is.
    as_: the SQL code string to parse as the table expression.
        If an `Expr` instance is passed, it will be used as-is.
    recursive: set the RECURSIVE part of the expression. Defaults to `False`.
    materialized: set the MATERIALIZED part of the expression.
    append: if `True`, add to any existing expressions.
        Otherwise, this resets the expressions.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified expression.
"""
    classes["Join"].on.__doc__ = """Append to or set the ON expressions.

Example:
    >>> import sqlglot
    >>> sqlglot.parse_one("JOIN x", into=Join).on("y = 1").sql()
    'JOIN x ON y = 1'

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
        Multiple expressions are combined with an AND operator.
    append: if `True`, AND the new expressions to any existing expression.
        Otherwise, this resets the expression.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Join expression.
"""
    classes["Join"].using.__doc__ = """Append to or set the USING expressions.

Example:
    >>> import sqlglot
    >>> sqlglot.parse_one("JOIN x", into=Join).using("foo", "bla").sql()
    'JOIN x USING (foo, bla)'

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
    append: if `True`, concatenate the new expressions to the existing "using" list.
        Otherwise, this resets the expression.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Join expression.
"""
    classes["Pivot"].output_columns.__doc__ = """Returns an ordered map of post-rename output column name -> pre-rename
source-side name, in the order the (UN)PIVOT produces them.

For callers that just want the names, iterate the dict (or call .keys()):
    >>> from sqlglot import parse_one, exp
    >>> piv = parse_one("SELECT * FROM t UNPIVOT(val FOR name IN (a, b))").find(exp.Pivot)
    >>> list(piv.output_columns(["a", "b", "c"]))
    ['c', 'name', 'val']

AST shape:
    PIVOT(SUM(val) FOR name IN ('a', 'b')):
        expressions: aggregate(s), e.g. [Sum(this=Column(val))]
        fields:      [In(this=Column(name), expressions=[Literal('a'), Literal('b')])]
        columns:     optional explicit output identifiers (e.g. set by Snowflake)

    UNPIVOT(val FOR name IN (a, b)):
        expressions: value Identifier(s), or Tuple(Identifiers) for multi-value
        fields:      [In(this=Identifier(name), expressions=[Column(a), Column(b)])]
                     For literal-aliased entries (`a AS 'x'`) the IN expressions
                     are wrapped in PivotAlias(this=Column, alias=Literal).

Args:
    pre_pivot_columns: Columns visible to the operator before it runs
        (e.g. the source table or subquery's projections).
"""
    classes["Query"].except_.__doc__ = """Builds an EXCEPT expression.

Example:
    >>> import sqlglot
    >>> sqlglot.parse_one("SELECT * FROM foo").except_("SELECT * FROM bla").sql()
    'SELECT * FROM foo EXCEPT SELECT * FROM bla'

Args:
    expressions: the SQL code strings.
        If `Expr` instance are passed, they will be used as-is.
    distinct: set the DISTINCT flag if and only if this is true.
    dialect: the dialect used to parse the input expression.
    opts: other options to use to parse the input expressions.

Returns:
    The new Except expression.
"""
    classes["Query"].intersect.__doc__ = """Builds an INTERSECT expression.

Example:
    >>> import sqlglot
    >>> sqlglot.parse_one("SELECT * FROM foo").intersect("SELECT * FROM bla").sql()
    'SELECT * FROM foo INTERSECT SELECT * FROM bla'

Args:
    expressions: the SQL code strings.
        If `Expr` instances are passed, they will be used as-is.
    distinct: set the DISTINCT flag if and only if this is true.
    dialect: the dialect used to parse the input expression.
    opts: other options to use to parse the input expressions.

Returns:
    The new Intersect expression.
"""
    classes["Query"].limit.__doc__ = """Adds a LIMIT clause to this query.

Example:
    >>> Select().select("1").union(Select().select("1")).limit(1).sql()
    'SELECT 1 UNION SELECT 1 LIMIT 1'

Args:
    expression: the SQL code string to parse.
        This can also be an integer.
        If a `Limit` instance is passed, it will be used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `Limit`.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    A limited Select expression.
"""
    classes["Query"].offset.__doc__ = """Set the OFFSET expression.

Example:
    >>> Select().from_("tbl").select("x").offset(10).sql()
    'SELECT x FROM tbl OFFSET 10'

Args:
    expression: the SQL code string to parse.
        This can also be an integer.
        If a `Offset` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `Offset`.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Query"].order_by.__doc__ = """Set the ORDER BY expression.

Example:
    >>> Select().from_("tbl").select("x").order_by("x DESC").sql()
    'SELECT x FROM tbl ORDER BY x DESC'

Args:
    *expressions: the SQL code strings to parse.
        If a `Group` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `Order`.
    append: if `True`, add to any existing expressions.
        Otherwise, this flattens all the `Order` expression into a single expression.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Query"].subquery.__doc__ = """Returns a `Subquery` that wraps around this query.

Example:
    >>> subquery = Select().select("x").from_("tbl").subquery()
    >>> Select().select("x").from_(subquery).sql()
    'SELECT x FROM (SELECT x FROM tbl)'

Args:
    alias: an optional alias for the subquery.
    copy: if `False`, modify this expression instance in-place.
"""
    classes["Query"].union.__doc__ = """Builds a UNION expression.

Example:
    >>> import sqlglot
    >>> sqlglot.parse_one("SELECT * FROM foo").union("SELECT * FROM bla").sql()
    'SELECT * FROM foo UNION SELECT * FROM bla'

Args:
    expressions: the SQL code strings.
        If `Expr` instances are passed, they will be used as-is.
    distinct: set the DISTINCT flag if and only if this is true.
    dialect: the dialect used to parse the input expression.
    opts: other options to use to parse the input expressions.

Returns:
    The new Union expression.
"""
    classes["Query"].where.__doc__ = """Append to or set the WHERE expressions.

Examples:
    >>> Select().select("x").from_("tbl").where("x = 'a' OR x < 'b'").sql()
    "SELECT x FROM tbl WHERE x = 'a' OR x < 'b'"

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
        Multiple expressions are combined with an AND operator.
    append: if `True`, AND the new expressions to any existing expression.
        Otherwise, this resets the expression.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified expression.
"""
    classes["Query"].with_.__doc__ = """Append to or set the common table expressions.

Example:
    >>> Select().with_("tbl2", as_="SELECT * FROM tbl").select("x").from_("tbl2").sql()
    'WITH tbl2 AS (SELECT * FROM tbl) SELECT x FROM tbl2'

Args:
    alias: the SQL code string to parse as the table name.
        If an `Expr` instance is passed, this is used as-is.
    as_: the SQL code string to parse as the table expression.
        If an `Expr` instance is passed, it will be used as-is.
    recursive: set the RECURSIVE part of the expression. Defaults to `False`.
    materialized: set the MATERIALIZED part of the expression.
    append: if `True`, add to any existing expressions.
        Otherwise, this resets the expressions.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    scalar: if `True`, this is a scalar common table expression.
    opts: other options to use to parse the input expressions.

Returns:
    The modified expression.
"""
    classes["Select"].cluster_by.__doc__ = """Set the CLUSTER BY expression.

Example:
    >>> Select().from_("tbl").select("x").cluster_by("x").sql(dialect="hive")
    'SELECT x FROM tbl CLUSTER BY x'

Args:
    *expressions: the SQL code strings to parse.
        If a `Group` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `Cluster`.
    append: if `True`, add to any existing expressions.
        Otherwise, this flattens all the `Order` expression into a single expression.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Select"].ctas.__doc__ = """Convert this expression to a CREATE TABLE AS statement.

Example:
    >>> Select().select("*").from_("tbl").ctas("x").sql()
    'CREATE TABLE x AS SELECT * FROM tbl'

Args:
    table: the SQL code string to parse as the table name.
        If another `Expr` instance is passed, it will be used as-is.
    properties: an optional mapping of table properties
    dialect: the dialect used to parse the input table.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input table.

Returns:
    The new Create expression.
"""
    classes["Select"].distinct.__doc__ = """Set the OFFSET expression.

Example:
    >>> Select().from_("tbl").select("x").distinct().sql()
    'SELECT DISTINCT x FROM tbl'

Args:
    ons: the expressions to distinct on
    distinct: whether the Select should be distinct
    copy: if `False`, modify this expression instance in-place.

Returns:
    Select: the modified expression.
"""
    classes["Select"].from_.__doc__ = """Set the FROM expression.

Example:
    >>> Select().from_("tbl").select("x").sql()
    'SELECT x FROM tbl'

Args:
    expression : the SQL code strings to parse.
        If a `From` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `From`.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Select"].group_by.__doc__ = """Set the GROUP BY expression.

Example:
    >>> Select().from_("tbl").select("x", "COUNT(1)").group_by("x").sql()
    'SELECT x, COUNT(1) FROM tbl GROUP BY x'

Args:
    *expressions: the SQL code strings to parse.
        If a `Group` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `Group`.
        If nothing is passed in then a group by is not applied to the expression
    append: if `True`, add to any existing expressions.
        Otherwise, this flattens all the `Group` expression into a single expression.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Select"].having.__doc__ = """Append to or set the HAVING expressions.

Example:
    >>> Select().select("x", "COUNT(y)").from_("tbl").group_by("x").having("COUNT(y) > 3").sql()
    'SELECT x, COUNT(y) FROM tbl GROUP BY x HAVING COUNT(y) > 3'

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
        Multiple expressions are combined with an AND operator.
    append: if `True`, AND the new expressions to any existing expression.
        Otherwise, this resets the expression.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Select"].hint.__doc__ = """Set hints for this expression.

Examples:
    >>> Select().select("x").from_("tbl").hint("BROADCAST(y)").sql(dialect="spark")
    'SELECT /*+ BROADCAST(y) */ x FROM tbl'

Args:
    hints: The SQL code strings to parse as the hints.
        If an `Expr` instance is passed, it will be used as-is.
    dialect: The dialect used to parse the hints.
    copy: If `False`, modify this expression instance in-place.

Returns:
    The modified expression.
"""
    classes["Select"].join.__doc__ = """Append to or set the JOIN expressions.

Example:
    >>> Select().select("*").from_("tbl").join("tbl2", on="tbl1.y = tbl2.y").sql()
    'SELECT * FROM tbl JOIN tbl2 ON tbl1.y = tbl2.y'

    >>> Select().select("1").from_("a").join("b", using=["x", "y", "z"]).sql()
    'SELECT 1 FROM a JOIN b USING (x, y, z)'

    Use `join_type` to change the type of join:

    >>> Select().select("*").from_("tbl").join("tbl2", on="tbl1.y = tbl2.y", join_type="left outer").sql()
    'SELECT * FROM tbl LEFT OUTER JOIN tbl2 ON tbl1.y = tbl2.y'

Args:
    expression: the SQL code string to parse.
        If an `Expr` instance is passed, it will be used as-is.
    on: optionally specify the join "on" criteria as a SQL string.
        If an `Expr` instance is passed, it will be used as-is.
    using: optionally specify the join "using" criteria as a SQL string.
        If an `Expr` instance is passed, it will be used as-is.
    append: if `True`, add to any existing expressions.
        Otherwise, this resets the expressions.
    join_type: if set, alter the parsed join type.
    join_alias: an optional alias for the joined source.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    Select: the modified expression.
"""
    classes["Select"].lateral.__doc__ = """Append to or set the LATERAL expressions.

Example:
    >>> Select().select("x").lateral("OUTER explode(y) tbl2 AS z").from_("tbl").sql()
    'SELECT x FROM tbl LATERAL VIEW OUTER EXPLODE(y) tbl2 AS z'

Args:
    *expressions: the SQL code strings to parse.
        If an `Expr` instance is passed, it will be used as-is.
    append: if `True`, add to any existing expressions.
        Otherwise, this resets the expressions.
    dialect: the dialect used to parse the input expressions.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    classes["Select"].lock.__doc__ = """Set the locking read mode for this expression.

Examples:
    >>> Select().select("x").from_("tbl").where("x = 'a'").lock().sql("mysql")
    "SELECT x FROM tbl WHERE x = 'a' FOR UPDATE"

    >>> Select().select("x").from_("tbl").where("x = 'a'").lock(update=False).sql("mysql")
    "SELECT x FROM tbl WHERE x = 'a' FOR SHARE"

Args:
    update: if `True`, the locking type will be `FOR UPDATE`, else it will be `FOR SHARE`.
    copy: if `False`, modify this expression instance in-place.

Returns:
    The modified expression.
"""
    classes["Select"].sort_by.__doc__ = """Set the SORT BY expression.

Example:
    >>> Select().from_("tbl").select("x").sort_by("x DESC").sql(dialect="hive")
    'SELECT x FROM tbl SORT BY x DESC'

Args:
    *expressions: the SQL code strings to parse.
        If a `Group` instance is passed, this is used as-is.
        If another `Expr` instance is passed, it will be wrapped in a `SORT`.
    append: if `True`, add to any existing expressions.
        Otherwise, this flattens all the `Order` expression into a single expression.
    dialect: the dialect used to parse the input expression.
    copy: if `False`, modify this expression instance in-place.
    opts: other options to use to parse the input expressions.

Returns:
    The modified Select expression.
"""
    globals()["EXPR_CLASSES"] = {cls.key: cls for cls in _CLASSES}


def _query(name):
    return lambda self, *args, **kwargs: _query_method(self, name, args, kwargs)


# py: expressions/builders.py::select
def select(*expressions, **kwargs):
    """Initializes a syntax tree from one or multiple SELECT expressions.

    Example:
        >>> select("col1", "col2").from_("tbl").sql()
        'SELECT col1, col2 FROM tbl'

    Args:
        *expressions: the SQL code string to parse as the expressions of a
            SELECT statement. If an Expr instance is passed, this is used as-is.
        dialect: the dialect used to parse the input expressions (in the case that an
            input expression is a SQL string).
        **opts: other options to use to parse the input expressions (again, in the case
            that an input expression is a SQL string).

    Returns:
        Select: the syntax tree for the SELECT statement.
    """
    return Select().select(*expressions, **kwargs)


# py: expressions/builders.py::from_
def from_(expression, **kwargs):
    """Initializes a syntax tree from a FROM expression.

    Example:
        >>> from_("tbl").select("col1", "col2").sql()
        'SELECT col1, col2 FROM tbl'

    Args:
        *expression: the SQL code string to parse as the FROM expressions of a
            SELECT statement. If an Expr instance is passed, this is used as-is.
        dialect: the dialect used to parse the input expression (in the case that the
            input expression is a SQL string).
        **opts: other options to use to parse the input expressions (again, in the case
            that the input expression is a SQL string).

    Returns:
        Select: the syntax tree for the SELECT statement.
    """
    return Select().from_(expression, **kwargs)


def _accessor(form, key):
    return {
        "item": lambda self: self.args[key],
        "get": lambda self: self.args.get(key),
        "list": lambda self: self.args.get(key) or [],
        "text": lambda self: self.text(key),
        "upper": lambda self: self.text(key).upper(),
        "bool": lambda self: bool(self.args.get(key)),
        "kind": lambda self: self.args.get(key) and self.args.get(key).upper(),
        "kind_upper": lambda self: self.args[key].upper(),
        "this": lambda self: self.this,
        "expression": lambda self: self.expression,
        "expressions": lambda self: self.expressions,
    }[form]
