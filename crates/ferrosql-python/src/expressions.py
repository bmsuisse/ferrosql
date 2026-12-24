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
    __slots__ = ()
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
        if not isinstance(self, type_):
            raise AssertionError(f"{_text(self)} is not {type_}.")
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

Expr.dump = lambda self: _dump(self)
Expr.load = classmethod(lambda cls, obj: _load(obj))
Expr.__reduce__ = lambda self: (_load, (_dump(self),))
Expr.to_s = _unported("Expr.to_s")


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


def _finish():
    """Attaches what needs the generated classes to exist."""
    for cls in _CLASSES:
        Node._register(cls, cls.__name__)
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
    # `table` of an update is a method, unlike the accessor of a column
    Update.table = _query("table")
    for cls in (Delete, Insert, Update):
        cls.returning = _query("returning")
    Update.where, Update.from_, Update.with_ = _query("where"), _query("from_"), _query("with_")
    Update.set_, Insert.with_, Delete.where = _query("set_"), _query("with_"), _query("where")
    Pivot.output_columns = lambda self, pre_pivot_columns: _output_columns(self, pre_pivot_columns)
    Tuple.isin = lambda self, *expressions, **kwargs: _isin(self, expressions, kwargs)
    Properties.from_dict = classmethod(lambda cls, properties: properties_from_dict(properties))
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
    globals()["EXPR_CLASSES"] = {cls.key: cls for cls in _CLASSES}


def _query(name):
    return lambda self, *args, **kwargs: _query_method(self, name, args, kwargs)


# py: expressions/builders.py::select
def select(*expressions, **kwargs):
    return Select().select(*expressions, **kwargs)


# py: expressions/builders.py::from_
def from_(expression, **kwargs):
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
