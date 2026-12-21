mod archive;
mod qmc;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use std::{
    collections::HashSet,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio_util::io::ReaderStream;

const INDEX_HTML: &str = include_str!("../static/index.html");

#[derive(Clone)]
struct AppState {
    data_dir: PathBuf,
    max_file_bytes: u64,
    job_ttl: Duration,
    semaphore: Arc<Semaphore>,
}

#[derive(Debug)]
struct Uploaded {
    index: usize,
    original_name: String,
    stored_path: PathBuf,
    size: u64,
}

#[derive(Debug)]
struct Processed {
    index: usize,
    name: String,
    ok: bool,
    output_name: Option<String>,
    output_path: Option<PathBuf>,
    size: u64,
    output_size: Option<u64>,
    error: Option<String>,
}

#[derive(Serialize)]
struct FileResult {
    index: usize,
    name: String,
    ok: bool,
    output_name: Option<String>,
    size: u64,
    output_size: Option<u64>,
    error: Option<String>,
    download_url: Option<String>,
}

#[derive(Serialize)]
struct DecryptResponse {
    job_id: String,
    results: Vec<FileResult>,
    zip_url: Option<String>,
    expires_in_seconds: u64,
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port: u16 = env_parse("PORT", 8080)?;
    let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0".to_string());
    let data_dir = PathBuf::from(
        std::env::var("DATA_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "./data".to_string()),
    );
    let max_file_mb: u64 = env_parse("MAX_FILE_MB", 500)?;
    let max_request_mb: u64 = env_parse("MAX_REQUEST_MB", 1024)?;
    let ttl_minutes: u64 = env_parse("JOB_TTL_MINUTES", 60)?;
    let concurrency: usize = env_parse("MAX_CONCURRENCY", 2)?;

    tokio::fs::create_dir_all(&data_dir).await?;

    let state = Arc::new(AppState {
        data_dir: data_dir.clone(),
        max_file_bytes: max_file_mb.max(1) * 1024 * 1024,
        job_ttl: Duration::from_secs(ttl_minutes.max(1) * 60),
        semaphore: Arc::new(Semaphore::new(concurrency.max(1))),
    });

    // 后台定期清理过期的任务目录
    {
        let cleanup_state = state.clone();
        tokio::spawn(async move {
            loop {
                let s = cleanup_state.clone();
                let _ = tokio::task::spawn_blocking(move || cleanup_expired(&s)).await;
                tokio::time::sleep(Duration::from_secs(300)).await;
            }
        });
    }

    let body_limit = (max_request_mb.max(1) * 1024 * 1024).min(usize::MAX as u64) as usize;
    let app = Router::new()
        .route("/", get(index))
        .route("/api/health", get(health))
        .route("/api/decrypt", post(decrypt_handler))
        .route("/api/download/{job_id}/{file}", get(download_handler))
        .layer(DefaultBodyLimit::max(body_limit))
        .with_state(state);

    let addr: SocketAddr = format!("{bind}:{port}")
        .parse()
        .map_err(|e| anyhow::anyhow!("无效的监听地址 {bind}:{port}: {e}"))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;

    println!("[*] qqmusic-web listening on http://{addr}");
    println!("[*] DATA_DIR={} MAX_FILE_MB={max_file_mb} MAX_REQUEST_MB={max_request_mb} JOB_TTL_MINUTES={ttl_minutes} MAX_CONCURRENCY={concurrency}", data_dir.display());

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

fn env_parse<T>(key: &str, default: T) -> anyhow::Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match std::env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<T>()
            .map_err(|e| anyhow::anyhow!("环境变量 {key} 的值无效: {e}")),
        _ => Ok(default),
    }
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn decrypt_handler(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> Response {
    let job_id = uuid::Uuid::new_v4().simple().to_string();
    let job_dir = state.data_dir.join(&job_id);

    match handle_decrypt(&state, &job_id, &job_dir, &mut multipart).await {
        Ok(response) => Json(response).into_response(),
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&job_dir).await;
            (
                err.status,
                Json(serde_json::json!({ "error": err.message })),
            )
                .into_response()
        }
    }
}

async fn handle_decrypt(
    state: &AppState,
    job_id: &str,
    job_dir: &Path,
    multipart: &mut Multipart,
) -> Result<DecryptResponse, ApiError> {
    let upload_dir = job_dir.join("uploads");
    let out_dir = job_dir.join("out");
    tokio::fs::create_dir_all(&upload_dir)
        .await
        .map_err(|e| ApiError::internal(format!("无法创建上传目录: {e}")))?;
    tokio::fs::create_dir_all(&out_dir)
        .await
        .map_err(|e| ApiError::internal(format!("无法创建输出目录: {e}")))?;

    let mut uploads: Vec<Uploaded> = Vec::new();
    let mut ekey: Option<String> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad(format!("解析上传内容失败: {e}")))?
    {
        let field_name = field.name().unwrap_or("").to_string();
        let raw_file_name = field.file_name().map(|name| name.to_string());

        if let Some(raw_name) = raw_file_name {
            if raw_name.trim().is_empty() {
                continue;
            }
            let index = uploads.len();
            let original_name = sanitize_file_name(&raw_name);
            let stored_path = upload_dir.join(format!("{index}.bin"));
            let mut file = tokio::fs::File::create(&stored_path)
                .await
                .map_err(|e| ApiError::internal(format!("无法保存上传文件: {e}")))?;

            let mut size: u64 = 0;
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|e| ApiError::bad(format!("读取上传文件失败: {e}")))?
            {
                size += chunk.len() as u64;
                if size > state.max_file_bytes {
                    return Err(ApiError {
                        status: StatusCode::PAYLOAD_TOO_LARGE,
                        message: format!(
                            "文件 {original_name} 超过单个文件大小限制（{} MB）",
                            state.max_file_bytes / 1024 / 1024
                        ),
                    });
                }
                file.write_all(&chunk)
                    .await
                    .map_err(|e| ApiError::internal(format!("写入上传文件失败: {e}")))?;
            }
            let _ = file.flush().await;

            uploads.push(Uploaded {
                index,
                original_name,
                stored_path,
                size,
            });
        } else if field_name == "ekey" {
            let text = field
                .text()
                .await
                .map_err(|e| ApiError::bad(format!("读取 ekey 字段失败: {e}")))?;
            let text = text.trim().to_string();
            if !text.is_empty() {
                ekey = Some(text);
            }
        } else {
            let _ = field.bytes().await;
        }
    }

    if uploads.is_empty() {
        return Err(ApiError::bad(
            "没有收到任何文件，请选择 .mflac 或 .mgg 文件后重试",
        ));
    }

    let _permit = state
        .semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::internal("服务正在关闭"))?;

    let job_dir_buf = job_dir.to_path_buf();
    let out_dir_buf = out_dir.clone();
    let ekey_buf = ekey.clone();
    let (processed, has_zip) = tokio::task::spawn_blocking(move || {
        let processed = process_uploads(&out_dir_buf, &uploads, ekey_buf.as_deref());
        let entries: Vec<(String, PathBuf)> = processed
            .iter()
            .filter(|item| item.ok)
            .filter_map(|item| {
                Some((item.output_name.clone()?, item.output_path.clone()?))
            })
            .collect();
        let zip_ok = if entries.is_empty() {
            false
        } else {
            match archive::write_zip(&job_dir_buf.join("archive.zip"), &entries) {
                Ok(()) => true,
                Err(err) => {
                    eprintln!("[!] 生成 ZIP 失败: {err:#}");
                    false
                }
            }
        };
        (processed, zip_ok)
    })
    .await
    .map_err(|e| ApiError::internal(format!("处理任务失败: {e}")))?;

    let ok_count = processed.iter().filter(|item| item.ok).count();
    let fail_count = processed.len() - ok_count;
    println!("[*] 任务 {job_id}: 成功 {ok_count}，失败 {fail_count}，ZIP={has_zip}");

    let results: Vec<FileResult> = processed
        .iter()
        .map(|item| FileResult {
            index: item.index,
            name: item.name.clone(),
            ok: item.ok,
            output_name: item.output_name.clone(),
            size: item.size,
            output_size: item.output_size,
            error: item.error.clone(),
            download_url: if item.ok {
                Some(format!("/api/download/{job_id}/{}", item.index))
            } else {
                None
            },
        })
        .collect();

    let zip_url = if has_zip {
        Some(format!("/api/download/{job_id}/archive.zip"))
    } else {
        None
    };

    if ok_count == 0 {
        let _ = tokio::fs::remove_dir_all(job_dir).await;
    }

    Ok(DecryptResponse {
        job_id: job_id.to_string(),
        results,
        zip_url,
        expires_in_seconds: state.job_ttl.as_secs(),
    })
}

fn process_uploads(out_dir: &Path, uploads: &[Uploaded], ekey: Option<&str>) -> Vec<Processed> {
    let mut used_names: HashSet<String> = HashSet::new();
    let mut processed = Vec::with_capacity(uploads.len());

    for upload in uploads {
        let Some(ext) = qmc::output_extension(&upload.original_name) else {
            processed.push(Processed {
                index: upload.index,
                name: upload.original_name.clone(),
                ok: false,
                output_name: None,
                output_path: None,
                size: upload.size,
                output_size: None,
                error: Some(
                    "不支持的文件类型（仅支持 .mflac / .mgg 等 QQ 音乐加密格式）".to_string(),
                ),
            });
            continue;
        };

        if upload.size == 0 {
            processed.push(Processed {
                index: upload.index,
                name: upload.original_name.clone(),
                ok: false,
                output_name: None,
                output_path: None,
                size: 0,
                output_size: None,
                error: Some("文件为空".to_string()),
            });
            continue;
        }

        let stem = file_stem(&upload.original_name);
        let mut output_name = format!("{stem}.{ext}");
        let mut suffix = 2;
        while !used_names.insert(output_name.clone()) {
            output_name = format!("{stem} ({suffix}).{ext}");
            suffix += 1;
        }

        let output_path = out_dir.join(format!("{}.{ext}", upload.index));
        match qmc::decrypt_file(&upload.stored_path, &output_path, &upload.original_name, ekey) {
            Ok(outcome) => {
                println!(
                    "[*] 解密成功: {} -> {}（{} 字节, 尾部={:?}, 外部 ekey={}）",
                    upload.original_name, output_name, outcome.bytes, outcome.tail, outcome.used_override_ekey
                );
                // 记录展示用文件名，下载单文件时读取
                let _ = std::fs::write(
                    out_dir.join(format!("{}.name", upload.index)),
                    output_name.as_bytes(),
                );
                processed.push(Processed {
                    index: upload.index,
                    name: upload.original_name.clone(),
                    ok: true,
                    output_name: Some(output_name),
                    output_path: Some(output_path),
                    size: upload.size,
                    output_size: Some(outcome.bytes),
                    error: None,
                });
            }
            Err(err) => {
                let _ = std::fs::remove_file(&output_path);
                processed.push(Processed {
                    index: upload.index,
                    name: upload.original_name.clone(),
                    ok: false,
                    output_name: None,
                    output_path: None,
                    size: upload.size,
                    output_size: None,
                    error: Some(format!("{err:#}")),
                });
            }
        }
    }

    processed
}

async fn download_handler(
    State(state): State<Arc<AppState>>,
    AxumPath((job_id, file)): AxumPath<(String, String)>,
) -> Response {
    if !is_valid_job_id(&job_id) {
        return (StatusCode::BAD_REQUEST, "无效的任务 ID").into_response();
    }
    let job_dir = state.data_dir.join(&job_id);
    if !job_dir.is_dir() {
        return (StatusCode::NOT_FOUND, "任务不存在或下载链接已过期").into_response();
    }

    if file == "archive.zip" {
        let path = job_dir.join("archive.zip");
        return serve_file(&path, "qqmusic_decrypt_output.zip", "application/zip").await;
    }

    let Ok(index) = file.parse::<usize>() else {
        return (StatusCode::NOT_FOUND, "文件不存在").into_response();
    };
    let out_dir = job_dir.join("out");

    for (ext, content_type) in [("flac", "audio/flac"), ("ogg", "audio/ogg")] {
        let path = out_dir.join(format!("{index}.{ext}"));
        if path.is_file() {
            let display_name = std::fs::read_to_string(out_dir.join(format!("{index}.name")))
                .map(|name| name.trim().to_string())
                .ok()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("track-{index}.{ext}"));
            return serve_file(&path, &display_name, content_type).await;
        }
    }

    (StatusCode::NOT_FOUND, "文件不存在").into_response()
}

async fn serve_file(path: &Path, download_name: &str, content_type: &str) -> Response {
    let Ok(file) = tokio::fs::File::open(path).await else {
        return (StatusCode::NOT_FOUND, "文件不存在").into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return (StatusCode::NOT_FOUND, "文件不存在").into_response();
    };

    let disposition = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback(download_name),
        percent_encode(download_name)
    );

    let body = Body::from_stream(ReaderStream::new(file));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, meta.len())
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn is_valid_job_id(job_id: &str) -> bool {
    job_id.len() == 32 && job_id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sanitize_file_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('.');
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '\0' && *c != '/' && *c != '\\')
        .take(180)
        .collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        "file".to_string()
    } else {
        cleaned
    }
}

fn file_stem(name: &str) -> String {
    match name.rfind('.') {
        Some(pos) if pos > 0 => name[..pos].to_string(),
        _ => name.to_string(),
    }
}

fn ascii_fallback(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fallback = fallback.trim().to_string();
    if fallback.is_empty() {
        "download".to_string()
    } else {
        fallback
    }
}

fn percent_encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len() * 3);
    for byte in name.as_bytes() {
        let b = *byte;
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn cleanup_expired(state: &AppState) {
    let Ok(entries) = std::fs::read_dir(&state.data_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !is_valid_job_id(&name) {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(now);
        let expired = now
            .duration_since(modified)
            .map(|age| age >= state.job_ttl)
            .unwrap_or(false);
        if expired {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_upload_file_names() {
        assert_eq!(sanitize_file_name("C:\\Users\\a\\song.mflac"), "song.mflac");
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name("  "), "file");
    }

    #[test]
    fn strips_last_extension() {
        assert_eq!(file_stem("a.b.mflac"), "a.b");
        assert_eq!(file_stem("noext"), "noext");
        assert_eq!(file_stem(".hidden"), ".hidden");
    }

    #[test]
    fn encodes_content_disposition_names() {
        assert_eq!(percent_encode("歌曲 A.flac"), "%E6%AD%8C%E6%9B%B2%20A.flac");
        assert_eq!(ascii_fallback("歌曲 A.flac"), "__ A.flac");
        assert_eq!(percent_encode("a-b_c.d~e"), "a-b_c.d~e");
    }

    #[test]
    fn validates_job_ids() {
        assert!(is_valid_job_id("0123456789abcdef0123456789abcdef"));
        assert!(!is_valid_job_id("../../etc"));
        assert!(!is_valid_job_id("0123456789abcdef0123456789abcdeZ"));
    }
}
