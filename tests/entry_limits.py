"""回环服务、独立 MCP、文件与实时入口使用同一组边界样本。"""
import json
from pathlib import Path
import subprocess as sp
import tempfile
import wave
from serve_config import BIN, FFMPEG, config, request, ws


def rpc(root, cfg, name):
    messages = [
        dict(id=1, method="initialize", params=dict(protocolVersion="2025-03-26")),
        dict(method="notifications/initialized"),
        dict(id=2, method="tools/list"),
        dict(id=3, method="tools/call", params=dict(name="transcribe", arguments=dict(path=name)))]
    lines = "".join(json.dumps(dict(jsonrpc="2.0", **m))+"\n" for m in messages)
    replies = sp.check_output([BIN, "mcp", "--config", cfg, "--root", root],
                              input=lines.encode(), timeout=180).splitlines()
    tools = json.loads(replies[1])["result"]["tools"]
    assert all("600 秒" in t["description"] for t in tools)
    assert tools[1]["inputSchema"]["properties"]["paths"]["maxItems"] == 2
    return json.loads(replies[2])["result"]


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    cfg = config(root, http_max_audio_seconds=600, ws_max_audio_seconds=600)
    old = cfg.read_text().split("[file]")[0]+"[http]"+cfg.read_text().split("[http]")[1]
    cfg.write_text(old+"""
[file]
max_audio_seconds=600
[listen]
max_audio_seconds=600
[mcp]
max_audio_seconds=600
max_batch_files=2
""")
    src = root/"speech.aiff"
    sp.run(["say", "-v", "Tingting", "-o", src, "欢迎大家学习语音转写，语音转写很有趣。"], check=True)
    speech = sp.check_output([FFMPEG, "-v", "error", "-i", src, "-ar", "16000", "-ac", "1", "-f", "s16le", "-"])
    with sp.Popen([BIN, "serve", "--config", cfg], stderr=sp.PIPE) as server:
        try:
            port = int(server.stderr.readline().split(b":")[-1])
            for seconds in (600, 601):
                pcm = speech+bytes(seconds*32000-2*len(speech))+speech
                path = root/f"{seconds}.wav"
                with wave.open(str(path), "wb") as wav:
                    wav.setparams((1, 2, 16000, 0, "NONE", ""))
                    wav.writeframes(pcm)
                ok = seconds == 600
                cli = sp.run([BIN, "--config", cfg, "--format", "json", path], capture_output=True, timeout=180)
                live = sp.run([BIN, "listen", "--config", cfg, "--input", "stdin", "--format", "json", "--delta"],
                              input=pcm, capture_output=True, timeout=180)
                assert (cli.returncode == 0) == (live.returncode == 0) == ok, (cli.stderr, live.stderr)
                events = [json.loads(line) for line in live.stdout.splitlines()]
                assert (events[-1]["type"] == "final") == ok
                text = ""
                for i, event in enumerate(events, 1):
                    assert event["seq"] == i and 0 <= event["keep"] <= len(text)
                    text = text[:event["keep"]]+event["append"]
                mcp = rpc(root, cfg, path.name)
                assert mcp["isError"] != ok
                http = request(port, 200 if ok else 400, path.read_bytes())
                stream = ws(port, "finish" if ok else "audio", pcm)
                if ok:
                    assert text == events[-1]["text"] == stream["text"]
                    assert json.loads(cli.stdout)["text"] == http["text"] == json.loads(mcp["content"][0]["text"])["text"]
                    assert text.count("语音转写") == 4
                else:
                    assert b"600" in cli.stderr and b"600" in live.stderr
                print(seconds, "文件、listen、MCP、HTTP、WS 通过", flush=True)
        finally:
            server.terminate()
    cfg.write_text(old)
    sp.run([BIN, "--config", cfg, "--format", "json", src], check=True, stdout=sp.DEVNULL)
    cfg.write_text(old+"\n[file]\nmax_file_bytes=1\n[listen]\nmax_audio_seconds=5\n")
    assert sp.run([BIN, "--config", cfg, src], capture_output=True).returncode
    sp.run([BIN, "listen", "--config", cfg, "--input", "stdin"], input=speech, check=True, capture_output=True)
    print("旧服务配置、文件字节和独立 listen 时长通过")
