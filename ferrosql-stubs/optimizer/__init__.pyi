from typing import Any

from .optimizer import RULES as RULES
from .optimizer import optimize as optimize

def __getattr__(name: str) -> Any: ...
