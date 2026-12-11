//! WebDAV 云端实现：把 WebDAV 服务器（坚果云 / Nextcloud / 群晖等）适配成
//! `object_store::ObjectStore`，与 S3 共用同一套备份 / 增量同步协议层。
//!
//! 协议面收敛在 PUT / GET / HEAD / DELETE / PROPFIND（Depth 1）/ MKCOL 六个
//! 动词；按 DAV 命名空间解析 PROPFIND 的 multistatus XML。
//!
//! 鉴权：HTTP Basic（应用密码）；传输安全依赖 HTTPS 端点。

use std::fmt::Debug;
use std::ops::Range;

use base64::Engine;
use chrono::{DateTime, TimeZone, Utc};
use futures::stream::{self, BoxStream};
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path as StorePath;
use object_store::{
    CopyOptions, GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};
use reqwest::Method;
use reqwest::Url;
use roxmltree::{Document, Node};

/// WebDAV 客户端：端点 + Basic 凭据 + 服务端根路径（用于把 PROPFIND 返回的
/// 绝对 href 折算回对象 key）。
#[derive(Clone)]
pub struct WebDavStore {
    client: reqwest::Client,
    base: Url,
    authorization: String,
    /// 端点 URL 的 Path 部分（以 / 结尾），href 去前缀用。
    base_path: String,
}

impl WebDavStore {
    /// 构造客户端；`endpoint` 形如 `https://dav.jianguoyun.com/dav/`，
    /// `prefix` 为对象键子目录（如 `ecopaste/`，可为空）。
    pub fn new(endpoint: &str, username: &str, password: &str, prefix: &str) -> Result<Self> {
        // 端点是目录 URL：保证尾斜杠，否则相对路径 join 会替换最后一段路径。
        let trimmed = endpoint.trim();
        let normalized = if trimmed.ends_with('/') {
            trimmed.to_owned()
        } else {
            format!("{trimmed}/")
        };
        let mut base = Url::parse(&normalized).map_err(url_err)?;
        let prefix = prefix.trim().trim_matches('/');
        if !prefix.is_empty() {
            base = base.join(&format!("{prefix}/")).map_err(url_err)?;
        }

        let authorization = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"))
        );
        let mut base_path = base.path().trim_end_matches('/').to_owned();
        base_path.push('/');

        Ok(Self {
            authorization,
            base,
            base_path,
            client: reqwest::Client::new(),
        })
    }

    /// 对象 key → 完整 URL。
    fn object_url(&self, location: &StorePath) -> Result<Url> {
        self.base.join(location.as_ref()).map_err(url_err)
    }

    /// PROPFIND 返回的绝对 href → 对象 key（去端点路径前缀并解码百分号）。
    fn href_to_key(&self, href: &str) -> Option<String> {
        let url = self.base.join(href).ok()?;
        if url.origin() != self.base.origin() {
            return None;
        }
        let relative = url.path().strip_prefix(&self.base_path)?;
        let decoded = percent_decode(relative)?;
        if decoded.is_empty() {
            return None;
        }

        Some(decoded)
    }

    /// 发送带鉴权的请求；404 统一转 `Error::NotFound`。
    async fn request(
        &self,
        method: Method,
        url: &Url,
        body: Option<reqwest::Body>,
        create_only: bool,
    ) -> Result<reqwest::Response> {
        let mut request = self
            .client
            .request(method, url.clone())
            .header("Authorization", &self.authorization);
        if let Some(body) = body {
            request = request.body(body);
        }
        if create_only {
            request = request.header(reqwest::header::IF_NONE_MATCH, "*");
        }

        let response = request.send().await.map_err(generic_err)?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(object_store::Error::NotFound {
                path: url.path().to_owned(),
                source: "404".into(),
            });
        }

        Ok(response)
    }

    /// 逐级 MKCOL 确保父目录存在；405（已存在）视为成功。
    async fn ensure_parent_dirs(&self, location: &StorePath) -> Result<()> {
        let key = location.as_ref();
        let segments: Vec<&str> = key.split('/').collect();
        let mut current = self.base.clone();

        for segment in segments.iter().take(segments.len().saturating_sub(1)) {
            current = current.join(&format!("{segment}/")).map_err(url_err)?;
            let response = self
                .client
                .request(mkcol_method(), current.clone())
                .header("Authorization", &self.authorization)
                .send()
                .await
                .map_err(generic_err)?;

            if !response.status().is_success() && response.status().as_u16() != 405 {
                return Err(object_store::Error::Generic {
                    store: "WebDAV",
                    source: format!("MKCOL {}: {}", current, response.status()).into(),
                });
            }
        }

        Ok(())
    }

    /// PROPFIND Depth 1：列出 `dir_url` 下的兄弟项（含自身条目，调用方过滤）。
    async fn propfind(&self, dir_url: &Url) -> Result<Vec<PropfindEntry>> {
        let response = self
            .client
            .request(propfind_method(), dir_url.clone())
            .header("Authorization", &self.authorization)
            .header("Depth", "1")
            .header("Content-Type", "application/xml")
            .body(PROPFIND_BODY)
            .send()
            .await
            .map_err(generic_err)?;

        if !response.status().is_success() {
            // 目录不存在 → NotFound：list 层据此对齐 S3 的空列表语义。
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(object_store::Error::NotFound {
                    path: dir_url.path().to_owned(),
                    source: "404".into(),
                });
            }

            return Err(object_store::Error::Generic {
                store: "WebDAV",
                source: format!("PROPFIND {}: {}", dir_url, response.status()).into(),
            });
        }

        let body = response.text().await.map_err(generic_err)?;

        parse_propfind(&body)
    }

    /// 删除单个对象，已不存在时视为成功，便于同步重试。
    async fn delete_object(&self, location: &StorePath) -> Result<()> {
        let url = self.object_url(location)?;
        let response = match self.request(Method::DELETE, &url, None, false).await {
            Ok(response) => response,
            Err(object_store::Error::NotFound { .. }) => return Ok(()),
            Err(err) => return Err(err),
        };

        if !response.status().is_success() {
            return Err(object_store::Error::Generic {
                store: "WebDAV",
                source: format!("DELETE {}: {}", url, response.status()).into(),
            });
        }

        Ok(())
    }

    /// 由 PROPFIND 条目构造对象元数据；目录条目跳过。
    fn entry_to_meta(entry: PropfindEntry, location: StorePath) -> ObjectMeta {
        ObjectMeta {
            e_tag: None,
            last_modified: entry.last_modified.unwrap_or_else(epoch),
            location,
            size: entry.size,
            version: None,
        }
    }

    /// prefix → PROPFIND 目标 URL。
    fn prefix_url(&self, prefix: Option<&StorePath>) -> Result<Url> {
        match prefix
            .map(StorePath::as_ref)
            .filter(|path| !path.is_empty())
        {
            Some(path) => self.base.join(&format!("{path}/")).map_err(url_err),
            None => Ok(self.base.clone()),
        }
    }
}

/// PROPFIND 请求体的最小集：href / 大小 / 修改时间 / 资源类型。
const PROPFIND_BODY: &str = r#"<?xml version="1.0"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;

fn propfind_method() -> Method {
    Method::from_bytes(b"PROPFIND").expect("valid method token")
}

fn mkcol_method() -> Method {
    Method::from_bytes(b"MKCOL").expect("valid method token")
}

fn generic_err(err: impl std::fmt::Display) -> object_store::Error {
    object_store::Error::Generic {
        store: "WebDAV",
        source: err.to_string().into(),
    }
}

fn url_err(err: url::ParseError) -> object_store::Error {
    generic_err(format!("invalid url: {err}"))
}

fn epoch() -> DateTime<Utc> {
    Utc.timestamp_opt(0, 0).single().unwrap_or_default()
}

/// PROPFIND multistatus 里的一个条目。
#[derive(Debug, PartialEq, Eq)]
struct PropfindEntry {
    href: String,
    is_collection: bool,
    size: u64,
    last_modified: Option<DateTime<Utc>>,
}

/// 按 DAV 命名空间识别资源，兼容旧服务返回的不带命名空间的元素。
fn parse_propfind(raw: &str) -> Result<Vec<PropfindEntry>> {
    let document =
        Document::parse(raw).map_err(|err| generic_err(format!("PROPFIND XML: {err}")))?;
    let root = document.root_element();
    if !is_dav_element(root, "multistatus") {
        return Err(generic_err("PROPFIND XML: expected DAV multistatus"));
    }

    Ok(root
        .children()
        .filter(|&node| is_dav_element(node, "response") && dav_status_ok(node))
        .filter_map(|response| {
            let href = dav_child(response, "href")?.text()?.trim();
            if href.is_empty() {
                return None;
            }

            let property = |name| {
                response
                    .children()
                    .filter(|&node| is_dav_element(node, "propstat") && dav_status_ok(node))
                    .filter_map(|node| dav_child(node, "prop"))
                    .find_map(|node| dav_child(node, name))
                    .or_else(|| dav_child(response, name))
            };
            Some(PropfindEntry {
                href: href.to_owned(),
                is_collection: property("resourcetype")
                    .is_some_and(|node| dav_child(node, "collection").is_some()),
                size: property("getcontentlength")
                    .and_then(|node| node.text()?.trim().parse().ok())
                    .unwrap_or(0),
                last_modified: property("getlastmodified")
                    .and_then(|node| parse_http_date(node.text()?.trim())),
            })
        })
        .collect())
}

fn is_dav_element(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && matches!(node.tag_name().namespace(), None | Some("DAV:"))
}

fn dav_child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|&child| is_dav_element(child, name))
}

/// PROPFIND 允许把不存在的属性放在单独的 404 propstat 中。
fn dav_status_ok(node: Node<'_, '_>) -> bool {
    let Some(status) = dav_child(node, "status") else {
        return true;
    };

    status
        .text()
        .and_then(|text| text.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code))
}

/// 解析 HTTP 日期（RFC 1123：`Sun, 06 Nov 1994 08:49:37 GMT`）。
fn parse_http_date(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

/// 百分号解码（WebDAV href 对中文文件名 / 空格做 URL 编码）；孤立 `%` 容错保留。
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&raw[index + 1..index + 3], 16) {
                out.push(value);
                index += 3;

                continue;
            }
        }

        out.push(bytes[index]);
        index += 1;
    }

    String::from_utf8(out).ok()
}

// ── object_store::ObjectStore 实现 ─────────────────────────────────────────

impl Debug for WebDavStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavStore")
            .field("base", &self.base)
            .finish()
    }
}

impl std::fmt::Display for WebDavStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WebDavStore({})", self.base)
    }
}

const NOT_IMPLEMENTED_MULTIPART: &str = "WebDAV 不支持分片上传（备份文件走单请求 PUT）";

#[async_trait::async_trait]
impl ObjectStore for WebDavStore {
    async fn put_opts(
        &self,
        location: &StorePath,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        let create_only = match opts.mode {
            PutMode::Create => true,
            PutMode::Overwrite => false,
            PutMode::Update(_) => {
                return Err(object_store::Error::NotImplemented {
                    operation: "put_opts with PutMode::Update".into(),
                    implementer: "WebDAV".into(),
                });
            }
        };
        let url = self.object_url(location)?;
        self.ensure_parent_dirs(location).await?;

        // 定长 body（Content-Length）：部分 WebDAV 服务（坚果云 / 入门 NAS 固件）
        // 对 chunked PUT 支持不佳；PutPayload 常驻内存，整包拼接代价可接受。
        let mut body = Vec::with_capacity(payload.content_length());
        for chunk in payload.iter() {
            body.extend_from_slice(chunk);
        }
        let response = self
            .request(Method::PUT, &url, Some(body.into()), create_only)
            .await?;

        if create_only && response.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Err(object_store::Error::AlreadyExists {
                path: location.to_string(),
                source: "WebDAV PUT If-None-Match: 412".into(),
            });
        }

        if !response.status().is_success() {
            return Err(object_store::Error::Generic {
                store: "WebDAV",
                source: format!("PUT {}: {}", url, response.status()).into(),
            });
        }

        return Ok(PutResult {
            extensions: Default::default(),
            e_tag: response
                .headers()
                .get("etag")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
            version: None,
        });
    }

    async fn put_multipart_opts(
        &self,
        _location: &StorePath,
        _opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        return Err(object_store::Error::NotSupported {
            source: NOT_IMPLEMENTED_MULTIPART.into(),
        });
    }

    async fn get_opts(&self, location: &StorePath, options: GetOptions) -> Result<GetResult> {
        let url = self.object_url(location)?;
        let method = if options.head {
            Method::HEAD
        } else {
            Method::GET
        };
        let response = self.request(method, &url, None, false).await?;

        if !response.status().is_success() {
            return Err(object_store::Error::Generic {
                store: "WebDAV",
                source: format!("GET {}: {}", url, response.status()).into(),
            });
        }

        let size = response
            .headers()
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = response
            .headers()
            .get("last-modified")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_http_date)
            .unwrap_or_else(epoch);
        let meta = ObjectMeta {
            e_tag: None,
            last_modified,
            location: location.clone(),
            size,
            version: None,
        };

        if options.head {
            return Ok(GetResult {
                extensions: Default::default(),
                attributes: Default::default(),
                meta,
                payload: GetResultPayload::Stream(futures::stream::empty().boxed()),
                range: Range { start: 0, end: 0 },
            });
        }

        let stream = response
            .bytes_stream()
            .map(|chunk| chunk.map_err(generic_err));

        return Ok(GetResult {
            extensions: Default::default(),
            attributes: Default::default(),
            meta,
            payload: GetResultPayload::Stream(stream.boxed()),
            range: Range {
                start: 0,
                end: size,
            },
        });
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<StorePath>>,
    ) -> BoxStream<'static, Result<StorePath>> {
        const CONCURRENT_DELETES: usize = 10;
        let store = self.clone();
        locations
            .map(move |location| {
                let store = store.clone();
                async move {
                    let location = location?;
                    store.delete_object(&location).await?;

                    Ok(location)
                }
            })
            .buffered(CONCURRENT_DELETES)
            .boxed()
    }

    fn list(&self, prefix: Option<&StorePath>) -> BoxStream<'static, Result<ObjectMeta>> {
        let paths = vec![prefix.cloned().unwrap_or_default()];
        // 部分 WebDAV 禁用 Depth: infinity，用 Depth: 1 逐层遍历来兑现 ObjectStore 的递归语义。
        stream::try_unfold((self.clone(), paths), |(store, mut paths)| async move {
            let Some(path) = paths.pop() else {
                return Ok::<_, object_store::Error>(None);
            };
            let listing = store.list_with_delimiter(Some(&path)).await?;
            paths.extend(listing.common_prefixes);
            let objects = stream::iter(listing.objects.into_iter().map(Ok));
            Ok(Some((objects, (store, paths))))
        })
        .try_flatten()
        .boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&StorePath>) -> Result<ListResult> {
        let dir_url = self.prefix_url(prefix)?;
        // S3 语义对齐：目录不存在 → 空 listing。
        let entries = match self.propfind(&dir_url).await {
            Ok(entries) => entries,
            Err(object_store::Error::NotFound { .. }) => Vec::new(),
            Err(err) => return Err(err),
        };

        let mut objects = Vec::new();
        let mut common_prefixes = Vec::new();
        let root = StorePath::default();
        let parent = prefix.unwrap_or(&root);

        for entry in entries {
            let Some(key) = self.href_to_key(&entry.href) else {
                continue;
            };
            let location = StorePath::from(key);
            if !location
                .prefix_match(parent)
                .is_some_and(|mut parts| parts.next().is_some() && parts.next().is_none())
            {
                continue;
            }
            if entry.is_collection {
                common_prefixes.push(location);
            } else {
                objects.push(Self::entry_to_meta(entry, location));
            }
        }
        common_prefixes.sort_unstable();
        common_prefixes.dedup();

        return Ok(ListResult {
            extensions: Default::default(),
            common_prefixes,
            objects,
        });
    }

    async fn copy_opts(
        &self,
        _from: &StorePath,
        _to: &StorePath,
        _options: CopyOptions,
    ) -> Result<()> {
        // 备份 / 同步链路只用 put/get/list/delete，COPY 不实现。
        return Err(object_store::Error::NotSupported {
            source: "WebDAV 拷贝未实现".into(),
        });
    }
}

/// 用 WebDAV 配置构造 object_store 客户端（供 s3::build_client 分支调用）。
/// prefix 由调用方在对象操作时拼进 key（与 S3 的 object_store 语义一致），
/// 这里只建到端点根。
pub fn build_client(
    url: &str,
    username: &str,
    password: &str,
) -> Result<std::sync::Arc<dyn ObjectStore>> {
    let store = WebDavStore::new(url, username, password, "")?;

    Ok(std::sync::Arc::new(store))
}

#[cfg(test)]
pub(super) mod test_server {
    use std::collections::{HashMap, HashSet};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use std::thread::JoinHandle;
    use std::time::Duration;

    /// Minimal Depth: 1 WebDAV server, including conditional PUT and parent requirements.
    pub struct TestServer {
        address: SocketAddr,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl TestServer {
        pub fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let signal = stop.clone();
            let worker = std::thread::spawn(move || {
                let mut directories = HashSet::from(["/dav".to_owned()]);
                let mut files = HashMap::new();
                for stream in listener.incoming() {
                    if signal.load(Ordering::Relaxed) {
                        break;
                    }
                    handle_request(stream.unwrap(), &mut directories, &mut files);
                }
            });
            Self {
                address,
                stop,
                worker: Some(worker),
            }
        }

        pub fn endpoint(&self) -> String {
            format!("http://{}/dav/", self.address)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = TcpStream::connect(self.address);
            if let Some(worker) = self.worker.take() {
                if !std::thread::panicking() {
                    worker.join().unwrap();
                }
            }
        }
    }

    fn handle_request(
        mut stream: TcpStream,
        directories: &mut HashSet<String>,
        files: &mut HashMap<String, Vec<u8>>,
    ) {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut request = request_line.split_whitespace();
        let method = request.next().unwrap();
        let path = request.next().unwrap().trim_end_matches('/');
        let mut length = 0;
        let mut create_only = false;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let Some((name, value)) = header.split_once(':') else {
                break;
            };
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
            if name.eq_ignore_ascii_case("if-none-match") {
                create_only = value.trim() == "*";
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();

        let parent = path.rsplit_once('/').unwrap().0;
        let mut response = Vec::new();
        let status = match method {
            "MKCOL" if directories.contains(path) => "405 Method Not Allowed",
            "MKCOL" if directories.contains(parent) => {
                directories.insert(path.to_owned());
                "201 Created"
            }
            "PUT" if directories.contains(parent) && create_only && files.contains_key(path) => {
                "412 Precondition Failed"
            }
            "PUT" if directories.contains(parent) => {
                files.insert(path.to_owned(), body);
                "201 Created"
            }
            "MKCOL" | "PUT" => "409 Conflict",
            "GET" | "HEAD" if files.contains_key(path) => {
                response = files[path].clone();
                "200 OK"
            }
            "DELETE" if files.remove(path).is_some() => "204 No Content",
            "PROPFIND" if directories.contains(path) => {
                response.extend(b"<d:multistatus xmlns:d=\"DAV:\">");
                for directory in directories.iter() {
                    if directory == path || directory.rsplit_once('/').unwrap().0 == path {
                        write!(response, "<d:response><d:href>{directory}/</d:href><d:resourcetype><d:collection/></d:resourcetype></d:response>").unwrap();
                    }
                }
                for (key, value) in files {
                    if key.rsplit_once('/').unwrap().0 == path {
                        write!(response, "<d:response><d:href>{key}</d:href><d:getcontentlength>{}</d:getcontentlength></d:response>", value.len()).unwrap();
                    }
                }
                response.extend(b"</d:multistatus>");
                "207 Multi-Status"
            }
            _ => "404 Not Found",
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.len()
        )
        .unwrap();
        if method != "HEAD" {
            stream.write_all(&response).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 坚果云风格的 multistatus：命名空间前缀 d:、目录 + 两个文件（含中文与空格编码）。
    #[test]
    fn parse_propfind_extracts_href_size_and_collection() {
        let body = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/ecopaste/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/ecopaste/backup%20one.ecopastebak</d:href>
    <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>1024</d:getcontentlength><d:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT</d:getlastmodified></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/ecopaste/%E5%A4%87%E4%BB%BD.ecopastebak</d:href>
    <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>2048</d:getcontentlength></d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;

        let entries = parse_propfind(body).unwrap();

        assert_eq!(entries.len(), 3);
        assert!(entries[0].is_collection);
        assert_eq!(entries[1].size, 1024);
        assert!(entries[1].last_modified.is_some());
        assert_eq!(entries[2].size, 2048);
    }

    /// 无前缀（裸 tag）命名空间的 multistatus 同样可解析。
    #[test]
    fn parse_propfind_supports_bare_tags() {
        let body = "<multistatus><response><href>/dav/a.bin</href>\
<propstat><prop><getcontentlength>7</getcontentlength></prop></propstat></response></multistatus>";

        let entries = parse_propfind(body).unwrap();

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].size, 7);
        assert!(!entries[0].is_collection);
    }

    #[test]
    fn parse_propfind_resolves_namespaces_and_successful_properties() {
        let body = r#"<ns0:multistatus xmlns:ns0="DAV:" xmlns:custom="urn:extension">
  <custom:response><ns0:href>/dav/ignored/</ns0:href></custom:response>
  <ns0:response>
    <ns0:href>/dav/sync/</ns0:href>
    <ns0:propstat xmlns="DAV:">
      <prop><resourcetype><collection /></resourcetype></prop>
      <status>HTTP/1.1 200 OK</status>
    </ns0:propstat>
  </ns0:response>
  <ns0:response>
    <ns0:href>/dav/a&amp;b.bin</ns0:href>
    <ns0:propstat>
      <ns0:prop><ns0:getcontentlength/></ns0:prop>
      <ns0:status>HTTP/1.1 404 Not Found</ns0:status>
    </ns0:propstat>
    <ns0:propstat>
      <ns0:prop><ns0:getcontentlength>7</ns0:getcontentlength></ns0:prop>
      <ns0:status>HTTP/1.1 200 OK</ns0:status>
    </ns0:propstat>
  </ns0:response>
</ns0:multistatus>"#;

        let entries = parse_propfind(body).unwrap();

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].href, "/dav/sync/");
        assert!(entries[0].is_collection);
        assert_eq!(entries[1].href, "/dav/a&b.bin");
        assert_eq!(entries[1].size, 7);
    }

    #[test]
    fn parse_propfind_rejects_non_dav_and_incomplete_responses() {
        assert!(parse_propfind("<html><body>Login</body></html>").is_err());
        assert!(parse_propfind("<multistatus xmlns='urn:other'/>").is_err());
        assert!(parse_propfind("<multistatus xmlns='DAV:'><response>").is_err());
        assert!(
            parse_propfind("<!DOCTYPE multistatus [<!ENTITY x 'data'>]><multistatus/>").is_err()
        );
        assert!(parse_propfind("<multistatus xmlns='DAV:'/>")
            .unwrap()
            .is_empty());
    }

    /// href 百分号解码：空格与中文还原，孤立 % 容错保留。
    #[test]
    fn percent_decode_handles_space_cjk_and_stray_percent() {
        assert_eq!(
            percent_decode("backup%20one.ecopastebak").as_deref(),
            Some("backup one.ecopastebak")
        );
        assert_eq!(
            percent_decode("%E5%A4%87%E4%BB%BD.ecopastebak").as_deref(),
            Some("备份.ecopastebak")
        );
        assert_eq!(percent_decode("100%.bin").as_deref(), Some("100%.bin"));
    }

    /// 端点 + 前缀拼接与 href 折算：中文对象名往返一致。
    #[test]
    fn href_roundtrip_from_endpoint_prefix() {
        let store =
            WebDavStore::new("https://dav.example.com/dav/", "user", "pass", "ecopaste").unwrap();

        assert_eq!(store.base.as_str(), "https://dav.example.com/dav/ecopaste/");
        let key = store
            .href_to_key("/dav/ecopaste/%E5%A4%87%E4%BB%BD.ecopastebak")
            .unwrap();

        assert_eq!(key, "备份.ecopastebak");
    }
}
