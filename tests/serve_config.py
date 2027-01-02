"""只在本机回环验证 serve 配置和资源限制。"""
import contextlib
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess as sp
import sys
import tempfile
import time

EXAMPLE = Path(__file__).resolve().parents[1]/"server.example.toml"
MODELS = Path(os.environ.get("TINYASR_MODEL_DIR", Path.home()/"tinyasr/models")).resolve()
FFMPEG = Path(shutil.which("ffmpeg")).resolve()
BIN = Path(sys.argv[1]).resolve()


def config(root, **changes):
    changes = dict({"port": 0, "model_dir": str(MODELS), "ffmpeg": str(FFMPEG)}, **changes)
    lines = []
    section = ""
    for line in EXAMPLE.read_text().splitlines():
        if line.startswith("["):
            section = line[1:-1]+"_"
        name = line.partition(" = ")[0]
        key = section+name
        if key in changes:
            value = changes.pop(key)
            if value is None:
                continue
            line = f"{name} = {json.dumps(value, ensure_ascii=False)}"
        lines.append(line)
    assert not changes, changes
    path = root/"server.toml"
    path.write_text("\n".join(lines)+"\n")
    return path


@contextlib.contextmanager
def serve(root, default=False, **options):
    path = config(root, **options)
    env = dict(os.environ, TINYASR_MODEL_DIR="/missing", TINYASR_PORT="1",
               TINYASR_LAG="999", MAX_SYMBOLS="0", HOME="/missing", PATH="/missing")
    if default:
        exe = root/"tinyasr"
        shutil.copy2(BIN, exe)
        alias = root/"bin"/"asr"
        alias.parent.mkdir()
        alias.symlink_to(exe)
        cmd = [alias, "serve"]
    else:
        cmd = [BIN, "serve", "--config", path]
    with sp.Popen(cmd, env=env, stderr=sp.PIPE) as p:
        try:
            line = p.stderr.readline()
            if line.startswith("缺少 tinypar".encode()):
                line = p.stderr.readline()
            assert line.startswith(b"http://127.0.0.1:"), line
            yield int(line.split(b":")[-1])
        finally:
            p.terminate()
            assert p.wait(timeout=8) == 0


def request(port, status=200, data=None, fmt="verbose_json"):
    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=180)) as c:
        if data is None:
            c.request("GET", "/health")
        else:
            body = b""
            for key, value in [("model", b"tinyasr-zh"), ("response_format", fmt.encode()), ("file", data)]:
                body += f'--part\r\nContent-Disposition: form-data; name="{key}"\r\n\r\n'.encode()+value+b"\r\n"
            c.request("POST", "/v1/audio/transcriptions", body+b"--part--\r\n",
                      {"Content-Type": "multipart/form-data; boundary=part"})
        r = c.getresponse()
        out = json.loads(r.read())
        assert r.status == status, (r.status, status)
        return out


def invalid(root):
    def reject(expected, *args):
        p = sp.run([BIN, "serve", *args], capture_output=True, timeout=4)
        assert p.returncode and expected in p.stderr.decode(), (args, p.stderr)
    for args in [("--port", "0"), ("--port=0",), ("--model-dir", "x"), ("--help", "--host"),
                 ("--config",), ("--config=",), ("--config", "x", "--config", "y")]:
        reject("仅支持", *args)
    reject("配置文件", "--config", root/"missing.toml")
    for key, value in [("port", 65536), ("port", -1), ("port", None), ("model_dir", ""),
                       ("host", "0.0.0.0"), ("host", "::"), ("max_inference", 0),
                       ("ws_max_audio_seconds", 7201), ("ws_max_session_seconds", 10801),
                       ("http_max_file_bytes", 2**128), ("http_max_header_bytes", 8191),
                       ("http_header_timeout_seconds", 0), ("ws_max_message_bytes", 65536),
                       ("http_max_audio_seconds", 0), ("model_threads", 17), ("beam", 0),
                       ("ffmpeg", "missing")]:
        expected = key.replace("http_", "http.").replace("ws_", "ws.")
        reject("TOML" if value == 2**128 else expected, "--config", config(root, **{key: value}))
    for params, expected in [({"max_connections": 1}, "max_connections"),
                             ({"max_inference": 3}, "512 MiB"),
                             ({"ws_max_session_seconds": 1}, "ws.max_session_seconds"),
                             ({"http_body_timeout_seconds": 2}, "http.body_timeout_seconds")]:
        reject(expected, "--config", config(root, **params))
    for extra, error in [("max_message_bytes = 1", "TOML"), ("typo = 1", "未知"), ("[http]", "TOML"), ("[extra]", "未知"), ('broken = "bad\\q"', "TOML"),
                         ("#"*65537, "64 KiB")]:
        path = config(root)
        path.write_text(path.read_text()+extra)
        reject(error, "--config="+str(path))
    print("旧参数、缺失、重复、未知、越界、溢出、资源冲突及非回环地址均拒绝")


def ws(port, mode, pcm=b""):
    script = """
const ws = new WebSocket('ws://127.0.0.1:'+process.argv[1]+'/v1/audio/stream');
const data = require('fs').readFileSync(0), mode = process.argv[2];
let timer, start, partial = 0, last;
ws.onopen = () => {
  start = performance.now();
  if (mode === 'idle') return;
  if (mode === 'session') {
    ws.send(Buffer.alloc(320));
    timer=setInterval(()=>ws.send(Buffer.alloc(320)),250);
    return;
  }
  if (mode === 'frame') return ws.send(Buffer.alloc(4097));
  for(let i=0;i<data.length;i+=4000) ws.send(data.subarray(i,i+4000));
  if (mode === 'finish') ws.send('finish');
};
ws.onmessage = e => {
  const v=JSON.parse(e.data);
  if(v.type==='partial')partial++;
  if(v.type==='final')last=v;
};
ws.onclose = e => {
  clearInterval(timer);
  console.log(JSON.stringify({code:e.code,seconds:(performance.now()-start)/1000,
    partial,duration:last?.duration_ms,text:last?.text}));
};
"""
    v = json.loads(sp.check_output(["node", "-e", script, str(port), mode], input=pcm, timeout=240))
    assert v["code"] == (1000 if mode == "finish" else 1008), v
    print("WS", mode, v["code"], round(v["seconds"], 3))
    return v


def limits(root, speech):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        selected = sock.getsockname()[1]
    (root/"models").symlink_to(MODELS, target_is_directory=True)
    (root/"decoder").symlink_to(FFMPEG)
    with serve(root, default=True, port=selected, host="localhost", model_dir="models", ffmpeg="decoder",
               max_connections=2, max_inference=1, ws_max_message_bytes=4096,
               ws_idle_timeout_seconds=1, ws_max_session_seconds=4, ws_processing_timeout_seconds=3,
               ws_max_audio_seconds=1, http_max_audio_seconds=1, http_max_file_bytes=250000,
               http_header_timeout_seconds=1, http_idle_timeout_seconds=1, http_body_timeout_seconds=2) as port:
        assert selected == port
        request(port)
        request(port, 400, speech.read_bytes())
        request(port, 400, bytes(250001))
        request(port, 413, bytes(268000))
        assert 0.85 < ws(port, "idle")["seconds"] < 1.8
        assert 3.85 < ws(port, "session")["seconds"] < 4.8
        assert ws(port, "frame")["seconds"] < .9
        assert ws(port, "audio", bytes(32002))["seconds"] < .9
        with socket.create_connection(("127.0.0.1", port), timeout=4) as a:
            a.sendall(f"GET /v1/audio/stream HTTP/1.1\r\nHost: localhost:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n".encode())
            assert b"101 Switching" in a.recv(4096)
            request(port, 503, b"x")
            with socket.create_connection(("127.0.0.1", port), timeout=2) as b:
                b.sendall(b"GET /health HTTP/1.1\r\n")
                with socket.create_connection(("127.0.0.1", port), timeout=2) as c:
                    try:
                        assert not c.recv(1)
                    except ConnectionResetError:
                        pass
                assert b.recv(1) == b""
            assert a.recv(4) == b"\x88\x02\x03\xf0"
        request(port)
        for drip in [False, True]:
            with socket.create_connection(("127.0.0.1", port), timeout=4) as c:
                start = time.monotonic()
                c.sendall(f"POST /v1/audio/transcriptions HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Length: 999\r\n\r\n".encode())
                if drip:
                    for _ in range(3):
                        time.sleep(.5)
                        c.sendall(b"x")
                assert b"400" in c.recv(512)
                assert abs(time.monotonic()-start-(2 if drip else 1)) < .5
        print("无参路径、相对路径、环境隔离、端口、连接/推理上限与 HTTP 超时通过")
    fake = root/"hang"
    fake.write_text("#!/bin/sh\nexec /bin/sleep 30\n")
    fake.chmod(0o700)
    with serve(root, ffmpeg="hang", http_processing_timeout_seconds=1, max_inference=1) as port:
        for _ in range(2):
            start = time.monotonic()
            request(port, 400, b"x")
            assert .9 < time.monotonic()-start < 1.6
        print("推理超时与名额复用通过")


def fragmented(root, speech):
    body = (b'--p\r\nContent-Disposition: form-data; name="file"\r\n\r\n'+speech.read_bytes()+
            b'\r\n--p\r\nContent-Disposition: form-data; name="model"\r\n\r\ntinyasr-zh\r\n--p--\r\n')
    with serve(root, max_inference=1) as port:
        for trailer, expected in [(b"", 200), (b"junk", 400)]:
            with socket.create_connection(("127.0.0.1", port), timeout=20) as sock:
                sock.sendall((f"POST /v1/audio/transcriptions HTTP/1.1\r\nHost: localhost:{port}\r\n"
                              f"Content-Type: multipart/form-data; boundary=p\r\n"
                              f"Content-Length: {len(body)+len(trailer)}\r\n\r\n").encode())
                sock.sendall(body[:-2])
                time.sleep(.1)
                sock.sendall(b"\r")
                time.sleep(.1)
                sock.sendall(b"\n"+trailer)
                assert int(sock.recv(512).split()[1]) == expected
        print("分帧结束符与尾随内容校验通过")


def long_audio(root, speech):
    wav = root/"long.wav"
    sp.run([FFMPEG,"-v","error","-i",speech,"-af","adelay=801000:all=1","-ar","16000","-ac","1",wav],check=True)
    pcm = sp.check_output([FFMPEG,"-v","error","-i",wav,"-f","s16le","-"])
    assert len(pcm) > 600*32000 and wav.stat().st_size > 25000000
    with serve(root) as port:
        doc = request(port, data=wav.read_bytes())
        assert doc["duration"] == (len(pcm)//32)/1000 and "语音转写" in doc["text"]
        print("HTTP 长音频通过", doc["duration"], len(doc["words"]))
        result = ws(port, "finish", pcm)
        assert result["duration"] == len(pcm)//32 and "语音转写" in result["text"] and result["partial"]
        print("WS 长音频通过", result["duration"], result["partial"])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        speech = root/"terms.aiff"
        sp.run(["say", "-v", "Tingting", "-o", speech, "欢迎大家学习语音转写，语音转写很有趣。"], check=True)
        invalid(root)
        limits(root, speech)
        fragmented(root, speech)
        long_audio(root, speech)
