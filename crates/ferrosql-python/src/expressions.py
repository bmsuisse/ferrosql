"""`ferrosql.expressions`: sqlglot's expression classes over the Rust tree.

The tree and its operations live in Rust (`Node`, expressions.rs). This file only holds what has
to be Python: the live views of `args`, `meta` and lists, and the members that call class
attributes. expressions_classes.py, generated, is executed after it in the same namespace.
"""

import copy as _copy
import datetime
import weakref as _weakref
from collections.abc import MutableMapping
from decimal import Decimal, InvalidOperation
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
        dtype = self._type
        return dtype is not None and dtype.is_type(*dtypes)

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
        for vs in reversed(self.args.values()) if reverse else self.args.values():
            if isinstance(vs, list):
                for v in reversed(vs) if reverse else vs:
                    if isinstance(v, Expr):
                        yield v
            elif isinstance(vs, Expr):
                yield vs

    def __iter__(self):
        if "expressions" in self.arg_types:
            return iter(self.args.get("expressions") or [])
        raise TypeError(f"'{self.__class__.__name__}' object is not iterable")

    def __deepcopy__(self, memo):
        return self.copy()

    def __copy__(self):
        return self.copy()

    def to_py(self):
        raise ValueError(f"{_text(self)} cannot be converted to a Python object.")

    def assert_is(self, type_):
        if not isinstance(self, type_):
            raise AssertionError(f"{_text(self)} is not {type_}.")
        return self

    def error_messages(self, args=None):
        # sqlglot also rejects unknown args, but only when unittest or pytest is loaded
        if UNITTEST:
            for k in self.args:
                if k not in self.arg_types:
                    raise TypeError(f"Unexpected keyword: '{k}' for {self.__class__}")
        errors = []
        for k in self.required_args:
            v = self.args.get(k)
            if v is None or (isinstance(v, list) and not v):
                errors.append(f"Required keyword: '{k}' missing for {self.__class__}")
        if args and isinstance(self, Func) and len(args) > len(self.arg_types) and not self.is_var_len_args:
            errors.append(
                f"The number of provided arguments ({len(args)}) is greater than "
                f"the maximum number of supported arguments ({len(self.arg_types)})"
            )
        return errors

    def update_positions(self, other=None, line=None, col=None, start=None, end=None):
        if isinstance(other, Expr):
            meta = other._meta
            if meta:
                self.meta.update({k: meta[k] for k in POSITION_META_KEYS if k in meta})
        else:
            if other is not None:
                line, col, start, end = other.line, other.col, other.start, other.end
            self.meta.update(line=line, col=col, start=start, end=end)
        return self

    def pipe(self, func, *args, **kwargs):
        return func(self, *args, **kwargs)

    def apply(self, func, *args, **kwargs):
        func(self, *args, **kwargs)
        return self


class Expression(Expr):
    __slots__ = ()


# Members of sqlglot's `Expr` that need the parser, the generator, builders or serde.
for _name in (
    "sql __str__ __reduce__ to_s dump load and_ or_ not_ as_ _binop __getitem__ isin between is_ like ilike eq neq "
    "rlike div asc desc __lt__ __le__ __gt__ __ge__ __add__ __radd__ __sub__ __rsub__ __mul__ __rmul__ "
    "__truediv__ __rtruediv__ __floordiv__ __rfloordiv__ __mod__ __rmod__ __pow__ __rpow__ __and__ __rand__ "
    "__or__ __ror__ __neg__ __invert__"
).split():
    setattr(Expr, _name, _unported(f"Expr.{_name}"))


class _AutoName(Enum):
    def into_expr(self, **kwargs):
        return DataType(this=self).set_kwargs(kwargs)


DType = _AutoName("DType", _DTYPES, module=__name__, qualname="DType")


# py: expressions/core.py::Literal.number
def _number(cls, number):
    lit = cls(this=str(number), is_string=False)
    try:
        to_py = lit.to_py()
        if not isinstance(to_py, str) and to_py < 0:
            lit.set("this", str(to_py.copy_abs() if isinstance(to_py, Decimal) else abs(to_py)))
            return Neg(this=lit)
    except Exception:
        pass
    return lit


# py: expressions/core.py::Literal.to_py
def _literal_to_py(self):
    if self.is_number:
        try:
            return int(self.this)
        except ValueError:
            try:
                return Decimal(self.this)
            except InvalidOperation as e:
                raise ValueError(f"Invalid numeric literal: {self.this!r}") from e
    return self.this


# py: expressions/core.py::Neg.to_py
def _neg_to_py(self):
    if self.is_number:
        return self.this.to_py() * -1
    return Expr.to_py(self)


# py: expressions/core.py::Func.from_arg_list
def _from_arg_list(cls, args):
    if cls.is_var_len_args:
        all_arg_keys = tuple(cls.arg_types)
        var_len_index = all_arg_keys.index(cls.var_len_arg_key)
        args_dict = {arg_key: arg for arg, arg_key in zip(args, all_arg_keys[:var_len_index])}
        args_dict[cls.var_len_arg_key] = args[var_len_index:]
    else:
        args_dict = {arg_key: arg for arg, arg_key in zip(args, cls.arg_types)}
    return cls(**args_dict)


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


# py: expressions/datatypes.py::DataType.build (strings need the parser)
def _build(cls, dtype, dialect=None, udt=False, copy=True, **kwargs):
    if isinstance(dtype, str):
        raise NotImplementedError("DataType.build of a string needs the parser")
    if isinstance(dtype, DType):
        return cls(this=dtype).set_kwargs(kwargs)
    if isinstance(dtype, (Identifier, Dot)) and udt:
        return cls(this=DType.USERDEFINED, kind=dtype, **kwargs)
    if isinstance(dtype, cls):
        return dtype.copy() if copy else dtype
    raise ValueError(f"Invalid data type: {type(dtype)}. Expected str or DType")


# py: expressions/datatypes.py::DataType.is_type
def _data_type_is_type(self, *dtypes, check_nullable=False):
    self_is_nullable = self.args.get("nullable")
    for dtype in dtypes:
        other = DataType.build(dtype, copy=False, udt=True)
        if (
            other.expressions
            or (check_nullable and (self_is_nullable or other.args.get("nullable")))
            or self.this == DType.USERDEFINED
            or other.this == DType.USERDEFINED
        ):
            matches = self == other
        else:
            matches = self.this == other.this
        if matches:
            return True
    return False


def _finish():
    """Attaches what needs the generated classes to exist."""
    for cls in _CLASSES:
        Node._register(cls, cls.__name__)
    for cls, members in (
        (Literal, {"number": classmethod(_number), "to_py": _literal_to_py,
                   # sqlglot returns the arg itself, not a bool
                   "is_string": property(lambda self: self.args["is_string"]),
                   "string": classmethod(lambda cls, string: cls(this=str(string), is_string=True))}),
        (Neg, {"to_py": _neg_to_py}),
        (Null, {"to_py": lambda self: None}),
        (Boolean, {"to_py": lambda self: self.this}),
        (Func, {"from_arg_list": classmethod(_from_arg_list), "sql_names": classmethod(_sql_names),
                "sql_name": classmethod(_sql_name), "_sql_names": [],
                "default_parser_mappings": classmethod(_default_parser_mappings)}),
        (DataType, {"build": classmethod(_build), "is_type": _data_type_is_type}),
        (Cast, {"is_type": lambda self, *dtypes: self.to.is_type(*dtypes)}),
    ):
        for name, member in members.items():
            setattr(cls, name, member)
    classes = {cls.__name__: cls for cls in _CLASSES}
    for name, attr, form, key in _ACCESSORS:
        setattr(classes[name], attr, property(_accessor(form, key)))
    for name, members in _UNPORTED.items():
        for member in members:
            if member not in vars(classes[name]):
                setattr(classes[name], member, _unported(f"{name}.{member}"))
    for name in _UNPORTED_FUNCTIONS:
        globals()[name] = _unported(name)
    globals()["EXPR_CLASSES"] = {cls.key: cls for cls in _CLASSES}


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
