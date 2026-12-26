//! Compile-time pre-gzipped embedded Web assets (`web/*`) with strict path-traversal guards.

include!(concat!(env!("OUT_DIR"), "/web_assets_table.rs"));

/// Resolved static Web asset payload ready for HTTP transmission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetResponse {
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub is_gzip: bool,
}

/// Serves a compile-time embedded Web asset (`CWD=/`-safe, zero disk I/O).
pub fn serve_embedded_asset(path: &str, accept_gzip: bool) -> Option<AssetResponse> {
    let normalized = normalize_and_validate_asset_path(path)?;
    let asset = EMBEDDED_ASSETS
        .binary_search_by_key(&normalized.as_str(), |entry| entry.path)
        .ok()
        .map(|idx| &EMBEDDED_ASSETS[idx])?;

    let (body, is_gzip) = if accept_gzip {
        (asset.gz.to_vec(), true)
    } else {
        (asset.raw.to_vec(), false)
    };
    Some(AssetResponse {
        content_type: asset.content_type,
        body,
        is_gzip,
    })
}

fn normalize_and_validate_asset_path(raw_path: &str) -> Option<String> {
    let path_only = raw_path.split(['?', '#']).next().unwrap_or("");
    if contains_forbidden_raw_chars(path_only) {
        return None;
    }
    let decoded = percent_decode_strict(path_only)?;
    if contains_forbidden_raw_chars(&decoded) {
        return None;
    }
    if decoded.is_empty() || decoded == "/" {
        return Some("/index.html".to_string());
    }
    let rel = decoded.strip_prefix('/')?;
    if rel.is_empty() {
        return Some("/index.html".to_string());
    }
    let mut segments = Vec::new();
    for seg in rel.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg.contains(':')
        {
            return None;
        }
        segments.push(seg);
    }
    Some(format!("/{}", segments.join("/")))
}

fn contains_forbidden_raw_chars(s: &str) -> bool {
    s.contains("..") || s.contains('\\') || s.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f)
}

fn percent_decode_strict(input: &str) -> Option<String> {
    if !input.contains('%') {
        return Some(input.to_string());
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex_digit(bytes[i + 1])?;
            let lo = from_hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

    #[test]
    fn test_embedded_web_assets_serve_gzipped_and_reject_traversal() {
        let index_gz = serve_embedded_asset("/", true).expect("index.html gzipped");
        assert!(index_gz.is_gzip);
        assert!(index_gz.content_type.contains("text/html"));
        let mut html = String::new();
        GzDecoder::new(index_gz.body.as_slice())
            .read_to_string(&mut html)
            .expect("valid gzip");
        assert!(html.contains("terminal-screen"));
        assert!(html.contains("inbox-drawer"));

        let js_raw = serve_embedded_asset("/app.js", false).expect("app.js raw");
        assert!(!js_raw.is_gzip);
        assert!(String::from_utf8_lossy(&js_raw.body).contains("inbox_resolve"));

        assert!(serve_embedded_asset("/../etc/passwd", true).is_none());
        assert!(serve_embedded_asset("/%2e%2e/secret", false).is_none());
    }
}
