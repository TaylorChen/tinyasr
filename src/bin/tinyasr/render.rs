mod correction;
use std::fmt::Write;
use tinyasr::Word;

struct Token {
    start: u64,
    end: u64,
    before: &'static str,
    text: String,
}
pub struct Document {
    words: Vec<Token>,
    duration: u64,
}
fn clock(ms: u64, sep: char) -> String {
    format!(
        "{:02}:{:02}:{:02}{sep}{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}
pub(super) fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if c < ' ' => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
fn join(words: &[Token]) -> String {
    let mut text = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            text.push_str(w.before)
        }
        text.push_str(&w.text)
    }
    text
}
fn sentence_end(w: &Token) -> bool {
    w.text
        .trim_end_matches(['”', '’', '」', '』', '）', '"'])
        .ends_with(['。', '？', '！', '!', '?', '.', '…'])
}
fn same_sentence(a: &Token, b: &Token) -> bool {
    !sentence_end(a) && !b.before.contains('\n') && b.start - a.end < 1000
}
fn width(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

// 按词换行，优先选择靠近行尾的标点。每条字幕最多两行。
fn line_len(words: &[Token]) -> usize {
    let mut columns = 0;
    let mut pause = None;
    for (i, w) in words.iter().enumerate() {
        columns += width(&w.text) + if i > 0 { w.before.len() } else { 0 };
        if i > 0 && (columns > 36 || w.end - words[0].start > 3500) {
            return pause.unwrap_or(i);
        }
        if columns >= 20 && w.text.ends_with(['，', ',', '、', '；', '：']) {
            pause = Some(i + 1)
        }
    }
    words.len()
}
impl Document {
    pub fn new(raw: Vec<Word>, duration: u64) -> super::Result<Self> {
        let mut words = Vec::new();
        let mut before = "";
        let mut last = 0;
        for w in raw {
            if w.text.trim().is_empty() {
                before = if w.text.contains("\n\n") {
                    "\n\n"
                } else {
                    "\n"
                };
                continue;
            }
            if !w.start.is_finite() || !w.end.is_finite() {
                return Err("模型返回无效时间".into());
            }
            let ms = |s: f32| ((s as f64 * 1000.).round() as u64).min(duration);
            let start = ms(w.start).max(last);
            let end = ms(w.end).max(start);
            last = end;
            if before.is_empty() && !words.is_empty() && !w.join {
                before = " "
            }
            words.push(Token {
                start,
                end,
                before,
                text: w.text,
            });
            before = "";
        }
        if words.is_empty() {
            return Err("未识别到语音".into());
        }
        Ok(Self { words, duration })
    }

    fn sentences(&self) -> impl Iterator<Item = &[Token]> {
        self.words.chunk_by(same_sentence)
    }
    fn subtitles(&self, vtt: bool) -> String {
        let mut out = if vtt {
            String::from("WEBVTT\n\n")
        } else {
            String::new()
        };
        let sep = if vtt { '.' } else { ',' };
        let mut number = 0;
        for mut rest in self.sentences() {
            while !rest.is_empty() {
                let first = line_len(rest);
                let n = first + line_len(&rest[first..]);
                let mut text = join(&rest[..first]);
                if n > first {
                    text.push('\n');
                    text.push_str(&join(&rest[first..n]))
                }
                if vtt {
                    text = text
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                }
                number += 1;
                if !vtt {
                    writeln!(out, "{number}").unwrap()
                }
                let start = rest[0].start;
                let end = rest[n - 1].end;
                writeln!(
                    out,
                    "{} --> {}\n{text}\n",
                    clock(start, sep),
                    clock(end, sep)
                )
                .unwrap();
                rest = &rest[n..];
            }
        }
        out
    }
    pub fn text(&self) -> String {
        join(&self.words)
    }
    fn json(&self) -> String {
        let mut out = format!(
            "{{\"duration_ms\":{},\"text\":{},\"sentences\":[",
            self.duration,
            quote(&join(&self.words))
        );
        for (i, s) in self.sentences().enumerate() {
            if i > 0 {
                out.push(',')
            }
            write!(
                out,
                "{{\"start_ms\":{},\"end_ms\":{},\"text\":{}}}",
                s[0].start,
                s.last().unwrap().end,
                quote(&join(s))
            )
            .unwrap();
        }
        out.push_str("],\"words\":[");
        for (i, w) in self.words.iter().enumerate() {
            if i > 0 {
                out.push(',')
            }
            write!(
                out,
                "{{\"start_ms\":{},\"end_ms\":{},\"before\":{},\"text\":{}}}",
                w.start,
                w.end,
                quote(w.before),
                quote(&w.text)
            )
            .unwrap();
        }
        out.push_str("]}\n");
        out
    }
    pub fn render(&self, fmt: &str, timestamps: bool) -> String {
        match fmt {
            "json" => return self.json(),
            "srt" | "vtt" => return self.subtitles(fmt == "vtt"),
            _ => {}
        }
        let md = fmt == "md";
        let mut out = String::new();
        for (i, s) in self.sentences().enumerate() {
            if i > 0 {
                let before = s[0].before;
                out.push_str(if before == "\n\n" {
                    "\n\n"
                } else if timestamps || before == "\n" {
                    if md { "  \n" } else { "\n" }
                } else {
                    before
                })
            }
            if timestamps {
                let bold = if md { "**" } else { "" };
                write!(
                    out,
                    "{bold}[{} - {}]{bold} ",
                    clock(s[0].start, '.'),
                    clock(s.last().unwrap().end, '.')
                )
                .unwrap()
            }
            out.push_str(&join(s))
        }
        out.push('\n');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn word(text: &str, start: f32, end: f32) -> Word {
        Word {
            text: text.into(),
            start,
            end,
            join: true,
        }
    }
    #[test]
    fn respects_breaks_and_real_bounds() {
        let d = Document::new(
            vec![
                word("甲。", 0.15, 0.5),
                word("\n\n", 0.5, 0.5),
                word("乙", 0.9, 1.3),
            ],
            1200,
        )
        .unwrap();
        assert_eq!(d.words.len(), 2);
        assert_eq!(d.render("txt", false), "甲。\n\n乙\n");
        assert_eq!(
            d.render("srt", false),
            "1\n00:00:00,150 --> 00:00:00,500\n甲。\n\n2\n00:00:00,900 --> 00:00:01,200\n乙\n\n"
        );
        assert!(
            d.render("md", true)
                .contains("**[00:00:00.900 - 00:00:01.200]** 乙")
        );
    }
    #[test]
    fn escapes_special_characters() {
        assert_eq!(quote("\"\\\n\t"), r#""\"\\\n\u0009""#);
        let d = Document::new(vec![word("<&>", 0., 1.)], 1000).unwrap();
        assert!(d.render("vtt", false).ends_with("&lt;&amp;&gt;\n\n"));
    }
    #[test]
    fn long_sentence_wraps_without_loss() {
        let d = Document::new(
            (0..72)
                .map(|i| word("文", i as f32 / 10., (i + 1) as f32 / 10.))
                .collect(),
            7200,
        )
        .unwrap();
        let s = d.render("srt", false);
        assert_eq!(s.matches(" --> ").count(), 2);
        assert_eq!(s.matches(&"文".repeat(18)).count(), 4);
        assert_eq!(d.sentences().count(), 1);
    }
    #[test]
    fn invalid_input() {
        assert!(Document::new(vec![], 0).is_err());
        assert!(Document::new(vec![word("甲", f32::NAN, 0.)], 500).is_err());
    }
    #[test]
    fn hours_do_not_wrap() {
        assert_eq!(clock(360000001, '.'), "100:00:00.001");
    }
}

#[cfg(all(feature = "server", unix))]
impl Document {
    pub(super) fn plain(&self) -> String {
        join(&self.words)
    }
    pub(super) fn api_json(&self, verbose: bool, word: bool, segment: bool) -> String {
        let mut out = format!(r#"{{"text":{}"#, quote(&self.plain()));
        let seconds = |ms: u64| ms as f64 / 1000.;
        if verbose {
            write!(
                out,
                r#","task":"transcribe","language":"zh","duration":{}"#,
                seconds(self.duration)
            )
            .unwrap();
            if segment || !word {
                out.push_str(",\"segments\":[");
                for (i, s) in self.sentences().enumerate() {
                    if i > 0 {
                        out.push(',')
                    }
                    write!(
                        out,
                        r#"{{"id":{i},"text":{},"start":{},"end":{}}}"#,
                        quote(&join(s)),
                        seconds(s[0].start),
                        seconds(s.last().unwrap().end)
                    )
                    .unwrap();
                }
                out.push(']');
            }
            if word || !segment {
                out.push_str(",\"words\":[");
                for (i, w) in self.words.iter().enumerate() {
                    if i > 0 {
                        out.push(',')
                    }
                    write!(
                        out,
                        r#"{{"word":{},"start":{},"end":{}}}"#,
                        quote(&w.text),
                        seconds(w.start),
                        seconds(w.end)
                    )
                    .unwrap();
                }
                out.push(']');
            }
        }
        out.push('}');
        out
    }
}
