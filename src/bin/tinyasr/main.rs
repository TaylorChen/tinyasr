#[path = "server/config.rs"]
mod config;
mod limits;
mod render;
#[cfg(all(feature = "server", unix))]
mod server;
mod service;

use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tinyasr::{Models, Transcription, Word};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HELP:&str="用法：tinyasr [--format txt|md|srt|vtt|json|all] [--timestamps] [--model-dir 目录] 输入 [输出文件]
      tinyasr --batch 目录 [--format all] [--output-dir 目录]
      tinyasr benchmark 清单.jsonl [--kb 词表.tsv]，各入口可用 --config 文件指定 TOML 限额。\n      tinyasr listen|serve|mcp --help （实时转写、本地 HTTP 或 MCP 服务）
可选 --kb 词表.tsv [--weknora 知识库ID]，另存纠错报告。单用 --weknora ID 或 --kb-config 配置.json 可直接检索。默认离线。
可选 --confidence [--confidence-threshold 0.7] [--max-queries N（纯本地默认 128，其他默认 8）]，将原始概率与检索明细写入 corrections.json。
默认在原目录生成同名 TXT，不覆盖已有文件。--timestamps 为 TXT 和 Markdown 添加句级时间。";
const FORMATS: [&str; 5] = ["txt", "md", "srt", "vtt", "json"];

#[derive(Default)]
struct Options {
    settings: Option<PathBuf>,
    limits: limits::Limits,
    threshold: Option<f64>,
    confidence: bool,
    budget: Option<usize>,
    config: Option<PathBuf>,
    kb: Option<PathBuf>,
    weknora: Option<String>,
    batch: bool,
    timestamps: bool,
    format: String,
    models: Option<PathBuf>,
    dir: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

impl Options {
    fn correction_enabled(&self) -> bool {
        self.confidence || self.kb.is_some() || self.weknora.is_some() || self.config.is_some()
    }
}

fn parse(args: impl Iterator<Item = String>) -> Result<Options> {
    let mut o = Options {
        format: "txt".into(),
        ..Options::default()
    };
    let mut args = args.peekable();
    while let Some(a) = args.next() {
        match a.as_str() {
            _ if a.starts_with("--config=") && o.settings.is_none() && a.len() > 9 => {
                o.settings = Some(a[9..].into())
            }
            "--config" if o.settings.is_none() => {
                o.settings = Some(args.next().ok_or("缺少配置文件")?.into())
            }
            "--confidence" => o.confidence = true,
            "--confidence-threshold" => {
                let value = args.next().ok_or("缺少阈值")?.parse::<f64>()?;
                if !(0.0..=1.0).contains(&value) {
                    return Err("阈值应在 0 到 1 之间".into());
                }
                o.threshold = Some(value);
                o.confidence = true;
            }
            "--max-queries" => {
                let value = args.next().ok_or("缺少查询上限")?.parse::<usize>()?;
                if value > 256 {
                    return Err("查询上限应在 0 到 256 之间".into());
                }
                o.budget = Some(value);
                o.confidence = true;
            }
            "--format" => o.format = args.next().ok_or("缺少格式")?.to_lowercase(),
            "--model-dir" => o.models = Some(args.next().ok_or("缺少模型目录")?.into()),
            "--output-dir" => o.dir = Some(args.next().ok_or("缺少输出目录")?.into()),
            "--kb-config" => o.config = Some(args.next().ok_or("缺少配置")?.into()),
            "--kb" => o.kb = Some(args.next().ok_or("缺少词表")?.into()),
            "--weknora" => o.weknora = Some(args.next().ok_or("缺少知识库 ID")?),
            "--batch" => o.batch = true,
            "--timestamps" => o.timestamps = true,
            "--" => {
                o.paths.extend(args.map(PathBuf::from));
                break;
            }
            _ if a.starts_with('-') && !Path::new(&a).is_file() => {
                return Err(format!("未知参数 {a}").into());
            }
            _ => o.paths.push(a.into()),
        }
    }
    if o.format == "markdown" {
        o.format = "md".into()
    }
    if o.format != "all" && !FORMATS.contains(&o.format.as_str()) {
        return Err("格式无效".into());
    }
    if o.paths.len() == 2 && o.paths[1].as_os_str().is_empty() {
        o.paths.pop();
    }
    if o.paths.is_empty()
        || o.paths.len() > 2
        || (o.paths.len() == 2 && (o.batch || o.dir.is_some() || o.format == "all"))
    {
        return Err(HELP.into());
    }
    if o.config.is_some() && (o.kb.is_some() || o.weknora.is_some()) {
        return Err("--kb-config 与 --kb、--weknora 互斥".into());
    }
    if o.confidence && o.kb.is_some() {
        return Err("置信度检索仅支持直接来源，不能与 TSV 规则合用".into());
    }
    Ok(o)
}

fn inputs(o: &Options) -> Result<Vec<PathBuf>> {
    let p = &o.paths[0];
    if !o.batch {
        return Ok(vec![p.clone()]);
    }
    let mut files = Vec::new();
    for item in fs::read_dir(p)? {
        let path = item?.path();
        let ext = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if path.is_file()
            && matches!(
                ext.as_str(),
                "mp4"
                    | "mov"
                    | "mkv"
                    | "avi"
                    | "webm"
                    | "m4v"
                    | "mp3"
                    | "wav"
                    | "flac"
                    | "m4a"
                    | "aac"
                    | "ogg"
                    | "opus"
                    | "wma"
                    | "aiff"
            )
        {
            files.push(path)
        }
    }
    files.sort();
    if files.is_empty() {
        return Err("目录中没有支持的媒体文件".into());
    }
    Ok(files)
}

fn decoder(path: Option<&Path>, program: &Path) -> Result<Command> {
    let mut decoder = Command::new(program);
    decoder
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .args(["-nostdin", "-v", "error", "-xerror", "-protocol_whitelist"]);
    if let Some(path) = path {
        decoder.args(["file,pipe", "-i"]).arg(path.canonicalize()?);
    } else {
        // 服务只从可定位的标准输入解码，禁止播放列表和外部文件引用。
        decoder.args([
            "fd",
            "-max_alloc",
            "67108864",
            "-format_whitelist",
            "wav,mp3,mov,matroska,webm,ogg,flac,aac,aiff,asf,avi",
            "-threads",
            "1",
            "-i",
            "fd:",
        ]);
    }
    decoder
        .args([
            "-map", "0:a:0", "-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1",
        ])
        .stdout(Stdio::piped());
    Ok(decoder)
}

fn recognize(
    models: &Models,
    path: Option<&Path>,
    capture: bool,
    seconds: u64,
) -> Result<(Vec<Word>, u64, Vec<Vec<tinyasr::Emission>>)> {
    let mut t = Transcription::new(models, "zh-Hans", 4)?;
    if capture {
        t.enable_trace();
    }
    let mut child = decoder(path, Path::new("ffmpeg"))?
        .spawn()
        .map_err(|e| format!("无法启动 ffmpeg：{e}"))?;
    let mut pipe = child.stdout.take().unwrap();
    let mut words = Vec::new();
    let mut count = 0u64;
    let mut buf = Vec::with_capacity(64000);
    loop {
        buf.clear();
        if let Err(e) = pipe.by_ref().take(64000).read_to_end(&mut buf) {
            drop(pipe);
            child.wait()?;
            return Err(e.into());
        }
        if buf.is_empty() {
            break;
        }
        let samples: Vec<_> = buf
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        count += samples.len() as u64;
        if count > seconds * 16000 {
            drop(pipe);
            let _ = child.kill();
            child.wait()?;
            return Err(format!("媒体超过 {seconds} 秒").into());
        }
        t.push(&samples);
        words.extend(t.by_ref().flatten());
    }
    if !child.wait()?.success() {
        return Err("ffmpeg 解码失败，请检查音轨".into());
    }
    t.finish();
    words.extend(t.by_ref().flatten());
    Ok((
        words,
        count * 1000 / tinyasr::SAMPLE_RATE as u64,
        t.take_trace().unwrap_or_default(),
    ))
}

fn process(o: &Options, models: &Models, input: &Path) -> Result<()> {
    if !input.is_file() {
        return Err("输入文件不存在".into());
    }
    if input.metadata()?.len() > o.limits.file_bytes {
        return Err("超过 file.max_file_bytes".into());
    }
    let mut outputs = Vec::new();
    for fmt in FORMATS {
        if o.format != "all" && o.format != fmt {
            continue;
        }
        let path = o.paths.get(1).cloned().unwrap_or_else(|| {
            o.dir
                .as_ref()
                .map_or_else(|| input.to_owned(), |d| d.join(input.file_name().unwrap()))
                .with_extension(fmt)
        });
        if path.try_exists()? {
            return Err(format!("拒绝覆盖 {}", path.display()).into());
        }
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?
        }
        outputs.push((fmt, path));
    }
    if o.correction_enabled() {
        let path = outputs[0].1.with_extension("corrections.json");
        if path.try_exists()? || path == outputs[0].1 {
            return Err(format!("报告路径冲突 {}", path.display()).into());
        }
        outputs.push(("report", path));
    }
    eprintln!("正在识别 {}", input.display());
    let (words, duration, trace) = recognize(
        models,
        Some(input),
        o.correction_enabled() && o.kb.is_none(),
        o.limits.file_seconds,
    )?;
    let mut doc = render::Document::new(words, duration)?;
    let report = o.correction_enabled().then(|| doc.correct(o, &trace));

    let mut created = Vec::new();
    for (fmt, path) in &outputs {
        let content = if *fmt == "report" {
            report.clone().unwrap()
        } else {
            doc.render(fmt, o.timestamps)
        };
        let result = fs::File::create_new(path).and_then(|mut f| {
            created.push(path);
            f.write_all(content.as_bytes())
        });
        if let Err(e) = result {
            for p in created {
                if let Err(err) = fs::remove_file(p) {
                    eprintln!("清理失败 {}：{err}", p.display())
                }
            }
            return Err(format!("写入 {} 失败：{e}", path.display()).into());
        }
    }
    for (_, path) in outputs {
        eprintln!("已写入 {}", path.display())
    }
    if !o.batch {
        print!(
            "{}",
            doc.render(
                if o.format == "all" { "txt" } else { &o.format },
                o.timestamps
            )
        );
    }
    Ok(())
}

fn load_models(models: Option<PathBuf>) -> Result<Models> {
    let dir = models
        .or_else(|| env::var_os("TINYASR_MODEL_DIR").map(PathBuf::from))
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join("tinyasr/models")))
        .ok_or("请指定 --model-dir")?;
    models_at(&dir, 5)
}

fn models_at(dir: &Path, threads: usize) -> Result<Models> {
    let mut models = Models::load_file(dir.join("zh.tzf"), dir.join("silero_vad.onnx"))
        .map_err(|e| format!("加载模型 {} 失败：{e}", dir.display()))?;
    let para = dir.join("tinypar.tpar");
    if para.try_exists()? {
        models.set_para_file(Some(&para))?
    } else {
        eprintln!("缺少 tinypar.tpar，已关闭自动分段")
    }
    models.set_threads(threads);
    Ok(models)
}

fn run() -> Result<()> {
    match env::args().nth(1).as_deref() {
        #[cfg(all(feature = "server", unix))]
        Some("serve") => return server::run(),
        #[cfg(not(all(feature = "server", unix)))]
        Some("serve") => return Err("serve 需要 POSIX 和 --features server".into()),
        Some("benchmark") => {
            let status = Command::new("python3")
                .args(["-I", "-X", "utf8", "-c", include_str!("benchmark.py")])
                .arg(env::current_exe()?)
                .args(env::args_os().skip(2))
                .status()?;
            std::process::exit(status.code().unwrap_or(1))
        }
        Some("listen" | "mcp") => return service::launch(),
        Some("--internal-pcm") => return service::live(),
        Some("--internal-media") => return service::media(),
        _ => {}
    }
    let args = env::args().skip(1);
    if matches!(env::args().nth(1).as_deref(), Some("-h" | "--help")) {
        println!("{HELP}");
        return Ok(());
    }
    let mut o = parse(args)?;
    o.limits = limits::load(o.settings.as_deref())?;
    let files = inputs(&o)?;
    let models = load_models(o.models.clone())?;
    let mut failed = 0;
    for file in files {
        if let Err(e) = process(&o, &models, &file) {
            eprintln!("{}：{e}", file.display());
            failed += 1
        }
    }
    if failed > 0 {
        return Err(format!("{failed} 个文件失败").into());
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("tinyasr：{e}");
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(s: &str) -> Result<Options> {
        parse(s.split_whitespace().map(str::to_owned))
    }
    #[test]
    fn legacy_and_batch() {
        let old = options("输入.mp4 输出.txt").unwrap();
        assert_eq!(old.format, "txt");
        assert_eq!(old.paths[1], Path::new("输出.txt"));
        let batch = options("--batch 目录 --timestamps --format all").unwrap();
        assert!(batch.batch && batch.timestamps);
    }
    #[test]
    fn explicit_sources() {
        assert!(!options("a").unwrap().correction_enabled());
        for args in [
            "--weknora demo a",
            "--kb-config demo.json a",
            "--kb x --weknora demo a",
        ] {
            assert!(options(args).unwrap().correction_enabled());
        }
        for args in [
            "--kb-config",
            "--kb-config x --kb y a",
            "--weknora id --kb-config x a",
        ] {
            assert!(options(args).is_err());
        }
    }
    #[test]
    fn rejects_ambiguous_output() {
        for s in [
            "--format xml a",
            "--format all a b",
            "--batch a b",
            "--output-dir a b c",
            "--format",
            "--unknown",
        ] {
            assert!(options(s).is_err(), "{s}");
        }
    }
}

#[test]
fn confidence_options() {
    let parse_args = |s: &str| parse(s.split_whitespace().map(String::from));
    for bad in [
        "--confidence-threshold NaN",
        "--confidence-threshold -0.1",
        "--confidence-threshold 1.1",
        "--max-queries 257",
        "--max-queries -1",
        "--confidence --kb x",
    ] {
        assert!(parse_args(&format!("a {bad}")).is_err());
    }
    assert!(!parse_args("a").unwrap().confidence);
    assert!(
        parse_args("a --max-queries 0 --confidence-threshold 1")
            .unwrap()
            .confidence
    );
}
