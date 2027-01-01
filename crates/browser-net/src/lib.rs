#![forbid(unsafe_code)]
//! Network stack: HTTP/HTTPS/data/file/about fetcher, cookies, two-tier HTTP
//! cache, CSP parsing, downloads and the pre-request ad/tracker blocker hook.

pub mod about;
mod cache;
mod client;
mod config;
pub mod cookies;
mod cors;
pub mod csp;
mod data_url;
mod decompress;
pub mod download;
mod error;
pub mod file_loader;
mod request;
mod stream;
mod transport;
mod util;
mod xfo;

#[cfg(test)]
mod tests;

pub use about::{AboutContext, about_page};
pub use cache::CacheStats;
pub use client::NetClient;
pub use config::{
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_DISK_CACHE_BYTES, DEFAULT_MAX_DECOMPRESSED_BYTES,
    DEFAULT_MAX_REDIRECTS, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_MEMORY_CACHE_BYTES,
    DEFAULT_REQUEST_TIMEOUT_MS, NetConfig,
};
pub use cookies::{Cookie, CookieJar, SameSite};
pub use cors::{CorsMode, CorsRequest, CredentialsMode};
pub use csp::{CspPolicy, CspSource};
pub use download::{
    DownloadEvent, DownloadId, DownloadManager, DownloadState, DownloadStatusSnapshot,
    sanitize_filename, unique_path,
};
pub use error::NetError;
pub use request::{CancellationToken, FetchRequest, HttpMethod, RedirectMode, ResourceResponse};
pub use stream::{NetStreamEvent, StreamControl, StreamHeaders};
pub use xfo::{XFrameOptions, x_frame_options_allows};
