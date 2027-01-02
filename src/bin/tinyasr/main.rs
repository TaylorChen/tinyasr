mod render;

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
可选 --kb 词表.tsv [--weknora 知识库ID]，另存纠错报告。仅 --weknora 联网检索命中词。
默认在原目录生成同名 TXT，不覆盖已有文件。--timestamps 为 TXT 和 Markdown 添加句级时间。";
const FORMATS: [&str; 5] = ["txt", "md", "srt", "vtt", "json"];

#[derive(Default)]
struct Options {
    kb: Option<PathBuf>,
    weknora: Option<String>,
    batch: bool,
    timestamps: bool,
    format: String,
    models: Option<PathBuf>,
    dir: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Options> {
    let mut o = Options {
        format: "txt".into(),
        ..Options::default()
    };
    let mut args = args.peekable();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--format" => o.format = args.next().ok_or("缺少格式")?.to_lowercase(),
            "--model-dir" => o.models = Some(args.next().ok_or("缺少模型目录")?.into()),
            "--output-dir" => o.dir = Some(args.next().ok_or("缺少输出目录")?.into()),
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
    if o.weknora.is_some() && o.kb.is_none() {
        return Err("--weknora 需指定 --kb".into());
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

fn recognize(models: &Models, path: &Path) -> Result<(Vec<Word>, u64)> {
    let mut t = Transcription::new(models, "zh-Hans", 4)?;
    let mut child = Command::new("ffmpeg")
        .env_remove("WEKNORA_API_KEY")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(path.canonicalize()?)
        .args([
            "-map", "0:a:0", "-ac", "1", "-ar", "16000", "-f", "f32le", "pipe:1",
        ])
        .stdout(Stdio::piped())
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
        t.push(&samples);
        words.extend(t.by_ref().flatten());
    }
    if !child.wait()?.success() {
        return Err("ffmpeg 解码失败，请检查音轨".into());
    }
    t.finish();
    words.extend(t.flatten());
    Ok((words, count * 1000 / tinyasr::SAMPLE_RATE as u64))
}

fn process(o: &Options, models: &Models, input: &Path) -> Result<()> {
    if !input.is_file() {
        return Err("输入文件不存在".into());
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
    if o.kb.is_some() {
        let path = outputs[0].1.with_extension("corrections.json");
        if path.try_exists()? || path == outputs[0].1 {
            return Err(format!("报告路径冲突 {}", path.display()).into());
        }
        outputs.push(("report", path));
    }
    eprintln!("正在识别 {}", input.display());
    let (words, duration) = recognize(models, input)?;
    let mut doc = render::Document::new(words, duration)?;
    let report =
        o.kb.as_ref()
            .map(|kb| doc.correct(kb, o.weknora.as_deref()));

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

fn run() -> Result<()> {
    let args = env::args().skip(1);
    if matches!(env::args().nth(1).as_deref(), Some("-h" | "--help")) {
        println!("{HELP}");
        return Ok(());
    }
    let o = parse(args)?;
    let files = inputs(&o)?;
    let dir = o
        .models
        .clone()
        .or_else(|| env::var_os("TINYASR_MODEL_DIR").map(PathBuf::from))
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join("tinyasr/models")))
        .ok_or("请指定 --model-dir")?;
    let mut models = Models::load_file(dir.join("zh.tzf"), dir.join("silero_vad.onnx"))
        .map_err(|e| format!("加载模型 {} 失败：{e}", dir.display()))?;
    let para = dir.join("tinypar.tpar");
    if para.try_exists()? {
        models.set_para_file(Some(&para))?
    } else {
        eprintln!("缺少 tinypar.tpar，已关闭自动分段")
    }
    models.set_threads(5);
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
