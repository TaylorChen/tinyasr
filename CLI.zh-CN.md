# 本地中文音视频转写

使用已有的 Rust/Cargo（支持 edition 2024）、PATH 中的 ffmpeg 和本地模型。CLI 不下载模型。标准构建复用已有 toml 解析器，关闭默认特性的核心库无外部 Rust 依赖。POSIX 上使用 `--features server` 启用服务，首次构建需要准备 Cargo 缓存。原库和本地改动沿用 Apache-2.0。

## 构建与试跑

在仓库根目录执行。除 serve 外，默认模型目录为 `$HOME/tinyasr/models`，也可设置 `TINYASR_MODEL_DIR` 或传入优先级更高的 `--model-dir 目录`。目录中需要 `zh.tzf`、`silero_vad.onnx`。有 `tinypar.tpar` 时自动换行和分段，缺少时会提示并继续。

```sh
cargo test --features server
cargo build --offline --release --features server --bin tinyasr
./target/release/tinyasr --help
./target/release/tinyasr --format all --timestamps "课程 第一讲.mp4"
```

## 安装与回退

以下命令适用于 macOS，假设 `$HOME/bin` 已在 PATH。使用独立目录保存二进制，删除工作树也能运行。脚本复制 cli-v8 的配置，旧文件保留。若无旧配置则使用示例，假设 ffmpeg 位于 `/opt/homebrew/bin/ffmpeg`，模型在 `$HOME/tinyasr/models`。使用前按实际位置核对。只替换指向上一版程序的链接，遇到其他已有文件会停止。

```sh
(
  set -eu
  mkdir -p "$HOME/bin" "$HOME/tinyasr"
  dest="$HOME/tinyasr/cli-v9"
  mkdir "$dest"
  install -m 755 target/release/tinyasr "$dest/tinyasr"
  if [ -f "$HOME/tinyasr/cli-v8/server.toml" ]; then
    cp "$HOME/tinyasr/cli-v8/server.toml" "$dest/server.toml"
  else
    sed "s|^model_dir = 'models'|model_dir = '../models'|" server.example.toml > "$dest/server.toml"
  fi
  for name in tinyasr asr; do
    p="$HOME/bin/$name"
    if [ -e "$p" ] || [ -L "$p" ]; then
      test "$(readlink "$p")" = "$HOME/tinyasr/cli-v8/tinyasr"
    fi
  done
  for name in tinyasr asr; do ln -sfn "$dest/tinyasr" "$HOME/bin/$name"; done
)
```

已安装时可用 `cmp target/release/tinyasr "$(command -v tinyasr)"` 核对。保留上一版程序及模型。要恢复原先的两个入口，执行下列命令。首次安装且没有上一版程序时，仅移除本次新建的两个链接即可。

```sh
(
  set -eu
  test -x "$HOME/tinyasr/cli-v8/tinyasr"
  for name in tinyasr asr; do
    p="$HOME/bin/$name"
    test "$(readlink "$p")" = "$HOME/tinyasr/cli-v9/tinyasr"
    ln -sfn "$HOME/tinyasr/cli-v8/tinyasr" "$p"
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

## 离线评测

需要 macOS 或 Linux、Python 3.10+、本地模型与 ffmpeg。以下示例在 macOS 空目录用 Tingting 生成带标准稿的样本。报告只写 stdout，进度写 stderr。

```sh
printf '%s\n' '欢迎大家学习语音转写，语音转写很有趣。' > 标准稿.txt
say -v Tingting -f 标准稿.txt -o 样本.aiff
printf '%s\n' '{"audio":"样本.aiff","reference":"标准稿.txt"}' > 清单.jsonl
tinyasr benchmark 清单.jsonl --threshold 0.7 > 评测.json
```

每行一个 JSON 对象，audio 和可选 reference 为相对清单的媒体和 UTF-8 稿件路径。允许再给 timestamps，例如 `[[0,20,180],[1,180,350]]`，每项为标准化后从零开始的字符位置、开始和结束毫秒。只用独立标注，缺失时省略相应字段。可传 `--config`、`--model-dir` 和本地 `--kb 词表.tsv`。不调用远端。单条对齐矩阵超过 1600 万格时请先切分。

- 做 NFKC 和 casefold，去掉标点、符号、下划线和空白。CER 以剩余字符计，WER 把连续 ASCII 字母数字作为一词，其余 Unicode 字母和数字逐字符计。纯汉字两者相同。最短编辑距离并列时优先对角、删除、插入。按标准稿总单元数 N 微平均，错误率为 (替换 S + 删除 D + 插入 I) / N。
- 仅对匹配的单字符词统计起止端点绝对误差，合并后按最近秩取 P50/P95。词概率赋给其各输出字符，按字符对齐判对错。十等宽桶左闭右开，1 归末桶。ECE 为各桶平均置信度与准确率之差绝对值的加权平均。严格低于阈值为低分。low_errors、high_errors 分别计低分找到和高分遗漏的错字。删除没有预测概率，不计入找错精确率、召回率或 ECE。无可评数据返回 null。
- RTF 为逐条冷启动转写及评分耗时之和除以总音频秒数，peak_rss_bytes 取 wait4 返回的各次子进程峰值最大值，不合计整个进程树。另跑的 TSV 纠错不计入两项性能指标，核对原始文本一致后再统计 corrected_cer、corrected_wer。无标准稿的条目只计性能。

## 各入口限额

共用实际程序旁的 `server.toml`，显式 `--config 文件` 只读取该文件。文件 CLI、listen、MCP 缺默认文件时沿用旧行为，也可单独提供下表分区。若包含服务参数，须给完整服务配置。serve 始终要求文件。旧版服务配置可省略三个新增分区。文件、listen、MCP 仍按原规则查找模型和 ffmpeg，服务根键仅供 serve 使用。

| 可选分区 | 字段和范围 | 缺省 |
| --- | --- | --- |
| file | max_file_bytes 1 到 68,719,476,736，max_audio_seconds 1 到 86400 | 不附加限额，示例限制 4 GiB 和 4 小时，批量逐文件检查 |
| listen | max_audio_seconds 1 到 7200 | 600 秒 |
| mcp | max_file_bytes 1 到 268,435,456，max_audio_seconds 1 到 7200 | 25,000,000 字节、600 秒 |
| mcp | max_batch_files 1 到 16，processing_timeout_seconds 1 到 10800 | 4 文件、整次调用 120 秒 |

## 实时转写、HTTP 与 MCP

三个入口复用当前二进制中的中文模型和渲染器。在 POSIX 上，serve 不调用 Python，listen 和 mcp 需要 Python 3.10+ 标准库。麦克风采集需要 ffmpeg，HTTP 与 MCP 文件解码需要 ffmpeg 支持 [fd 协议](https://ffmpeg.org/ffmpeg-protocols.html#fd)，可用 `ffmpeg -protocols` 确认。listen 和 mcp 支持原有 `--model-dir` 和环境变量，serve 独立读文件。三个命令始终离线。serve 启动时加载一次只读模型，每个文件或实时流单独创建识别状态。时间戳由模型估计，不含 OCR、说话人分离或独立强制对齐。

### listen

仅在确认有权采集后执行 `tinyasr listen`。默认请求麦克风，按 Ctrl+C 停止采集并排空。macOS 通过 AVFoundation，Linux 通过 PulseAudio。选择设备用 `--input 编号`。macOS 可用 `ffmpeg -hide_banner -f avfoundation -list_devices true -i ""` 枚举，列完后空输入报错属正常。系统声音需要已配置并路由好的回环输入，本工具不安装驱动、不修改路由。设备权限、编号和采集效果需在目标机确认。

以下命令只回放文件。输入为无文件头的 16 kHz、单声道、小端有符号 16 位 PCM。结束时关闭写端，最后不足 100 ms 的完整样本也会排空。奇数字节、无语音、无输入超过 30 秒或超过 listen 时长上限（默认 600 秒）时失败。

```sh
ffmpeg -v error -i 课程.mp4 -ac 1 -ar 16000 -f s16le - | tinyasr listen --input stdin --format json
ffmpeg -v error -i 课程.mp4 -ac 1 -ar 16000 -f s16le - | tinyasr listen --input stdin --format srt > 实时.srt
```

默认 txt，也支持 srt、vtt。这三种格式仅把最近 80 个字符及进度毫秒写入 stderr，stdout 只写一次终稿。json 为逐行事件，`partial` 的 text 是完整预览快照，end_ms 是已输入时长。每次替换前一版，收到唯一 `final` 时用其全文、词句时间轴和 duration_ms 定稿。请勿拼接不同快照。实时 Session 与文件 Transcription 的上下文不同，结果可能有差异。

### 增量预览

```sh
ffmpeg -v error -i 课程.mp4 -ac 1 -ar 16000 -f s16le - | tinyasr listen --input stdin --format json --delta
```

WebSocket 使用 `/v1/audio/stream?mode=delta`。每条事件的 seq 从 1 递增。将本地文本保留前 keep 个 Unicode 码点，再追加 append。Python 可用 `text = text[:event["keep"]] + event["append"]`，JavaScript 用 Array.from 按码点处理。keep 可能减小，不能把上次显示内容当作定稿。序号跳跃时暂停应用补丁，等待完整 final 或重新开始。正常 EOF 或 finish 排空后，final 用 keep=0 重建全文，并保留 text、words、sentences 和 duration_ms。取消没有终稿。

### 连续中文语音的内存与切分

中文模型可能把没有空格的整段话当作一个内部词。旧版只在词间找停顿，遇到这种输入时可能从开头反复重算。cli-v9 的实时识别在包含左上下文的原始窗口达到约 20 秒时，按音频帧触发检查。优先使用已经确认的句界，否则在有明确时间差的 token 之间找可回放的边界。优先选择距当前 2 到 8 秒的较大间隙，保留约 4 秒左上下文和可修订尾部。不会切开同帧 token 或连续数字内部。找不到可靠边界时可能延后切分。补齐的前导和尾部静音也会计入模型输入，20 秒并非硬性内存上限。

以下为一次 macOS arm64 Release 的回环测试。使用简体中文模型、5 个模型线程和束宽 4，循环合成语音，加速发送，未额外设置分配器参数。表中为服务进程采样峰值 RSS，单位 MiB。单流与双流使用各自的服务进程并行测试。

| 音频内容与时长 | 单流 | 双流合计 |
| --- | ---: | ---: |
| 短句连续循环 10 分钟，不另补停顿 | 274.2 | 349.3 |
| 课程连续循环 10 分钟，不另补停顿 | 280.3 | 337.1 |
| 课程每轮约 14.13 秒，补至 18 秒后循环 120 分钟 | 229.0 | 293.1 |

10 分钟组分别使用单流快照和双流增量，120 分钟组均用增量。每组各路终稿和逐词时间轴一致。该结果仅说明测试样本上的行为，不能推断真实录音的准确率或其他平台的内存峰值。macOS 临时浮点缓冲区按容量档分配，减少不同尺寸空闲大块的驻留。长会话仍需保存终稿、词时间轴及分段信息。取消后识别名额可以复用，进程 RSS 未必立即下降。请按实测资源设置并发和音频时长。

### serve

各入口共用 [toml 1.2](https://docs.rs/toml/1.2.3/toml/) 解析配置，只启用 std、parse 和 serde 功能。网络层依赖 [Axum 0.8](https://docs.rs/axum/0.8.9/axum/) 的 HTTP/1、multipart 和 WebSocket 功能，以及 [Tokio 1](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html) 的运行时、网络、定时器、信号、子进程和阻塞任务。Hyper 1 和 hyper-util 0.1 控制 HTTP/1 连接与读头超时，base64 0.22 校验握手，tempfile 3 创建匿名文件。推理不在异步线程运行。超时或断连时终止解码子进程，已经开始的同步模型调用在返回后释放名额。

**迁移。** cli-v6 的 `serve --port 8080 --model-dir 目录` 改为在文件中填写 `port`、`model_dir`，再运行 `tinyasr serve --config 文件`。也接受 `--config=文件`。无参时只读实际二进制旁的 `server.toml`，从符号链接启动时取目标目录。不会查找当前目录、HOME、环境变量或内置默认值。除 `--help`、`-h` 外拒绝其他参数。配置改动需重启。回退至 cli-v6 后需恢复原启动参数。

**准备配置。** 从[完整示例](server.example.toml)复制。假设已按前文准备模型，以下命令不会覆盖已有文件。ffmpeg 路径按本机实际位置修改。相对路径均以配置文件所在目录为准，不展开 `~` 或变量。配置能指定执行程序，只使用可信、不可被其他用户改写的文件。

```sh
cp -n server.example.toml "$HOME/tinyasr/server.toml"
./target/release/tinyasr serve --config "$HOME/tinyasr/server.toml"
```

配置为 UTF-8 普通文件，最多 64 KiB。采用标准 TOML 语法，支持行尾注释、单引号字面字符串、双引号转义与整数分隔符。公共键放在文件开头，协议参数分别放在 `[http]` 和 `[ws]` 表中。下表用点号表示所属表，例如 `ws.idle_timeout_seconds` 对应 `[ws]` 下的 `idle_timeout_seconds`。24 个键均必填，拒绝未知表、重复键、未知键和类型错误。无效配置在监听前报错退出。

| 配置项 | 取值和含义 |
| --- | --- |
| `host`、`port` | 仅 `'127.0.0.1'` 或 `'localhost'`，均绑定 127.0.0.1。端口 0 至 65535，0 表示由系统分配，实际地址打印至 stderr。 |
| `model_dir`、`ffmpeg` | 已解压模型目录、可执行文件路径。服务不使用环境变量选择模型或从 PATH 搜索解码程序。 |
| `model_threads`、`beam` | 共享模型线程数 1 至 16，束宽 1 至 8。示例分别为 5 和 4。 |
| `max_connections`、`max_inference` | 连接 1 至 256，含升级后的流。推理名额 1 至 8，不超过连接数。连接满时关闭新连接，名额满时拒绝新上传或流并返回 503，不排队。 |
| `http.max_file_bytes`、`http.form_overhead_bytes` | 文件 1 至 268435456 字节，表单额外预算 1024 至 65536 字节。两者之和是正文上限，乘推理名额不得超过 512 MiB。 |
| `http.max_header_bytes`、`http.max_parts` | 请求头 8192 至 131072 字节，表单 2 至 8 部分。 |
| `http.max_part_header_bytes`、`http.max_field_bytes` | 每部分头 128 至 4095 字节，单个普通文本字段 12 至 127 字节。 |
| `http.header_timeout_seconds`、`http.body_timeout_seconds` | 读头 1 至 120 秒。读完请求头后，正文与表单解析另限 1 至 3600 秒。 |
| `http.idle_timeout_seconds`、`http.processing_timeout_seconds` | 正文单次等待读取 1 至 3600 秒，不超过正文总时限。解析后解码与推理共 1 至 10800 秒。读头后外层总预算为正文、处理、空闲三项之和。 |
| `http.max_audio_seconds`、`ws.max_audio_seconds` | 各自 1 至 7200 秒，按解码后样本数或累计输入 PCM 字节数计算。 |
| `ws.max_session_seconds` | 升级后会话总时长 1 至 10800 秒。音频可加速发送，音频时长与会话时间独立。 |
| `ws.idle_timeout_seconds`、`ws.processing_timeout_seconds` | 单次收发、单条消息推理各 1 至 3600 秒，均不得超过会话总时限。 |
| `ws.max_message_bytes` | 帧和重组后的单条输入消息上限 6 至 65535 字节。 |

示例同时接收 32 个连接、2 个识别任务，HTTP 单文件 250,000,000 字节，两种协议各允许 2 小时音频，WebSocket 总时长 3 小时，空闲 60 秒。两小时单声道 16 kHz s16le 约 230.4 MB，加容器头后仍须满足文件上限。HTTP 按最多 64 KiB 分块传给解析器，文件部分写入匿名临时文件，写入和解码通道各只排一块。磁盘较慢时暂停读取。上传开始即占用识别名额，临时目录需留足空间。512 MiB 约束仅计在途表单预算，进程还需模型、解码、预览和结果内存。按可用内存降低并发或文件上限。协议采样率、容器和 fd 白名单等安全限制固定。

在另一终端执行下列请求。仅绑定 IPv4 回环，不提供认证、跨域或公网服务。只在可信的单用户环境运行，其他本机进程也能请求。拒绝 Origin、非本机 Host、分块上传和客户端文件路径。健康检查确认进程响应，不能证明推理成功。

```sh
curl -fsS http://127.0.0.1:8080/health
curl -fsS http://127.0.0.1:8080/v1/models
curl -fsS -H 'Expect:' http://127.0.0.1:8080/v1/audio/transcriptions -F model=tinyasr-zh -F file=@课程.mp4 -F language=zh -F response_format=verbose_json -F 'timestamp_granularities[]=word'
```

按 [OpenAI 转写接口](https://platform.openai.com/docs/api-reference/audio/createTranscription) 和[模型列表](https://platform.openai.com/docs/api-reference/models/list)实现常用子集。multipart 需 file、model，兼容别名 whisper-1，实际仍跑本地中文模型。language 仅 zh，response_format 支持 json（默认，仅 text）、text、verbose_json（秒级时间，可选 word 和 segment）、srt、vtt。未实现 prompt、翻译、SSE 和云模型特有字段。未知参数返回错误。拒绝 Expect 握手（417），大文件用上例的空 Expect 头。文件名忽略，临时文件通过描述符交给 ffmpeg，只开放 fd 协议和常见媒体容器，结束自动清理。

实时端点 `ws://127.0.0.1:8080/v1/audio/stream` 是自定义 [WebSocket](https://www.rfc-editor.org/rfc/rfc6455) 子集，供非浏览器客户端使用。按顺序发送带掩码的二进制消息（单帧及重组后的消息均受 `ws.max_message_bytes` 限制，不支持压缩），PCM 与 listen 相同。最后发送文本帧 `finish`，读取逐帧 JSON 快照和 final，服务端随后关闭。直接关闭表示取消。超限或超时会关闭会话。见下方可执行客户端测试。

### mcp

启动 `tinyasr mcp --root 录音目录`，由客户端通过 stdio 驱动。按 [MCP 生命周期](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle)、[传输](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)与[工具](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)实现。每行一条 UTF-8 JSON-RPC 消息，最多 65536 字节，超长报错后退出。协商 2025-11-25、2025-06-18、2025-03-26 或 2024-11-05。收到 initialized 后支持 tools/list、tools/call。工具结果在 content[0].text，字幕为正文，其他为 JSON 字符串。stdin EOF 退出。

```sh
tinyasr mcp --root 录音目录 <<'JSON'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"demo","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"transcribe","arguments":{"path":"课程.mp4"}}}
JSON
```

| 工具 | 参数与结果 |
| --- | --- |
| transcribe | path，返回全文和词句时间轴 |
| batch | paths，默认 1 至 4 项，依次处理，任一失败整批报错 |
| subtitles | path、format（srt 或 vtt） |
| confidence | path，返回原文及离线评分报告 |
| correct | path、rules（最多 4096 字符的 TSV 字符串，如 `auto\t语音转鞋\t语音转写`），沿用下文风险审核，返回原文、记录和结果 |

仅指定专用媒体目录。路径必须相对该目录，拒绝隐藏项、符号链接、非普通文件及未列出的扩展名。不会写回原文件，不接收外部配置、命令、URL 或输出路径。与下文用于检索的 MCP 客户端分开。MCP 默认每文件至多 600 秒、25,000,000 字节，整次工具调用限时 120 秒。tools/list 反映当前限额。按顺序处理，超时终止工作进程。服务不适合暴露给不可信网络。

### 本机可运行示例

在 macOS 仓库根目录执行。使用本机已有的 Tingting 语音和 Node.js 22.4+ 内置 WebSocket 客户端。脚本在临时目录生成合成音视频，按真实节奏回放 stdin 和模拟采集进程，执行 HTTP 请求、WebSocket 和独立 stdio 客户端的五个工具调用，退出时清理。不会请求真实麦克风。

```sh
cargo build --offline --release --features server --bin tinyasr
python3 -B tests/services.py target/release/tinyasr
python3 -B tests/serve_config.py target/release/tinyasr
```

## 直接检索配置

使用 `--kb-config kb-examples/config.json`，与 `--kb` 和 `--weknora` 互斥。配置不自动加载。单独 `--weknora ID` 等价于仅开启 WeKnora、关键词查询和待审，读取 `WEKNORA_URL`、`WEKNORA_API_KEY`。旧 `--kb 文件.tsv` 和 `--kb 文件.tsv --weknora ID` 沿用[词表规则与参考片段](README.md#离线-tsv-纠错)。

1. 复制整个 [kb-examples](kb-examples/) 目录到可信位置。配置文件须为 UTF-8 JSON，最大 64 KiB。文件路径相对于配置文件所在目录。每个输入文件重新读配置和建立索引。
2. 将 `enabled` 设为要启用的名称数组，如 `["csv"]`、`["wiki","sqlite"]` 或 `["dify"]`。名称须对应 `sources` 里的键，最多 12 个、不重复，未选来源不读取数据或密钥。配置层和选中服务拒绝未知字段。不要从检索结果导入配置。
3. 对网络来源替换示例地址、集合或库 ID，并在进程启动前通过安全渠道注入对应 `key_env` 指定的密钥。仅支持 `TINYASR_*_KEY` 和 WeKnora 专用变量。使用 HTTPS，仅回环可用 HTTP，不接受 URL 用户信息、查询参数、片段或重定向。各 URL 填服务根地址，HTTP 和 MCP 填完整端点。仅给检索权限，单独审计服务端模型、日志及数据留存。
4. 使用全新输出目录运行 [README 的命令](README.md#直接从知识库纠错无需-tsv)。先检查报告的 `error`、`original`、`records`，确认召回质量后再决定是否更改模式。即使检索失败，成功写出原始转写仍返回零。

### 本地来源

| 名称 | 示例与要求 |
| --- | --- |
| json | [数组示例](kb-examples/data.json)，每项含 id 和 content，正文是普通段落，无需错误词映射。 |
| csv | [表格示例](kb-examples/data.csv)，首行严格为 id,content，支持标准 CSV 引号。 |
| wiki | [Markdown 示例](kb-examples/wiki/demo.md)，递归读取 .md 非空行，来源为相对文件名和行号。拒绝文件软链接和目录外文件。 |
| sqlite | 使用只读 [FTS5](https://www.sqlite.org/fts5.html) 表 docs，content 存正文，rowid 标识来源。用二、三字片段 MATCH，按 rank 排序。中文建议使用 trigram，少于三字的查询可能无结果。 |

在新复制的示例目录内，可执行下列命令创建独立演示库。需要带 FTS5 trigram 的 SQLite 3.34+ 和 sqlite3 命令。随后在配置里选 `["sqlite"]`。

```sh
test ! -e demo.db && sqlite3 demo.db < init.sql
```

JSON、CSV 单文件及 Wiki 合计各限 16 MiB，单篇 Markdown 限 2 MiB。按 160 字切片、重叠 16 字，最多 50000 片，以相同双字片段数量排序。索引在内存中，建议先选小目录。数据库和配置必须来自可信来源。

### 服务与协议

[可直接编辑的全部来源配置](kb-examples/config.json)逐项列出了 URL、密钥变量、模型、库名及维度。下面列出适配范围，外部服务以合成数据在本机回环模拟，未对真实租户、召回质量或所有版本做验收。

| 名称 | 请求、鉴权和返回字段 |
| --- | --- |
| elasticsearch | [Elasticsearch v9 Search](https://www.elastic.co/docs/api/doc/elasticsearch/operation/operation-search)，ApiKey，POST /{index}/_search，match content，读取 hits.hits 的 _id、_source.content。 |
| dify | [Dify Classic v1](https://docs.dify.ai/en/api-reference/knowledge-bases/retrieve-chunks-from-a-knowledge-base-test-retrieval)，Bearer，POST /v1/datasets/{dataset}/retrieve，内部知识库语义检索，records[].segment.id/content。 |
| ragflow | [RAGFlow API v1](https://ragflow.io/docs/http_api_reference)，Bearer，POST /api/v1/retrieval，question、dataset_ids，读取 data.chunks[].id/content。 |
| weknora | [腾讯 WeKnora v0.9.3](https://github.com/Tencent/WeKnora/blob/v0.9.3/docs/swagger.json)，X-API-Key，POST /api/v1/knowledge-search，query、knowledge_base_ids，读取 data[].id/content。 |
| qdrant | [Qdrant Query Points，1.10+](https://api.qdrant.tech/api-reference/search/query-points)，api-key，POST /collections/{collection}/points/query，默认未命名向量，读取 result.points[].id 和 payload.content。 |
| milvus | [Milvus 2.5 REST v2](https://milvus.io/api-reference/restful/v2.5.x/v2/Vector%20%28v2%29/Search.md)，Bearer，POST /v2/vectordb/entities/search，默认数据库、单向量字段，主键 id，读取 data[].id/content。 |
| http | 自定义 JSON 契约，Bearer，POST 完整 URL，发送 `{"query":"语音","limit":3}`，返回 `{"results":[{"id":"a","content":"语音转写"}]}`。 |
| mcp | [Streamable HTTP 2025-06-18](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)，Bearer。initialize、notifications/initialized、tools/list、[tools/call](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)，只支持首屏声明且接受 query 字符串的 search、knowledge_search 或 retrieve，读取文本块。支持 JSON 和 SSE，带会话 ID 时最后尝试 DELETE，允许服务器返回 405。只连接可信只读工具，不支持 stdio、任意命令或服务端回调。 |

向量库另需配置 embedding 的 url、model 和 key_env。调用兼容 [OpenAI Embeddings](https://developers.openai.com/api/reference/resources/embeddings/methods/create) 的 POST /v1/embeddings，Bearer，输入当前查询，返回 data[0].embedding。与建库使用相同模型，dimension 填实际集合维度。客户端在查询前校验向量长度和每个数值的有限性，未自动探测集合元数据。相同端点、模型、密钥变量与查询复用本文件的向量。

### 纠错与外发范围

- `scope` 默认 keywords，常规查询从提示词和标点切分的中文片段截取 2 至 4 字短词。纯本地评分时可[扩展到完整词条](#本地关键词排序)。sentence 每句最多 160 字，paragraph 按连续三句分组、最多 480 字。未启用评分时每文件按顺序至多 8 个去重查询，每来源每次最多取 3 条、各保留前 160 字。长文后段可能没有检索覆盖。短词也可能包含敏感信息。不会发送音频、路径和时间轴。
- 相同片段保留首个来源。常规片段索引比较 2 至 4 字窗口，仅考虑相差一个汉字且读音相同，或四字中三字相同的候选。macOS 用 CoreFoundation 单字普通话读音，忽略声调，多音字可能出错。其他 Unix 上仅四字文本相似待审。需要 Python 3.9+，不需 pip，Windows 未支持。
- `mode` 默认 review 全部待审。auto 仅接受唯一、同音、至少有两个匹配邻字的建议。hybrid 进一步要求四字窗口且差异字左右都有匹配。重叠冲突、数字单位、否定及风险词统一交由 Rust 保护。保护为启发式，服务返回的数据不能作为指令执行。自动模式仍可能误改，敏感场景请用 review。
- 不配置 llm 时不调用模型消歧。需要时在顶层加入下列字段，另行设置密钥。兼容 [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) 的 POST /v1/chat/completions，最多 3 次，只发送原短词及 2 至 8 个候选，返回值只能是候选下标。推荐项在来源末尾标注 LLM推荐，歧义保留人工复核。即使只选本地来源，加此字段也会允许发送这些短词和候选。

```json
{"llm":{"url":"https://llm.example.org","model":"demo","key_env":"TINYASR_LLM_KEY"}}
```

- 单次套接字超时 3 秒，响应上限 256 KiB。每文件适配器约 25 秒，MCP 清理另留至多 4 秒。任一选中服务失败、格式异常、密钥回显或 LLM 越界时，丢弃本文件全部建议，保留原文并告警。报告可能包含原文、术语和资料 ID，请妥善存放。未启用评分时单文件最多处理 256 组句内短词。

## 置信度报告

可用 [README 示例](README.md#低分片段与按需检索) 的命令，也可将以下 JSON 保存为独立文件，放在 `kb-examples/data.json` 旁边，使用 `--kb-config 文件名`。本例仅查询本地 JSON。批量时预算和记录按文件独立计算。

```json
{
  "confidence": true,
  "confidence_threshold": 0.7,
  "max_queries": 8,
  "enabled": ["json"],
  "sources": {"json": {"type": "json", "path": "data.json"}}
}
```

- `--confidence` 或 `confidence: true` 开启报告。指定阈值或预算也会开启，命令行数值优先。阈值为 0 到 1 的有限数，默认 0.7 仅供试验。预算为 0 到 256 的整数，只启用本地来源且未配置 LLM 时默认 128，其他情况默认 8。显式预算优先，0 只评分。要完全关闭，请移除阈值、预算和开启标志。单用 `--confidence` 无需配置任何来源。TSV 词表及其远端参考流程不接受评分选项。
- 所有直接来源和单用 `--weknora` 共享同一组查询。每个去重查询分别送到每个选中来源，预算限制唯一查询数。两个来源、预算 8 最多发起 16 次搜索，额外的向量化、MCP 协议请求及可选 LLM 请求另计。外发关键词限 2 至 4 个汉字，在低分位置附近截取，避开常用提示词，短句不整句发送。sentence 和 paragraph 会发送更大范围的文本，长文本窗口围绕触发位置选取，仍分别限 160 和 480 字。请先评估隐私风险。
- 文件解码使用最终选中的路径，含束搜索丢字时的贪心回退。Rust 调用方可在 push 前调用 `Transcription::enable_trace()`，完整消费 push 和 finish 的迭代结果后用 `take_trace()` 读取，排除空白换行。已有 Word、迭代器输出与 C 接口保持原样。
- 报告 `confidence.tokens` 按 sequence 标识每次发射，包含词表 id、原始 piece、映射回原音频的 40 毫秒帧号、logp 和 exp(logp)。只记录最终保留且能对齐的输出，排除 blank、EOU 和丢弃的左上下文。概率未经校准。纯标点及分词符不计入词分，后补标点没有模型分数。中英文混合或带标点的同一个 Token 不拆造概率。
- `words` 与 original.words 顺序对应，tokens 引用 sequence。一个 Token 覆盖多个字时共享编号，多 Token 合词取有效文字 Token 的最低概率，缺失对齐、无文字或存在无效文字分数时为 null。sentences 给出首词下标、词数、缺失数和已知词分的最小值，全缺失为 null。lexical_histogram 按唯一有效文字 Token 计数，十档从 [0,0.1) 到 [0.9,1]。词句分用于发现风险，不能推算整句正确率。
- 扫描全文，只有已知词分严格小于阈值才触发。同句低分词间隔不超过一个词且间隙不超过 500 毫秒时合并。regions 记录起止毫秒、句子索引、原因及 low 数组，每项依次为句内起始字符下标、结束下标（不含）和分数。索引从 0 开始。无可用上下文记 no_context。按查询去重，除下述本地关键词排序外，最低概率优先，同分按时间，再执行预算。评分模式没有前 256 组短词截断。
- queries 标出 searched、budget、no_source 或 skipped_error。calls 按来源给出 hit、miss 或 failed，search_calls 统计实际搜索尝试，http_requests 统计 HTTP 请求尝试，含辅助调用。只有实际查询覆盖的低分位置参与直接纠错，原有风险保护和 review 默认值保持不变。失败时检查顶层 error，保留原文。Python 不可用或配置解析失败时可能没有 confidence。报告含原文和查询，须按原始资料保管。

### 本地关键词排序

在仓库根目录使用自带配置试跑。第一条采用纯本地默认预算，第二条显式限制每文件最多 30 个去重查询。

```sh
./target/release/tinyasr "课程.mp4" --confidence --kb-config kb-examples/config.json --output-dir 本地默认
./target/release/tinyasr "课程.mp4" --confidence-threshold 0.7 --max-queries 30 --kb-config kb-examples/config.json --output-dir 本地限额
```

macOS 下开启评分、预算大于零、只选本地来源且不使用 LLM 时，`keywords` 会先扫描全文。其他 Unix 平台沿用原有片段匹配。JSON、CSV 的 content 和 Wiki 的独立行可作词条。2 至 16 个连续汉字的已知原词受保护，只有 3 至 16 字的完整词条才生成新同音建议。按系统普通话单字读音去声调构建反向索引，多音字可能误判。只接受一个异字且异字本身低分的匹配。独立词条以外的长文和 SQLite 仍走原片段检索。新增建议一律 review，即使选择 auto 或 hybrid 也须人工核对。保护表中的数字、否定字和原单位字不作为替换位置。若建议新增单位字，须至少四字、全文另有规范写法且异字不紧跟数字，仍只待审。

在 confidence.queries 查看 score 和 features。按分数从高到低排序，同分时优先选择概率较低、时间较早的查询。分数不能代表正确率。缺失项计零，不重新归一化。各项按以下比例相加。

- 30% 不确定性，取 1 减词概率。没有术语证据时，常用虚词乘 0.25，保留所在短语。
- 30% 词条证据，完整同音候选按字数除以 4，上限 1。
- 20% 完整拼音一致且只差一字。
- 10% 上下文，异字在词内两侧有锚点，或全文另有目标写法。
- 10% 一致性，原写法额外出现次数和其他同音写法数之和除以 2，上限 1。occurrences、variants、target_occurrences 分别记录原写法次数、含自身的同音写法种数和目标次数。

先建索引并扫描原文，再按预算调用各来源。索引匹配不计作搜索调用，hit 只代表返回资料。提高预算可能增加耗时和无关资料。混用远端或启用 LLM 时不做本地扩词，仍使用原查询范围及请求限制。
