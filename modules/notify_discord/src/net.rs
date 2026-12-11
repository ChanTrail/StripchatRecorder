//! 网络连接层 / Network connection layer
//!
//! 负责解析 Webhook URL，并建立到目标主机的 TCP 连接（可经 HTTP/SOCKS5 代理隧道）。
//! 本文件只做装配：声明子模块并对外导出入口函数。
//!
//! Parses the webhook URL and establishes the TCP connection to the target host
//! (optionally through an HTTP/SOCKS5 proxy tunnel). This file only assembles:
//! it declares the submodules and re-exports their entry points.
//!
//! 子模块划分 / Submodule layout:
//! - `url`：Webhook URL 解析为 (host, port, path) / Parse the webhook URL into (host, port, path)
//! - `proxy`：HTTP CONNECT 与 SOCKS5 隧道握手 / HTTP CONNECT and SOCKS5 tunnel handshakes
//! - `tcp`：建立直连或代理 TCP 连接（小发送缓冲区） / Direct or proxied TCP connect (small send buffer)

mod proxy;
mod tcp;
mod url;

pub(crate) use tcp::tcp_connect;
pub(crate) use url::parse_url;
