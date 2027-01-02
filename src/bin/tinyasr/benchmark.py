"""逐条离线评测，报告不包含原文和路径。"""
import argparse
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import unicodedata


def units(text):
    text = unicodedata.normalize("NFKC", text).casefold()
    words = re.findall(r"[a-z0-9]+|[^\W_]", text)
    return "".join(words), words


def align(ref, hyp):
    """最短编辑路径，等价时优先对角、删除、插入。"""
    if len(ref)*len(hyp) > 16_000_000:
        raise ValueError("对齐矩阵超过 1600 万格，请切分样本")
    prev = list(range(len(hyp)+1))
    trace = []
    for i, a in enumerate(ref, 1):
        row, ops = [i], bytearray()
        for j, b in enumerate(hyp, 1):
            costs = (prev[j-1]+(a != b), prev[j]+1, row[-1]+1)
            cost = min(costs)
            row.append(cost)
            ops.append(costs.index(cost))
        prev = row
        trace.append(ops)
    counts = dict(S=0, D=0, I=0, N=len(ref))
    matches = {}
    i, j = len(ref), len(hyp)
    while i or j:
        op = trace[i-1][j-1] if i and j else (1 if i else 2)
        if op == 0:
            i -= 1
            j -= 1
            if ref[i] == hyp[j]:
                matches[j] = i
            else:
                counts["S"] += 1
        elif op == 1:
            i -= 1
            counts["D"] += 1
        else:
            j -= 1
            counts["I"] += 1
    return counts, matches


def aggregate(rows):
    if not rows:
        return None
    c = {key: sum(r[key] for r in rows) for key in "SDIN"}
    c["rate"] = (c["S"]+c["D"]+c["I"])/c["N"]
    return c


def calibration(scores, threshold):
    if not scores:
        return None
    bins = []
    for i in range(10):
        group = [(p, ok) for p, ok in scores if min(9, int(p*10)) == i]
        if group:
            bins.append(dict(bin=i, n=len(group), confidence=sum(p for p, _ in group)/len(group),
                             accuracy=sum(ok for _, ok in group)/len(group)))
    errors = sum(not ok for _, ok in scores)
    low = [ok for p, ok in scores if p < threshold]
    found = low.count(False)
    return dict(bins=bins, scored=len(scores), threshold=threshold,
                ece=sum(b["n"]*abs(b["confidence"]-b["accuracy"]) for b in bins)/len(scores),
                low=len(low), low_errors=found, high_errors=errors-found,
                precision=found/len(low) if low else None, recall=found/errors if errors else None)


def evaluate(ref, doc, probs, marks):
    chars, words = units(ref)
    if not chars:
        raise ValueError("标准稿标准化后为空")
    hyp, tokens = units(doc["text"])
    cer, matched = align(chars, hyp)
    wer, _ = align(words, tokens)
    gold = {}
    if marks is not None:
        for index, start, end in marks:
            if (not all(type(v) is int for v in (index, start, end)) or index in gold
                    or not 0 <= index < len(chars) or not 0 <= start <= end <= doc["duration_ms"]):
                raise ValueError("时间标注无效")
            gold[index] = start, end
    scores, offsets = [], []
    pos = 0
    if probs and len(probs) != len(doc["words"]):
        raise ValueError("置信度数量不匹配")
    for i, word in enumerate(doc["words"]):
        part = units(word["text"])[0]
        if hyp[pos:pos+len(part)] != part:
            raise ValueError("词与原文无法对齐")
        for j in range(pos, pos+len(part)):
            p = probs[i]["probability"] if probs else None
            if p is not None:
                scores.append((p, j in matched))
            # 只比较单字符词，避免将整个词的区间误用作逐字时间。
            if len(part) == 1 and matched.get(j) in gold:
                a, b = gold[matched[j]]
                offsets.extend([abs(word["start_ms"]-a), abs(word["end_ms"]-b)])
        pos += len(part)
    if pos != len(hyp):
        raise ValueError("词未覆盖全文")
    return cer, wer, scores, offsets


def recognize(args, path, kb=None):
    with tempfile.TemporaryDirectory() as tmp:
        output = Path(tmp)/"out.json"
        cmd = [sys.argv[1], "--format", "json"]
        if args.config:
            cmd.extend(["--config", args.config])
        if args.model_dir:
            cmd.extend(["--model-dir", args.model_dir])
        cmd.extend(["--kb", kb] if kb else ["--confidence", "--max-queries", "0"])
        start = time.monotonic()
        with subprocess.Popen([*cmd, path.resolve(), output], stdout=subprocess.DEVNULL) as proc:
            _, status, usage = os.wait4(proc.pid, 0)
            proc.returncode = os.waitstatus_to_exitcode(status)
            if proc.returncode:
                raise ValueError("转写进程失败")
        elapsed = time.monotonic()-start
        report = json.loads(output.with_suffix(".corrections.json").read_text(encoding="utf8"))
        if report["error"]:
            raise ValueError("纠错或评分失败")
        rss = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
        return json.loads(output.read_text(encoding="utf8")), report, elapsed, rss


def main():
    parser = argparse.ArgumentParser(prog="tinyasr benchmark", allow_abbrev=False)
    parser.add_argument("manifest", type=Path, help="JSONL，每行 audio、可选 reference 和 timestamps")
    parser.add_argument("--kb", type=Path, help="本地 TSV，另跑一次对比纠错")
    parser.add_argument("--config", type=Path)
    parser.add_argument("--model-dir", type=Path)
    parser.add_argument("--threshold", type=float, default=.7)
    args = parser.parse_args(sys.argv[2:])
    if not 0 <= args.threshold <= 1:
        parser.error("阈值应为 0 到 1")
    rows, scores, offsets = [], [], []
    root = args.manifest.parent
    for line in args.manifest.read_text(encoding="utf8").splitlines():
        item = json.loads(line)
        if set(item)-{"audio", "reference", "timestamps"} or "audio" not in item:
            raise ValueError("清单字段无效")
        path = root/item["audio"]
        doc, report, seconds, rss = recognize(args, path)
        duration = doc["duration_ms"]/1000
        row = dict(line=len(rows)+1, audio_seconds=duration, seconds=seconds, peak_rss_bytes=rss,
                   rtf=seconds/duration, cer=None, wer=None, corrected_cer=None, corrected_wer=None)
        if "reference" in item:
            ref = (root/item["reference"]).read_text(encoding="utf8")
            c, w, sc, ts = evaluate(ref, doc, report["confidence"]["words"], item.get("timestamps"))
            row.update(cer=aggregate([c]), wer=aggregate([w]))
            scores.extend(sc)
            offsets.extend(ts)
            if args.kb:
                after, audit, _, _ = recognize(args, path, args.kb)
                if audit["original"]["text"] != doc["text"]:
                    raise ValueError("两次原始识别不一致，不能比较纠错")
                ac, aw, _, _ = evaluate(ref, after, [], None)
                row.update(corrected_cer=aggregate([ac]), corrected_wer=aggregate([aw]))
        elif "timestamps" in item:
            raise ValueError("时间标注需要标准稿")
        rows.append(row)
    if not rows:
        raise ValueError("清单为空")
    offsets.sort()
    metrics = {k: aggregate([r[k] for r in rows if r[k]]) for k in
               ("cer", "wer", "corrected_cer", "corrected_wer")}
    timing = {f"p{q}": offsets[math.ceil(q*len(offsets)/100)-1] for q in (50, 95)} if offsets else None
    print(json.dumps(dict(metrics, samples=rows, references=sum(r["cer"] is not None for r in rows),
                          timing_ms=timing, endpoints=len(offsets), calibration=calibration(scores, args.threshold),
                          rtf=sum(r["seconds"] for r in rows)/sum(r["audio_seconds"] for r in rows),
                          peak_rss_bytes=max(r["peak_rss_bytes"] for r in rows)), allow_nan=False))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, TypeError) as error:
        sys.exit(f"评测失败：{error}")
