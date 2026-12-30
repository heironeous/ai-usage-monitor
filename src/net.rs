use anyhow::{anyhow, Context, Result};
use flate2::read::{DeflateDecoder, GzDecoder};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT_ENCODING, CONTENT_ENCODING, RETRY_AFTER};
use reqwest::{Client, Response};
use std::io::Read;
use std::time::Duration;

/// Maximum decompressed payload for standard JSON API responses (2 MiB).
pub const MAX_API_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Maximum decompressed payload for large public status feeds like GCP `incidents.json` (16 MiB).
pub const MAX_STATUS_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Build a shared, performance-tuned HTTPS client:
/// - `https_only(true)` (all provider/status/OAuth endpoints are HTTPS)
/// - `tcp_nodelay(true)` to eliminate Nagle latency on small JSON requests and TLS handshakes
/// - `Accept-Encoding: gzip, deflate` by default (decoded using already-bundled SIMD `flate2/zlib-rs`)
/// - Tight connect/read/total timeouts + bounded keep-alive pool matched to poll intervals
pub fn build_http_client() -> Client {
    let mut default_headers = HeaderMap::with_capacity(1);
    default_headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip, deflate"));

    Client::builder()
        .https_only(true)
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(18))
        .pool_idle_timeout(Duration::from_secs(120))
        .pool_max_idle_per_host(2)
        .tcp_keepalive(Duration::from_secs(60))
        .default_headers(default_headers)
        .build()
        .expect("build reqwest client")
}

/// Read an HTTP response body and transparently decompress `gzip` / `deflate` content-encoding
/// up to `max_bytes` to guard against unbounded memory use.
pub async fn read_response_bytes(resp: Response, max_bytes: usize) -> Result<Vec<u8>> {
    let encoding = resp
        .headers()
        .get(CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .map(str::to_ascii_lowercase);

    let raw = resp.bytes().await.context("read HTTP response body")?;
    decode_content_encoding(&raw, encoding.as_deref(), max_bytes)
}

/// Read an HTTP response body as UTF-8 text (lossy on invalid bytes), decompressing gzip/deflate.
pub async fn read_response_text(resp: Response, max_bytes: usize) -> Result<String> {
    let bytes = read_response_bytes(resp, max_bytes).await?;
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

pub fn decode_content_encoding(
    raw: &[u8],
    encoding: Option<&str>,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    match encoding {
        Some(enc) if enc.contains("gzip") || enc.contains("x-gzip") => {
            let decoder = GzDecoder::new(raw);
            read_capped(decoder, max_bytes, raw.len().saturating_mul(3))
                .context("decompress gzip response")
        }
        Some(enc) if enc.contains("deflate") => {
            let decoder = DeflateDecoder::new(raw);
            read_capped(decoder, max_bytes, raw.len().saturating_mul(3))
                .context("decompress deflate response")
        }
        _ => {
            if raw.len() > max_bytes {
                return Err(anyhow!("HTTP response exceeded {max_bytes} byte limit"));
            }
            Ok(raw.to_vec())
        }
    }
}

fn read_capped<R: Read>(reader: R, max_bytes: usize, hint: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(hint.min(max_bytes).min(256 * 1024));
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    limited.read_to_end(&mut out)?;
    if out.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompressed response exceeded size limit",
        ));
    }
    Ok(out)
}

/// Parse an HTTP `Retry-After` header (integer delta-seconds) clamped to `[min_secs, max_secs]`.
pub fn parse_retry_after_secs(headers: &HeaderMap, min_secs: u64, max_secs: u64) -> Option<u64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(secs.clamp(min_secs, max_secs));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        let delta = dt
            .with_timezone(&chrono::Utc)
            .signed_duration_since(chrono::Utc::now())
            .num_seconds();
        if delta > 0 {
            return Some((delta as u64).clamp(min_secs, max_secs));
        }
    }
    None
}

/// Zero-allocation ASCII case-insensitive substring check.
#[inline]
pub fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn decodes_gzip_and_plain_bodies_with_size_cap() {
        let payload = br#"{"status":"ok","items":[1,2,3,4,5]}"#;
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(payload).unwrap();
        let compressed = enc.finish().unwrap();

        let decoded = decode_content_encoding(&compressed, Some("gzip"), 1024).unwrap();
        assert_eq!(decoded, payload);

        let plain = decode_content_encoding(payload, None, 1024).unwrap();
        assert_eq!(plain, payload);

        assert!(decode_content_encoding(&compressed, Some("gzip"), 8).is_err());
    }

    #[test]
    fn parses_retry_after_seconds_and_clamps() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(parse_retry_after_secs(&h, 30, 900), Some(120));

        h.insert(RETRY_AFTER, HeaderValue::from_static("5"));
        assert_eq!(parse_retry_after_secs(&h, 30, 900), Some(30));

        h.insert(RETRY_AFTER, HeaderValue::from_static("9999"));
        assert_eq!(parse_retry_after_secs(&h, 30, 900), Some(900));
    }

    #[test]
    fn ascii_icase_substring_matches_without_allocating() {
        assert!(contains_ascii_icase("Vertex AI Gemini", "gemini"));
        assert!(contains_ascii_icase("Claude-3.5-SONNET", "sonnet"));
        assert!(!contains_ascii_icase("Cloud SQL", "gemini"));
        assert!(!contains_ascii_icase("hi", "longer"));
    }
}
