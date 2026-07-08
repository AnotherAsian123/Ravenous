"""Test environment: must be set before any ``app`` module is imported,
because ``app.config.settings`` is constructed at import time.

Uses test-* dirs (not dev-*) so a running dev server's open SQLite handle
never collides with test cleanup on Windows."""

import os

os.environ["CONFIG_DIR"] = "test-config"
os.environ["DOWNLOADS_DIR"] = "test-downloads"
