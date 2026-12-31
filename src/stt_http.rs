//! Explicit, in-memory HTTP speech-to-text transport for Windows.
//! Local recognition is still the default; this is called only for a
//! selected API backend. No URLs, request bodies, tokens, or response text
//! are ever included in transport error messages or logs.

use crate::config::{MAX_RECORDING_SECONDS, SAMPLE_RATE};
use crate::transcriber::{normalize_text, TranscriptionResult};
use serde::Deserialize;
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_TOKEN: usize = 1024;
const MAX_URL: usize = 2048;

struct Endpoint {
    host: String,
    port: u16,
    secure: bool,
    path: String,
}

fn api_name(cloud: bool) -> &'static str {
    if cloud { "Cloud API" } else { "Local API" }
}

fn invalid_url(cloud: bool) -> String {
    format!("{} base URL is invalid - check Settings", api_name(cloud))
}

fn parse_endpoint(url: &str, cloud: bool) -> Result<Endpoint, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err(format!("{} URL missing - check Settings", api_name(cloud)));
    }
    // Conservative ASCII syntax keeps the authority/path interpretation the
    // same at both validation and request time; URLs are never echoed.
    if url.len() > MAX_URL
        || !url.bytes().all(|b| (0x21..=0x7e).contains(&b))
        || url.contains(['\\', '?', '#', '@', '%'])
    {
        return Err(invalid_url(cloud));
    }
    let (scheme, rest) = url.split_once("://").ok_or_else(|| invalid_url(cloud))?;
    let secure = scheme.eq_ignore_ascii_case("https");
    if !secure && !scheme.eq_ignore_ascii_case("http") {
        return Err(invalid_url(cloud));
    }
    if cloud && !secure {
        return Err("Cloud API requires an HTTPS URL".to_string());
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() {
        return Err(invalid_url(cloud));
    }
    let (host, port, loopback) = if let Some(inner) = authority.strip_prefix('[') {
        let (ip, suffix) = inner.split_once(']').ok_or_else(|| invalid_url(cloud))?;
        let ip: Ipv6Addr = ip.parse().map_err(|_| invalid_url(cloud))?;
        let port = if suffix.is_empty() {
            if secure { 443 } else { 80 }
        } else {
            parse_port(suffix.strip_prefix(':').ok_or_else(|| invalid_url(cloud))?, cloud)?
        };
        (format!("[{ip}]"), port, ip.is_loopback())
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, parse_port(port, cloud)?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        if host.is_empty()
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    || label.starts_with('-')
                    || label.ends_with('-')
            })
        {
            return Err(invalid_url(cloud));
        }
        let ip = host.parse::<Ipv4Addr>().ok();
        let localhost = host.eq_ignore_ascii_case("localhost");
        let loopback = localhost || ip.is_some_and(|ip| ip.is_loopback());
        // Local mode must not send audio off-device, even if the name
        // "localhost" is overridden by an unusual resolver configuration.
        let host = if !cloud && localhost {
            "127.0.0.1".to_string()
        } else {
            host.to_string()
        };
        (host, port, loopback)
    };
    if !cloud && !loopback {
        return Err("Local API URL must point to this PC (127.0.0.1 or [::1])".to_string());
    }
    let path = path.trim_end_matches('/');
    if !path.is_empty() && path.split('/').any(|seg| {
        seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
            })
    }) {
        return Err(invalid_url(cloud));
    }
    let path = if path.is_empty() {
        "/transcribe".to_string()
    } else {
        format!("/{path}/transcribe")
    };
    Ok(Endpoint { host, port, secure, path })
}

fn parse_port(port: &str, cloud: bool) -> Result<u16, String> {
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_url(cloud));
    }
    port.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| invalid_url(cloud))
}

/// Validate a base URL without making a request.
pub fn validate_url(base_url: &str, cloud: bool) -> Result<(), String> {
    parse_endpoint(base_url, cloud).map(|_| ())
}

fn validate_token(token: &str, cloud: bool) -> Result<(), String> {
    if cloud && token.is_empty() {
        return Err("Cloud API token missing - check Settings".to_string());
    }
    if token.len() > MAX_TOKEN || !token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(format!("{} token is invalid - check Settings", api_name(cloud)));
    }
    Ok(())
}

/// Validate all connection settings (no microphone data or network I/O).
pub fn validate_endpoint(base_url: &str, token: &str, cloud: bool) -> Result<(), String> {
    validate_url(base_url, cloud)?;
    validate_token(token, cloud)
}

fn audio_payload(audio: &[f32]) -> Result<Vec<u8>, String> {
    if audio.is_empty() {
        return Err("no audio samples to transcribe".to_string());
    }
    if audio.len() > (MAX_RECORDING_SECONDS * SAMPLE_RATE as f32) as usize {
        return Err("audio exceeds maximum recording length".to_string());
    }
    if audio.iter().any(|sample| !sample.is_finite()) {
        return Err("audio contains invalid samples".to_string());
    }
    let mut payload = Vec::with_capacity(audio.len() * 4);
    for sample in audio {
        // Raw little-endian float32 PCM, no local worker length prefix.
        payload.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(payload)
}

#[derive(Deserialize)]
struct Reply {
    text: Option<String>,
    elapsed: Option<f64>,
    audio_seconds: Option<f64>,
    chunks: Option<usize>,
    error: Option<serde_json::Value>,
}

fn parse_reply(body: &[u8], cloud: bool) -> Result<TranscriptionResult, String> {
    let invalid = || format!("{} returned an invalid transcription response", api_name(cloud));
    if body.len() > MAX_RESPONSE {
        return Err(format!("{} response exceeds size limit", api_name(cloud)));
    }
    // Don't include serde errors: a remote server can put transcript text or
    // credentials in a malformed value or an error field.
    let reply: Reply = serde_json::from_slice(body).map_err(|_| invalid())?;
    if reply.error.is_some() {
        return Err(format!("{} transcription failed", api_name(cloud)));
    }
    let text = reply.text.ok_or_else(invalid)?;
    let elapsed = reply.elapsed.filter(|v| v.is_finite() && *v >= 0.0).ok_or_else(invalid)?;
    let duration = reply.audio_seconds.filter(|v| v.is_finite() && *v >= 0.0).ok_or_else(invalid)?;
    let chunks = reply.chunks.ok_or_else(invalid)?;
    Ok(TranscriptionResult {
        text: normalize_text(&[&text]),
        device: if cloud { "cloud".into() } else { "local API".into() },
        compute_type: "api".into(),
        elapsed_seconds: elapsed,
        audio_seconds: duration,
        chunks,
    })
}

fn status_error(status: u32, cloud: bool) -> String {
    let name = api_name(cloud);
    match status {
        401 => format!("{name}: 401 token rejected - check Settings"),
        403 => format!("{name}: 403 access denied"),
        300..=399 => format!("{name}: HTTP {status} redirect refused"),
        404 => format!("{name}: 404 /transcribe not found - check Settings"),
        429 => format!("{name}: 429 rate limit reached"),
        500..=599 => format!("{name}: HTTP {status} server error"),
        _ => format!("{name}: HTTP {status} request failed"),
    }
}

/// Synchronous request. Call only from the background transcription thread,
/// not the UI thread. Never retries using another backend.
pub fn transcribe(
    base_url: &str,
    token: &str,
    audio: &[f32],
    cloud: bool,
) -> Result<TranscriptionResult, String> {
    transcribe_with_cancel(base_url, token, audio, cloud, || false)
}

fn canceled() -> String {
    "Speech API request canceled by backend change".to_string()
}

/// Check the generation at entry and immediately before starting the HTTP
/// POST. Once the send has begun, a later switch must discard its result;
/// it cannot recall the audio already sent on that request.
pub fn transcribe_with_cancel(
    base_url: &str,
    token: &str,
    audio: &[f32],
    cloud: bool,
    is_cancelled: impl Fn() -> bool,
) -> Result<TranscriptionResult, String> {
    if is_cancelled() {
        return Err(canceled());
    }
    let endpoint = parse_endpoint(base_url, cloud)?;
    validate_token(token, cloud)?;
    let payload = audio_payload(audio)?;
    let response = post(&endpoint, token, &payload, cloud, &is_cancelled)?;
    parse_reply(&response, cloud)
}

#[cfg(target_os = "windows")]
fn post(
    endpoint: &Endpoint,
    token: &str,
    payload: &[u8],
    cloud: bool,
    is_cancelled: &impl Fn() -> bool,
) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { WinHttpCloseHandle(self.0); }
        }
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let name = api_name(cloud);
    let failure = |stage: &str| {
        // Only a fixed stage and numeric OS error code; no URL or response.
        let code = unsafe { GetLastError() };
        if code == 12002 {
            format!("{name} timed out ({stage})")
        } else {
            format!("{name} unreachable or request failed ({stage}, WinHTTP {code})")
        }
    };
    let checked = |ptr: *mut c_void, stage: &str| {
        if ptr.is_null() { Err(failure(stage)) } else { Ok(Handle(ptr)) }
    };
    let option_u32 = |handle: *mut c_void, option: u32, value: u32, stage: &str| {
        let ok = unsafe {
            WinHttpSetOption(
                handle, option, (&value as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if ok == 0 { Err(failure(stage)) } else { Ok(()) }
    };

    // Direct connection: do not forward microphone audio or API tokens via
    // ambient system proxy settings. Windows validates TLS normally.
    let agent = wide("S2T/1.0");
    let session = checked(unsafe {
        WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), 0)
    }, "open")?;
    if unsafe { WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 120_000) } == 0 {
        return Err(failure("timeouts"));
    }
    let host = wide(&endpoint.host);
    let connection = checked(unsafe { WinHttpConnect(session.0, host.as_ptr(), endpoint.port, 0) }, "connect")?;
    let verb = wide("POST");
    let path = wide(&endpoint.path);
    let flags = if endpoint.secure { WINHTTP_FLAG_SECURE } else { 0 };
    let request = checked(unsafe {
        WinHttpOpenRequest(connection.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), flags)
    }, "prepare")?;
    // Prevent cross-origin or downgraded redirects, ambient authentication,
    // and cookie replay. Fail closed if the safety options cannot be set.
    option_u32(request.0, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER, "redirect policy")?;
    option_u32(
        request.0, WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES,
        "request privacy options",
    )?;
    let mut header = "Content-Type: application/octet-stream\r\nAccept: application/json\r\n".to_string();
    if !token.is_empty() {
        header.push_str("X-S2T-Token: ");
        header.push_str(token);
        header.push_str("\r\n");
    }
    let header = wide(&header);
    let len = payload.len() as u32; // bounded by the five-minute recording limit
    // WinHttpConnect/OpenRequest only prepare handles; the audio-bearing
    // network send begins here. Recheck after that preparation.
    if is_cancelled() {
        return Err(canceled());
    }
    if unsafe {
        WinHttpSendRequest(
            request.0, header.as_ptr(), (header.len() - 1) as u32,
            payload.as_ptr() as *mut c_void, len, len, 0,
        )
    } == 0 {
        return Err(failure("send"));
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
        return Err(failure("receive"));
    }
    let mut status = 0u32;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(), (&mut status as *mut u32).cast::<c_void>(),
            &mut status_len, null_mut(),
        )
    } == 0 {
        return Err(failure("status"));
    }
    if status != 200 {
        return Err(status_error(status, cloud));
    }
    let mut response = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("{name} timed out (response body)"));
        }
        // Apply a full-response deadline rather than allowing slow trickle
        // responses to extend the 120-second read indefinitely.
        option_u32(
            request.0, WINHTTP_OPTION_RECEIVE_TIMEOUT,
            remaining.as_millis().max(1).min(120_000) as u32, "receive timeout",
        )?;
        let mut read = 0u32;
        if unsafe {
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast::<c_void>(), buffer.len() as u32, &mut read)
        } == 0 {
            return Err(failure("read"));
        }
        if read == 0 { break; }
        let read = read as usize;
        if read > buffer.len() || response.len().saturating_add(read) > MAX_RESPONSE {
            return Err(format!("{name} response exceeds size limit"));
        }
        response.extend_from_slice(&buffer[..read]);
    }
    Ok(response)
}

#[cfg(not(target_os = "windows"))]
fn post(
    _endpoint: &Endpoint, _token: &str, _payload: &[u8], _cloud: bool,
    _is_cancelled: &impl Fn() -> bool,
) -> Result<Vec<u8>, String> {
    Err("S2T API recognition is only available on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_validation_and_privacy_boundaries() {
        let local = parse_endpoint("http://127.0.0.1:8000/", false).unwrap();
        assert_eq!((local.host.as_str(), local.port, local.secure, local.path.as_str()), ("127.0.0.1", 8000, false, "/transcribe"));
        let named = parse_endpoint("http://localhost:8000", false).unwrap();
        assert_eq!(named.host, "127.0.0.1");
        let v6 = parse_endpoint("http://[::1]:8000", false).unwrap();
        assert_eq!(v6.host, "[::1]");
        let cloud = parse_endpoint("https://api.example.test/v1/", true).unwrap();
        assert_eq!((cloud.port, cloud.secure, cloud.path.as_str()), (443, true, "/v1/transcribe"));
        for invalid in [
            "http://api.example.test", "https://", "https://user:pass@api.example.test",
            "https://api.example.test:0", "https://api.example.test:65536",
            "https://api.example.test:123evil", "https://api.example.test/path?token=x",
            "https://api.example.test/#foo", "https://api.example.test/../secret",
            "https://api.example.test/%2e%2e", "https://api.example.test\\foo",
            "https://api.example.test//unsafe", "ftp://api.example.test",
        ] {
            assert!(validate_url(invalid, true).is_err());
        }
        assert!(validate_url("https://api.example.test/a\r\nb", true).is_err());
        for invalid in ["http://localhost.example.test:8000", "http://127.1:8000", "http://192.168.1.2:8000", "https://api.example.test"] {
            assert!(validate_url(invalid, false).is_err());
        }
        assert!(validate_endpoint("https://api.example.test", "", true).is_err());
        assert!(validate_endpoint("https://api.example.test", "token\r\nX-Test: leak", true).is_err());
        assert!(validate_endpoint("https://api.example.test", "synthetic-token", true).is_ok());
        assert!(validate_endpoint("http://127.0.0.1:8000", "", false).is_ok());
    }

    #[test]
    fn raw_pcm_has_no_local_worker_prefix() {
        let payload = audio_payload(&[1.0, -0.5, 0.25]).unwrap();
        assert_eq!(payload, [1.0f32.to_le_bytes(), (-0.5f32).to_le_bytes(), 0.25f32.to_le_bytes()].concat());
        assert!(audio_payload(&[]).is_err());
        assert!(audio_payload(&[f32::NAN]).is_err());
    }

    #[test]
    fn reply_schema_and_errors_do_not_echo_remote_content() {
        let result = parse_reply(br#"{"text":" test   Hinglish ","elapsed":0.2,"audio_seconds":1.0,"chunks":1}"#, true).unwrap();
        assert_eq!(result.text, "test Hinglish");
        assert_eq!(result.device, "cloud");
        assert_eq!(result.chunks, 1);
        for body in [
            br#"{"error":"PRIVATE_SENTINEL"}"#.as_slice(),
            br#"{"text":"PRIVATE_SENTINEL"}"#.as_slice(),
            br#"{"text":"PRIVATE_SENTINEL","elapsed":-3,"audio_seconds":1,"chunks":1}"#.as_slice(),
            br#"PRIVATE_SENTINEL"#.as_slice(),
        ] {
            let error = parse_reply(body, true).unwrap_err();
            assert!(!error.contains("PRIVATE_SENTINEL"));
        }
        assert!(parse_reply(&vec![b'x'; MAX_RESPONSE + 1], false).is_err());
    }

    #[cfg(target_os = "windows")]
    fn loopback_server(status: &str, response_headers: &str, response_body: &str) -> (String, std::thread::JoinHandle<(String, Vec<u8>)>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{response_headers}\r\n{response_body}", response_body.len());
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("loopback request not received: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                stream.read_exact(&mut byte).unwrap();
                headers.extend_from_slice(&byte);
                assert!(headers.len() < 16_384, "unexpected oversized header");
            }
            let headers = String::from_utf8(headers).unwrap();
            let len = headers.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
            }).expect("expected content length");
            assert!(len < 1024);
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            (headers, body)
        });
        (url, handle)
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn winhttp_canceled_before_send_never_posts_audio() {
        use std::cell::Cell;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());

        // Already canceled at entry.
        let result = transcribe_with_cancel(&url, "synthetic-token", &[0.25], false, || true);
        assert_eq!(result.unwrap_err(), canceled());
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));

        // Still permitted at entry, but invalidated at the send boundary
        // after WinHTTP initialization. No connection reaches the listener.
        let checks = Cell::new(0);
        let result = transcribe_with_cancel(&url, "synthetic-token", &[0.25], false, || {
            let count = checks.get();
            checks.set(count + 1);
            count > 0
        });
        assert_eq!(result.unwrap_err(), canceled());
        assert_eq!(checks.get(), 2, "both cancellation boundaries must be checked");
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn winhttp_loopback_posts_raw_audio_and_token() {
        let (url, server) = loopback_server(
            "200 OK", "", r#"{"text":"synthetic Hinglish","elapsed":0.025,"audio_seconds":0.001,"chunks":1}"#,
        );
        let samples = [0.0f32, 0.5, -0.25];
        let result = transcribe(&url, "synthetic-token", &samples, false);
        let (headers, body) = server.join().unwrap();
        let result = result.unwrap();
        assert_eq!(result.device, "local API");
        assert_eq!(result.text, "synthetic Hinglish");
        assert!(headers.starts_with("POST /transcribe HTTP/"));
        let headers = headers.to_ascii_lowercase();
        assert!(headers.contains("content-type: application/octet-stream"));
        assert!(headers.contains("x-s2t-token: synthetic-token"));
        assert_eq!(body, audio_payload(&samples).unwrap());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn winhttp_loopback_rejects_auth_error_and_redirect_without_fallback() {
        let (url, server) = loopback_server("401 Unauthorized", "", r#"{"error":"PRIVATE_SENTINEL"}"#);
        let result = transcribe(&url, "synthetic-wrong-token", &[0.0], false);
        server.join().unwrap();
        let error = result.unwrap_err();
        assert!(error.contains("401 token rejected"));
        assert!(!error.contains("PRIVATE_SENTINEL"));

        let (url, server) = loopback_server("307 Temporary Redirect", "Location: /different\r\n", "");
        let result = transcribe(&url, "", &[0.0], false);
        let (headers, _) = server.join().unwrap();
        assert!(!headers.to_ascii_lowercase().contains("x-s2t-token:"));
        assert!(result.unwrap_err().contains("307 redirect refused"));
    }
}
