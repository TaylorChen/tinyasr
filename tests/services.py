"""macOS 端到端示例。仅生成合成语音，绝不打开实际录音设备。"""
import contextlib
import http.client
import json
import os
from pathlib import Path
from serve_config import config
import select
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time

BIN = str(Path(sys.argv[1]).resolve())
PIPE = sp.PIPE


def run(*args, **kwargs):
    return sp.run(args, capture_output=True, check=True, timeout=120, **kwargs).stdout


def sample(root):
    aiff = root / "source.aiff"
    run("say", "-v", "Tingting", "-o", aiff, "今天我们学习语音识别。欢迎大家来到课堂。今天天气非常好。"
        "我们开始新的课程。请大家认真听讲。今天的课程到这里结束。谢谢大家。")
    run("ffmpeg", "-v", "error", "-i", aiff, "-ar", "16000", "-ac", "1", root/"a.wav")
    run("ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=size=64x64", "-i", aiff,
        "-shortest", root/"b.mp4")
    return run("ffmpeg", "-v", "error", "-i", root/"a.wav", "-f", "s16le", "-")


def check_final(doc, pcm):
    assert doc["type"] == "final" and doc["duration_ms"] == len(pcm)//32
    for term in ("今天我们", "认真听讲", "谢谢大家"):
        assert doc["text"].count(term) == 1, doc["text"]
    assert "".join(w["before"]+w["text"] for w in doc["words"]) == doc["text"]
    assert doc["words"][-1]["end_ms"] <= doc["duration_ms"]


def replay(pcm, root):
    cmd = [BIN, "listen", "--input", "stdin", "--format"]
    with sp.Popen([*cmd, "json"], stdin=PIPE, stdout=PIPE) as p:
        start = time.monotonic()
        first = None
        for i in range(0, len(pcm), 3200):
            p.stdin.write(pcm[i:i+3200])
            p.stdin.flush()
            if select.select([p.stdout], [], [], 0)[0]:
                event = json.loads(p.stdout.readline())
                assert event["type"] == "partial"
                if first is None and event["text"]:
                    first = time.monotonic()-start
            time.sleep(max(0, start+(i+3200)/32000-time.monotonic()))
        lines = p.communicate(timeout=90)[0].splitlines()
        assert p.returncode == 0 and first and first < len(pcm)/32000
        check_final(json.loads(lines[-1]), pcm)
        print("实时预览和尾段通过，首次可见秒数", round(first, 2), "总秒数", len(pcm)/32000)
    for fmt in ("txt", "srt", "vtt"):
        out = run(*cmd, fmt, input=pcm).decode()
        assert out.count("谢谢大家") == 1
        assert ("-->" in out) == (fmt != "txt")
    for data in (b"", b"X", bytes(32000)):
        assert sp.run([*cmd, "json"], input=data, capture_output=True, timeout=20).returncode
    fake = root/"ffmpeg"
    fake.write_text("#!/bin/sh\necho 'Permission denied' >&2\nexit 1\n")
    fake.chmod(0o700)
    env = dict(os.environ, PATH=str(root)+":"+os.environ["PATH"])
    denied = sp.run([BIN, "listen"], env=env, capture_output=True, timeout=10)
    assert denied.returncode and b"Permission denied" in denied.stderr and not denied.stdout
    fake.write_text("""#!/usr/bin/env python3
import os, signal, sys, time
from pathlib import Path
args = sys.argv[1:]
assert args == ["-nostdin", "-v", "error", "-f", "avfoundation", "-i", ":default",
                "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"], args
signal.signal(signal.SIGINT, lambda *_: sys.exit(255))
data = Path(os.environ["PCM"]).read_bytes()
for i in range(0, len(data), 3200):
    sys.stdout.buffer.write(data[i:i+3200])
    sys.stdout.buffer.flush()
    time.sleep(.1)
Path(os.environ["DONE"]).write_text(str(os.getpid()))
signal.pause()
""")
    (root/"a.pcm").write_bytes(pcm)
    done = root/"ready"
    start = time.monotonic()
    with sp.Popen([BIN, "listen", "--format", "json"], stdout=PIPE,
                  env=dict(env, PCM=str(root/"a.pcm"), DONE=str(done))) as proc:
        try:
            assert select.select([proc.stdout], [], [], 10)[0]
            event = json.loads(proc.stdout.readline())
            first = time.monotonic()-start
            assert event["type"] == "partial" and event["text"] and event["end_ms"] > 0
            while not done.exists():
                assert time.monotonic()-start < 45 and proc.poll() is None
                time.sleep(.05)
            proc.send_signal(signal.SIGINT)
            lines = proc.communicate(timeout=30)[0].splitlines()
            assert proc.returncode == 0
            check_final(json.loads(lines[-1]), pcm)
            try:
                os.kill(int(done.read_text()), 0)
            except ProcessLookupError:
                pass
            else:
                raise AssertionError("模拟采集进程仍存活")
            print("默认模拟麦克风首次预览秒数", round(first, 2), "Ctrl+C 排空及清理通过")
        finally:
            if proc.poll() is None:
                proc.terminate()
    print("字幕、空流、奇数字节、静音、模拟设备及模拟权限拒绝通过")


def rpc(root):
    (root/"link.wav").symlink_to(root/"a.wav")
    (root/"bad.wav").write_text("#EXTM3U\nhttp://127.0.0.1:1/\n")
    with (root/"big.wav").open("wb") as f:
        f.truncate(25000001)
    with sp.Popen([BIN, "mcp", "--root", root], stdin=PIPE, stdout=PIPE) as p:
        def send(method, params=None, notify=False):
            msg = dict(jsonrpc="2.0", method=method, params=params or {})
            if not notify:
                msg["id"] = 42
            p.stdin.write(json.dumps(msg).encode()+b"\n")
            p.stdin.flush()
            if not notify:
                assert select.select([p.stdout], [], [], 125)[0]
                reply = json.loads(p.stdout.readline())
                assert reply["id"] == 42 and reply["jsonrpc"] == "2.0"
                return reply

        assert send("tools/list")["error"]["code"] == -32002
        init = send("initialize", dict(protocolVersion="2025-11-25", capabilities={},
                                       clientInfo=dict(name="demo", version="1")))
        assert init["result"]["protocolVersion"] == "2025-11-25"
        send("notifications/initialized", notify=True)
        names = {t["name"] for t in send("tools/list")["result"]["tools"]}
        assert names == {"transcribe", "batch", "subtitles", "confidence", "correct"}
        for name in sorted(names):
            args = dict(path="a.wav")
            if name == "batch":
                args = dict(paths=["a.wav", "b.mp4"])
            if name == "subtitles":
                args["format"] = "vtt"
            if name == "correct":
                args["rules"] = "auto\t课堂\t教室"
            result = send("tools/call", dict(name=name, arguments=args))["result"]
            assert not result["isError"], result
            text = result["content"][0]["text"]
            assert "谢谢大家" in text
            if name == "batch":
                assert len(json.loads(text)) == 2
            if name == "subtitles":
                assert text.startswith("WEBVTT")
            if name == "confidence":
                assert json.loads(text)["report"]["confidence"]["words"]
            if name == "correct":
                assert json.loads(text)["report"]["records"][0]["status"] == "review"
                run("say", "-v", "Tingting", "-o", root/"terms.aiff", "欢迎大家学习语音转写，语音转写很有趣。")
                safe = dict(path="terms.aiff", rules="auto\t语音转写\t语音记录")
                fixed = send("tools/call", dict(name=name, arguments=safe))["result"]
                assert not fixed["isError"]
                report = json.loads(fixed["content"][0]["text"])
                assert report["result"]["text"].count("语音记录") == 2
                assert report["report"]["original"]["text"].count("语音转写") == 2
            print("MCP", name, "通过")
        for path in ("../a.wav", str(root/"a.wav"), "link.wav", "bad.wav", "big.wav", "a.pcm"):
            assert send("tools/call", dict(name="transcribe", arguments=dict(path=path)))["result"]["isError"]
        for args in (dict(paths=["a.wav"]*5), dict(paths=["a.wav"], config="x")):
            assert "error" in send("tools/call", dict(name="batch", arguments=args))
        assert "error" in send("unknown")
        p.stdin.close()
        assert not p.wait(timeout=5)
        print("MCP 边界与 EOF 通过")


def http_api(root, pcm):
    path = config(root, http_max_file_bytes=25000000, http_max_audio_seconds=600,
                  ws_max_session_seconds=660, ws_max_audio_seconds=600, ws_idle_timeout_seconds=10)
    env = dict(os.environ, PATH="/missing")
    with sp.Popen([BIN, "serve", "--config", path], stderr=PIPE, env=env) as p, contextlib.ExitStack() as cleanup:
        cleanup.callback(p.terminate)
        port = int(p.stderr.readline().split(b":")[-1])

        def request(path, status=200, body=None, **headers):
            with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=110)) as c:
                try:
                    c.request("GET" if body is None else "POST", path, body, headers)
                except BrokenPipeError:
                    # 表单头无效或满载时可以提前断开写端，仍须读到并校验响应码。
                    if status not in (400, 503):
                        raise
                response = c.getresponse()
                out = response.read().decode()
                assert response.status == status, (response.status, out[:150])
                return out

        assert json.loads(request("/health"))["status"] == "ok"
        assert json.loads(request("/v1/models"))["data"][0]["id"] == "tinyasr-zh"
        request("/health", 400, Origin="https://example.org")
        request("/health", 400, Host="example.org")
        request("/bad", 404)
        url = "/v1/audio/transcriptions"
        request(url, 413, b"", **{"Content-Length": "26000000"})
        request(url, 400, b"bad")
        with socket.create_connection(("127.0.0.1", port), timeout=3) as sock:
            # 即使相同的长度也要拒绝，不能等待读取正文。
            sock.sendall(f"POST {url} HTTP/1.1\r\nHost: localhost:{port}\r\n"
                         "Content-Length: 100\r\ncontent-length: 100\r\n\r\n".encode())
            assert sock.recv(4096).startswith(b"HTTP/1.1 400")
        for fmt in ("text", "json", "verbose_json", "srt", "vtt", "bad"):
            data = b""
            for key, value in [("model", b"whisper-1"), ("language", b"zh"),
                               ("response_format", fmt.encode()), ("file", (root/"a.wav").read_bytes())]:
                suffix = '; filename="../../忽略的文件.wav"' if key == "file" else ""
                data += f'--test\r\nContent-Disposition: form-data; name="{key}"{suffix}\r\n\r\n'.encode()
                data += value + b"\r\n"
            out = request(url, 400 if fmt == "bad" else 200, data+b"--test--\r\n",
                          **{"Content-Type": 'multipart/form-data; boundary="test"'})
            if fmt != "bad":
                assert "谢谢大家" in out
            if fmt == "verbose_json":
                valid = data
                assert json.loads(out)["words"][-1]["end"] <= len(pcm)/32000
            if fmt in ("srt", "vtt"):
                assert "-->" in out
        headers = {"Content-Type": "multipart/form-data; boundary=test"}
        def field(name, value):
            return f'--test\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode()
        word = field("timestamp_granularities[]", "word")
        segment = field("timestamp_granularities[]", "segment")
        end = b"--test--\r\n"
        for extra in (word, segment, word+segment):
            doc = json.loads(request(url, 200, valid+extra+end, **headers))
            assert ("words" in doc) == (word in extra)
            assert ("segments" in doc) == (segment in extra)
        for extra in (word*2, field("model", "whisper-1"), field("stream", "true"),
                      field("unknown", "x"), field("stream", "x"*128)):
            request(url, 400, valid+extra+end, **headers)
        request(url, 400, valid+end+b"junk", **headers)
        request(url, 400, valid.replace(b"Content-Disposition", b"X:"+b" "*4096+b"\r\nContent-Disposition", 1)+end, **headers)
        print("HTTP 五格式、时间戳、无 Python 和错误路径通过")

        def connect():
            sock = socket.create_connection(("127.0.0.1", port), timeout=15)
            sock.sendall(f"GET /v1/audio/stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n".encode())
            assert b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=" in sock.recv(4096)
            return sock

        with connect() as idle, connect() as cancelled:
            request(url, 503, valid+end, **headers)
            request("/health")
            cancelled.close()
            assert idle.recv(4) == b"\x88\x02\x03\xf0"
        request(url, 200, valid+end, **headers)
        print("并发上限、健康检查、断连、空闲超时及许可释放通过")
        with connect() as sock:
            sock.sendall(b"\x82\x00")
            assert sock.recv(4)[0] == 136
        script = """
const ws = new WebSocket('ws://127.0.0.1:'+process.argv[1]+'/v1/audio/stream');
const audio = require('fs').readFileSync(0);
ws.onopen = () => {
  for (let i=0; i<audio.length; i+=3201) ws.send(audio.subarray(i,i+3201));
  ws.send('finish');
};
ws.onmessage = e => console.log(e.data);
ws.onclose = e => process.exitCode = e.code === 1000 ? 0 : 1;
"""
        lines = run("node", "-e", script, str(port), input=pcm).splitlines()
        assert json.loads(lines[0])["type"] == "partial"
        check_final(json.loads(lines[-1]), pcm)
        print("WebSocket 异常帧、Node 客户端及尾段通过")


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    pcm = sample(root)
    replay(pcm, root)
    http_api(root, pcm)
    rpc(root)
