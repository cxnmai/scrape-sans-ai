use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use ureq::ResponseExt;
use url::Url;

const USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";

fn as_url(location: &str) -> Option<Url> {
    Url::parse(location).ok().filter(|url| matches!(url.scheme(), "http" | "https"))
}

fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

/// Fetch a path, URL, data: URI or "-" (stdin).
///
/// Relative locations resolve against `base`, the URL or file path of the referring
/// document. Returns the content and its own location, for resolving its references.
pub fn read(location: &str, base: Option<&str>) -> Result<(Vec<u8>, Option<String>)> {
    if let Some(uri) = location.strip_prefix("data:") {
        let Some((header, payload)) = uri.split_once(',') else { bail!("malformed data: URI") };
        let content = if header.ends_with(";base64") {
            let compact: String = payload.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            base64::engine::general_purpose::STANDARD.decode(compact).context("decoding data: URI")?
        } else {
            percent_decode(payload)
        };
        return Ok((content, base.map(str::to_owned)));
    }
    if location == "-" {
        let mut content = Vec::new();
        std::io::stdin().read_to_end(&mut content)?;
        return Ok((content, None));
    }
    let mut location = location.to_owned();
    if let Some(base) = base.filter(|_| as_url(&location).is_none()) {
        location = match as_url(base) {
            Some(base) => base.join(&location)?.to_string(),
            None => Path::new(base).parent().unwrap_or(Path::new("")).join(&location).to_string_lossy().into_owned(),
        };
    }
    if let Some(url) = as_url(&location) {
        let mut response = ureq::get(url.as_str()).header("User-Agent", USER_AGENT).call()?;
        let final_url = response.get_uri().to_string();
        let content = response.body_mut().with_config().limit(256 << 20).read_to_vec()?;
        return Ok((content, Some(final_url)));
    }
    let content = std::fs::read(&location).with_context(|| format!("reading {location}"))?;
    Ok((content, Some(location)))
}
