use super::{Models, Transcription, decoder, load_models, render::Document, service::Live};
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
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
    task::spawn_blocking,
    time::{Instant, timeout, timeout_at},
};

const FILE: usize = 25_000_000;
const BODY: usize = FILE + 16384;
const IDLE: Duration = Duration::from_secs(10);
const WORK: Duration = Duration::from_secs(90);
type Slot = Arc<OwnedSemaphorePermit>;
struct App {
    port: u16,
    models: Arc<Models>,
    slots: Arc<Semaphore>,
}

pub fn run() -> super::Result<()> {
    let mut port = 8080;
    let mut dir = None;
    let mut args = env::args().skip(2);
    while let Some(arg) = args.next() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
        match name {
            "-h" | "--help" => {
                println!("用法：tinyasr serve [--port 8080] [--model-dir 目录]，仅绑定 127.0.0.1");
                return Ok(());
            }
            "--port" => {
                port = value
                    .or_else(|| args.next())
                    .ok_or("缺少端口")?
                    .parse::<u16>()?
            }
            "--model-dir" => {
                dir = Some(value.or_else(|| args.next()).ok_or("缺少模型目录")?.into())
            }
            _ => return Err("未知参数，请查看 serve --help".into()),
        }
    }
    let models = Arc::new(load_models(dir)?);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
            let port = listener.local_addr()?.port();
            let state = Arc::new(App {
                port,
                models,
                slots: Arc::new(Semaphore::new(2)),
            });
            let connections = Arc::new(Semaphore::new(32));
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
                let deadline = Instant::now() + Duration::from_secs(15);
                let router = Router::new()
                    .fallback(handle)
                    .with_state(state.clone())
                    .layer(DefaultBodyLimit::max(BODY))
                    .layer(axum::Extension(deadline));
                tokio::spawn(async move {
                    let _permit = permit;
                    let Ok(Ok((socket, duplicate))) = timeout(IDLE, read_head(socket)).await else {
                        return;
                    };
                    let router = if duplicate {
                        Router::new().fallback(|| async { invalid() })
                    } else {
                        router
                    };
                    let conn = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(IDLE)
                        .keep_alive(false)
                        .serve_connection(TokioIo::new(socket), TowerToHyperService::new(router))
                        .with_upgrades();
                    // 断连或写超时直接释放连接，不记录 URL、请求或媒体。
                    let _ = timeout_at(deadline + WORK + IDLE, conn).await;
                });
            }
            Ok(())
        })
}

// Hyper 合并相同的 Content-Length。保留旧服务拒绝重复长度的约束，
// 有界读取一次请求头，连同预读的正文原样交回 Hyper 解析。连接不复用。
async fn read_head(
    socket: TcpStream,
) -> std::io::Result<(impl tokio::io::AsyncRead + tokio::io::AsyncWrite, bool)> {
    let (read, write) = socket.into_split();
    let mut reader = BufReader::new(read).take(128 * 1024);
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
        (&Method::GET, "/v1/audio/stream") => {
            if h.get_all(SEC_WEBSOCKET_KEY).iter().count() != 1
                || !h
                    .get(SEC_WEBSOCKET_KEY)
                    .is_some_and(|k| STANDARD.decode(k).is_ok_and(|v| v.len() == 16))
            {
                return invalid();
            }
            let Ok(ws) = WebSocketUpgrade::from_request_parts(&mut req.into_parts().0, &()).await
            else {
                return invalid();
            };
            let Ok(permit) = slot() else { return busy() };
            ws.max_frame_size(65535)
                .max_message_size(65535)
                .on_upgrade(move |socket| stream(socket, app.models.clone(), permit))
        }
        (&Method::POST, "/v1/audio/transcriptions") => {
            let Some(n) = h
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
            else {
                return invalid();
            };
            if n > BODY {
                return reply(
                    Code::PAYLOAD_TOO_LARGE,
                    r#"{"error":{"message":"请求过大"}}"#,
                );
            }
            if n == 0 || h.get_all(CONTENT_LENGTH).iter().count() != 1 {
                return invalid();
            }
            let Ok(permit) = slot() else { return busy() };
            let deadline = *req.extensions().get::<Instant>().unwrap();
            let Ok(Some(form)) = timeout_at(deadline, upload(req, n)).await else {
                return invalid();
            };
            match timeout(WORK, transcribe(form, app.models.clone(), permit)).await {
                Ok(Some(response)) => response,
                _ => invalid(),
            }
        }
        _ => reply(Code::NOT_FOUND, r#"{"error":{"message":"路径无效"}}"#),
    }
}

struct Form {
    file: Bytes,
    format: String,
    word: bool,
    segment: bool,
}

async fn upload(req: Request, n: usize) -> Option<Form> {
    let (parts, mut body) = req.into_parts();
    let mut bytes = Vec::with_capacity(n);
    use axum::body::HttpBody;
    while let Some(frame) = timeout(
        IDLE,
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)),
    )
    .await
    .ok()?
    {
        let data = frame.ok()?.into_data().ok()?;
        if bytes.len() + data.len() > n {
            return None;
        }
        bytes.extend_from_slice(&data);
    }
    if bytes.len() != n {
        return None;
    }
    let boundary = parts
        .headers
        .get(CONTENT_TYPE)?
        .to_str()
        .ok()?
        .split(';')
        .skip(1)
        .filter_map(|s| s.trim().split_once('='))
        .find(|(k, _)| k.eq_ignore_ascii_case("boundary"))?
        .1
        .trim_matches('"');
    if !(1..=70).contains(&boundary.len())
        || !boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"'()+_,./:=?-".contains(&b))
    {
        return None;
    }
    // Multipart 会归一化空白并忽略尾部数据，先按原始字节检查各部分的边界与头长度。
    let marker = format!("--{boundary}");
    let start = format!("{marker}\r\n");
    let end = format!("{marker}--");
    let mut lines = bytes.split_inclusive(|&b| b == b'\n').peekable();
    let mut parts_left: usize = 0;
    let mut closed = false;
    while let Some(line) = lines.next() {
        if line == start.as_bytes() {
            parts_left += 1;
            if parts_left > 8 {
                return None;
            }
            let mut len = 0;
            loop {
                let header = lines.next()?;
                if header == b"\r\n" {
                    break;
                }
                len += header.len();
                if len >= 4098 || !header.ends_with(b"\r\n") {
                    return None;
                }
            }
        } else if line.strip_suffix(b"\r\n").unwrap_or(line) == end.as_bytes() {
            if lines.peek().is_some() {
                return None;
            }
            closed = true;
        } else if parts_left == 0 {
            return None;
        }
    }
    if !closed {
        return None;
    }
    let mut multi = Multipart::from_request(Request::from_parts(parts, Body::from(bytes)), &())
        .await
        .ok()?;
    let mut fields = std::collections::HashMap::new();
    let (mut word, mut segment) = (false, false);
    let mut file = None;
    while let Some(field) = multi.next_field().await.ok()? {
        parts_left = parts_left.checked_sub(1)?;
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
        let data = field.bytes().await.ok()?;
        match key.as_str() {
            "file" if file.is_none() && (1..=FILE).contains(&data.len()) => file = Some(data),
            "timestamp_granularities[]" if data == "word" && !word => word = true,
            "timestamp_granularities[]" if data == "segment" && !segment => segment = true,
            "model" | "language" | "stream" | "response_format" if data.len() < 128 => {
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
    if parts_left != 0 {
        return None;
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
    Some(Form {
        file: file?,
        format,
        word,
        segment,
    })
}

async fn transcribe(form: Form, models: Arc<Models>, permit: Slot) -> Option<Response> {
    let Form {
        file,
        format,
        word,
        segment,
    } = form;
    let guard = permit.clone();
    let input = spawn_blocking(move || {
        let _guard = guard;
        let mut f = tempfile::tempfile()?;
        f.write_all(&file)?;
        f.rewind()?;
        std::io::Result::Ok(f)
    })
    .await
    .ok()?
    .ok()?;
    let mut child = tokio::process::Command::from(decoder(None).ok()?)
        .stdin(input)
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut pcm = Vec::new();
    const MAX: u64 = 600 * 16000 * 4;
    child
        .stdout
        .take()?
        .take(MAX + 1)
        .read_to_end(&mut pcm)
        .await
        .ok()?;
    if pcm.len() as u64 > MAX || pcm.len() % 4 != 0 || !child.wait().await.ok()?.success() {
        return None;
    }
    // HTTP 超时或断连时，取消下一块推理。正在执行的模型调用仍占用许可。
    let (cancel, _receiver) = oneshot::channel::<()>();
    spawn_blocking(move || {
        let _permit = permit;
        let mut t = Transcription::new(&models, "zh-Hans", 4).ok()?;
        let mut words = vec![];
        for chunk in pcm.chunks(64000) {
            if cancel.is_closed() {
                return None;
            }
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
        let doc = Document::new(words, pcm.len() as u64 / 64).ok()?;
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
    })
    .await
    .ok()?
}

// 每个会话由一个阻塞任务独占，单次只提交一帧，写回完成后再读取。
type Job = (Bytes, oneshot::Sender<Vec<String>>);
async fn stream(mut socket: WebSocket, models: Arc<Models>, permit: Slot) {
    let (tx, mut rx) = mpsc::channel::<Job>(1);
    spawn_blocking(move || {
        let _permit = permit;
        let Ok(mut live) = Live::new(&models) else {
            return;
        };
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
    let result = timeout(Duration::from_secs(660), exchange(&mut socket, tx)).await;
    let code = match result {
        Ok(Some(true)) => 1000,
        Ok(Some(false)) => return,
        _ => 1008,
    };
    let _ = timeout(
        IDLE,
        socket.send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        }))),
    )
    .await;
}

async fn exchange(socket: &mut WebSocket, tx: mpsc::Sender<Job>) -> Option<bool> {
    let mut size = 0;
    loop {
        let msg = timeout(IDLE, socket.recv()).await.ok()??.ok()?;
        let data = match msg {
            Message::Close(_) => return Some(false),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Text(s) if s == "finish" && size > 0 && size % 2 == 0 => Bytes::new(),
            Message::Binary(b) if b.is_empty() => continue,
            Message::Binary(b) if size + b.len() <= 600 * 32000 => b,
            _ => return None,
        };
        size += data.len();
        let done = data.is_empty();
        let (reply, rx) = oneshot::channel();
        tx.send((data, reply)).await.ok()?;
        for event in timeout(WORK, rx).await.ok()?.ok()? {
            timeout(IDLE, socket.send(Message::Text(event.into())))
                .await
                .ok()?
                .ok()?;
        }
        if done {
            return Some(true);
        }
    }
}
