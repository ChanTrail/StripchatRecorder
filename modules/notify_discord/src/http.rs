//! 原始 HTTP/1.1 读写 / Raw HTTP/1.1 I/O
//!
//! 在 TCP/TLS 流上直接写出 multipart 请求（带真实进度上报）并读取 HTTP 响应。
//! 本文件只做装配：声明子模块并对外导出入口函数。
//!
//! Writes the multipart request directly onto the TCP/TLS stream (with real progress
//! reporting) and reads the HTTP response. This file only assembles: it declares the
//! submodules and re-exports their entry points.
//!
//! 子模块划分 / Submodule layout:
//! - `multipart`：分块写出 multipart 请求并上报 `PROGRESS:` / `STATUS:` / Chunked multipart write with `PROGRESS:` / `STATUS:` reporting
//! - `response`：读取响应头与 body（Content-Length / chunked） / Read response headers and body (Content-Length / chunked)

mod multipart;
mod response;

pub(crate) use multipart::write_multipart_with_progress;
pub(crate) use response::read_http_response;
