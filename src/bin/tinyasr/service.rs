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

pub(super) struct Live<'a> {
    session: Session<'a>,
    frozen: Vec<Word>,
    total: u64,
}
impl<'a> Live<'a> {
    pub fn new(models: &'a Models, beam: usize) -> Result<Self> {
        Ok(Self {
            session: Session::new(
                models,
                "zh-Hans",
                tinyasr::Options {
                    beam,
                    ..Default::default()
                },
            )?,
            frozen: vec![],
            total: 0,
        })
    }

    // 每次 100 ms，末尾用不足一块（可为空）触发排空。
    pub fn step(&mut self, bytes: &[u8], fmt: &str) -> Result<String> {
        if bytes.len() % 2 != 0 {
            return Err("PCM 样本不完整".into());
        }
        let pcm: Vec<_> = bytes
            .chunks_exact(2)
            .map(|x| i16::from_le_bytes([x[0], x[1]]) as f32 / 32768.)
            .collect();
        self.total += pcm.len() as u64;
        let ms = self.total / 16;
        let done = pcm.len() < 1600;
        let mut events = self.session.push(&pcm);
        if done {
            events.extend(self.session.finish())
        }
        let mut preview = Vec::new();
        let mut changed = false;
        for event in events {
            match event {
                Event::Commit(words) => {
                    self.frozen.extend(words);
                    preview.clear();
                }
                Event::Replace(words) => {
                    self.frozen = words;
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
            return Ok(Document::new(std::mem::take(&mut self.frozen), ms)?.render(fmt, false));
        }
        if changed {
            let words = self.frozen.iter().chain(&preview).cloned().collect();
            if let Ok(doc) = Document::new(words, ms) {
                return Ok(format!(
                    r#"{{"type":"partial","end_ms":{ms},"text":{}}}"#,
                    quote(doc.render("txt", false).trim_end())
                ));
            }
        }
        Ok(String::new())
    }
}

// 每 100 ms 回复一行，空行表示没有变化。短块只能出现在 EOF。
pub fn live() -> Result<()> {
    let models = load_models(None)?;
    let mut live = Live::new(&models, tinyasr::DEFAULT_BEAM)?;
    let fmt = env::args().nth(2).unwrap_or_default();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut bytes = Vec::with_capacity(3200);

    loop {
        bytes.clear();
        input.by_ref().take(3200).read_to_end(&mut bytes)?;
        output.write_all(live.step(&bytes, &fmt)?.as_bytes())?;
        if bytes.len() < 3200 {
            return Ok(output.flush()?);
        }
        writeln!(output)?;
        output.flush()?;
    }
}
