//! HTTP for the updater through Windows' own client (Windows.Web.Http: the user's proxy settings, Windows' TLS),
//! with the headers GitHub's REST API asks for and no caching (a stale "latest release" would hide an update).

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Foundation::Uri;
use windows::Storage::Streams::{Buffer, DataReader, InputStreamOptions};
use windows::Web::Http::Filters::{HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior};
use windows::Web::Http::{HttpClient as WinHttpClient, HttpCompletionOption, HttpStatusCode};
use windows_core::HSTRING;
use windows_future::{AsyncOperationWithProgressCompletedHandler, AsyncStatus, IAsyncOperationWithProgress};

use super::github::{HttpClient, UpdateError, Version, is_https_url};

const BUFFER_SIZE: u32 = 81920;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_GET_BYTES: u64 = 4 * 1024 * 1024;
const MAX_STREAM_BYTES: u64 = 512 * 1024 * 1024;

pub struct WindowsHttp {
    client: WinHttpClient,
}

fn http_error(error: windows_core::Error) -> UpdateError {
    UpdateError::Http(error.message())
}

fn join_timeout<T, P>(op: IAsyncOperationWithProgress<T, P>, timeout: Duration) -> Result<T, UpdateError>
where
    T: windows_core::RuntimeType + 'static,
    P: windows_core::RuntimeType + 'static,
{
    if op.Status().map_err(http_error)? == AsyncStatus::Started {
        if timeout.is_zero() {
            let _ = op.Cancel();
            return Err(UpdateError::Http("The request timed out.".into()));
        }
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let done = Arc::clone(&signal);
        let handler = AsyncOperationWithProgressCompletedHandler::new(move |_, _| {
            let (lock, cvar) = &*done;
            if let Ok(mut finished) = lock.lock() {
                *finished = true;
                cvar.notify_one();
            }
            Ok(())
        });
        op.SetCompleted(&handler).map_err(http_error)?;
        let (lock, cvar) = &*signal;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cvar
            .wait_timeout_while(guard, timeout, |finished| !*finished)
            .unwrap_or_else(|e| e.into_inner());
        if !*guard {
            let _ = op.Cancel();
            return Err(UpdateError::Http("The request timed out.".into()));
        }
    }
    op.GetResults().map_err(http_error)
}

impl WindowsHttp {
    pub fn new() -> Result<Self, UpdateError> {
        let filter = HttpBaseProtocolFilter::new().map_err(http_error)?;
        let cache = filter.CacheControl().map_err(http_error)?;
        cache
            .SetReadBehavior(HttpCacheReadBehavior::NoCache)
            .map_err(http_error)?;
        cache
            .SetWriteBehavior(HttpCacheWriteBehavior::NoCache)
            .map_err(http_error)?;
        let client = WinHttpClient::Create(&filter).map_err(http_error)?;
        let headers = client.DefaultRequestHeaders().map_err(http_error)?;
        // GitHub's REST API requires a User-Agent; pin the API version it answers with.
        headers
            .UserAgent()
            .and_then(|agent| agent.TryParseAdd(&HSTRING::from(format!("OpenSense/{}", Version::current()))))
            .map_err(http_error)?;
        headers
            .Accept()
            .and_then(|accept| accept.TryParseAdd(&HSTRING::from("application/vnd.github+json")))
            .map_err(http_error)?;
        headers
            .TryAppendWithoutValidation(&HSTRING::from("X-GitHub-Api-Version"), &HSTRING::from("2022-11-28"))
            .map_err(http_error)?;
        Ok(Self { client })
    }

    fn send(
        &self,
        url: &str,
        headers_only: bool,
        timeout: Duration,
    ) -> Result<Option<windows::Web::Http::HttpResponseMessage>, UpdateError> {
        if !is_https_url(url) {
            return Err(UpdateError::Http("Refusing non-HTTPS update URL.".into()));
        }
        let uri = Uri::CreateUri(&HSTRING::from(url)).map_err(http_error)?;
        let scheme = uri.SchemeName().map_err(http_error)?;
        if !scheme.to_string_lossy().eq_ignore_ascii_case("https") {
            return Err(UpdateError::Http("Refusing non-HTTPS update URL.".into()));
        }
        let option = if headers_only {
            HttpCompletionOption::ResponseHeadersRead
        } else {
            HttpCompletionOption::ResponseContentRead
        };
        let op = self.client.GetWithOptionAsync(&uri, option).map_err(http_error)?;
        let response = join_timeout(op, timeout)?;
        let status = response.StatusCode().map_err(http_error)?;
        if status == HttpStatusCode::NotFound {
            return Ok(None);
        }
        if !response.IsSuccessStatusCode().map_err(http_error)? {
            let reason = response.ReasonPhrase().map(|r| r.to_string_lossy()).unwrap_or_default();
            return Err(UpdateError::Http(format!(
                "Response status code does not indicate success: {} ({reason}).",
                status.0
            )));
        }
        Ok(Some(response))
    }
}

// SAFETY: WinRT's HttpClient is agile (usable from any thread).
unsafe impl Send for WindowsHttp {}
// SAFETY: as above.
unsafe impl Sync for WindowsHttp {}

impl HttpClient for WindowsHttp {
    fn get(&self, url: &str) -> Result<Option<Vec<u8>>, UpdateError> {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let Some(response) = self.send(url, true, remaining())? else {
            return Ok(None);
        };
        let content = response.Content().map_err(http_error)?;
        let announced = content
            .Headers()
            .and_then(|h| h.ContentLength())
            .ok()
            .and_then(|l| l.Value().ok());
        if announced.is_some_and(|n| n > MAX_GET_BYTES) {
            return Err(UpdateError::Http(format!(
                "Response exceeds maximum size ({MAX_GET_BYTES} bytes)."
            )));
        }
        let stream_op = content.ReadAsInputStreamAsync().map_err(http_error)?;
        let stream = join_timeout(stream_op, remaining())?;
        let buffer = Buffer::Create(BUFFER_SIZE).map_err(http_error)?;
        let mut scratch = vec![0u8; BUFFER_SIZE as usize];
        let mut bytes = Vec::with_capacity(announced.unwrap_or(0).min(MAX_GET_BYTES) as usize);
        loop {
            let read_op = stream
                .ReadAsync(&buffer, BUFFER_SIZE, InputStreamOptions::Partial)
                .map_err(http_error)?;
            let read = join_timeout(read_op, remaining())?;
            let count = read.Length().map_err(http_error)? as usize;
            if count == 0 {
                return Ok(Some(bytes));
            }
            if (bytes.len() as u64).saturating_add(count as u64) > MAX_GET_BYTES {
                return Err(UpdateError::Http(format!(
                    "Response exceeds maximum size ({MAX_GET_BYTES} bytes)."
                )));
            }
            DataReader::FromBuffer(&read)
                .and_then(|reader| reader.ReadBytes(&mut scratch[..count]))
                .map_err(http_error)?;
            bytes.extend_from_slice(&scratch[..count]);
        }
    }

    fn stream(
        &self,
        url: &str,
        length: &mut dyn FnMut(Option<u64>),
        chunk: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<(), UpdateError> {
        let response = self
            .send(url, true, REQUEST_TIMEOUT)?
            .ok_or_else(|| UpdateError::Http(format!("{url}: 404 Not Found")))?;
        let content = response.Content().map_err(http_error)?;
        let announced = content
            .Headers()
            .and_then(|h| h.ContentLength())
            .ok()
            .and_then(|l| l.Value().ok());
        if announced.is_some_and(|n| n > MAX_STREAM_BYTES) {
            return Err(UpdateError::Http(format!(
                "Download exceeds maximum size ({MAX_STREAM_BYTES} bytes)."
            )));
        }
        length(announced);
        let stream_op = content.ReadAsInputStreamAsync().map_err(http_error)?;
        let stream = join_timeout(stream_op, REQUEST_TIMEOUT)?;
        let buffer = Buffer::Create(BUFFER_SIZE).map_err(http_error)?;
        let mut bytes = vec![0u8; BUFFER_SIZE as usize];
        let mut received = 0u64;
        loop {
            let read_op = stream
                .ReadAsync(&buffer, BUFFER_SIZE, InputStreamOptions::Partial)
                .map_err(http_error)?;
            let read = join_timeout(read_op, REQUEST_TIMEOUT)?;
            let count = read.Length().map_err(http_error)? as usize;
            if count == 0 {
                return Ok(());
            }
            received = received.saturating_add(count as u64);
            if received > MAX_STREAM_BYTES {
                return Err(UpdateError::Http(format!(
                    "Download exceeds maximum size ({MAX_STREAM_BYTES} bytes)."
                )));
            }
            DataReader::FromBuffer(&read)
                .and_then(|reader| reader.ReadBytes(&mut bytes[..count]))
                .map_err(http_error)?;
            chunk(&bytes[..count])?;
        }
    }
}
