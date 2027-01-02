"""本地协议回归，只使用合成关键词和随机测试密钥。"""
import http.server
import json
import os
import pathlib
import secrets
import subprocess
import sys
import threading
import time

key = secrets.token_hex(24)
adapter = pathlib.Path("src/bin/tinyasr/render/weknora.py")
requests = []


class Mock(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        assert self.path == "/api/v1/knowledge-search"
        assert self.headers["X-API-Key"] == key
        assert self.headers["Content-Type"] == "application/json"
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body == {"query": "语音转写", "knowledge_base_ids": ["demo"], "match_count": 3}
        requests.append(body)
        row = {"id": "chunk", "content": "合成参考", "knowledge_base_id": "demo"}
        if mode == "timeout":
            time.sleep(4)
            return
        if mode == "echo":
            row["content"] = key
        self.send_response({"auth": 401, "redirect": 302}.get(mode, 200))
        self.send_header("Location", "/other")
        self.end_headers()
        self.wfile.write({
            "invalid": b"{",
            "oversize": b"x" * 262145,
            "failed": b'{"success":false,"data":[]}',
        }.get(mode, json.dumps({"success": True, "data": [row, row]}).encode()))


with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Mock) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    env = dict(os.environ, WEKNORA_API_KEY=key,
               WEKNORA_URL=f"http://127.0.0.1:{server.server_port}")
    for mode in ("ok", "echo", "auth", "redirect", "invalid", "oversize", "failed", "timeout"):
        count = len(requests)
        result = subprocess.run([sys.executable, "-I", "-X", "utf8", "-c", adapter.read_text()],
                                env=env, input="demo\n语音转写\n", text=True,
                                capture_output=True, timeout=6)
        assert len(requests) == count + 1
        assert key not in str(result)
        assert (result.returncode == 0) == (mode == "ok"), mode
        if mode == "ok":
            assert "合成参考" in result.stdout
    server.shutdown()
print("WeKnora 协议测试通过")
