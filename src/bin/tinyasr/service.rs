use super::*;
use render::{Document, quote};
use std::io;
use tinyasr::{Event, Session};

pub fn launch() -> Result<()> {
    let mut path = None;
    let mut args = env::args().skip(2);
    while let Some(arg) = args.next() {
        if let Some(value) = arg.strip_prefix("--config=") {
            if path.is_some() || value.is_empty() {
                return Err("重复或空 --config".into());
            }
            path = Some(value.into());
        } else if arg == "--config" {
            if path.is_some() {
                return Err("重复 --config".into());
            }
            path = Some(PathBuf::from(args.next().ok_or("缺少配置文件")?));
        }
    }
    let l = limits::load(path.as_deref())?;
    let mut cmd = Command::new("python3");
    cmd.args(["-I", "-X", "utf8", "-c", include_str!("service.py")])
        .arg(env::current_exe()?)
        .arg(format!(
            "{},{},{},{},{}",
            l.listen, l.mcp, l.bytes, l.batch, l.timeout
        ))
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
    let seconds = args.next().ok_or("缺少时长")?.parse::<u64>()?;
    if !(1..=7200).contains(&seconds) {
        return Err("无效时长".into());
    }
    let o = Options {
        confidence: fmt == "confidence",
        kb: args.next().map(PathBuf::from),
        ..Default::default()
    };
    let (words, ms, trace) = recognize(&load_models(None)?, None, o.confidence, seconds)?;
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
    // 仅缓存已经提交的文本。每次预览都完整替换上次的临时尾部。
    prefix: String,
    separator: &'static str,
    keep: usize,
    tail: String,
    seq: usize,
    pub delta: bool,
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
            prefix: String::new(),
            separator: "",
            keep: 0,
            tail: String::new(),
            seq: 0,
            delta: false,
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
        let mut offset = self.prefix.len();
        for event in events {
            match event {
                Event::Commit(words) => {
                    append_words(&mut self.prefix, &mut self.separator, &words);
                    self.frozen.extend(words);
                    preview.clear();
                }
                Event::Replace(words) => {
                    self.prefix.clear();
                    self.separator = "";
                    self.keep = 0;
                    self.tail.clear();
                    offset = 0;
                    append_words(&mut self.prefix, &mut self.separator, &words);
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
            let doc = Document::new(std::mem::take(&mut self.frozen), ms)?;
            let result = doc.render(fmt, false);
            if self.delta {
                // 最终分段可以改写任意位置。最后一条补丁总能独立恢复。
                let text = doc.text();
                return Ok(result.replacen(
                    '{',
                    &format!(
                        r#"{{"seq":{},"keep":0,"append":{},"#,
                        self.seq + 1,
                        quote(&text)
                    ),
                    1,
                ));
            }
            return Ok(result);
        }
        if changed {
            let stable = self.prefix.len();
            let mut before = self.separator;
            append_words(&mut self.prefix, &mut before, &preview);
            let text = self.prefix.trim_end();
            let event = if self.delta {
                self.seq += 1;
                let (same, append) = patch(&self.tail, &self.prefix[offset..]);
                let event = format!(
                    r#"{{"type":"partial","end_ms":{ms},"seq":{},"keep":{},"append":{}}}"#,
                    self.seq,
                    self.keep + same,
                    quote(append)
                );
                self.tail.clear();
                self.tail.push_str(&self.prefix[stable..]);
                self.keep += self.prefix[offset..stable].chars().count();
                event
            } else if !text.is_empty() {
                format!(
                    r#"{{"type":"partial","end_ms":{ms},"text":{}}}"#,
                    quote(text)
                )
            } else {
                String::new()
            };
            self.prefix.truncate(stable);
            return Ok(event);
        }
        Ok(String::new())
    }
}

// 两次预览相同的字符仍然可能在下一次撤回。只在临时尾部寻找共同前缀。
fn patch<'a>(previous: &str, current: &'a str) -> (usize, &'a str) {
    let mut bytes = 0;
    let mut count = 0;
    for (a, b) in previous.chars().zip(current.chars()) {
        if a != b {
            break;
        }
        count += 1;
        bytes += a.len_utf8();
    }
    (count, &current[bytes..])
}

#[test]
fn revisions() {
    assert_eq!(patch("你🌐好", "你🌐吗"), (2, "吗"));
    assert_eq!(patch("你🌐吗", "你"), (1, ""));
    assert_eq!(patch("你", ""), (0, ""));
    assert_eq!(patch("", "甲"), (0, "甲"));
}

fn append_words(out: &mut String, before: &mut &'static str, words: &[Word]) {
    for w in words {
        if w.text.trim().is_empty() {
            *before = if w.text.contains("\n\n") {
                "\n\n"
            } else {
                "\n"
            };
            continue;
        }
        if !out.is_empty() {
            out.push_str(if before.is_empty() && !w.join {
                " "
            } else {
                *before
            });
        }
        out.push_str(&w.text);
        *before = "";
    }
}

// 每 100 ms 回复一行，空行表示没有变化。短块只能出现在 EOF。
pub fn live() -> Result<()> {
    let models = load_models(None)?;
    let mut live = Live::new(&models, tinyasr::DEFAULT_BEAM)?;
    let fmt = env::args().nth(2).unwrap_or_default();
    live.delta = env::args().nth(3).as_deref() == Some("delta");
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
