"""仅由显式请求启动。每个文件使用独立、限时的内存索引和查询缓存。"""
import collections
import contextlib
import csv
import ctypes
import functools
import http.client
import io
import json
import math
import os
from pathlib import Path
import re
import signal
import sqlite3
import sys
import time
import unicodedata
import urllib.parse

LOCAL = {"json", "csv", "wiki", "sqlite"}
FIELDS = {
    "elasticsearch": {"index"}, "dify": {"dataset"}, "ragflow": {"dataset"},
    "weknora": {"dataset"}, "http": set(), "mcp": {"tool"},
    "qdrant": {"collection", "embedding", "dimension"},
    "milvus": {"collection", "embedding", "dimension"},
}
HAN = re.compile(r"[一-鿿]{2,}")
SECRETS = set()


def require(ok):
    if not ok:
        raise ValueError("无效配置或数据")


def unique(items):
    obj = dict(items)
    require(len(obj) == len(items))
    return obj


def validate(service, model=False):
    kind = "model" if model else service["type"]
    if kind in LOCAL:
        require(set(service) == {"type", "path"} and isinstance(service["path"], str)
                and service["path"])
        return
    fields = {"model"} if model else {"type"} | FIELDS[kind]
    require(set(service) == fields | {"url", "key_env"})
    for name in fields - {"dimension", "embedding"}:
        require(re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_./-]{0,127}", service[name])
                and (name == "model" or "/" not in service[name]))
    if kind == "mcp":
        require(service["tool"] in ("search", "knowledge_search", "retrieve"))
    if "embedding" in fields:
        require(type(service["dimension"]) is int and 1 <= service["dimension"] <= 16384)
        validate(service["embedding"], True)
    url = service["url"]
    require(url.isascii() and url.isprintable() and not re.search(r"[\\ ?#@]", url))
    u = urllib.parse.urlsplit(url)
    require(u.hostname and (u.scheme == "https" or
            (u.scheme == "http" and u.hostname in ("127.0.0.1", "::1", "localhost"))))
    require(u.port != 0 and not re.search(r"(^|/)\.\.?(/|$)", u.path))
    name = service["key_env"]
    require((kind == "weknora" and name == "WEKNORA_API_KEY")
            or re.fullmatch("TINYASR_[A-Z0-9_]+_KEY", name))
    key = os.environ[name]
    require(key and key.isascii() and key.isprintable() and not key.isspace())
    SECRETS.add(key)


def request(s, path, body, headers=None, method="POST"):
    u = urllib.parse.urlsplit(s["url"])
    key = os.environ[s["key_env"]]
    kind = s.get("type")
    auth = {"weknora": {"X-API-Key": key}, "qdrant": {"api-key": key},
            "elasticsearch": {"Authorization": "ApiKey " + key}}
    h = auth.get(kind, {"Authorization": "Bearer " + key})
    h.update({"Content-Type": "application/json", **(headers or {})})
    if body is not None:
        require(not any(k in json.dumps(body, ensure_ascii=False) for k in SECRETS))
    cls = http.client.HTTPSConnection if u.scheme == "https" else http.client.HTTPConnection
    with contextlib.closing(cls(u.hostname, u.port, timeout=3)) as client:
        target = u.path.rstrip("/") + path if path else u.path or "/"
        client.request(method, target, None if body is None else json.dumps(body), h)
        r = client.getresponse()
        if method == "DELETE":
            require(r.status in (200, 202, 204, 405))
            return
        if kind == "mcp" and "id" not in body:
            require(r.status == 202)
            return
        require(r.status == 200)
        if r.headers.get_content_type() == "text/event-stream":
            require(kind == "mcp")
            left, data = 262144, []
            while left > 0:
                line = r.readline(left + 1)
                left -= len(line)
                require(line and left >= 0)
                if line.startswith(b"data:"):
                    data.append(line[5:])
                if not line.strip() and data:
                    value = json.loads(b"".join(data))
                    if value.get("id") == body["id"]:
                        break
                    data.clear()
            else:
                raise ValueError()
        else:
            raw = r.read(262145)
            require(len(raw) <= 262144)
            value = json.loads(raw)
        require(not any(k in json.dumps(value, ensure_ascii=False) for k in SECRETS))
        if kind == "mcp":
            return value, r.getheader("Mcp-Session-Id")
        return value


@contextlib.contextmanager
def mcp(s):
    version = "2025-06-18"
    headers = {"Accept": "application/json, text/event-stream"}
    seq = 0

    def rpc(method, params, notify=False):
        nonlocal seq
        body = dict(jsonrpc="2.0", method=method, params=params)
        if notify:
            return request(s, "", body, headers)
        seq += 1
        body["id"] = seq
        msg, session = request(s, "", body, headers)
        if method == "initialize" and session:
            require(re.fullmatch(r"[!-~]{1,256}", session)
                    and not any(k in session for k in SECRETS))
            headers["Mcp-Session-Id"] = session
        require(msg["jsonrpc"] == "2.0" and msg["id"] == seq and "error" not in msg)
        return msg["result"]

    def search(query):
        result = rpc("tools/call", dict(name=s["tool"], arguments={"query": query}))
        require(not result.get("isError") and isinstance(result["content"], list)
                and all(x["type"] == "text" for x in result["content"]))
        return [(s["tool"] + "-" + str(i), row["text"])
                for i, row in enumerate(result["content"]) if row["type"] == "text"]

    try:
        init = rpc("initialize", dict(protocolVersion=version, capabilities={},
                                      clientInfo=dict(name="tinyasr", version="0.1.0")))
        headers["MCP-Protocol-Version"] = version
        require(init["protocolVersion"] == version and "tools" in init["capabilities"])
        rpc("notifications/initialized", {}, True)
        tools = rpc("tools/list", {})["tools"]
        require(any(t["name"] == s["tool"] and "query" in t["inputSchema"]["properties"]
                    for t in tools))
        yield search
    finally:
        if "Mcp-Session-Id" in headers:
            signal.alarm(4)
            headers["MCP-Protocol-Version"] = version
            request(s, "", None, headers, "DELETE")
            signal.alarm(max(1, math.ceil(DEADLINE-time.monotonic())))


def rows(items, extract):
    require(isinstance(items, list))
    return [extract(row) for row in items[:3]]


def remote(s, q, embeddings):
    kind = s["type"]
    if kind == "elasticsearch":
        r = request(s, "/" + s["index"] + "/_search",
                    {"size": 3, "query": {"match": {"content": q}}})
        require(not r.get("timed_out") and not r.get("_shards", {}).get("failed"))
        return rows(r["hits"]["hits"], lambda x: (x["_id"], x["_source"]["content"]))
    if kind == "dify":
        r = request(s, "/v1/datasets/" + s["dataset"] + "/retrieve",
                    {"query": q, "retrieval_model": {"search_method": "semantic_search",
                     "top_k": 3, "reranking_enable": False, "score_threshold_enabled": False}})
        return rows(r["records"], lambda x: (x["segment"]["id"], x["segment"]["content"]))
    if kind == "ragflow":
        r = request(s, "/api/v1/retrieval", dict(question=q, dataset_ids=[s["dataset"]],
                                                 page=1, page_size=3))
        require(r["code"] == 0)
        return rows(r["data"]["chunks"], lambda x: (x["id"], x["content"]))
    if kind == "weknora":
        r = request(s, "/api/v1/knowledge-search",
                    dict(query=q, knowledge_base_ids=[s["dataset"]], match_count=3))
        require(r["success"] is True and all(x.get("knowledge_base_id") in
                (None, "", s["dataset"]) for x in r["data"]))
        return rows(r["data"], lambda x: (x["id"], x["content"]))
    if kind == "http":
        r = request(s, "", dict(query=q, limit=3))
        return rows(r["results"], lambda x: (x["id"], x["content"]))
    e = s["embedding"]
    cache_key = (e["url"], e["model"], e["key_env"], q)
    if cache_key not in embeddings:
        r = request(e, "/v1/embeddings", dict(model=e["model"], input=q))
        embeddings[cache_key] = r["data"][0]["embedding"]
    vector = embeddings[cache_key]
    require(isinstance(vector, list) and len(vector) == s["dimension"] and
            all(type(v) in (int, float) and math.isfinite(v) for v in vector))
    if kind == "qdrant":
        r = request(s, "/collections/" + s["collection"] + "/points/query",
                    dict(query=vector, limit=3, with_payload=True))
        require(r["status"] == "ok")
        return rows(r["result"]["points"], lambda x: (x["id"], x["payload"]["content"]))
    require(kind == "milvus")
    r = request(s, "/v2/vectordb/entities/search", dict(collectionName=s["collection"],
                data=[vector], limit=3, outputFields=["content"]))
    require(r["code"] == 0)
    return rows(r["data"], lambda x: (x["id"], x["content"]))


def read(path, limit):
    require(path.is_file() and path.stat().st_size <= limit)
    return path.read_text(encoding="utf-8-sig")


def documents(kind, path):
    if kind == "wiki":
        require(path.is_dir())
        size = 0
        for f in sorted(path.rglob("*.md")):
            require(path in f.resolve().parents and not f.is_symlink())
            size += f.stat().st_size
            require(size <= 16777216)
            for n, line in enumerate(read(f, 2097152).splitlines(), 1):
                if line.strip():
                    yield str(f.relative_to(path)) + ":" + str(n), line
    else:
        raw = read(path, 16777216)
        if kind == "json":
            data = json.loads(raw, object_pairs_hook=unique)
            require(isinstance(data, list))
        else:
            data = csv.DictReader(io.StringIO(raw))
            require(data.fieldnames == ["id", "content"])
        for row in data:
            require(type(row["id"]) in (str, int) and str(row["id"]).strip())
            yield row["id"], row["content"]


def grams(text, n=2):
    return {text[i:i+n] for i in range(len(text)-n+1)}


@contextlib.contextmanager
def provider(s, root, embeddings):
    kind = s["type"]
    if kind == "mcp":
        with mcp(s) as search:
            yield search
    elif kind not in LOCAL:
        yield lambda q: remote(s, q, embeddings)
    elif kind == "sqlite":
        path = (root / s["path"]).resolve()
        with contextlib.closing(sqlite3.connect(path.as_uri()+"?mode=ro", uri=True)) as db:
            db.execute("PRAGMA query_only=ON")
            db.execute("PRAGMA trusted_schema=OFF")
            schema = db.execute("SELECT sql FROM sqlite_master WHERE name='docs'").fetchone()
            require(schema and re.search(r"(?i)\busing\s+fts5\s*\(", schema[0]))
            def search(q):
                terms = sorted(grams(q) | grams(q, 3))
                match = " OR ".join('"' + t.replace('"', '""') + '"' for t in terms)
                return db.execute("SELECT rowid,content FROM docs WHERE docs MATCH ? "
                                  "ORDER BY rank LIMIT 3", (match,)).fetchall()
            yield search
    else:
        index = collections.defaultdict(list)
        chunks = []
        for ident, text in documents(kind, (root / s["path"]).resolve()):
            require(isinstance(text, str) and text.strip())
            for start in range(0, len(text), 144):
                chunk = text[start:start+160]
                require(len(chunks) < 50000)
                for g in grams(chunk):
                    index[g].append(len(chunks))
                chunks.append((ident, chunk))

        def search(q):
            counts = collections.Counter(i for g in sorted(grams(q)) for i in index.get(g, []))
            return [chunks[i] for i, _ in counts.most_common(3)]
        yield search


@functools.lru_cache(maxsize=8192)
def sound(char):
    # macOS 自带汉字转拉丁文服务。不启动外部命令或加载配置指定的库。
    if sys.platform != "darwin":
        return char
    cf = core_foundation()
    p = cf.CFStringCreateMutable(None, 0)
    require(p)
    try:
        cf.CFStringAppendCString(p, char.encode(), 0x08000100)
        transform = ctypes.c_void_p.in_dll(cf, "kCFStringTransformMandarinLatin")
        require(cf.CFStringTransform(p, None, transform, False))
        buf = ctypes.create_string_buffer(128)
        require(cf.CFStringGetCString(p, buf, len(buf), 0x08000100))
        return "".join(c for c in unicodedata.normalize("NFD", buf.value.decode())
                       if not unicodedata.combining(c) or c == "\u0308")
    finally:
        cf.CFRelease(p)


@functools.lru_cache()
def core_foundation():
    cf = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
    ptr = ctypes.c_void_p
    cf.CFStringCreateMutable.argtypes = [ptr, ctypes.c_long]
    cf.CFStringCreateMutable.restype = ptr
    cf.CFStringAppendCString.argtypes = [ptr, ctypes.c_char_p, ctypes.c_uint32]
    cf.CFStringAppendCString.restype = None
    cf.CFStringTransform.argtypes = [ptr, ptr, ptr, ctypes.c_bool]
    cf.CFStringTransform.restype = ctypes.c_bool
    cf.CFStringGetCString.argtypes = [ptr, ptr, ctypes.c_long, ctypes.c_uint32]
    cf.CFStringGetCString.restype = ctypes.c_bool
    cf.CFRelease.argtypes = [ptr]
    cf.CFRelease.restype = None
    return cf


def queries(sentences, scope):
    seen = set()
    for i, text in enumerate(sentences):
        if scope == "keywords":
            parts = re.split("欢迎大家|今天|我们|学习|介绍|关于|使用|进行|非常|这个|的是|可以|需要", text)
            # 仅取短词，不将短句直接原样发出。
            choices = [word[j:j+4] for part in parts for word in HAN.findall(part)
                       for j in range(0, max(1, len(word)-2), 2)]
            choices = [q[:-1] if q == text.strip("，。！？ ") else q for q in choices]
        elif scope == "sentence":
            choices = [text[:160]]
        else:
            choices = ["".join(sentences[i:i+3])[:480]] if i % 3 == 0 else []
        for q in choices:
            if len(q) >= 2 and q not in seen:
                seen.add(q)
                yield q
                if len(seen) == 8:
                    return


WINDOWS = ((2, 1), (1, 2), (3, 0), (0, 3), (2, 0), (0, 2), (1, 1), (1, 0), (0, 1))


def glossary(results):
    # 片段构成短语索引。每次只允许一个汉字不同，左右邻字作为语境。
    table = collections.defaultdict(dict)
    for source, content in results:
        for word in HAN.findall(content):
            for i, char in enumerate(word):
                for left, right in WINDOWS:
                    if i >= left and i + right < len(word):
                        key = word[i-left:i], word[i+1:i+1+right]
                        table[key].setdefault(char, source)
    return table


def choose(llm, term, candidates):
    messages = [{"role": "system", "content": "仅选同音纠错候选，返回从0开始的整数序号。"},
                {"role": "user", "content": json.dumps([term, candidates], ensure_ascii=False)}]
    r = request(llm, "/v1/chat/completions", dict(model=llm["model"], messages=messages))
    answer = r["choices"][0]["message"]["content"].strip()
    require(re.fullmatch("[0-9]", answer) and int(answer) < len(candidates))
    return candidates[int(answer)]


def candidates(sentences, table, mode, llm):
    calls = 0
    emitted = set()
    for n, sentence in enumerate(sentences):
        for word in HAN.findall(sentence):
            for i, char in enumerate(word):
                for a, b in WINDOWS:
                    if i < a or i+b >= len(word):
                        continue
                    left, right = word[i-a:i], word[i+1:i+1+b]
                    choices = table.get((left, right))
                    if not choices:
                        continue
                    if char in choices or len(choices) > 12:
                        break
                    matches = {left+c+right: src for c, src in choices.items()
                               if sound(c) == sound(char) or a+b == 3}
                    if not matches:
                        continue
                    term = left+char+right
                    if (n, term) in emitted:
                        break
                    emitted.add((n, term))
                    if len(emitted) > 256:
                        return
                    selected = None
                    if llm and 1 < len(matches) <= 8 and calls < 3:
                        selected = choose(llm, term, list(matches))
                        calls += 1
                    for suggestion, source in matches.items():
                        auto = (len(matches) == 1 and sound(suggestion[a]) == sound(char)
                                and ((mode == "auto" and a+b >= 2)
                                     or (mode == "hybrid" and a+b == 3 and a and b)))
                        if selected == suggestion:
                            source += ":LLM推荐"
                        yield n, term, suggestion, source, left or right, "auto" if auto else "review"
                    break


def timeout(*_):
    raise TimeoutError()


def run(config, kb, sentences):
    root = Path.cwd()
    if config:
        require(not kb)
        root = Path(config).resolve().parent
        opts = json.loads(read(Path(config), 65536), object_pairs_hook=unique)
    else:
        require(kb)
        opts = {"enabled": ["direct"], "sources": {"direct": dict(type="weknora",
                url=os.environ["WEKNORA_URL"], key_env="WEKNORA_API_KEY", dataset=kb)}}
    require(set(opts) <= {"enabled", "sources", "mode", "scope", "llm"})
    enabled, sources = opts["enabled"], opts["sources"]
    require(isinstance(enabled, list) and 1 <= len(enabled) <= 12
            and len(set(enabled)) == len(enabled))
    scope, mode = opts.get("scope", "keywords"), opts.get("mode", "review")
    require(scope in ("keywords", "sentence", "paragraph") and mode in ("review", "auto", "hybrid"))
    llm = opts.get("llm")
    if llm is not None:
        validate(llm, True)
    for name in enabled:
        require(re.fullmatch("[a-zA-Z0-9_-]{1,48}", name))
        require("type" in sources[name] and sources[name]["type"] in LOCAL | set(FIELDS))
        validate(sources[name])
    terms = list(queries(sentences, scope))
    results, embeddings = {}, {}
    for name in enabled:
        s = sources[name]
        if not terms and s["type"] not in LOCAL:
            continue
        with provider(s, root, embeddings) as search:
            for q in terms:
                for ident, content in search(q)[:3]:
                    require(type(ident) in (int, str) and isinstance(content, str))
                    ident = " ".join(str(ident).split())[:96]
                    require(ident and ident.isprintable() and content.strip())
                    results.setdefault(content[:160], f"{s['type']}:{name}:{ident}")
    table = glossary((src, text) for text, src in results.items())
    output = []
    for row in candidates(sentences, table, mode, llm):
        line = "\t".join(map(str, row))
        require(not any(key in line for key in SECRETS))
        output.append(line)
    if output:
        print("\n".join(output))


if __name__ == "__main__":
    try:
        DEADLINE = time.monotonic()+25
        signal.signal(signal.SIGALRM, timeout)
        signal.alarm(25)
        run(*json.load(sys.stdin))
    except Exception:
        sys.exit(1)
