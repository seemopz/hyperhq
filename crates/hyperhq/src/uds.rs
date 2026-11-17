//! HTTP/1.1 over Unix sockets: how the front and the company workers talk to each other.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{UnixListener, UnixStream};

/// Refuses a socket path the system cannot bind (too long for `sockaddr_un`): a configuration error.
pub fn check_path_len(path: &Path) -> anyhow::Result<()> {
    // Size of `sockaddr_un.sun_path`, which also holds the closing NUL.
    let limit = if cfg!(target_os = "linux") { 108 } else { 104 };
    let len = path.as_os_str().len();
    if len >= limit {
        bail!(
            "socket path {} is {len} bytes long, the system allows at most {}: use a shorter run_dir",
            path.display(),
            limit - 1
        );
    }
    Ok(())
}

/// Binds `path`, refusing if another process is serving it. A stale socket file is replaced.
pub fn bind_exclusive(path: &Path) -> anyhow::Result<UnixListener> {
    check_path_len(path)?;
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            bail!("{} is in use: another process is already serving it", path.display());
        }
        std::fs::remove_file(path).with_context(|| format!("removing stale socket {}", path.display()))?;
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    // The front (another OS user in production) reaches workers through the shared group.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

#[derive(Clone, Debug)]
pub struct Client {
    path: PathBuf,
}

pub struct Response {
    pub status: StatusCode,
    pub content_type: Option<String>,
    /// Headers the front passes on to the browser (see [`PASSED_HEADERS`]).
    pub passed: Vec<(String, String)>,
    pub body: Bytes,
}

/// Worker response headers the front forwards besides the content type: how a file is shown, and
/// when a 429 may be retried.
pub const PASSED_HEADERS: &[&str] = &["content-disposition", "content-security-policy", "retry-after"];

impl Response {
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> anyhow::Result<T> {
        serde_json::from_slice(&self.body).with_context(|| {
            format!(
                "decoding response ({}): {}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

impl Client {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Client { path: path.into() }
    }

    pub async fn request(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: Bytes,
    ) -> anyhow::Result<Response> {
        let stream = UnixStream::connect(&self.path)
            .await
            .with_context(|| format!("connecting to {}", self.path.display()))?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder().method(method).uri(uri).header("host", "localhost");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = sender.send_request(req.body(Full::new(body))?).await?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let passed = PASSED_HEADERS
            .iter()
            .filter_map(|h| {
                let v = resp.headers().get(*h)?.to_str().ok()?;
                Some(((*h).to_owned(), v.to_owned()))
            })
            .collect();
        let body = resp.into_body().collect().await?.to_bytes();
        Ok(Response {
            status,
            content_type,
            passed,
            body,
        })
    }

    pub async fn get(&self, uri: &str) -> anyhow::Result<Response> {
        self.request(Method::GET, uri, &[], Bytes::new()).await
    }

    pub async fn post_json<T: serde::Serialize>(&self, uri: &str, body: &T) -> anyhow::Result<Response> {
        let body = Bytes::from(serde_json::to_vec(body)?);
        self.request(Method::POST, uri, &[("content-type", "application/json")], body)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_exclusive_refuses_live_socket() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.sock");
        let _live = bind_exclusive(&p).unwrap();
        let err = bind_exclusive(&p).unwrap_err().to_string();
        assert!(err.contains("in use"), "{err}");
    }

    #[test]
    fn bind_exclusive_names_the_limit_for_a_too_long_path() {
        let p = Path::new("/tmp").join("d".repeat(110)).join("w.sock");
        let err = bind_exclusive(&p).unwrap_err().to_string();
        assert!(err.contains("w.sock") && err.contains("at most 10"), "{err}");
        assert!(!p.parent().unwrap().exists(), "nothing is created for a refused path");
    }

    #[tokio::test]
    async fn bind_exclusive_replaces_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.sock");
        drop(bind_exclusive(&p).unwrap());
        assert!(p.exists(), "file stays behind after the listener is dropped");
        assert!(bind_exclusive(&p).is_ok());
    }

    #[tokio::test]
    async fn client_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.sock");
        let listener = bind_exclusive(&p).unwrap();
        let app = axum::Router::new().route("/x", axum::routing::post(|body: String| async move { body }));
        tokio::spawn(async move { axum::serve(listener, app).await });
        let r = Client::new(&p)
            .post_json("/x", &serde_json::json!({"a": 1}))
            .await
            .unwrap();
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(&r.body[..], br#"{"a":1}"#);
    }
}
