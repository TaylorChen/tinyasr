use super::{Document, Token, join, quote};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

#[derive(PartialEq, Eq)]
struct Candidate {
    sentence: Option<usize>,
    position: Option<usize>,
    term: String,
    suggestion: String,
    source: String,
    context: String,
    approved: bool,
}

trait Retriever {
    fn retrieve(&self, terms: &[&str]) -> Result<Vec<Candidate>, &'static str>;
}

struct Glossary<'a>(&'a Path);
impl Retriever for Glossary<'_> {
    fn retrieve(&self, _: &[&str]) -> Result<Vec<Candidate>, &'static str> {
        let data = fs::read_to_string(self.0).map_err(|_| "无法读取 UTF-8 词表")?;
        let mut rules = Vec::new();
        for (i, line) in data.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            let mode = fields.next().unwrap();
            let term = fields.next().unwrap_or("");
            let suggestion = fields.next().unwrap_or("");
            let context = fields.next().unwrap_or("");
            if !matches!(mode, "auto" | "review")
                || fields.next().is_some()
                || [term, suggestion].iter().any(|s| {
                    s.is_empty()
                        || s.chars().count() > 32
                        || s.chars().any(|c| c.is_whitespace() || c.is_control())
                })
                || rules.len() >= 4096
            {
                return Err("词表格式错误或超过限额");
            }
            rules.push(Candidate {
                sentence: None,
                position: None,
                term: term.into(),
                suggestion: suggestion.into(),
                source: format!("local:{}", i + 1),
                context: context.into(),
                approved: mode == "auto",
            });
        }
        Ok(rules)
    }
}

// 进程只接收句子与配置位置。校验完整输出后才允许修改时间轴。
struct Direct<'a> {
    config: Option<&'a Path>,
    kb: Option<&'a str>,
    sentences: String,
    audit: &'a std::cell::RefCell<String>,
}

impl Retriever for Direct<'_> {
    fn retrieve(&self, _: &[&str]) -> Result<Vec<Candidate>, &'static str> {
        const ERROR: &str = "直接检索失败，请检查 Python、配置、权限、超时、向量维度和响应格式";
        let mut child = Command::new("python3")
            .args(["-I", "-X", "utf8", "-c", include_str!("direct.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ERROR)?;
        let config = self.config.and_then(Path::to_str).unwrap_or("");
        let written = writeln!(
            child.stdin.take().unwrap(),
            "[{}, {}, {}]",
            quote(config),
            quote(self.kb.unwrap_or("")),
            self.sentences
        );
        let output = child.wait_with_output().map_err(|_| ERROR)?;
        if written.is_err() {
            return Err(ERROR);
        }
        let mut rules = Vec::new();
        for line in std::str::from_utf8(&output.stdout)
            .map_err(|_| ERROR)?
            .lines()
        {
            if let Some(json) = line.strip_prefix("@audit\t") {
                *self.audit.borrow_mut() = format!(",\"confidence\":{json}");
                continue;
            }
            let [index, term, suggestion, source, context, mode] =
                line.split('\t').collect::<Vec<_>>()[..]
            else {
                return Err(ERROR);
            };
            let (index, position) = match index.split_once(':') {
                Some((n, pos)) => (n, Some(pos.parse().map_err(|_| ERROR)?)),
                None => (index, None),
            };
            rules.push(Candidate {
                position,
                sentence: Some(index.parse().map_err(|_| ERROR)?),
                term: term.into(),
                suggestion: suggestion.into(),
                source: source.into(),
                context: context.into(),
                approved: mode == "auto",
            });
        }
        if !output.status.success() {
            return Err(ERROR);
        }
        Ok(rules)
    }
}

struct WeKnora<'a>(&'a str);
impl Retriever for WeKnora<'_> {
    fn retrieve(&self, terms: &[&str]) -> Result<Vec<Candidate>, &'static str> {
        const ERROR: &str =
            "WeKnora 检索失败，请检查 Python 3、地址、空间密钥、权限、超时和响应格式";
        if self.0.is_empty() || self.0.chars().any(char::is_control) {
            return Err(ERROR);
        }
        let mut process = Command::new("python3")
            .args(["-I", "-X", "utf8", "-c", include_str!("weknora.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ERROR)?;
        let written = writeln!(
            process.stdin.take().unwrap(),
            "{}\n{}",
            self.0,
            terms.join("\n")
        );
        let output = process.wait_with_output().map_err(|_| ERROR)?;
        if !output.status.success() || written.is_err() {
            return Err(ERROR);
        }
        let mut results = Vec::new();
        for line in std::str::from_utf8(&output.stdout)
            .map_err(|_| ERROR)?
            .lines()
        {
            let [term, id, text] = line.split('\t').collect::<Vec<_>>()[..] else {
                return Err(ERROR);
            };
            let item = Candidate {
                sentence: None,
                position: None,
                term: term.into(),
                suggestion: text.into(),
                source: format!("weknora:{}:{id}", self.0),
                context: String::new(),
                approved: false,
            };
            if !results.contains(&item) {
                results.push(item)
            }
        }
        Ok(results)
    }
}

// 自动规则只允许普通汉字。风险标记检查整句，避免局部替换改变限定条件。
fn risky(text: &str) -> bool {
    text.chars().any(|c| c.is_numeric() || "零〇一二两三四五六七八九十百千万亿半点分之克升毫微米秒时片粒支次度元岁年月日天倍成斤吨寸伏瓦赫安%％℃°不无非未没否勿禁莫免别拒缺除停忌误毒药病癌症死危血痛炎菌诊疗孕敏肝肾心肺针剂服糖压阴阳患疗伤残亡急救麻醉".contains(c))
    || text.split(|c:char| !c.is_ascii_alphabetic()).any(|s|matches!(s.to_ascii_lowercase().as_str(),"mg"|"g"|"kg"|"ml"|"l"|"mm"|"cm"|"m"|"km"|"hz"|"iu"|"ug"|"not"|"no"))
}

struct Hit<'a> {
    start: usize,
    end: usize,
    rule: &'a Candidate,
    safe: bool,
    suffix: String,
}

fn hits<'a>(words: &[Token], rules: &'a [Candidate]) -> Vec<Hit<'a>> {
    let mut found = Vec::new();
    let mut offset = 0;
    for (index, sentence) in words.chunk_by(super::same_sentence).enumerate() {
        let text = join(sentence);
        let risk = risky(&text);
        for rule in rules {
            if rule.sentence.is_some_and(|i| i != index)
                || !text.contains(&rule.term)
                || !text.contains(&rule.context)
            {
                continue;
            }
            let mut cursor = 0;
            for i in 0..sentence.len() {
                if i > 0 {
                    cursor +=
                        sentence[i - 1].text.chars().count() + sentence[i].before.chars().count();
                }
                if rule.position.is_some_and(|p| p != cursor) {
                    continue;
                }
                let mut rest = rule.term.as_str();
                for (j, w) in sentence[i..].iter().enumerate() {
                    if j > 0 && !w.before.is_empty() {
                        break;
                    }
                    // 模型可能把标点附在末字上，只允许保留标点后缀。
                    if let Some(suffix) = w.text.strip_prefix(rest) {
                        if !suffix
                            .chars()
                            .all(|c| "，。！？、；：…,”’」』）.!?".contains(c))
                        {
                            break;
                        }
                        let safe = rule.approved
                            && !risk
                            && !risky(&rule.suggestion)
                            && rule.term.chars().count() >= 2
                            && rule.term != rule.suggestion
                            && rule
                                .term
                                .chars()
                                .chain(rule.suggestion.chars())
                                .all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
                        found.push(Hit {
                            start: offset + i,
                            end: offset + i + j + 1,
                            rule,
                            safe,
                            suffix: suffix.into(),
                        });
                        break;
                    }
                    let Some(next) = rest.strip_prefix(&w.text) else {
                        break;
                    };
                    rest = next;
                }
            }
        }
        offset += sentence.len();
    }
    found.sort_by_key(|h| h.start);
    found
}

impl Document {
    fn apply(
        &mut self,
        local: &dyn Retriever,
        remote: Option<&dyn Retriever>,
    ) -> Result<String, &'static str> {
        let rules = local.retrieve(&[])?;
        let matches = hits(&self.words, &rules);
        let mut terms = Vec::new();
        let mut references = Vec::new();
        if let Some(provider) = remote {
            for h in &matches {
                let term = h.rule.term.as_str();
                if !terms.contains(&term) {
                    terms.push(term)
                }
                if terms.len() == 8 {
                    break;
                }
            }
            if !terms.is_empty() {
                references = provider.retrieve(&terms)?
            }
        }
        let mut records = Vec::new();
        let mut edits = Vec::new();
        let mut previous_end = 0;
        for (i, h) in matches.iter().enumerate() {
            let conflict =
                h.start < previous_end || matches.get(i + 1).is_some_and(|n| n.start < h.end);
            previous_end = previous_end.max(h.end);
            let status = if conflict {
                "conflict"
            } else if h.safe {
                edits.push(h);
                "applied"
            } else {
                "review"
            };
            let first = &self.words[h.start];
            let last = &self.words[h.end - 1];
            records.push(format!(r#"{{"term":{},"suggestion":{},"source":{},"context":{},"start_ms":{},"end_ms":{},"status":"{status}"}}"#,quote(&h.rule.term),quote(&h.rule.suggestion),quote(&h.rule.source),quote(&h.rule.context),first.start,last.end));
        }
        for r in references {
            records.push(format!(
                r#"{{"term":{},"excerpt":{},"source":{},"status":"review"}}"#,
                quote(&r.term),
                quote(&r.suggestion),
                quote(&r.source)
            ));
        }
        for h in edits.into_iter().rev() {
            let end = self.words[h.end - 1].end;
            let token = &mut self.words[h.start];
            token.text = h.rule.suggestion.clone();
            token.text.push_str(&h.suffix);
            token.end = end;
            self.words.drain(h.start + 1..h.end);
        }
        Ok(records.join(","))
    }

    pub(crate) fn correct(
        &mut self,
        options: &crate::Options,
        trace: &[Vec<tinyasr::Emission>],
    ) -> String {
        let path = options.kb.as_deref();
        let kb = options.weknora.as_deref();
        let config = options.config.as_deref();
        let audit = std::cell::RefCell::new(String::new());
        let original = self.json();
        let remote = kb.map(WeKnora);
        let result = if let Some(path) = path {
            self.apply(
                &Glossary(path),
                remote.as_ref().map(|r| r as &dyn Retriever),
            )
        } else {
            let sentences = self
                .sentences()
                .map(|s| quote(&join(s)))
                .collect::<Vec<_>>()
                .join(",");
            let mut evidence = Vec::new();
            if trace.len() == self.words.len() {
                for group in trace {
                    let tokens = group
                        .iter()
                        .map(|e| {
                            let lp = if e.logp.is_finite() {
                                f64::from(e.logp).to_string()
                            } else {
                                "null".into()
                            };
                            format!(
                                "[{},{},{},{},{}]",
                                e.sequence,
                                e.id,
                                e.frame,
                                quote(&e.piece),
                                lp
                            )
                        })
                        .collect::<Vec<_>>();
                    evidence.push(format!("[{}]", tokens.join(",")));
                }
            }
            let lengths = self.sentences().map(|s| s.len()).collect::<Vec<_>>();
            let number = |x: Option<f64>| x.map_or("null".into(), |v| v.to_string());
            let sentences = format!(
                r#" [ [{sentences}], {{"enabled":{},"threshold":{},"budget":{},"words":{original},"lengths":{lengths:?},"trace":[{}]}} ] "#,
                options.confidence,
                number(options.threshold),
                number(options.budget.map(|b| b as f64)),
                evidence.join(",")
            );
            self.apply(
                &Direct {
                    audit: &audit,
                    config,
                    kb,
                    sentences,
                },
                None,
            )
        };
        let (records, error) = match result {
            Ok(records) => (records, "null".into()),
            Err(reason) => {
                eprintln!("纠错未执行，保留原文：{reason}");
                (String::new(), quote(reason))
            }
        };
        let extra = audit.into_inner();
        format!(r#"{{"original":{original},"error":{error},"records":[{records}]{extra}}}"#)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Rules(&'static [(&'static str, &'static str, &'static str, bool)]);
    impl Retriever for Rules {
        fn retrieve(&self, _: &[&str]) -> Result<Vec<Candidate>, &'static str> {
            Ok(self
                .0
                .iter()
                .map(|&(term, suggestion, context, approved)| Candidate {
                    sentence: None,
                    position: None,
                    term: term.into(),
                    suggestion: suggestion.into(),
                    context: context.into(),
                    source: "test".into(),
                    approved,
                })
                .collect())
        }
    }
    fn document(text: &str) -> Document {
        Document {
            duration: 5000,
            words: text
                .chars()
                .enumerate()
                .map(|(i, c)| Token {
                    text: c.to_string(),
                    before: "",
                    start: i as u64 * 100,
                    end: i as u64 * 100 + 80,
                })
                .collect(),
        }
    }
    #[test]
    fn context_and_span() {
        let rules = Rules(&[("转鞋", "转写稿", "语音", true)]);
        let mut d = document("语音转鞋。转鞋");
        assert!(d.apply(&rules, None).unwrap().contains("applied"));
        assert_eq!(join(&d.words), "语音转写稿。转鞋");
        assert_eq!((d.words[2].start, d.words[2].end), (200, 380));
        for fmt in crate::FORMATS {
            assert!(d.render(fmt, false).contains("语音转写稿"))
        }
    }
    #[test]
    fn attached_punctuation() {
        let mut d = document("转鞋转鞋");
        d.words[1].text.push('，');
        d.words[3].text.push('。');
        d.apply(&Rules(&[("转鞋", "转写", "", true)]), None)
            .unwrap();
        assert_eq!(join(&d.words), "转写，转写。");
    }
    #[test]
    fn protect() {
        for text in [
            "勿转鞋",
            "转鞋三次",
            "转鞋5",
            "转鞋mg",
            "转鞋毫升",
            "转鞋禁忌",
            "转鞋药",
            "转鞋阴性不明",
            "转鞋阳性",
            "转鞋急救",
        ] {
            let mut d = document(text);
            assert!(
                d.apply(&Rules(&[("转鞋", "转写", "", true)]), None)
                    .unwrap()
                    .contains("review")
            );
            assert_eq!(join(&d.words), text);
        }
        for rules in [
            Rules(&[("转鞋", "转写", "", false)]),
            Rules(&[("转鞋", "未转写", "", true)]),
            Rules(&[("转鞋", "转写", "", true), ("鞋子", "协作", "", true)]),
        ] {
            let mut d = document("转鞋子");
            let report = d.apply(&rules, None).unwrap();
            assert!(!report.contains("applied"));
            assert_eq!(join(&d.words), "转鞋子");
        }
    }
}
