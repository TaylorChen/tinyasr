use super::super::Result;
use std::{
    env,
    fs::File,
    io::Read,
    net::Ipv4Addr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct Config {
    pub host: Ipv4Addr,
    pub port: u16,
    pub model_dir: PathBuf,
    pub ffmpeg: PathBuf,
    pub model_threads: usize,
    pub beam: usize,
    pub max_connections: usize,
    pub max_inference: usize,
    pub form: FormLimits,
    pub body_bytes: usize,
    pub header_bytes: usize,
    pub pcm_bytes: u64,
    pub header_timeout: Duration,
    pub body_timeout: Duration,
    pub http_idle: Duration,
    pub processing: Duration,
    pub ws_session: Duration,
    pub ws_bytes: usize,
    pub ws_idle: Duration,
    pub ws_processing: Duration,
    pub ws_message: usize,
}

#[derive(Clone, Copy)]
pub(super) struct FormLimits {
    pub file_bytes: usize,
    pub parts: usize,
    pub part_header_bytes: usize,
    pub field_bytes: usize,
}

pub(super) fn arguments() -> Result<Option<PathBuf>> {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let path = match args.as_slice() {
        [] => env::current_exe()?
            .canonicalize()?
            .with_file_name("server.toml"),
        [flag] if flag == "--help" || flag == "-h" => {
            println!(
                "用法：tinyasr serve [--config 文件]\n默认读取实际可执行文件同目录的 server.toml。仅监听 IPv4 回环，所有参数均在文件中指定。"
            );
            return Ok(None);
        }
        [flag, path]
            if flag == "--config"
                && !path.is_empty()
                && !path.as_encoded_bytes().starts_with(b"-") =>
        {
            path.into()
        }
        [arg] if arg.as_encoded_bytes().starts_with(b"--config=") && arg.len() > 9 => {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(&arg.as_bytes()[9..]).into()
        }
        _ => return Err(
            "serve 仅支持 --config 文件 或 --help，请将 --port、--model-dir 等参数迁移到配置文件"
                .into(),
        ),
    };
    Ok(Some(path))
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let mut text = String::new();
        if !path.metadata()?.is_file() {
            return Err("需要普通配置文件".into());
        }
        let file = File::open(path)?;
        if file.take(65537).read_to_string(&mut text)? > 65536 {
            return Err("配置文件超过 64 KiB".into());
        }
        let absolute = std::path::absolute(path)?;
        let cfg = Self::parse(&text, absolute.parent().ok_or("缺少配置目录")?)?;
        if !cfg.model_dir.is_dir() {
            return Err("model_dir 需要有效目录".into());
        }
        if !cfg
            .ffmpeg
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return Err("ffmpeg 需要可执行文件路径".into());
        }
        Ok(cfg)
    }

    fn parse(text: &str, base: &Path) -> Result<Self> {
        let root = text.parse::<toml::Table>().map_err(|e| {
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
        let mut fields = Section {
            prefix: String::new(),
            values: root,
        };
        let mut http = fields.section("http")?;
        let mut ws = fields.section("ws")?;
        let host = match fields.string("host")?.as_str() {
            "127.0.0.1" | "localhost" => Ipv4Addr::LOCALHOST,
            _ => return Err("host 仅允许 127.0.0.1 或 localhost".into()),
        };
        let port = fields.number("port", 0, 65535)? as u16;
        let model_dir = base.join(fields.string("model_dir")?);
        let ffmpeg = base.join(fields.string("ffmpeg")?);
        let model_threads = fields.number("model_threads", 1, 16)?;
        let beam = fields.number("beam", 1, 8)?;
        let max_connections = fields.number("max_connections", 1, 256)?;
        let max_inference = fields.number("max_inference", 1, 8)?;
        if max_inference > max_connections {
            return Err("max_inference 不得超过 max_connections".into());
        }
        let file_bytes = http.number("max_file_bytes", 1, 256 * 1024 * 1024)?;
        let body_bytes = file_bytes + http.number("form_overhead_bytes", 1024, 65536)?;
        if body_bytes as u64 * max_inference as u64 > 512 * 1024 * 1024 {
            return Err("表单大小乘 max_inference 不得超过 512 MiB".into());
        }
        let header_bytes = http.number("max_header_bytes", 8192, 131072)?;
        let form = FormLimits {
            file_bytes,
            parts: http.number("max_parts", 2, 8)?,
            part_header_bytes: http.number("max_part_header_bytes", 128, 4095)?,
            field_bytes: http.number("max_field_bytes", 12, 127)?,
        };
        let pcm_bytes = http.number("max_audio_seconds", 1, 7200)? as u64 * 64000;
        let header_timeout = http.seconds("header_timeout_seconds", 120)?;
        let body_timeout = http.seconds("body_timeout_seconds", 3600)?;
        let http_idle = http.seconds("idle_timeout_seconds", 3600)?;
        let processing = http.seconds("processing_timeout_seconds", 10800)?;
        let ws_session = ws.seconds("max_session_seconds", 10800)?;
        let ws_bytes = ws.number("max_audio_seconds", 1, 7200)? * 32000;
        let ws_idle = ws.seconds("idle_timeout_seconds", 3600)?;
        let ws_processing = ws.seconds("processing_timeout_seconds", 3600)?;
        let ws_message = ws.number("max_message_bytes", 6, 65535)?;
        if ws_idle > ws_session || ws_processing > ws_session {
            return Err("ws.idle_timeout_seconds 和 ws.processing_timeout_seconds 不得超过 ws.max_session_seconds".into());
        }
        if http_idle > body_timeout {
            return Err("http.idle_timeout_seconds 不得超过 http.body_timeout_seconds".into());
        }
        fields.finish()?;
        http.finish()?;
        ws.finish()?;
        Ok(Self {
            host,
            port,
            model_dir,
            ffmpeg,
            model_threads,
            beam,
            max_connections,
            max_inference,
            form,
            body_bytes,
            header_bytes,
            pcm_bytes,
            header_timeout,
            body_timeout,
            http_idle,
            processing,
            ws_session,
            ws_bytes,
            ws_idle,
            ws_processing,
            ws_message,
        })
    }
}

// TOML 语法完全交给 toml crate。逐项取出并校验，拒绝各层剩余键。
struct Section {
    prefix: String,
    values: toml::Table,
}
impl Section {
    fn take(&mut self, key: &str) -> Result<toml::Value> {
        self.values
            .remove(key)
            .ok_or_else(|| format!("缺少配置项 {}{key}", self.prefix).into())
    }
    fn section(&mut self, key: &'static str) -> Result<Self> {
        let toml::Value::Table(values) = self.take(key)? else {
            return Err(format!("{key} 必须为 TOML 表").into());
        };
        Ok(Self {
            prefix: format!("{key}."),
            values,
        })
    }
    fn string(&mut self, key: &str) -> Result<String> {
        if let toml::Value::String(v) = self.take(key)? {
            if !v.trim().is_empty() && !v.chars().any(char::is_control) {
                return Ok(v);
            }
        }
        Err(format!("{}{key} 必须为非空字符串且不含控制字符", self.prefix).into())
    }
    fn number(&mut self, key: &str, min: usize, max: usize) -> Result<usize> {
        self.take(key)?
            .as_integer()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|v| (min..=max).contains(v))
            .ok_or_else(|| format!("{}{key} 必须是 {min} 到 {max} 的整数", self.prefix).into())
    }
    fn seconds(&mut self, key: &str, max: usize) -> Result<Duration> {
        Ok(Duration::from_secs(self.number(key, 1, max)? as u64))
    }
    fn finish(self) -> Result<()> {
        if let Some(k) = self.values.keys().next() {
            return Err(format!("未知配置项 {}{k}", self.prefix).into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const EXAMPLE: &str = include_str!("../../../../server.example.toml");

    #[test]
    fn standard_toml_and_units() {
        let text = EXAMPLE
            .replace("'models'", r#""mo\u0064els" # 路径转义"#)
            .replace("8080", "0x1F90");
        let cfg = Config::parse(&text, Path::new("base")).unwrap();
        assert_eq!(cfg.model_dir, Path::new("base/models"));
        assert_eq!(cfg.port, 8080);
        assert_eq!(cfg.pcm_bytes, 460800000);
        assert_eq!(cfg.ws_bytes, 230400000);
        assert_eq!(cfg.ws_session, Duration::from_secs(10800));
        assert_eq!(cfg.body_bytes, 250016384);
    }

    #[test]
    fn rejects_unknown_sections_keys_and_mistyped_values() {
        for (old, new) in [
            ("[ws]", "[websocket]"),
            ("[http]", "[[http]]"),
            ("[http]", "extra = false\n[http]"),
            ("[ws]", "extra = 1\n[ws]"),
            ("8080", "'8080'"),
            ("8080", "8080.0"),
            ("8080", "true"),
            ("8080", "[8080]"),
            ("'models'", r#""a\u0000b""#),
            ("10_800", "10_801"),
            ("max_inference = 2", "max_inference = 3"),
            ("[ws]", "[http]\n[ws]"),
        ] {
            let text = EXAMPLE.replace(old, new);
            assert_ne!(text, EXAMPLE);
            assert!(Config::parse(&text, Path::new(".")).is_err(), "{new}");
        }
    }
}
