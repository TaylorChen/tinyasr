"""离线服务入口。只将已校验的数据交给同一份 Rust 可执行文件。"""
import argparse
import base64
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import select
import signal
import stat
import struct
import subprocess
import sys
import tempfile
from email.message import Message
from http.server import BaseHTTPRequestHandler, HTTPServer

BIN = sys.argv[1]
LIMIT = 25_000_000
MODEL = "tinyasr-zh"


def encode(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False).encode()


def require(ok):
    if not ok:
        raise ValueError("参数或输入无效")


@contextlib.contextmanager
def deadline(seconds):
    def expire(*_):
        raise TimeoutError("操作超时")
    old = signal.signal(signal.SIGALRM, expire)
    signal.alarm(seconds)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, old)


@contextlib.contextmanager
def child(command, **kwargs):
    proc = subprocess.Popen(command, start_new_session=True, stdout=subprocess.PIPE, **kwargs)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(proc.pid, signal.SIGKILL)
        proc.wait()
        proc.stdout.close()
        if proc.stdin:
            proc.stdin.close()


def media(data, fmt, rules=None):
    require(0 < len(data) <= LIMIT)
    with tempfile.TemporaryDirectory() as tmp:
        cmd = [BIN, "--internal-media", fmt]
        if rules is not None:
            require(isinstance(rules, str) and 0 < len(rules) <= 4096)
            glossary = Path(tmp) / "terms.tsv"
            glossary.write_text(rules, encoding="utf8")
            cmd.append(glossary)
        # 允许 MP4 尾部索引回读，解码器只得到匿名文件描述符。
        with tempfile.TemporaryFile(dir=tmp) as source:
            source.write(data)
            source.seek(0)
            with child(cmd, stdin=source, stderr=subprocess.DEVNULL) as proc:
                out, _ = proc.communicate(timeout=90)
                require(proc.returncode == 0)
    if fmt in ("srt", "vtt"):
        return out.decode()
    result = json.loads(out)
    if "report" in result:
        require(not result["report"]["error"])
    return result


class Live:
    def __init__(self, proc):
        self.proc = proc
        self.buf = bytearray()
        self.size = 0

    def push(self, data):
        self.size += len(data)
        require(self.size <= 600 * 32000)
        self.buf.extend(data)
        while len(self.buf) >= 3200:
            self.proc.stdin.write(self.buf[:3200])
            self.proc.stdin.flush()
            del self.buf[:3200]
            if not select.select([self.proc.stdout], [], [], 90)[0]:
                raise TimeoutError("识别超时")
            line = self.proc.stdout.readline()
            require(line)
            if line.strip():
                yield json.loads(line)

    def finish(self):
        require(self.size and not self.size % 2)
        data, _ = self.proc.communicate(self.buf, timeout=90)
        require(self.proc.returncode == 0)
        return data


@contextlib.contextmanager
def live(fmt="json"):
    with child([BIN, "--internal-pcm", fmt], stdin=subprocess.PIPE) as proc:
        yield Live(proc)


@contextlib.contextmanager
def audio(device):
    if device == "stdin":
        yield sys.stdin.buffer
        return
    require(device == "default" or device.isdecimal())
    print("正在请求音频输入，按 Ctrl+C 停止并排空。", file=sys.stderr)
    if sys.platform == "darwin":
        source = ["avfoundation", "-i", ":" + device]
    elif sys.platform.startswith("linux"):
        source = ["pulse", "-i", device]
    else:
        raise ValueError("请使用 --input stdin")
    with child(["ffmpeg", "-nostdin", "-v", "error", "-f", *source,
                "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"],
               stdin=subprocess.DEVNULL) as proc:
        stopped = False

        def stop(*_):
            nonlocal stopped
            stopped = True
            proc.send_signal(signal.SIGINT)

        old = signal.signal(signal.SIGINT, stop)
        try:
            yield proc.stdout
        finally:
            signal.signal(signal.SIGINT, old)
        status = proc.wait(timeout=5)
        if status and not (stopped and status in (255, -signal.SIGINT)):
            raise ValueError("采集失败，请检查设备和录音权限")


def listen(args):
    with live(args.format) as stream:
        with audio(args.input) as source:
            collect(args, stream, source)
        data = stream.finish()
        if args.format == "json":
            data = encode(dict(type="final", **json.loads(data))) + b"\n"
        sys.stdout.buffer.write(data)


def collect(args, stream, source):
    while True:
        try:
            if not select.select([source], [], [], 30)[0]:
                raise TimeoutError("音频输入超时")
            chunk = source.read1(8192)
        except KeyboardInterrupt:
            break
        if not chunk:
            break
        for event in stream.push(chunk):
            if args.format == "json":
                print(encode(event).decode(), flush=True)
            else:
                print(f'[{event["end_ms"]} ms] {event["text"]}', file=sys.stderr, flush=True)


def multipart(content_type, body):
    header = Message()
    header["Content-Type"] = content_type
    boundary = header.get_boundary()
    require(header.get_content_type() == "multipart/form-data" and boundary
            and re.fullmatch(r"[a-zA-Z0-9'()+_,./:=?-]{1,70}", boundary))
    marker = b"--" + boundary.encode()
    require(body.startswith(marker+b"\r\n") and body.count(b"\r\n"+marker) <= 8)
    parts = body[len(marker)+2:].split(b"\r\n"+marker)
    require(parts.pop() in (b"--", b"--\r\n"))
    fields = {}
    timing_fields = set()
    for i, part in enumerate(parts):
        if i:
            require(part.startswith(b"\r\n"))
            part = part[2:]
        headers, sep, value = part.partition(b"\r\n\r\n")
        require(sep and len(headers) < 4096)
        msg = Message()
        for line in headers.decode().split("\r\n"):
            key, colon, val = line.partition(":")
            require(colon and key not in msg)
            msg[key] = val.strip()
        name = msg.get_param("name", header="content-disposition")
        require(msg.get_content_disposition() == "form-data")
        if name == "timestamp_granularities[]":
            require(value in (b"word", b"segment") and value not in timing_fields)
            timing_fields.add(value)
            continue
        require(name in
                ("file", "model", "language", "response_format", "stream") and name not in fields)
        require(name == "file" or len(value) < 128)
        fields[name] = value if name == "file" else value.decode()
    require(fields.get("model") in (MODEL, "whisper-1") and fields.get("language", "zh") == "zh"
            and fields.get("stream", "false") == "false" and fields.get("file"))
    fmt = fields.get("response_format", "json")
    require(not timing_fields or fmt == "verbose_json")
    require(fmt in ("text", "json", "verbose_json", "srt", "vtt"))
    result = media(fields["file"], fmt if fmt in ("srt", "vtt") else "json")
    if fmt in ("srt", "vtt"):
        return result, "text/vtt" if fmt == "vtt" else "application/x-subrip"
    if fmt == "text":
        return result["text"], "text/plain"
    payload = dict(text=result["text"])
    if fmt == "verbose_json":
        def timing(row):
            return dict(start=row["start_ms"]/1000, end=row["end_ms"]/1000)
        payload.update(task="transcribe", language="zh", duration=result["duration_ms"]/1000,
                       segments=[dict(id=i, text=s["text"], **timing(s))
                                 for i, s in enumerate(result["sentences"])],
                       words=[dict(word=w["text"], **timing(w)) for w in result["words"]])
        if timing_fields == {b"word"}:
            del payload["segments"]
        if timing_fields == {b"segment"}:
            del payload["words"]
    return payload, "application/json"


def frame(op, data):
    n = len(data)
    size = bytes([n]) if n < 126 else (struct.pack("!BH", 126, n) if n < 65536
                                      else struct.pack("!BQ", 127, n))
    return bytes([128 | op]) + size + data


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass  # 不记录请求内容和 URL

    def handle(self):
        self.connection.settimeout(10)
        try:
            with deadline(15):
                self.handle_one_request()
        except (OSError, ValueError):
            self.close_connection = True

    def handle_expect_100(self):
        self.send_error(417)
        return False

    def reply(self, code, value, mime="application/json"):
        body = value.encode() if isinstance(value, str) else encode(value)
        self.send_response(code)
        self.send_header("Content-Type", mime+"; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.close_connection = True
        upgraded = False
        try:
            require(not self.headers.get_all("Origin") and len(self.headers.get_all("Host", [])) == 1
                    and self.headers["Host"] in (f"127.0.0.1:{self.server.server_port}",
                                                 f"localhost:{self.server.server_port}"))
            require("Transfer-Encoding" not in self.headers)
            if self.command == "POST" and self.path == "/v1/audio/transcriptions":
                require(len(self.headers.get_all("Content-Length", [])) == 1)
                n = int(self.headers["Content-Length"])
                if n > LIMIT+16384:
                    return self.reply(413, {"error": {"message": "请求过大"}})
                require(n > 0)
                body = self.rfile.read(n)
                require(len(body) == n)
                signal.alarm(100)
                return self.reply(200, *multipart(self.headers.get("Content-Type", ""), body))
            if self.command != "GET":
                return self.reply(404, {"error": {"message": "路径无效"}})
            if self.path == "/health":
                return self.reply(200, {"status": "ok"})
            if self.path == "/v1/models":
                return self.reply(200, dict(object="list", data=[
                    dict(id=MODEL, object="model", created=0, owned_by="local")]))
            if self.path != "/v1/audio/stream":
                return self.reply(404, {"error": {"message": "路径无效"}})
            key = self.headers.get("Sec-WebSocket-Key", "")
            require(self.headers.get("Upgrade", "").lower() == "websocket"
                    and "upgrade" in self.headers.get("Connection", "").lower().replace(" ", "").split(",")
                    and self.headers.get("Sec-WebSocket-Version") == "13"
                    and len(base64.b64decode(key, validate=True)) == 16)
            accept = hashlib.sha1((key+"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
            self.send_response(101)
            self.send_header("Upgrade", "websocket")
            self.send_header("Connection", "Upgrade")
            self.send_header("Sec-WebSocket-Accept", base64.b64encode(accept).decode())
            self.end_headers()
            upgraded = True
            signal.alarm(660)
            self.stream()
        except (ValueError, OSError, subprocess.TimeoutExpired):
            if upgraded:
                self.wfile.write(frame(8, struct.pack("!H", 1008)))
            else:
                self.reply(400, {"error": {"message": "请求无效、解码失败或未识别到语音"}})

    do_POST = do_GET

    def stream(self):
        def read(n):
            data = self.rfile.read(n)
            require(len(data) == n)
            return data

        with live() as stream:
            while True:
                opcode, length = read(2)
                require(opcode in (129, 130, 136, 137, 138) and length & 128)
                length &= 127
                require(length < 127 and (opcode < 136 or length < 126))
                if length == 126:
                    length = int.from_bytes(read(2), "big")
                    require(length >= 126)
                mask = read(4)
                data = bytes(v ^ mask[i % 4] for i, v in enumerate(read(length)))
                if opcode == 136:
                    self.wfile.write(frame(8, b""))
                    return
                if opcode == 137:
                    self.wfile.write(frame(10, data))
                elif opcode == 129:
                    require(data == b"finish")
                    final = dict(type="final", **json.loads(stream.finish()))
                    self.wfile.write(frame(1, encode(final)) + frame(8, b"\x03\xe8"))
                    return
                elif opcode == 130:
                    for event in stream.push(data):
                        self.wfile.write(frame(1, encode(event)))


def read_media(root, path):
    require(isinstance(path, str) and path and not os.path.isabs(path))
    pieces = path.split("/")
    require(len(pieces) <= 16 and all(p and not p.startswith(".") for p in pieces))
    require(Path(path).suffix.lower() in {
        ".wav", ".mp3", ".mp4", ".mov", ".m4a", ".mkv", ".webm", ".ogg",
        ".opus", ".flac", ".aac", ".aiff", ".avi", ".wma", ".m4v"})
    with contextlib.ExitStack() as stack:
        fd = root
        for i, piece in enumerate(pieces):
            flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
            if i < len(pieces)-1:
                flags |= os.O_DIRECTORY
            fd = os.open(piece, flags, dir_fd=fd)
            stack.callback(os.close, fd)
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_size <= LIMIT)
        with os.fdopen(fd, "rb", closefd=False) as f:
            return f.read(LIMIT+1)


def tool(name, description, **properties):
    return dict(name=name, description=description, inputSchema=dict(
        type="object", properties=properties, required=list(properties), additionalProperties=False))


PATH = dict(type="string", description="输入根目录内的相对媒体路径")
TOOLS = [
    tool("transcribe", "转写中文音视频，返回词句时间轴", path=PATH),
    tool("batch", "按顺序转写一至四个文件", paths=dict(type="array", items=PATH, minItems=1, maxItems=4)),
    tool("subtitles", "生成字幕文本", path=PATH, format=dict(type="string", enum=["srt", "vtt"])),
    tool("confidence", "分析低置信度片段", path=PATH),
    tool("correct", "使用本地词表纠错并返回原文和记录", path=PATH,
         rules=dict(type="string", description="TSV，每行 auto 或 review、原词、建议词，以制表符分隔"))
]


def call(root, params):
    require(isinstance(params, dict) and set(params) <= {"name", "arguments", "_meta"})
    name, args = params.get("name"), params.get("arguments")
    spec = next((t for t in TOOLS if t["name"] == name), None)
    require(spec and isinstance(args, dict) and set(args) == set(spec["inputSchema"]["required"]))
    paths = args["paths"] if name == "batch" else [args["path"]]
    require(isinstance(paths, list) and 1 <= len(paths) <= 4)
    if name == "subtitles":
        require(args["format"] in ("srt", "vtt"))
    if name == "correct":
        require(isinstance(args["rules"], str))
    fmt = args.get("format", "confidence" if name == "confidence" else "json")
    try:
        with deadline(120):
            values = [media(read_media(root, p), fmt, args.get("rules")) for p in paths]
            value = values if name == "batch" else values[0]
            text = value if isinstance(value, str) else encode(value).decode()
        return dict(content=[dict(type="text", text=text)], isError=False)
    except (ValueError, OSError, subprocess.TimeoutExpired):
        return dict(content=[dict(type="text", text="请检查媒体路径、格式、时长、词表或超时限制")], isError=True)


def mcp(root):
    state = "new"
    versions = ("2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05")
    while line := sys.stdin.buffer.readline(65537):
        response = dict(jsonrpc="2.0", id=None)
        code, message = -32700, "解析错误"
        try:
            require(len(line) <= 65536)
            req = json.loads(line.decode())
            encode(req)
            code, message = -32600, "无效请求"
            require(isinstance(req, dict) and req.get("jsonrpc") == "2.0"
                    and isinstance(req.get("method"), str))
            method, params = req["method"], req.get("params", {})
            if "id" not in req:
                if method == "notifications/initialized" and state == "init":
                    state = "ready"
                continue
            require(type(req["id"]) in (int, str))
            response["id"] = req["id"]
            code, message = -32602, "参数错误"
            require(isinstance(params, dict))
            if method == "ping":
                result = {}
            elif method == "initialize" and state == "new":
                version = params.get("protocolVersion")
                require(isinstance(version, str))
                result = dict(protocolVersion=version if version in versions else versions[0],
                              capabilities={"tools": {}}, serverInfo=dict(name="tinyasr", version="0.1.0"))
                state = "init"
            elif state != "ready":
                code, message = -32002, "请先完成初始化"
                raise ValueError
            elif method == "tools/list":
                result = dict(tools=TOOLS)
            elif method == "tools/call":
                result = call(root, params)
            else:
                code, message = -32601, "未知方法"
                raise ValueError
            response["result"] = result
        except (ValueError, RecursionError):
            response["error"] = dict(code=code, message=message)
        print(json.dumps(response, ensure_ascii=True), flush=True)
        if len(line) > 65536:
            return


def main():
    parser = argparse.ArgumentParser(prog="tinyasr", allow_abbrev=False)
    sub = parser.add_subparsers(required=True, dest="mode")
    mic = sub.add_parser("listen", description="默认请求麦克风，Ctrl+C 排空。")
    mic.add_argument("--input", default="default", help="default、设备编号或 stdin（16 kHz 单声道 s16le）")
    mic.add_argument("--format", choices=["txt", "json", "srt", "vtt"], default="txt")
    http = sub.add_parser("serve", description="仅绑定 127.0.0.1")
    http.add_argument("--port", type=int, default=8080)
    rpc = sub.add_parser("mcp", description="本地 stdio MCP 服务")
    rpc.add_argument("--root", required=True, type=Path, help="仅允许读取此目录内的媒体")
    for p in (mic, http, rpc):
        p.add_argument("--model-dir", type=Path)
    args = parser.parse_args(sys.argv[2:])
    if os.name != "posix":
        parser.error("新入口需要 POSIX 系统")
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    if args.model_dir:
        os.environ["TINYASR_MODEL_DIR"] = str(args.model_dir)
    directory = Path(os.environ.get("TINYASR_MODEL_DIR", Path.home()/"tinyasr"/"models"))
    for file in ("zh.tzf", "silero_vad.onnx"):
        if not (directory/file).is_file():
            raise ValueError(f"缺少模型 {file}，请检查 --model-dir")
    if args.mode == "listen":
        listen(args)
    elif args.mode == "serve":
        require(0 <= args.port <= 65535)
        with HTTPServer(("127.0.0.1", args.port), Handler) as server:
            print(f"http://127.0.0.1:{server.server_port}", file=sys.stderr, flush=True)
            server.serve_forever()
    else:
        root = os.open(args.root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            mcp(root)
        finally:
            os.close(root)


try:
    main()
except KeyboardInterrupt:
    sys.exit(130)
except (ValueError, OSError, subprocess.TimeoutExpired) as error:
    sys.exit(f"tinyasr: {error}")
