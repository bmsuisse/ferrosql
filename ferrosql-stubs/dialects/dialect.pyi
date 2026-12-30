from typing import Any

from . import Dialect as Dialect
from . import Dialects as Dialects
from . import Generator as Generator
from . import NormalizationStrategy as NormalizationStrategy
from . import Parser as Parser
from . import Tokenizer as Tokenizer

def __getattr__(name: str) -> Any: ...
