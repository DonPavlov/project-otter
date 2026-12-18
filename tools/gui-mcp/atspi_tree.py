#!/usr/bin/python3
"""Prints the accessibility tree of the Otter window as JSON: [{role, name, x, y, w, h}].
Run with the system Python (needs python-gobject and at-spi2-core) on the test session's D-Bus."""

import json
import sys

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

LIMIT = 5000


def safe(f, default=None):
    try:
        return f()
    except Exception:
        return default


def walk(node, out, depth=0):
    if len(out) >= LIMIT or depth > 60:
        return
    name = safe(node.get_name, "") or ""
    role = safe(node.get_role_name, "") or ""
    ext = safe(lambda: node.get_extents(Atspi.CoordType.SCREEN))
    if ext and ext.width > 0 and ext.height > 0 and (name.strip() or role in ("entry", "text")):
        out.append({"role": role, "name": name, "x": ext.x, "y": ext.y, "w": ext.width, "h": ext.height})
    for i in range(safe(node.get_child_count, 0)):
        c = safe(lambda: node.get_child_at_index(i))
        if c is not None:
            walk(c, out, depth + 1)


def main():
    want = sys.argv[1] if len(sys.argv) > 1 else "otter"
    desktop = Atspi.get_desktop(0)
    out = []
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if app is not None and want.lower() in (safe(app.get_name, "") or "").lower():
            walk(app, out)
    json.dump(out, sys.stdout, ensure_ascii=False)


if __name__ == "__main__":
    main()
