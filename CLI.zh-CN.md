# 本地中文音视频转写

使用已有的 Rust/Cargo（支持 edition 2024）、PATH 中的 ffmpeg 和本地模型。CLI 不下载模型，无新增 Cargo 依赖。原库和本地改动沿用 Apache-2.0。

## 构建与试跑

在仓库根目录执行。默认模型目录为 `$HOME/tinyasr/models`，也可设置 `TINYASR_MODEL_DIR` 或传入优先级更高的 `--model-dir 目录`。目录中需要 `zh.tzf`、`silero_vad.onnx`。有 `tinypar.tpar` 时自动换行和分段，缺少时会提示并继续。

```sh
cargo test --offline
cargo build --offline --release --bin tinyasr
./target/release/tinyasr --help
./target/release/tinyasr --format all --timestamps "课程 第一讲.mp4"
```

## 安装与回退

以下命令适用于 macOS，假设 `$HOME/bin` 已在 PATH。使用独立目录保存二进制，删除工作树也能运行。只替换指向上一版程序的链接，遇到其他已有文件会停止。

```sh
(
  set -eu
  mkdir -p "$HOME/bin" "$HOME/tinyasr"
  dest="$HOME/tinyasr/cli-v2"
  mkdir "$dest"
  install -m 755 target/release/tinyasr "$dest/tinyasr"
  for name in tinyasr asr; do
    p="$HOME/bin/$name"
    if [ -e "$p" ] || [ -L "$p" ]; then
      test "$(readlink "$p")" = "$HOME/tinyasr/cli-v1/tinyasr"
    fi
  done
  for name in tinyasr asr; do ln -sfn "$dest/tinyasr" "$HOME/bin/$name"; done
)
```

已安装时可用 `cmp target/release/tinyasr "$(command -v tinyasr)"` 核对。保留上一版程序及模型。要恢复原先的两个入口，执行下列命令。首次安装且没有上一版程序时，仅移除本次新建的两个链接即可。

```sh
(
  set -eu
  test -x "$HOME/tinyasr/cli-v1/tinyasr"
  for name in tinyasr asr; do
    p="$HOME/bin/$name"
    test "$(readlink "$p")" = "$HOME/tinyasr/cli-v2/tinyasr"
    ln -sfn "$HOME/tinyasr/cli-v1/tinyasr" "$p"
  done
)
```

## 用法

```sh
tinyasr "课程.mp4"                       # 同目录生成课程.txt，正文也打印到终端
asr "课程.mp4" "整理/第一讲.txt"         # 自动创建父目录
tinyasr --format md --timestamps "课程.mp4"
tinyasr --format srt "课程.mp4"
tinyasr --format vtt "课程.mp4"
tinyasr --format json "课程.mp4"
tinyasr --format all --timestamps --output-dir 成果 "课程.mp4"
asr --batch 录音目录 --format all --output-dir 批量成果
tinyasr -- -开头的文件.wav
```

- 默认 TXT。单格式可指定输出文件，扩展名不会改变格式。`all` 仅识别一次，生成同名 txt、md、srt、vtt、json，终端打印 TXT。单文件指定输出名、`--output-dir` 二选一。批量和 all 只能指定目录。
- 遇到已有目标拒绝覆盖，all 中任一目标冲突会跳过该输入。请改用新目录。批处理按文件名排序，仅处理第一层常用音视频文件（如 mp4、mov、mkv、webm、wav、mp3、m4a、flac），同名不同扩展名可能冲突。单个失败后继续，结束时存在失败则返回非零。批量不在终端打印正文。
- 取首条音轨，解码为 16 kHz 单声道，按一秒分块送入模型，结束时排空剩余结果。固定简体中文、5 线程、beam 4。时间相对解码音频起点，未补偿容器中的音轨偏移。
- `--timestamps` 给 TXT 和 Markdown 每句添加起止时间。JSON 始终包含全文 text、解码时长 duration_ms、词 words 和句 sentences。start_ms、end_ms 是模型时间取整后的毫秒值，限制在音频范围内并裁掉与前词的重叠。中文词级单元通常为单字，逐项拼接 before 和 text 可还原全文。按句末标点、TinyPar 换行或至少一秒的停顿断句，句子取首尾词时间。
- SRT 和 WebVTT 始终带时间。长句按词边界拆分，每条最多两行，每行目标 18 个全角字符或 3.5 秒，优先在标点处换行，不拆单个长词。字幕时间取对应首尾词，模型时间属于估计值。
