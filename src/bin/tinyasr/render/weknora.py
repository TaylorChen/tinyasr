"""通过标准输入接收知识库 ID 和已命中词。仅输出筛选后的候选。"""
import http.client
import json
import os
import signal
import sys
import urllib.parse


def search():
    signal.alarm(15)
    url = urllib.parse.urlsplit(os.environ["WEKNORA_URL"])
    key = os.environ["WEKNORA_API_KEY"]
    if (not url.hostname or url.username is not None or url.path not in ("", "/")
            or url.query or url.fragment or not key or not key.isprintable()):
        raise ValueError()
    if url.scheme == "https":
        connection = http.client.HTTPSConnection
    elif url.scheme == "http" and url.hostname in ("localhost", "127.0.0.1", "::1"):
        connection = http.client.HTTPConnection
    else:
        raise ValueError()
    kb, *terms = sys.stdin.read().splitlines()
    if not kb.strip():
        raise ValueError()
    for term in terms:
        client = connection(url.hostname, url.port, timeout=3)
        try:
            request = {"knowledge_base_ids": [kb], "query": term, "match_count": 3}
            client.request("POST", "/api/v1/knowledge-search", json.dumps(request),
                           {"Content-Type": "application/json", "X-API-Key": key})
            response = client.getresponse()
            if response.status != 200:
                raise ValueError()
            body = response.read(262145)
            if len(body) > 262144:
                raise ValueError()
            result = json.loads(body)
            rows = result["data"]
            if result["success"] is not True or not isinstance(rows, list):
                raise ValueError()
            for row in rows[:3]:
                if row.get("knowledge_base_id") not in (None, "", kb):
                    raise ValueError()
                source, content = row["id"], row["content"]
                if not isinstance(source, str) or not isinstance(content, str):
                    raise ValueError()
                source, content = " ".join(source.split()), " ".join(content.split())
                if not source or not content or key in source or key in content:
                    raise ValueError()
                print(term, source[:96], content[:160], sep="\t")
        finally:
            client.close()


try:
    search()
except Exception:
    sys.exit(1)
