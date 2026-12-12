use std::{
    fmt,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use reqwest::Url;
use rustix::fs::{Mode, OFlags, open};

const MAX_FILE_BYTES: u64 = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 1 << 20;

/// A FIFO in place of a state file or token must not block startup or consume a worker.
pub fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds {limit} bytes"),
        ));
    }
    Ok(bytes)
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Timeout,
    Http(u16),
    RateLimited(Duration),
    Message(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => formatter.write_str("timeout"),
            Self::Http(status) => write!(formatter, "HTTP {status}"),
            Self::RateLimited(delay) if delay.is_zero() => formatter.write_str("HTTP 429"),
            Self::RateLimited(delay) => write!(
                formatter,
                "HTTP 429; server cooldown {} seconds",
                delay.as_secs()
            ),
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<reqwest::Error> for TransportError {
    fn from(error: reqwest::Error) -> Self {
        Self::Message(error.without_url().to_string())
    }
}

impl From<io::Error> for TransportError {
    fn from(error: io::Error) -> Self {
        Self::Message(error.to_string())
    }
}

#[derive(Debug)]
pub struct ProbeIo {
    client: reqwest::Client,
}

impl ProbeIo {
    pub fn new() -> Result<Arc<Self>, TransportError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("empty-status/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Arc::new(Self { client }))
    }

    pub async fn read(&self, path: impl AsRef<Path>) -> Result<Vec<u8>, TransportError> {
        let path = path.as_ref().to_owned();
        self.blocking(move || read_bounded(&path, MAX_FILE_BYTES))
            .await?
            .map_err(Into::into)
    }

    pub async fn read_link(&self, path: impl AsRef<Path>) -> Result<PathBuf, TransportError> {
        let path = path.as_ref().to_owned();
        self.blocking(move || std::fs::read_link(path))
            .await?
            .map_err(Into::into)
    }

    pub async fn get(&self, url: Url) -> Result<Vec<u8>, TransportError> {
        self.execute(self.client.get(url)).await
    }

    pub async fn get_bearer(&self, url: Url, token: &str) -> Result<Vec<u8>, TransportError> {
        self.execute(self.client.get(url).bearer_auth(token)).await
    }

    async fn execute(&self, request: reqwest::RequestBuilder) -> Result<Vec<u8>, TransportError> {
        let mut response = request.send().await.map_err(TransportError::from)?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let delay = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| {
                    value
                        .parse::<u64>()
                        .ok()
                        .map(Duration::from_secs)
                        .or_else(|| {
                            let at = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
                            Duration::try_from(jiff::Timestamp::now().duration_until(at)).ok()
                        })
                })
                .unwrap_or(Duration::ZERO);
            return Err(TransportError::RateLimited(delay));
        }
        if !status.is_success() {
            return Err(TransportError::Http(status.as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err(TransportError::Message(
                    "HTTP response exceeds 1 MiB".to_owned(),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    pub async fn blocking<F, T>(&self, operation: F) -> Result<T, TransportError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let task = tokio::task::spawn_blocking(operation);
        // A timed-out probe must not leave queued work behind a saturated pool.
        // Work already running cannot be cancelled, but the pool bounds it.
        let _abort = AbortOnDrop(task.abort_handle());
        task.await
            .map_err(|error| TransportError::Message(format!("blocking probe failed: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use super::ProbeIo;

    #[test]
    fn timed_out_queued_io_is_cancelled_before_the_pool_recovers() -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()?;
        let (release, held) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let blocker = runtime.spawn_blocking(move || {
            ready.send(())?;
            let _ = held.recv();
            Ok::<_, mpsc::SendError<()>>(())
        });
        started.recv()?;
        let ran = Arc::new(AtomicBool::new(false));
        let queued = Arc::clone(&ran);
        runtime.block_on(async move {
            let io = ProbeIo::new()?;
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(10),
                    io.blocking(move || queued.store(true, Ordering::SeqCst)),
                )
                .await
                .is_err()
            );
            // Dropping a raw JoinHandle would still execute the obsolete read
            // after this release, accumulating work across repeated timeouts.
            release.send(())?;
            blocker.await??;
            io.blocking(|| ()).await?;
            assert!(!ran.load(Ordering::SeqCst));
            Ok(())
        })
    }
}
