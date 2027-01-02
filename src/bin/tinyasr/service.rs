use super::*;
use render::{Document, quote};
use std::io;
use tinyasr::{Event, Session};

pub fn launch() -> Result<()> {
    let mut cmd = Command::new("python3");
    cmd.args(["-I", "-X", "utf8", "-c", include_str!("service.py")])
        .arg(env::current_exe()?)
        .args(env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec().into())
    }
    #[cfg(not(unix))]
    std::process::exit(cmd.status()?.code().unwrap_or(1))
}

pub fn media() -> Result<()> {
    let mut args = env::args().skip(2);
    let fmt = args.next().ok_or("缺少输出类型")?;
    let o = Options {
        confidence: fmt == "confidence",
        kb: args.next().map(PathBuf::from),
        ..Default::default()
    };
    let (words, ms, trace) = recognize(&load_models(None)?, None, o.confidence)?;
    let mut doc = Document::new(words, ms)?;
    if o.correction_enabled() {
        let report = doc.correct(&o, &trace);
        println!(
            r#"{{"report":{report},"result":{}}}"#,
            doc.render("json", false)
        );
    } else {
        print!("{}", doc.render(&fmt, false));
    }
    Ok(())
}

// 每 100 ms 回复一行，空行表示没有变化。短块只能出现在 EOF。
pub fn live() -> Result<()> {
    let models = load_models(None)?;
    let mut session = Session::new(&models, "zh-Hans", Default::default())?;
    let mut frozen = Vec::new();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut bytes = Vec::with_capacity(3200);
    let mut total = 0;
    loop {
        bytes.clear();
        input.by_ref().take(3200).read_to_end(&mut bytes)?;
        if bytes.len() % 2 != 0 {
            return Err("PCM 样本不完整".into());
        }
        let pcm: Vec<_> = bytes
            .chunks_exact(2)
            .map(|x| i16::from_le_bytes([x[0], x[1]]) as f32 / 32768.)
            .collect();
        total += pcm.len() as u64;
        let ms = total / 16;
        let done = pcm.len() < 1600;
        let mut events = session.push(&pcm);
        if done {
            events.extend(session.finish())
        }
        let mut preview = Vec::new();
        let mut changed = false;
        for event in events {
            match event {
                Event::Commit(words) => {
                    frozen.extend(words);
                    preview.clear();
                }
                Event::Replace(words) => {
                    frozen = words;
                    preview.clear();
                }
                Event::Partial { mut open, tail } => {
                    open.extend(tail);
                    preview = open;
                }
                Event::Eou { .. } => continue,
            }
            changed = true;
        }
        if done {
            let doc = Document::new(frozen, ms)?;
            let fmt = env::args().nth(2).unwrap_or_default();
            write!(output, "{}", doc.render(&fmt, false))?;
            return Ok(output.flush()?);
        }
        if changed {
            let words = frozen.iter().chain(&preview).cloned().collect();
            if let Ok(doc) = Document::new(words, ms) {
                write!(
                    output,
                    r#"{{"type":"partial","end_ms":{ms},"text":{}}}"#,
                    quote(doc.render("txt", false).trim_end())
                )?;
            }
        }
        writeln!(output)?;
        output.flush()?;
    }
}
