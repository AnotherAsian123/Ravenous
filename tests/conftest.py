"""Test environment: must be set before any ``app`` module is imported,
because ``app.config.settings`` is constructed at import time."""

import os

os.environ.setdefault("CONFIG_DIR", "dev-config")
os.environ.setdefault("DOWNLOADS_DIR", "dev-downloads")
