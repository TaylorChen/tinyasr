use super::config;
use super::{Models, Transcription, decoder, models_at, render::Document, service::Live};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{
        DefaultBodyLimit, FromRequest, FromRequestParts, Multipart, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{Method, StatusCode as Code, header::*},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use config::Config;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    env,
    io::{Seek, Write},
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    task::spawn_blocking,
    time::timeout,
};

type Slot = Arc<OwnedSemaphorePermit>;
struct App {
    config: Config,
    port: u16,
    models: Arc<Models>,
    slots: Arc<Semaphore>,
}

pub fn run() -> super::Result<()> {
    let Some(path) = config::arguments()? else {
        return Ok(());
    };
    // 库的调试开关会改变解码与时间戳。仅当前服务进程隔离这些变量，
    // 不修改父进程环境，也不在多线程环境中调用不安全的 remove_var。
    let overrides = [
        "MAX_SYMBOLS",
        "INT8_DOT",
        "TINYASR_KERNEL",
        "TINYASR_INT8",
        "TINYASR_X86",
        "TINYASR_INT_X86",
        "TINYASR_NOTRIM",
        "TINYASR_LAG",
    ];
    if overrides.iter().any(|key| env::var_os(key).is_some()) {
        use std::os::unix::process::CommandExt;
        let mut clean = std::process::Command::new(env::current_exe()?);
        for key in overrides {
            clean.env_remove(key);
        }
        return Err(clean.args(env::args_os().skip(1)).exec().into());
    }
    let config = Config::load(&path).map_err(|e| format!("配置文件 {}：{e}", path.display()))?;
    let models = Arc::new(
        models_at(&config.model_dir, config.model_threads)
            .map_err(|e| format!("model_dir 加载失败：{e}"))?,
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = TcpListener::bind((config.host, config.port)).await?;
            let port = listener.local_addr()?.port();
            let connections = Arc::new(Semaphore::new(config.max_connections));
            let state = Arc::new(App {
                port,
                models,
                slots: Arc::new(Semaphore::new(config.max_inference)),
                config,
            });
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            eprintln!("http://127.0.0.1:{port}");
            loop {
                let (socket, _) = tokio::select! {
                    s = listener.accept() => s?,
                    _ = term.recv() => break,
                    _ = tokio::signal::ctrl_c() => break,
                };
                let Ok(permit) = connections.clone().try_acquire_owned() else {
                    continue;
                };
                let permit = Arc::new(permit);
                let app = state.clone();
                let router = Router::new()
                    .fallback(handle)
                    .with_state(state.clone())
                    .layer(DefaultBodyLimit::max(app.config.body_bytes))
                    .layer(axum::Extension(permit.clone()));
                tokio::spawn(async move {
                    let _connection = permit;
                    let cfg = &app.config;
                    let Ok(Ok((socket, duplicate))) =
                        timeout(cfg.header_timeout, read_head(socket, cfg.header_bytes)).await
                    else {
                        return;
                    };
                    let router = if duplicate {
                        Router::new().fallback(|| async { invalid() })
                    } else {
                        router
                    };
                    let conn = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(cfg.header_timeout)
                        .max_buf_size(cfg.header_bytes)
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(socket), TowerToHyperService::new(router))
                        .with_upgrades();
                    // 断连或写超时直接释放连接，不记录 URL、请求或媒体。
                    let _ = timeout(cfg.body_timeout + cfg.processing + cfg.http_idle, conn).await;
                });
            }
            Ok(())
        })
}

// Hyper 合并相同的 Content-Length。保留旧服务拒绝重复长度的约束，
// 有界读取一次请求头，连同预读的正文原样交回 Hyper 解析。连接不复用。
async fn read_head(
    socket: TcpStream,
    limit: usize,
) -> std::io::Result<(impl tokio::io::AsyncRead + tokio::io::AsyncWrite, bool)> {
    let (read, write) = socket.into_split();
    let mut reader = BufReader::new(read).take(limit as u64);
    let mut head = Vec::new();
    let mut lengths = 0;
    loop {
        let start = head.len();
        if reader.read_until(b'\n', &mut head).await? == 0 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let line = &head[start..];
        if line == b"\r\n" || line == b"\n" {
            if start == 0 {
                head.clear();
                continue;
            }
            break;
        }
        if line
            .get(..15)
            .is_some_and(|name| name.eq_ignore_ascii_case(b"content-length:"))
        {
            lengths += 1;
        }
    }
    let input = std::io::Cursor::new(head).chain(reader.into_inner());
    Ok((tokio::io::join(input, write), lengths > 1))
}

const JSON: &str = "application/json; charset=utf-8";
fn reply(code: Code, text: impl Into<String>) -> Response {
    (code, [(CONTENT_TYPE, JSON)], text.into()).into_response()
}
fn invalid() -> Response {
    reply(
        Code::BAD_REQUEST,
        r#"{"error":{"message":"请求无效、解码失败或未识别到语音"}}"#,
    )
}
fn busy() -> Response {
    reply(
        Code::SERVICE_UNAVAILABLE,
        r#"{"error":{"message":"识别繁忙"}}"#,
    )
}
async fn handle(State(app): State<Arc<App>>, req: Request) -> Response {
    let h = req.headers();
    let cfg = &app.config;
    if h.contains_key(ORIGIN)
        || h.contains_key(TRANSFER_ENCODING)
        || h.get_all(HOST).iter().count() != 1
        || !["localhost", "127.0.0.1"]
            .iter()
            .any(|host| h[HOST] == format!("{host}:{}", app.port))
    {
        return invalid();
    }
    if h.contains_key(EXPECT) {
        return Code::EXPECTATION_FAILED.into_response();
    }
    let slot = || app.slots.clone().try_acquire_owned().map(Arc::new);
    match (req.method(), req.uri().to_string().as_str()) {
        (&Method::GET, "/health") => reply(Code::OK, r#"{"status":"ok"}"#),
        (&Method::GET, "/v1/models") => reply(
            Code::OK,
            r#"{"object":"list","data":[{"id":"tinyasr-zh","object":"model","created":0,"owned_by":"local"}]}"#,
        ),
        (&Method::GET, "/v1/audio/stream" | "/v1/audio/stream?mode=delta") => {
            let delta = req.uri().query().is_some();
            if h.get_all(SEC_WEBSOCKET_KEY).iter().count() != 1
                || !h
                    .get(SEC_WEBSOCKET_KEY)
                    .is_some_and(|k| STANDARD.decode(k).is_ok_and(|v| v.len() == 16))
            {
                return invalid();
            }
            // 升级后 HTTP future 结束，但连接名额要保留到 WS 真正关闭。
            let connection = req.extensions().get::<Slot>().unwrap().clone();
            let Ok(ws) = WebSocketUpgrade::from_request_parts(&mut req.into_parts().0, &()).await
            else {
                return invalid();
            };
            let Ok(permit) = slot() else { return busy() };
            ws.max_frame_size(cfg.ws_message)
                .max_message_size(cfg.ws_message)
                .on_upgrade(move |socket| async move {
                    let _connection = connection;
                    stream(socket, app, permit, delta).await
                })
        }
        (&Method::POST, "/v1/audio/transcriptions") => {
            let Some(n) = h
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
            else {
                return invalid();
            };
            if n > cfg.body_bytes {
                return reply(
                    Code::PAYLOAD_TOO_LARGE,
                    r#"{"error":{"message":"请求过大"}}"#,
                );
            }
            if n == 0 || h.get_all(CONTENT_LENGTH).iter().count() != 1 {
                return invalid();
            }
            let Ok(permit) = slot() else { return busy() };
            let Ok(Some(form)) =
                timeout(cfg.body_timeout, upload(req, n, cfg, permit.clone())).await
            else {
                return invalid();
            };
            match timeout(cfg.processing, transcribe(form, app.clone(), permit)).await {
                Ok(Some(response)) => response,
                _ => invalid(),
            }
        }
        _ => reply(Code::NOT_FOUND, r#"{"error":{"message":"路径无效"}}"#),
    }
}

struct Form {
    file: std::fs::File,
    format: String,
    word: bool,
    segment: bool,
}

// 有界通道让 Multipart 每次只得到一块，避免解析器一次轮询读尽已就绪的数据。
struct Frames(mpsc::Receiver<Bytes>);
impl hyper::body::Body for Frames {
    type Data = Bytes;
    type Error = std::convert::Infallible;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        self.0
            .poll_recv(cx)
            .map(|data| data.map(|b| Ok(hyper::body::Frame::data(b))))
    }
}

async fn upload(req: Request, n: usize, cfg: &Config, permit: Slot) -> Option<Form> {
    let (parts, mut body) = req.into_parts();
    let (tx, rx) = mpsc::channel(1);
    let req = Request::from_parts(parts, Body::new(Frames(rx)));
    let limit = cfg.form;
    let boundary = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.split(';')
                .skip(1)
                .filter_map(|s| s.trim().split_once('='))
                .find(|(k, _)| k.eq_ignore_ascii_case("boundary"))
        })
        .map(|(_, v)| v.trim_matches('"'))
        .unwrap_or("");
    let valid = (1..=70).contains(&boundary.len())
        && boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"'()+_,./:=?-".contains(&b));
    let start = format!("--{boundary}\r\n");
    let end = format!("--{boundary}--");
    let feed = async move {
        use axum::body::HttpBody;
        let mut left = n;
        let mut count = 0;
        let mut header = None;
        let mut closed = false;
        let mut line = Vec::new();
        while let Some(frame) = timeout(
            cfg.http_idle,
            std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)),
        )
        .await
        .ok()?
        {
            let mut bytes = frame.ok()?.into_data().ok()?;
            left = left.checked_sub(bytes.len())?;
            if !valid {
                continue;
            }
            // 只保留可能是边界的行首。头部按原始字节计数，拒绝尾随内容。
            for piece in bytes.split_inclusive(|&b| b == b'\n') {
                if closed {
                    return None;
                }
                let cap = if header.is_some() {
                    limit.part_header_bytes + 4
                } else {
                    end.len() + 3
                };
                line.extend_from_slice(&piece[..piece.len().min(cap - line.len())]);
                if header.is_some() && line.len() == cap {
                    return None;
                }
                if !piece.ends_with(b"\n") {
                    continue;
                }
                if let Some(size) = header {
                    if line == b"\r\n" {
                        header = None
                    } else {
                        let total = size + line.len();
                        if !line.ends_with(b"\r\n") || total > limit.part_header_bytes + 2 {
                            return None;
                        }
                        header = Some(total);
                    }
                } else if line == start.as_bytes() {
                    count += 1;
                    if count > limit.parts {
                        return None;
                    }
                    header = Some(0usize);
                } else if line.strip_suffix(b"\r\n") == Some(end.as_bytes()) {
                    closed = true;
                } else if count == 0 {
                    return None;
                }
                line.clear();
            }
            while !bytes.is_empty() {
                let part = bytes.split_to(bytes.len().min(65536));
                // 解析器读到末尾的 -- 就会退出。最后的 CRLF 可能分两帧到达，
                // 仍由上面的原始行检查验证，任何尾随内容都会被拒绝。
                if tx.send(part).await.is_err()
                    && !closed
                    && !line.strip_suffix(b"\r").is_some_and(|s| s == end.as_bytes())
                {
                    return None;
                }
            }
        }
        (valid && left == 0 && (closed || line == end.as_bytes())).then_some(count)
    };
    let (count, result) = tokio::join!(feed, parse_form(req, limit, permit));
    let (form, parsed) = result?;
    (count? == parsed).then_some(form)
}

async fn parse_form(
    req: Request,
    limit: config::FormLimits,
    permit: Slot,
) -> Option<(Form, usize)> {
    let mut parsed = 0;
    let mut multi = Multipart::from_request(req, &()).await.ok()?;
    let mut fields = std::collections::HashMap::new();
    let (mut word, mut segment) = (false, false);
    let mut file = None;
    while let Some(mut field) = multi.next_field().await.ok()? {
        parsed += 1;
        if parsed > limit.parts {
            return None;
        }
        let headers = field.headers();
        if headers
            .keys()
            .any(|k| headers.get_all(k).iter().count() != 1)
            || !std::str::from_utf8(headers.get(CONTENT_DISPOSITION)?.as_bytes())
                .ok()?
                .split(';')
                .next()?
                .eq_ignore_ascii_case("form-data")
        {
            return None;
        }
        let key = field.name()?.to_owned();
        if key == "file" && file.is_none() {
            let (tx, mut rx) = mpsc::channel::<Bytes>(1);
            let guard = permit.clone();
            let writer = spawn_blocking(move || {
                let _permit = guard;
                let mut file = tempfile::tempfile()?;
                while let Some(data) = rx.blocking_recv() {
                    file.write_all(&data)?;
                }
                file.rewind()?;
                std::io::Result::Ok(file)
            });
            let mut size = 0;
            while let Some(data) = field.chunk().await.ok()? {
                size += data.len();
                if size > limit.file_bytes {
                    return None;
                }
                tx.send(data).await.ok()?;
            }
            drop(tx);
            if size == 0 {
                return None;
            }
            file = Some(writer.await.ok()?.ok()?);
            continue;
        }
        let mut value = Vec::new();
        while let Some(data) = field.chunk().await.ok()? {
            if value.len() + data.len() > limit.field_bytes {
                return None;
            }
            value.extend_from_slice(&data);
        }
        let data = Bytes::from(value);
        match key.as_str() {
            "timestamp_granularities[]" if data == "word" && !word => word = true,
            "timestamp_granularities[]" if data == "segment" && !segment => segment = true,
            "model" | "language" | "stream" | "response_format"
                if data.len() <= limit.field_bytes =>
            {
                if fields
                    .insert(key, String::from_utf8(data.to_vec()).ok()?)
                    .is_some()
                {
                    return None;
                }
            }
            _ => return None,
        }
    }

    let format = fields
        .remove("response_format")
        .unwrap_or_else(|| "json".into());
    if !matches!(fields.get("model")?.as_str(), "tinyasr-zh" | "whisper-1")
        || fields.get("language").is_some_and(|s| s != "zh")
        || fields.get("stream").is_some_and(|s| s != "false")
        || !matches!(
            format.as_str(),
            "json" | "text" | "verbose_json" | "srt" | "vtt"
        )
        || ((word || segment) && format != "verbose_json")
    {
        return None;
    }
    Some((
        Form {
            file: file?,
            format,
            word,
            segment,
        },
        parsed,
    ))
}

async fn transcribe(form: Form, app: Arc<App>, permit: Slot) -> Option<Response> {
    let Form {
        file,
        format,
        word,
        segment,
    } = form;
    let mut child = tokio::process::Command::from(decoder(None, &app.config.ffmpeg).ok()?)
        .env_clear()
        .stdin(file)
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    // 一秒一块，容量为一的通道对解码器施加背压，避免缓存数小时 PCM。
    let mut output = child.stdout.take()?;
    let limit = app.config.pcm_bytes;
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(1);
    let inference = spawn_blocking(move || {
        let _permit = permit;
        let mut t = Transcription::new(&app.models, "zh-Hans", app.config.beam).ok()?;
        let mut words = vec![];
        let mut total = 0;
        loop {
            let chunk = rx.blocking_recv()?;
            if chunk.is_empty() {
                break;
            }
            total += chunk.len() as u64;
            let samples: Vec<_> = chunk
                .chunks_exact(4)
                .map(|x| f32::from_le_bytes(x.try_into().unwrap()))
                .collect();
            if samples.iter().any(|v| !v.is_finite()) {
                return None;
            }
            t.push(&samples);
            words.extend(t.by_ref().flatten());
        }
        t.finish();
        words.extend(t.by_ref().flatten());
        let doc = Document::new(words, total / 64).ok()?;
        let (mime, body) = match format.as_str() {
            "vtt" => ("text/vtt; charset=utf-8", doc.render("vtt", false)),
            "srt" => (
                "application/x-subrip; charset=utf-8",
                doc.render("srt", false),
            ),
            "text" => ("text/plain; charset=utf-8", doc.plain()),
            _ => (JSON, doc.api_json(format == "verbose_json", word, segment)),
        };
        Some(([(CONTENT_TYPE, mime)], body).into_response())
    });
    let decoded = async {
        let mut remaining = limit;
        loop {
            let mut chunk = Vec::with_capacity(64000);
            let n = (&mut output)
                .take(64000.min(remaining + 1))
                .read_to_end(&mut chunk)
                .await
                .ok()?;
            if n == 0 {
                break;
            }
            if n as u64 > remaining || n % 4 != 0 {
                return None;
            }
            remaining -= n as u64;
            tx.send(chunk).await.ok()?;
        }
        if !child.wait().await.ok()?.success() {
            return None;
        }
        // 仅正常 EOF 才排空模型，取消或超时会关闭通道。
        tx.send(Vec::new()).await.ok()
    }
    .await;
    drop(output);
    drop(child);
    drop(tx);
    // 非法输入也等识别线程释放许可再答复，避免紧接的正常请求误报繁忙。
    let response = inference.await.ok()?;
    decoded?;
    response
}

// 每个会话由一个阻塞任务独占，单次只提交一帧，写回完成后再读取。
type Job = (Bytes, oneshot::Sender<Vec<String>>);
async fn stream(mut socket: WebSocket, app: Arc<App>, permit: Slot, delta: bool) {
    let cfg = &app.config;
    let models = app.models.clone();
    let beam = cfg.beam;
    let (tx, mut rx) = mpsc::channel::<Job>(1);
    spawn_blocking(move || {
        let _permit = permit;
        let Ok(mut live) = Live::new(&models, beam) else {
            return;
        };
        live.delta = delta;
        let mut buf = Vec::new();
        while let Some((data, reply)) = rx.blocking_recv() {
            let mut events = vec![];
            if data.is_empty() {
                let Ok(doc) = live.step(&buf, "json") else {
                    return;
                };
                events.push(doc.trim_end().replacen('{', r#"{"type":"final","#, 1));
            } else {
                buf.extend_from_slice(&data);
                let mut chunks = buf.chunks_exact(3200);
                for chunk in &mut chunks {
                    if reply.is_closed() {
                        return;
                    }
                    let Ok(event) = live.step(chunk, "json") else {
                        return;
                    };
                    if !event.is_empty() {
                        events.push(event)
                    }
                }
                let consumed = buf.len() - chunks.remainder().len();
                buf.drain(..consumed);
            }
            if reply.send(events).is_err() {
                return;
            }
        }
    });
    let result = timeout(cfg.ws_session, exchange(&mut socket, tx, cfg)).await;
    let code = match result {
        Ok(Some(true)) => 1000,
        Ok(Some(false)) => return,
        _ => 1008,
    };
    let _ = timeout(
        cfg.ws_idle,
        socket.send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        }))),
    )
    .await;
}

async fn exchange(socket: &mut WebSocket, tx: mpsc::Sender<Job>, cfg: &Config) -> Option<bool> {
    let mut size = 0;
    loop {
        let msg = timeout(cfg.ws_idle, socket.recv()).await.ok()??.ok()?;
        let data = match msg {
            Message::Close(_) => return Some(false),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Text(s) if s == "finish" && size > 0 && size % 2 == 0 => Bytes::new(),
            Message::Binary(b) if b.is_empty() => continue,
            Message::Binary(b) if size + b.len() <= cfg.ws_bytes => b,
            _ => return None,
        };
        size += data.len();
        let done = data.is_empty();
        let (reply, rx) = oneshot::channel();
        tx.send((data, reply)).await.ok()?;
        for event in timeout(cfg.ws_processing, rx).await.ok()?.ok()? {
            timeout(cfg.ws_idle, socket.send(Message::Text(event.into())))
                .await
                .ok()?
                .ok()?;
        }
        if done {
            return Some(true);
        }
    }
}
