"""`ferrosql.executor` and `ferrosql.planner`, over the classes and functions of executor.rs."""

import sys

exp = _parent.expressions

# Functions added to, or replacing, the built in ones of a query
ENV = {}
Table, Tables = exp.Table_, exp.Tables


class Step:
    """One step of a plan."""

    def __init__(self, fields):
        self.__dict__.update(fields)


class Scan(Step):
    pass


class Join(Step):
    pass


class Aggregate(Step):
    pass


class Sort(Step):
    pass


class SetOperation(Step):
    def __init__(self, fields):
        super().__init__(fields)
        # The core names the step by its operation
        self.op = getattr(exp, self.type_name)


_STEPS = {cls.__name__: cls for cls in (Scan, Join, Aggregate, Sort)}


class Plan(exp._Plan):
    _found = None

    def _graph(self):
        if self._found is None:
            root, fields = self._steps()
            steps = [_STEPS.get(f["type_name"], SetOperation)(f) for f in fields]
            for step in steps:
                step.dependencies = {steps[i] for i in step.dependencies}
                step.dependents = {steps[i] for i in step.dependents}
            self._found = steps[root]
        return self._found

    @property
    def root(self):
        return self._graph()

    @property
    def dag(self):
        dag, nodes = {}, [self.root]
        while nodes:
            node = nodes.pop()
            if node not in dag:
                dag[node] = set(node.dependencies)
                nodes.extend(node.dependencies)
        return dag

    @property
    def leaves(self):
        return (node for node, deps in self.dag.items() if not deps)


# py: executor/__init__.py::execute
def execute(sql, schema=None, dialect=None, tables=None):
    if isinstance(schema, sys.modules["ferrosql.schema"].Schema):
        schema = schema.mapping
    return exp._execute(sql, schema, dialect, tables, ENV)


# py: executor/table.py::ensure_tables
def ensure_tables(d, dialect=None):
    if isinstance(d, Tables):
        return d
    return Tables(d or {}, dialect)


class _Context:
    def __init__(self, executor):
        self.executor = executor

    def eval(self, code):
        return self.executor._eval(code)


class PythonExecutor(exp._PythonExecutor):
    def __new__(cls, env=None, tables=None):
        return super().__new__(cls, {**ENV, **(env or {})}, tables)

    def __init__(self, env=None, tables=None):
        pass

    def context(self, tables):
        if tables:
            raise NotImplementedError("PythonExecutor.context(tables)")
        return _Context(self)

    def generate(self, expression):
        return expression


_module("planner", Plan=Plan, Step=Step, Scan=Scan, Join=Join, Aggregate=Aggregate, Sort=Sort, SetOperation=SetOperation)
_module("executor.env", ENV=ENV)
_module("executor.table", Table=Table, Tables=Tables, ensure_tables=ensure_tables)
_module("executor.python", PythonExecutor=PythonExecutor)
_module("executor", execute)
