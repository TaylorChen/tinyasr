"""纯合成逐字证据，独立检查直接检索的规划及实际调用。"""
import contextlib
import importlib.util
import math
from pathlib import Path

spec = importlib.util.spec_from_file_location("direct", Path("src/bin/tinyasr/render/direct.py"))
direct = importlib.util.module_from_spec(spec)
spec.loader.exec_module(direct)


def synthetic(sentences, scores):
    words, trace = [], []
    for n, text in enumerate(sentences):
        for j, char in enumerate(text):
            seq = len(words)
            words.append(dict(text=char, before="", start_ms=seq*100, end_ms=seq*100+100))
            p = scores.get((n, j), 1)
            trace.append([[seq, seq, seq, char, math.log(p)]] if p else [])
    return dict(words=dict(words=words), trace=trace, lengths=list(map(len, sentences)),
                enabled=True, threshold=None, budget=None)


def check(sentences, scores, budget=1, scope="keywords"):
    audit = {}
    terms, locations = direct.plan(sentences, synthetic(sentences, scores), scope, .5, budget, ["json"], audit)
    return audit, terms, locations


sample = ["学习语音转鞋。"]
a, terms, _ = check(sample, {(0, 3): .5, (0, 4): None})
assert not terms and not a["regions"] and a["sentences"][0]["missing"] == 2
a, terms, _ = check(sample, {(0, 3): .49, (0, 5): .1})
assert terms == ["语音转鞋"] and len(a["regions"]) == 1
assert a["regions"][0]["start_ms"] == 300 and a["regions"][0]["end_ms"] == 600
assert not check(["你好。"], {(0, 0): .1})[1]
assert not check(sample, {(0, 4): .1}, 0)[1]
for scope, limit in (("sentence", 160), ("paragraph", 480)):
    a, terms, _ = check(["前"*600+"末尾。"], {(0, 601): .1}, scope=scope)
    assert terms[0].endswith("末尾。") and len(terms[0]) == limit
texts = ["学习语音"+chr(0x5100+n)+"鞋。" for n in range(300)] + sample*2
scores = {(n, 5): .4 for n in range(len(texts))}
scores[301, 5] = .01
a, terms, allowed = check(texts, scores)
assert len(a["queries"]) == 301 and a["duplicates"] == 1
assert terms == ["语音转鞋"] and a["queries"][0]["sentence"] == 301
assert allowed == {(300, 5), (301, 5)}
table = direct.glossary([("test", "语音转写")])
rows = list(direct.candidates(sample*302, table, "review", None, set(scores)))
assert len(rows) == 302 and rows[-1][0] == "301:2"
calls = []


@contextlib.contextmanager
def observe(source, root, embeddings):
    with provider(source, root, embeddings) as search:
        def counted(q):
            calls.append(q)
            return search(q)
        yield counted


provider = direct.provider
direct.provider = observe
data = synthetic(texts, scores)
data.update(threshold=.5, budget=1)
direct.run("kb-examples/config.json", "", [texts, data])
assert calls == terms and direct.AUDIT["calls"][0]["query"] == calls[0]
print("阈值等值、缺失、合并、短句隐私、长句尾部、重复、预算、302 组与本地调用核对通过")
