"""无需模型的已知答案。"""
import math
import runpy

api = runpy.run_path("src/bin/tinyasr/benchmark.py")
align, total = api["align"], api["aggregate"]
assert api["units"]("ＡbＣ，医 学！123") == ("abc医学123", ["abc", "医", "学", "123"])
assert align("甲乙", "甲丙")[0] == dict(S=1, D=0, I=0, N=2)
assert align("甲乙", "乙")[0]["D"] == 1
assert align("甲", "甲乙")[0]["I"] == 1
assert total([align("甲", "乙")[0], align("甲乙丙", "甲乙丙")[0]])["rate"] == .25
assert total([]) is None
doc = dict(text="甲乙丁戊", duration_ms=500, words=[
    dict(text=c, start_ms=i*100, end_ms=i*100+80) for i, c in enumerate("甲乙丁戊")])
c, w, scores, times = api["evaluate"]("甲乙丙己", doc,
    [dict(probability=p) for p in (.9, 1, .1, .7)], [[0, 10, 100], [1, 130, 220], [2, 230, 320]])
assert times == [10, 20, 30, 40] and c == w == dict(S=2, N=4, I=0, D=0)
result = api["calibration"](scores, .7)
assert math.isclose(result["ece"], .225)
assert result["low_errors"] == result["high_errors"] == 1
assert result["precision"] == 1 and result["recall"] == .5
assert api["calibration"]([], .7) is None
print("标准化、编辑路径、微平均、时间对齐、分桶、阈值等号及缺失评分通过")
