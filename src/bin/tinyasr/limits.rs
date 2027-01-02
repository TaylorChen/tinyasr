use super::*;
use std::{fs::File, time::Duration};
#[derive(Clone, Copy)]
pub struct Limits {
    pub file_seconds: u64,
    pub file_bytes: u64,
    pub listen: usize,
    pub mcp: usize,
    pub bytes: usize,
    pub batch: usize,
    pub timeout: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            file_seconds: u64::MAX / 16000,
            file_bytes: u64::MAX,
            listen: 600,
            mcp: 600,
            bytes: 25_000_000,
            batch: 4,
            timeout: 120,
        }
    }
}
pub fn load(path: Option<&Path>) -> Result<Limits> {
    let default = env::current_exe()?.with_file_name("server.toml");
    if path.is_none() && !default.try_exists()? {
        return Ok(Limits::default());
    }
    let path = path.unwrap_or(&default);
    let (text, _) = read(path).map_err(|e| format!("配置文件 {}：{e}", path.display()))?;
    let (rest, limits) = parse(&text)?;
    if !rest.values.is_empty() {
        super::config::Config::from_section(rest, Path::new("."))?;
    }
    Ok(limits)
}
pub fn read(path: &Path) -> Result<(String, PathBuf)> {
    let mut text = String::new();
    if !path.metadata()?.is_file() {
        return Err("需要普通配置文件".into());
    }
    let file = File::open(path)?;
    if file.take(65537).read_to_string(&mut text)? > 65536 {
        return Err("配置文件超过 64 KiB".into());
    }
    let absolute = std::path::absolute(path)?;
    Ok((text, absolute))
}
pub fn parse(text: &str) -> Result<(Section, Limits)> {
    let mut root = text.parse::<toml::Table>().map_err(|e| {
        let line = e
            .span()
            .map(|span| {
                text.as_bytes()[..span.start.min(text.len())]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1
            })
            .unwrap_or(1);
        format!("TOML 第 {line} 行：{}", e.message())
    })?;

    let mut l = Limits::default();
    for name in ["file", "listen", "mcp"] {
        let Some(value) = root.remove(name) else {
            continue;
        };
        let toml::Value::Table(values) = value else {
            return Err(format!("{name} 必须为 TOML 表").into());
        };
        let mut section = Section {
            prefix: format!("{name}."),
            values,
        };
        let mut number = |key, max, default| -> Result<usize> {
            if section.values.contains_key(key) {
                section.number(key, 1, max)
            } else {
                Ok(default)
            }
        };
        match name {
            "file" => {
                if section.values.contains_key("max_audio_seconds") {
                    l.file_seconds = section.number("max_audio_seconds", 1, 86400)? as u64;
                }
                if let Some(value) = section.values.remove("max_file_bytes") {
                    l.file_bytes = value
                        .as_integer()
                        .filter(|n| (1..=68_719_476_736).contains(n))
                        .ok_or("file.max_file_bytes 应在 1 到 68719476736")?
                        as u64;
                }
            }
            "listen" => l.listen = number("max_audio_seconds", 7200, l.listen)?,
            _ => {
                l.mcp = number("max_audio_seconds", 7200, l.mcp)?;
                l.bytes = number("max_file_bytes", 268435456, l.bytes)?;
                l.batch = number("max_batch_files", 16, l.batch)?;
                l.timeout = number("processing_timeout_seconds", 10800, l.timeout)?;
            }
        }
        section.finish()?;
    }
    Ok((
        Section {
            prefix: String::new(),
            values: root,
        },
        l,
    ))
}
// TOML 语法完全交给 toml crate。逐项取出并校验，拒绝各层剩余键。
pub(crate) struct Section {
    prefix: String,
    values: toml::Table,
}
impl Section {
    pub(crate) fn take(&mut self, key: &str) -> Result<toml::Value> {
        self.values
            .remove(key)
            .ok_or_else(|| format!("缺少配置项 {}{key}", self.prefix).into())
    }
    pub(crate) fn section(&mut self, key: &'static str) -> Result<Self> {
        let toml::Value::Table(values) = self.take(key)? else {
            return Err(format!("{key} 必须为 TOML 表").into());
        };
        Ok(Self {
            prefix: format!("{key}."),
            values,
        })
    }
    pub(crate) fn string(&mut self, key: &str) -> Result<String> {
        if let toml::Value::String(v) = self.take(key)? {
            if !v.trim().is_empty() && !v.chars().any(char::is_control) {
                return Ok(v);
            }
        }
        Err(format!("{}{key} 必须为非空字符串且不含控制字符", self.prefix).into())
    }
    pub(crate) fn number(&mut self, key: &str, min: usize, max: usize) -> Result<usize> {
        self.take(key)?
            .as_integer()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|v| (min..=max).contains(v))
            .ok_or_else(|| format!("{}{key} 必须是 {min} 到 {max} 的整数", self.prefix).into())
    }
    pub(crate) fn seconds(&mut self, key: &str, max: usize) -> Result<Duration> {
        Ok(Duration::from_secs(self.number(key, 1, max)? as u64))
    }
    pub(crate) fn finish(self) -> Result<()> {
        if let Some(k) = self.values.keys().next() {
            return Err(format!("未知配置项 {}{k}", self.prefix).into());
        }
        Ok(())
    }
}
