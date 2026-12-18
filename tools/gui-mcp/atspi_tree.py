#!/usr/bin/python3
"""Prints the accessibility tree of the Otter window as JSON: [{role, name, x, y, w, h}].
Run with the system Python (needs python-gobject and at-spi2-core) on the test session's D-Bus."""

import json
import sys

LIMIT = 5000


def serve_bus(addr):
    from gi.repository import Gio, GLib
    xml = (
        "<node>"
        '<interface name="org.a11y.Bus"><method name="GetAddress"><arg direction="out" type="s"/></method></interface>'
        '<interface name="org.a11y.Status">'
        '<property name="IsEnabled" type="b" access="readwrite"/>'
        '<property name="ScreenReaderEnabled" type="b" access="readwrite"/>'
        "</interface></node>"
    )
    info = Gio.DBusNodeInfo.new_for_xml(xml)
    state = {"IsEnabled": True, "ScreenReaderEnabled": True}

    def on_call(_c, _s, _p, _i, method, _par, inv):
        if method == "GetAddress":
            inv.return_value(GLib.Variant("(s)", (addr,)))

    def on_get(_c, _s, _p, _i, prop):
        return GLib.Variant("b", state.get(prop, True))

    def on_set(_c, _s, _p, _i, prop, val):
        state[prop] = val.get_boolean()
        return True

    def on_bus(conn, _name):
        for iface in info.interfaces:
            conn.register_object("/org/a11y/bus", iface, on_call, on_get, on_set)

    flags = Gio.BusNameOwnerFlags.ALLOW_REPLACEMENT | Gio.BusNameOwnerFlags.REPLACE
    Gio.bus_own_name(Gio.BusType.SESSION, "org.a11y.Bus", flags, on_bus, None, None)
    GLib.MainLoop().run()


def safe(f, default=None):
    try:
        return f()
    except Exception:
        return default


def walk(Atspi, node, out, depth=0):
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
            walk(Atspi, c, out, depth + 1)


def main():
    if sys.argv[1:2] == ["--bus"]:
        serve_bus(sys.argv[2])
        return
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
    want = sys.argv[1] if len(sys.argv) > 1 else "otter"
    desktop = Atspi.get_desktop(0)
    out = []
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if app is not None and want.lower() in (safe(app.get_name, "") or "").lower():
            walk(Atspi, app, out)
    json.dump(out, sys.stdout, ensure_ascii=False)


if __name__ == "__main__":
    main()
