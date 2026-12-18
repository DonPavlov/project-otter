#!/usr/bin/env python3
"""Talks MCP to otter_gui_mcp.py over stdio like a client would: lists the tools, launches Otter,
clicks through a few screens, checks the answers. Exit code 0 when all went as expected."""

import json
import subprocess
import sys
from pathlib import Path

SERVER = Path(__file__).resolve().parent / "otter_gui_mcp.py"


class Client:
    def __init__(self):
        self.p = subprocess.Popen([sys.executable, str(SERVER)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.id = 0

    def call(self, method, params=None):
        self.id += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params or {}}) + "\n")
        self.p.stdin.flush()
        msg = json.loads(self.p.stdout.readline())
        assert msg.get("id") == self.id, msg
        if "error" in msg:
            raise RuntimeError(msg["error"])
        return msg["result"]

    def tool(self, name, **args):
        res = self.call("tools/call", {"name": name, "arguments": args})
        text = res["content"][0]["text"]
        images = [c for c in res["content"] if c["type"] == "image"]
        if res.get("isError"):
            raise RuntimeError(f"{name}: {text}")
        print(f"  {name} {args or ''} -> {text.splitlines()[0][:100] if text else ''}"
              + (f" [+{len(images)} screenshot]" if images else ""), flush=True)
        return text, images

    def close(self):
        self.p.stdin.close()
        self.p.wait(30)


def main():
    platform = sys.argv[1] if len(sys.argv) > 1 else "linux"
    c = Client()
    try:
        init = c.call("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                     "clientInfo": {"name": "mcp_check", "version": "1"}})
        assert init["serverInfo"]["name"] == "otter-gui", init
        c.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        names = [t["name"] for t in c.call("tools/list")["tools"]]
        print(f"{platform}: tools: {', '.join(names)}")
        assert {"launch", "click", "screenshot", "read_screen", "pen_files", "stop"} <= set(names)

        text, images = c.tool("launch", platform=platform, scenario="both", language="en", store="bookii")
        assert images and images[0]["mimeType"] == "image/png" and len(images[0]["data"]) > 1000
        _, _ = c.tool("wait_for_text", text="Bauernhof", timeout=60)
        screen, _ = c.tool("read_screen")
        assert "Bauernhof" in screen and "Drachen" in screen, screen
        c.tool("click", text="tiptoi")
        ok, _ = c.tool("wait_for_text", text="Weltkarte", timeout=30)
        assert json.loads(ok)["ok"], ok
        files, _ = c.tool("pen_files", pen="tiptoi")
        assert any(f["file"] == "Weltkarte.gme" and f["gme_date"] == "20130417" for f in json.loads(files)), files
        c.tool("stop")
        print(f"{platform}: MCP check passed")
    finally:
        try:
            c.tool("stop")
        except Exception:
            pass
        c.close()


if __name__ == "__main__":
    main()
