//! HTTPS requests through Windows' own HTTP stack (Windows.Web.Http): TLS,
//! the system proxy and certificate store come from Windows, so Buddy adds no
//! network library of its own.

use std::time::Duration;

use windows::Foundation::Uri;
use windows::Storage::Streams::UnicodeEncoding;
use windows::Web::Http::{HttpClient, HttpMethod, HttpRequestMessage, HttpStringContent};
use windows_core::HSTRING;

use crate::com::Mta;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("the request failed: {0}")]
    Failed(String),
    #[error("no answer within {0:?}")]
    TimedOut(Duration),
}

/// What came back: the HTTP status and the body as text.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub body: String,
}

/// POSTs `body` as JSON to `url` with `headers`. Header values (an API key)
/// are never logged or put in errors.
pub async fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: String,
    within: Duration,
) -> Result<Answer, HttpError> {
    let url = HSTRING::from(url);
    let headers: Vec<(HSTRING, HSTRING)> = headers
        .iter()
        .map(|(k, v)| (HSTRING::from(*k), HSTRING::from(*v)))
        .collect();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("http".into())
        .spawn(move || {
            let _ = tx.send(send(&url, &headers, &body));
        })
        .map_err(|e| HttpError::Failed(e.to_string()))?;
    match tokio::time::timeout(within, rx).await {
        Ok(Ok(r)) => r.map_err(|e| HttpError::Failed(e.message().to_string())),
        Ok(Err(_)) => Err(HttpError::Failed("the request thread ended".into())),
        // The thread finishes on its own; its answer is dropped.
        Err(_) => Err(HttpError::TimedOut(within)),
    }
}

fn send(
    url: &HSTRING,
    headers: &[(HSTRING, HSTRING)],
    body: &str,
) -> windows::core::Result<Answer> {
    let _mta = Mta::enter()?;
    let client = HttpClient::new()?;
    let request = HttpRequestMessage::Create(&HttpMethod::Post()?, &Uri::CreateUri(url)?)?;
    let sent = request.Headers()?;
    for (k, v) in headers {
        sent.TryAppendWithoutValidation(k, v)?;
    }
    request.SetContent(
        &HttpStringContent::CreateFromStringWithEncodingAndMediaType(
            &HSTRING::from(body),
            UnicodeEncoding::Utf8,
            &HSTRING::from("application/json"),
        )?,
    )?;
    let response = client.SendRequestAsync(&request)?.join()?;
    let status = response.StatusCode()?.0 as u16;
    let body = response
        .Content()?
        .ReadAsStringAsync()?
        .join()?
        .to_string_lossy();
    Ok(Answer { status, body })
}
