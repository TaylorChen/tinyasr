"""离线服务入口。只将已校验的数据交给同一份 Rust 可执行文件。"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import select
import signal
import stat
import subprocess
import sys
import tempfile

BIN = sys.argv[1]
LISTEN, SECONDS, LIMIT, BATCH, TIMEOUT = map(int, sys.argv[2].split(","))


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
        cmd = [BIN, "--internal-media", fmt, str(SECONDS)]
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
                out, _ = proc.communicate(timeout=TIMEOUT)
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
        if self.size > LISTEN * 32000:
            raise ValueError(f"音频超过 listen.max_audio_seconds ({LISTEN} 秒)")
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
def live(fmt="json", delta=False):
    with child([BIN, "--internal-pcm", fmt, "delta" if delta else "snapshot"], stdin=subprocess.PIPE) as proc:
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
    with live(args.format, args.delta or args.format != "json") as stream:
        with audio(args.input) as source:
            collect(args, stream, source)
        data = stream.finish()
        if args.format == "json":
            data = encode(dict(type="final", **json.loads(data))) + b"\n"
        sys.stdout.buffer.write(data)


def collect(args, stream, source):
    preview = []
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
                del preview[event["keep"]:]
                preview.extend(event["append"])
                tail = "".join(preview[-80:]).replace("\n", " ")
                print(f'[{event["end_ms"]} ms] {tail}', file=sys.stderr, flush=True)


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
    return dict(name=name, description=description + f"。每文件 ≤ {LIMIT} 字节、{SECONDS} 秒，每次调用 ≤ {TIMEOUT} 秒，批量最多 {BATCH} 个", inputSchema=dict(
        type="object", properties=properties, required=list(properties), additionalProperties=False))


PATH = dict(type="string", description="输入根目录内的相对媒体路径")
TOOLS = [
    tool("transcribe", "转写中文音视频，返回词句时间轴", path=PATH),
    tool("batch", "按顺序转写指定数量以内的文件", paths=dict(type="array", items=PATH, minItems=1, maxItems=BATCH)),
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
    require(isinstance(paths, list) and 1 <= len(paths) <= BATCH)
    if name == "subtitles":
        require(args["format"] in ("srt", "vtt"))
    if name == "correct":
        require(isinstance(args["rules"], str))
    fmt = args.get("format", "confidence" if name == "confidence" else "json")
    try:
        with deadline(TIMEOUT):
            values = [media(read_media(root, p), fmt, args.get("rules")) for p in paths]
            value = values if name == "batch" else values[0]
            text = value if isinstance(value, str) else encode(value).decode()
        return dict(content=[dict(type="text", text=text)], isError=False)
    except (ValueError, OSError, subprocess.TimeoutExpired):
        return dict(content=[dict(type="text", text=f"请检查媒体路径、格式、词表或限额（{LIMIT} 字节、{SECONDS} 秒、调用超时 {TIMEOUT} 秒）")], isError=True)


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
    mic.add_argument("--delta", action="store_true", help="以带序号的 JSON 补丁替换预览尾部")
    rpc = sub.add_parser("mcp", description="本地 stdio MCP 服务")
    rpc.add_argument("--root", required=True, type=Path, help="仅允许读取此目录内的媒体")
    for p in (mic, rpc):
        p.allow_abbrev = False
        p.add_argument("--config", type=Path, help="统一 TOML 限额文件")
        p.add_argument("--model-dir", type=Path)
    args = parser.parse_args(sys.argv[3:])
    if args.mode == "listen" and args.delta and args.format != "json":
        parser.error("--delta 需要 --format json")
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
