# tinyasr · 中文本地转写 CLI（TaylorChen Fork）

本 Fork 在 [dkaraush/tinyasr](https://github.com/dkaraush/tinyasr) 的 Rust 库上新增本地命令行工具，并修复 ARM 多线程计算在 Debug 模式下可能出现的偏移下溢。[上游英文原文](README.en.md) 保留库、模型、多语言和 Web 演示说明，许可证沿用 [Apache-2.0](LICENSE)。

| 功能 | 用法与结果 |
| --- | --- |
| 文字稿 | 默认 TXT，兼容 `tinyasr 输入 [输出.txt]` 和安装别名后的 `asr 输入 [输出.txt]`。Markdown 用 `--format md`。加 `--timestamps` 显示每句起止时间。 |
| 时间轴 | `--format json` 包含全文、解码时长、词级和句级起止毫秒。中文通常按单字计时。按标点、TinyPar 换行或至少一秒停顿断句，时间取首尾词。 |
| 字幕 | `--format srt` 或 `--format vtt`，按词时间切分，每条最多两行，优先在标点处换行。 |
| 多格式与批量 | `--format all` 每个文件只识别一次，生成 TXT、Markdown、SRT、WebVTT 和 JSON。`--batch 目录` 顺序处理第一层常用音视频，失败后继续，最终返回非零。 |

## 离线评测

用 UTF-8 JSONL 清单把音频与标准稿配对。每行形如 `{"audio":"课程.mp4","reference":"标准稿.txt"}`，路径相对清单。运行 `tinyasr benchmark 清单.jsonl`，可加 `--kb 本地词表.tsv` 对比纠错前后。缺标准稿时省略 reference，准确率返回 null。只用有来源的标准稿，合成语音以合成前的脚本为准。[评测示例、时间标注和指标口径](CLI.zh-CN.md#离线评测)

## 实时转写和本地服务

- `tinyasr listen` 请求默认麦克风，Ctrl+C 停止。回放文件可用 `ffmpeg -v error -i 课程.mp4 -ac 1 -ar 16000 -f s16le - | tinyasr listen --input stdin --format json`。每条预览替换上一条，最终只保留 final。
- `tinyasr serve --config 文件` 仅监听 IPv4 回环，示例端口为 8080，支持健康检查、模型列表、OpenAI 常用 multipart 转写格式和自定义 WebSocket 实时转写。
- `tinyasr mcp --root 录音目录` 通过 stdio 提供单文件、批量、字幕、置信度和本地词表纠错五个工具。

在 POSIX 上，`serve` 由 Rust Axum 和 Tokio 提供，启动时加载一次模型，HTTP 与 WebSocket 共用配置指定的识别名额，满载返回 503。服务运行无需 Python。仅 HTTP 文件解码需要支持 fd 的 ffmpeg。另两个入口 `listen` 和 `mcp` 仍使用 Python 3.10+ 标准库，麦克风采集需要 ffmpeg，MCP 解码也需要 fd。默认离线。listen 和 MCP 默认每段十分钟。各入口共用 [server.toml 示例](server.example.toml)，通过 `[file]`、`[listen]`、`[mcp]`、`[http]`、`[ws]` 独立限额。旧配置可直接使用。只在可信本机使用。详见[中文手册中的命令、协议边界和合成语音示例](CLI.zh-CN.md#实时转写http-与-mcp)。

HTTP 按块写入匿名临时文件，上传和识别共享并发名额。长时间实时预览可用 `listen --format json --delta` 或 WebSocket 的 `/v1/audio/stream?mode=delta`。按序号保留 keep 个 Unicode 码点，再附加 append。临时文字随时可能回退，结束以 final 为准。默认 JSON 仍返回完整快照。

**连续中文语音。** cli-v9 修复长时间无明显停顿时重解码窗口持续增长的问题。listen 和 WebSocket 共用这项改动，原来的 JSON 快照和增量协议都可继续使用。macOS 构建按容量档复用大块临时缓冲区，无需修改系统分配器。模型、已提交文本、时间轴和终稿仍会占用内存。[窗口边界、实测数据与限制](CLI.zh-CN.md#连续中文语音的内存与切分)

### 从 cli-v6 迁移服务

新版只接受 `serve --config 文件` 或帮助。无参数时读实际可执行文件旁的 `server.toml`。删除启动脚本中的 `--port` 和 `--model-dir`，改填文件里的 `port` 和 `model_dir`。使用标准 TOML，HTTP 与 WebSocket 参数分别位于 `[http]` 和 `[ws]` 表，启动时校验全部必填字段。环境变量不能覆盖服务参数。其他命令未找到默认配置时沿用原限额。

先按下文构建。在仓库根目录执行下列命令，假设模型在 `$HOME/tinyasr/models`，ffmpeg 在 `/opt/homebrew/bin/ffmpeg`。其他位置请先编辑配置。只加载可信文件，因为其中指定了解码程序。

```sh
cp -n server.example.toml "$HOME/tinyasr/server.toml"
./target/release/tinyasr serve --config "$HOME/tinyasr/server.toml"
```

[示例配置](server.example.toml) 允许 2 小时音频、3 小时 WebSocket 会话、60 秒空闲，单文件仍受 250,000,000 字节限制。请按可用内存和音频码率调整。[配置范围与回退方法](CLI.zh-CN.md#serve)

## 快速开始

需要支持 edition 2024 的 Rust/Cargo、PATH 中的 ffmpeg 和本地模型。将 `zh.tzf`、`silero_vad.onnx` 放在 `$HOME/tinyasr/models`，普通转写也可指定 `--model-dir`。同目录有 `tinypar.tpar` 时自动分段。CLI 不下载模型。详见[安装两个命令、输出规则和回退步骤](CLI.zh-CN.md)。

在仓库根目录构建。首次准备模型时，可把仓库 models 目录下这三个同名 .gz 文件解压到上述目录（保留原压缩文件）。把示例文件和目录替换为自己的路径。

```sh
cargo build --release --features server --bin tinyasr
./target/release/tinyasr "课程.mp4" "整理/正文.txt"
./target/release/tinyasr --format md --timestamps "课程.mp4"
./target/release/tinyasr --format all --output-dir 成果 "课程.mp4"
./target/release/tinyasr --batch 录音目录 --format all --output-dir 批量成果
```

当前 CLI 固定简体中文，读取第一条音轨。时间为模型估计值，从解码音频起点计算。批量不递归，同名目标发生冲突时拒绝覆盖，请更换输出目录。

## 直接从知识库纠错，无需 TSV

默认仅离线转写。直接检索需要 Python 3.9+ 标准库，适配器随二进制嵌入。macOS 使用系统普通话拼音转换，其他 Unix 平台仅生成文本相似候选。先用仓库自带的合成资料试跑，默认只在报告里给建议。原文已正确时可能没有候选。

```sh
./target/release/tinyasr "课程.mp4" --kb-config kb-examples/config.json --format all --output-dir 检索
./target/release/tinyasr --batch 录音目录 --kb-config kb-examples/config.json --format all --output-dir 批量检索
```

编辑[完整示例](kb-examples/config.json)中的 `enabled` 数组选择来源，例如 `["wiki","csv"]`。只读取所选来源，默认仅启用本地 JSON。请使用自己审核过的配置，确认地址、权限和允许外发的内容后再开启网络服务。

| 来源 | 配置中的名称 |
| --- | --- |
| 本地文件和索引 | `json`、`csv`、`wiki`（Markdown 目录）、`sqlite`（FTS5） |
| 搜索与知识库 | `elasticsearch`、`dify`、`ragflow`、`weknora` |
| 向量库 | `qdrant`、`milvus`，另需兼容的 embedding 服务 |
| 接口与工具 | `http`、`mcp`（Streamable HTTP） |

- 默认 `scope: keywords` 仅查询短关键词。选择 `sentence` 或 `paragraph` 会发送句子或连续句组。密钥用环境变量，禁用重定向。可选 LLM 默认关闭，开启后会额外发送歧义词和候选。
- 默认 `mode: review`。可选 `auto` 或条件更严的 `hybrid`。按检索片段构造临时术语索引，结合邻字、文本相似度和拼音筛选。数字、单位、否定、风险标记和重叠候选受保护。误识别、多音字和不可信资料仍可能导致错误，重要内容请人工核对。
- 每个输入另存 `*.corrections.json`，含原文、时间轴、来源、候选和处理状态。服务异常保留原文并告警。详见[配置、各服务协议、限制与测试](CLI.zh-CN.md#直接检索配置)。

## 低分片段与按需检索

在仓库根目录试跑以下命令。第一条离线生成原文和概率报告，后两条仅查询示例中的本地 JSON，分别使用默认预算和显式上限。需要 Python 3.9+ 标准库，无需安装 Python 包。

```sh
./target/release/tinyasr "课程.mp4" --confidence --output-dir 评分
./target/release/tinyasr "课程.mp4" --confidence --kb-config kb-examples/config.json --output-dir 本地排序
./target/release/tinyasr "课程.mp4" --confidence-threshold 0.7 --max-queries 8 --kb-config kb-examples/config.json --format all --output-dir 低分检索
```

**本地关键词排序**在 macOS 上启用。需要开启评分、使用默认的 `keywords` 范围、只选本地来源、关闭 LLM 且预算大于零。

- 对 JSON、CSV 的独立词条和 Wiki 的独立行建立无声调拼音反向索引。保留已有的 2 至 16 字有效词，新增同音建议限 3 至 16 个连续汉字，只差一个低分字，双字同音不单独触发。新增建议仅待审，保留原文。SQLite 和普通长文仍按片段检索。
- 按不确定性 30%、术语匹配 30%、拼音 20%、上下文 10% 和全文一致性 10% 排序。缺失项记零。没有术语证据时，常用虚词的不确定性降至四分之一，保留相关短语。全文重复和同音异写参与评分。详见[计算方法](CLI.zh-CN.md#本地关键词排序)。
- 评分检索仅启用本地来源且未配置 LLM 时，每文件默认最多 128 个去重查询。混用远端或配置 LLM 时默认 8，不扩展外发关键词。显式 `--max-queries` 覆盖配置文件的 `max_queries`，范围 0 至 256，0 只评分。每个查询分别送到各启用来源，协议、向量化和模型请求另计。

打开输出目录里的 `课程.corrections.json`。先看 `confidence.regions` 的低分时间段，再看 `queries` 和 `calls` 核实为什么查、查了哪些来源、是否命中，最后检查 `records` 中的建议。0.7 只是实验起点，模型概率未经校准，不能当作识别正确率。只有严格低于阈值的词触发候选，检索命中不会直接授权替换。默认不联网，未启用评分时沿用原有流程。详见[配置和统计口径](CLI.zh-CN.md#置信度报告)。

## 离线 TSV 纠错

默认不纠错、不联网。准备 UTF-8 词表，每行用制表符分隔模式、原词、建议和可选的同句关键词。空行和以 `#` 开头的行会跳过。以下仅用于演示，先在空目录中准备输出，已有文件不会被覆盖。

```sh
printf 'auto\t转鞋\t转写\t语音\nreview\t语音转写\t语音识别\n' > 示例.tsv
./target/release/tinyasr "课程.mp4" --kb 示例.tsv --format all --timestamps --output-dir 校对
./target/release/tinyasr --batch 录音目录 --kb 示例.tsv --format all --output-dir 批量校对
```

- `review` 用于术语、歧义词和高风险词，原词和建议可相同。只提供候选。没有拼音推断或自由改写。
- `auto` 代表你已人工审核该映射。只匹配完整连续的模型词，不能跨空格、断句或停顿边界。指定关键词时须同句出现。原词至少两个汉字，替换只允许普通汉字。每个词至多 32 个字符，每份词表至多 4096 条规则。
- 在原文上匹配一次，重叠命中全部待审。整句或建议含数字、常见量词单位、否定及部分敏感词标记时降为待审。保护表是启发式的，可能漏判或误拦，专业术语和重要内容请始终选择 `review`。
- 所有格式共享纠错结果。替换后的词组取原始首尾词的时间范围，JSON 不为新字分配虚构时间。旁边的 `课程.corrections.json` 另存原始全文、词句时间轴（`original`）、错误（`error`）和 `records`。记录含本地行号、原词、建议、上下文条件、时间范围和状态（`applied` 已应用、`review` 待审、`conflict` 冲突）。报告包含原文，请妥善保管。
- 词表读取、格式或远端检索失败时，整个文件保留原转写，标准错误给出警告，报告写入错误原因。转写写出成功仍返回零，自动化流程应检查报告的 `error`。输出或报告已存在则跳过该输入并报错。

## 可选的腾讯 WeKnora 检索

搭配 TSV 时远端只提供待审参考。先在可信环境中设置 `WEKNORA_URL`（服务根地址，使用 HTTPS，仅本机回环允许 HTTP）、`WEKNORA_API_KEY`（有目标空间检索权限的空间 Key）和 `WEKNORA_KB_ID`（示例命令引用的单个知识库 ID）。密钥通过环境注入，请勿写入命令、词表或仓库。需要系统已有的 Python 3.8+ 标准库，适配器已嵌入程序，无需 pip。仅在确认命中词可以发送给该服务及其配置的模型服务后运行。

```sh
./target/release/tinyasr "课程.mp4" --kb 示例.tsv --weknora "${WEKNORA_KB_ID:?}" --format all --output-dir 远端校对
```

上述 TSV 联用方式对每个文件按出现顺序发送至多 8 个去重的命中原词，无命中则不请求。不会附带音频、文件名、句子或完整词表。每词请求 3 条，响应最多 256 KiB，每条保留最多 160 字的参考片段和来源（库 ID、分块 ID），同词相同结果去重。单次套接字超时 3 秒，适配进程总时限 15 秒，不跟随重定向。远端资料不会触发自动替换。

也可单独使用以下命令，按直接检索的默认关键词策略生成待审建议，无需 TSV。

```sh
./target/release/tinyasr "课程.mp4" --weknora "${WEKNORA_KB_ID:?}" --format all --output-dir 直接远端
```

协议按 [WeKnora v0.9.3 Swagger](https://github.com/Tencent/WeKnora/blob/v0.9.3/docs/swagger.json)、[路由](https://github.com/Tencent/WeKnora/blob/v0.9.3/internal/router/routes_chat.go) 和[处理器](https://github.com/Tencent/WeKnora/blob/v0.9.3/internal/handler/session/qa.go) 实现。使用 `X-API-Key` 调用 `POST /api/v1/knowledge-search`，请求含 `query`、`knowledge_base_ids`、`match_count`，读取 `success` 和 `data[].id/content`。仅用本地 mock 验证协议，其他版本与真实部署需单独验证。

## 测试与扩展

```sh
cargo test --features server --offline
python3 tests/weknora.py
python3 tests/direct.py
python3 -B tests/confidence.py
python3 -B tests/benchmark.py
python3 -B tests/entry_limits.py target/release/tinyasr
python3 -B tests/serve_config.py target/release/tinyasr
```

Python 测试使用合成数据，外部服务仅在本机回环地址模拟。直接检索测试使用 macOS 拼音服务和 SQLite FTS5 trigram。参见[适配器](src/bin/tinyasr/render/direct.py)和[时间轴审核逻辑](src/bin/tinyasr/render/correction.rs)。标准构建复用已有的 `toml` 解析器。首次构建服务需联网获取 Cargo 依赖或提前准备缓存，之后可加 `--offline`。网络服务依赖仅由 server 启用，关闭默认特性的核心库仍无外部依赖。更多命令、模型优先级、字幕分行及安装回退见[中文手册](CLI.zh-CN.md)。使用 Rust 库或 C 接口请参阅[上游英文文档](README.en.md)和[集成指南](INTEGRATION.md)。
