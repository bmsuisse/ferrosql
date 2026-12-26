from typing import Any

def __getattr__(name: str) -> Any: ...

# The builder, not the submodule of that name
array: Any
