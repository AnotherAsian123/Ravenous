"""Shared Jinja2 environment.

``asset_stamp`` changes on every process start and is appended to static
asset URLs, so browsers pick up new JS/CSS after each container update
instead of running stale cached copies.
"""

import time
from pathlib import Path

from fastapi.templating import Jinja2Templates

templates = Jinja2Templates(directory=Path(__file__).parent / "templates")
templates.env.globals["asset_stamp"] = str(int(time.time()))
