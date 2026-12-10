//! HTTP for the updater through Windows' own client (Windows.Web.Http: the user's proxy settings, Windows' TLS),
//! with the headers GitHub's REST API asks for and no caching (a stale "latest release" would hide an update).

use windows::Foundation::Uri;
use windows::Storage::Streams::{Buffer, DataReader, InputStreamOptions};
use windows::Web::Http::Filters::{HttpBaseProtocolFilter, HttpCacheReadBehavior, HttpCacheWriteBehavior};
use windows::Web::Http::{HttpClient as WinHttpClient, HttpCompletionOption, HttpStatusCode};
use windows_core::HSTRING;

use super::github::{HttpClient, UpdateError, Version};

const BUFFER_SIZE: u32 = 81920;

pub struct WindowsHttp {
    client: WinHttpClient,
}

fn http_error(error: windows_core::Error) -> UpdateError {
    UpdateError::Http(error.message())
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
    ) -> Result<Option<windows::Web::Http::HttpResponseMessage>, UpdateError> {
        let uri = Uri::CreateUri(&HSTRING::from(url)).map_err(http_error)?;
        let option = if headers_only {
            HttpCompletionOption::ResponseHeadersRead
        } else {
            HttpCompletionOption::ResponseContentRead
        };
        let response = self
            .client
            .GetWithOptionAsync(&uri, option)
            .and_then(|op| op.join())
            .map_err(http_error)?;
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
        let Some(response) = self.send(url, false)? else {
            return Ok(None);
        };
        let buffer = response
            .Content()
            .and_then(|c| c.ReadAsBufferAsync())
            .and_then(|op| op.join())
            .map_err(http_error)?;
        let length = buffer.Length().map_err(http_error)?;
        let mut bytes = vec![0u8; length as usize];
        DataReader::FromBuffer(&buffer)
            .and_then(|reader| reader.ReadBytes(&mut bytes))
            .map_err(http_error)?;
        Ok(Some(bytes))
    }

    fn stream(
        &self,
        url: &str,
        length: &mut dyn FnMut(Option<u64>),
        chunk: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> Result<(), UpdateError> {
        let response = self
            .send(url, true)?
            .ok_or_else(|| UpdateError::Http(format!("{url}: 404 Not Found")))?;
        let content = response.Content().map_err(http_error)?;
        let announced = content
            .Headers()
            .and_then(|h| h.ContentLength())
            .ok()
            .and_then(|l| l.Value().ok());
        length(announced);
        let stream = content
            .ReadAsInputStreamAsync()
            .and_then(|op| op.join())
            .map_err(http_error)?;
        let buffer = Buffer::Create(BUFFER_SIZE).map_err(http_error)?;
        let mut bytes = vec![0u8; BUFFER_SIZE as usize];
        loop {
            let read = stream
                .ReadAsync(&buffer, BUFFER_SIZE, InputStreamOptions::Partial)
                .and_then(|op| op.join())
                .map_err(http_error)?;
            let count = read.Length().map_err(http_error)? as usize;
            if count == 0 {
                return Ok(());
            }
            DataReader::FromBuffer(&read)
                .and_then(|reader| reader.ReadBytes(&mut bytes[..count]))
                .map_err(http_error)?;
            chunk(&bytes[..count])?;
        }
    }
}
