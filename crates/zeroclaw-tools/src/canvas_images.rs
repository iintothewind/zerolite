//! Server-side image inlining for canvas frames.
//!
//! A canvas frame runs in a sandboxed iframe whose CSP blocks network access,
//! and an image the model would have to paste as base64 never arrives intact.
//! So on `render`/`update` the canvas tool rewrites the `src`/`href` of every
//! `<img>` and SVG `<image>` in html and svg frames: a local path the agent may
//! read, or an http(s) URL fetched under the `web_fetch` checks, becomes a
//! `data:` URI. The model only ever writes the path or URL; the authored source
//! (with the original references) is what `snapshot` and `update` work on.
//!
//! A reference that cannot be inlined is left untouched and reported; it never
//! fails the render. An http(s) URL left as is can still be loaded by the
//! browser (the frame CSP allows `img-src https:`), but it is missing from
//! canvas screenshots.

use base64::Engine as _;
use regex::Regex;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, LazyLock};
use zeroclaw_config::policy::SecurityPolicy;

use crate::image_info::ImageInfoTool;
use crate::web_fetch::WebFetchTool;

/// Largest single image that is inlined (2 MB).
pub const MAX_INLINE_IMAGE_BYTES: usize = 2 * 1024 * 1024;

/// Largest frame after inlining (16 MB): a source up to the 10 MB limit
/// keeps room for images. Images past this budget stay links.
pub const MAX_INLINED_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Total bytes of fetched URL images kept for re-inlining after `update`.
const URL_CACHE_BYTES: usize = 16 * 1024 * 1024;

static IMAGE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<(?:img|image)\b[^>]*>").expect("valid regex"));

static IMAGE_ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\s(?:src|href|xlink:href)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
        .expect("valid regex")
});

/// What happened to one image reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageOutcome {
    /// Replaced with a `data:` URI of an image file of `bytes` bytes.
    Inlined {
        /// `jpeg`, `png`, `gif`, `webp`, `bmp` or `svg`.
        format: &'static str,
        /// Pixel size read from the image header, when it has one.
        size: Option<(u32, u32)>,
        bytes: usize,
    },
    /// Left as written, with the reason.
    Left(String),
}

/// One reference found in the frame, with its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageNote {
    pub reference: String,
    pub outcome: ImageOutcome,
}

/// The rendered frame content and a note per distinct image reference.
#[derive(Debug, Clone)]
pub struct InlineResult {
    pub content: String,
    pub notes: Vec<ImageNote>,
}

impl InlineResult {
    /// One line per reference for the tool result; empty when none.
    pub fn summary(&self) -> String {
        if self.notes.is_empty() {
            return String::new();
        }
        let mut out = String::from("\nImages:");
        for note in &self.notes {
            let shown = shorten(&note.reference, 120);
            match &note.outcome {
                ImageOutcome::Inlined {
                    format,
                    size,
                    bytes,
                } => {
                    let size = size.map_or(String::new(), |(w, h)| format!(" {w}×{h}"));
                    out.push_str(&format!(
                        "\n- {shown}: inlined ({format}{size}, {bytes} bytes)"
                    ));
                }
                ImageOutcome::Left(reason) => {
                    out.push_str(&format!("\n- {shown}: left as written ({reason})"));
                }
            }
        }
        out
    }
}

fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// How a reference would be loaded.
enum Source {
    Url(String),
    Local(String),
}

fn classify(raw: &str) -> Option<Source> {
    let value = raw.trim();
    let lower = value.to_ascii_lowercase();
    if value.is_empty()
        || value.starts_with('#')
        || lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("javascript:")
        || lower.starts_with("//")
    {
        return None;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(Source::Url(value.to_string()));
    }
    if lower.starts_with("file://") {
        return Some(Source::Local(value["file://".len()..].to_string()));
    }
    // Any other scheme (mailto:, about:, …) is not a file.
    if let Some(colon) = value.find(':') {
        let scheme = &value[..colon];
        let looks_like_scheme = scheme.len() > 1
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        if looks_like_scheme {
            return None;
        }
    }
    Some(Source::Local(value.to_string()))
}

/// Byte ranges of image references in html or svg source, with their decoded
/// values, in source order.
fn find_references(source: &str) -> Vec<(Range<usize>, String)> {
    let mut found = Vec::new();
    for tag in IMAGE_TAG.find_iter(source) {
        for caps in IMAGE_ATTR.captures_iter(tag.as_str()) {
            let Some(value) = caps.get(1).or_else(|| caps.get(2)).or_else(|| caps.get(3)) else {
                continue;
            };
            let start = tag.start() + value.start();
            let end = tag.start() + value.end();
            found.push((start..end, value.as_str().replace("&amp;", "&")));
        }
    }
    found
}

/// Image MIME type by content, or `None` when the bytes are not an image the
/// canvas shows.
fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    match ImageInfoTool::detect_format(bytes) {
        "png" => return Some("image/png"),
        "jpeg" => return Some("image/jpeg"),
        "gif" => return Some("image/gif"),
        "webp" => return Some("image/webp"),
        "bmp" => return Some("image/bmp"),
        _ => {}
    }
    let head = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let lower = text.to_ascii_lowercase();
    if (lower.starts_with("<svg") || lower.starts_with("<?xml") || lower.starts_with("<!--"))
        && lower.contains("<svg")
    {
        return Some("image/svg+xml");
    }
    None
}

/// Read a file the agent's policy lets it read, refusing anything larger than
/// `max_bytes`. Paths resolve like the file tools (relative to the workspace).
pub async fn read_permitted_file(
    policy: &SecurityPolicy,
    raw_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let full = policy.resolve_tool_path(raw_path);
    let resolved = tokio::fs::canonicalize(&full)
        .await
        .map_err(|e| format!("cannot open {}: {e}", full.display()))?;
    if !policy.is_resolved_path_readable(&resolved) {
        return Err(format!(
            "{} is outside the paths this agent may read",
            resolved.display()
        ));
    }
    let metadata = tokio::fs::metadata(&resolved)
        .await
        .map_err(|e| format!("cannot stat {}: {e}", resolved.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", resolved.display()));
    }
    if metadata.len() > max_bytes as u64 {
        return Err(format!(
            "{} is {} bytes, more than the {max_bytes} allowed",
            resolved.display(),
            metadata.len()
        ));
    }
    tokio::fs::read(&resolved)
        .await
        .map_err(|e| format!("cannot read {}: {e}", resolved.display()))
}

/// An image ready to inline.
struct Loaded {
    data_uri: String,
    format: &'static str,
    size: Option<(u32, u32)>,
    bytes: usize,
}

/// Fetched URL images, kept so `update` does not download them again.
#[derive(Default)]
struct UrlCache {
    entries: HashMap<String, Arc<Loaded>>,
    bytes: usize,
}

impl UrlCache {
    fn get(&self, url: &str) -> Option<Arc<Loaded>> {
        self.entries.get(url).cloned()
    }

    fn insert(&mut self, url: String, image: Arc<Loaded>) {
        let len = image.data_uri.len();
        if len > URL_CACHE_BYTES {
            return;
        }
        if self.bytes + len > URL_CACHE_BYTES {
            self.entries.clear();
            self.bytes = 0;
        }
        self.bytes += len;
        if let Some(old) = self.entries.insert(url, image) {
            self.bytes -= old.data_uri.len();
        }
    }
}

/// Turns image references in canvas frames into `data:` URIs.
pub struct ImageInliner {
    policy: Option<Arc<SecurityPolicy>>,
    fetcher: Option<Arc<WebFetchTool>>,
    cache: parking_lot::Mutex<UrlCache>,
}

impl ImageInliner {
    pub fn new(policy: Option<Arc<SecurityPolicy>>, fetcher: Option<Arc<WebFetchTool>>) -> Self {
        Self {
            policy,
            fetcher,
            cache: parking_lot::Mutex::new(UrlCache::default()),
        }
    }

    async fn load(&self, source: &Source) -> Result<Arc<Loaded>, String> {
        let bytes = match source {
            Source::Url(url) => {
                if let Some(hit) = self.cache.lock().get(url) {
                    return Ok(hit);
                }
                let Some(fetcher) = &self.fetcher else {
                    return Err(
                        "web_fetch is disabled, so the browser loads it and screenshots miss it"
                            .into(),
                    );
                };
                let (_content_type, bytes) = fetcher
                    .fetch_image_bytes(url, MAX_INLINE_IMAGE_BYTES)
                    .await?;
                bytes
            }
            Source::Local(path) => {
                let Some(policy) = &self.policy else {
                    return Err("no agent policy to check local files against".into());
                };
                read_permitted_file(policy, path, MAX_INLINE_IMAGE_BYTES).await?
            }
        };
        let mime = sniff_mime(&bytes).ok_or("not a png, jpeg, gif, webp, bmp or svg image")?;
        let format = match mime {
            "image/svg+xml" => "svg",
            other => other.trim_start_matches("image/"),
        };
        let size = if format == "svg" {
            None
        } else {
            ImageInfoTool::extract_dimensions(&bytes, format)
        };
        let image = Arc::new(Loaded {
            data_uri: format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&bytes)
            ),
            format,
            size,
            bytes: bytes.len(),
        });
        if let Source::Url(url) = source {
            self.cache.lock().insert(url.clone(), image.clone());
        }
        Ok(image)
    }

    /// Inline the image references of an html or svg frame. Other content
    /// types are returned unchanged (the viewer shows them as plain text).
    pub async fn inline(&self, content_type: &str, source: &str) -> InlineResult {
        if !matches!(content_type, "html" | "svg") {
            return InlineResult {
                content: source.to_string(),
                notes: Vec::new(),
            };
        }
        let references = find_references(source);
        let mut resolved: HashMap<String, Result<Arc<Loaded>, String>> = HashMap::new();
        let mut notes = Vec::new();
        let mut budget = MAX_INLINED_FRAME_BYTES.saturating_sub(source.len());
        for (_, value) in &references {
            if resolved.contains_key(value) {
                continue;
            }
            let Some(kind) = classify(value) else {
                continue;
            };
            let outcome = match self.load(&kind).await {
                Ok(image) if image.data_uri.len() > budget => Err(format!(
                    "the frame would exceed {MAX_INLINED_FRAME_BYTES} bytes"
                )),
                Ok(image) => {
                    budget -= image.data_uri.len();
                    Ok(image)
                }
                Err(reason) => Err(reason),
            };
            notes.push(ImageNote {
                reference: value.clone(),
                outcome: match &outcome {
                    Ok(image) => ImageOutcome::Inlined {
                        format: image.format,
                        size: image.size,
                        bytes: image.bytes,
                    },
                    Err(reason) => ImageOutcome::Left(reason.clone()),
                },
            });
            resolved.insert(value.clone(), outcome);
        }

        let mut content = String::with_capacity(source.len());
        let mut last = 0;
        for (range, value) in references {
            if let Some(Ok(image)) = resolved.get(&value) {
                content.push_str(&source[last..range.start]);
                content.push_str(&image.data_uri);
                last = range.end;
            }
        }
        content.push_str(&source[last..]);
        InlineResult { content, notes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00,
    ];

    fn policy_for(workspace: PathBuf) -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy {
            workspace_dir: workspace,
            forbidden_paths: Vec::new(),
            ..SecurityPolicy::default()
        })
    }

    #[test]
    fn finds_img_and_svg_image_references_in_any_quoting() {
        let source = r#"<p><img alt="a" src="a.png"><image xlink:href='b.svg'/><img src=c.jpg></p>
<a href="not-an-image.png">x</a><IMG SRC="http://x/y?a=1&amp;b=2">"#;
        let values: Vec<String> = find_references(source)
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        assert_eq!(values, ["a.png", "b.svg", "c.jpg", "http://x/y?a=1&b=2"]);
    }

    #[test]
    fn classify_skips_data_fragments_and_foreign_schemes() {
        assert!(classify("data:image/png;base64,AAAA").is_none());
        assert!(classify("#frag").is_none());
        assert!(classify("blob:abc").is_none());
        assert!(classify("mailto:a@b").is_none());
        assert!(classify("//cdn.example/x.png").is_none());
        assert!(matches!(classify("https://x/y.png"), Some(Source::Url(_))));
        assert!(matches!(classify("/tmp/a.png"), Some(Source::Local(p)) if p == "/tmp/a.png"));
        assert!(
            matches!(classify("file:///tmp/a.png"), Some(Source::Local(p)) if p == "/tmp/a.png")
        );
        assert!(matches!(classify("img/a.png"), Some(Source::Local(_))));
    }

    #[test]
    fn sniff_accepts_images_and_svg_but_not_text() {
        assert_eq!(sniff_mime(PNG_1X1), Some("image/png"));
        assert_eq!(
            sniff_mime(b"<?xml version=\"1.0\"?>\n<svg xmlns='x'/>"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff_mime(b"<html><body>hi</body></html>"), None);
        assert_eq!(sniff_mime(b"plain text"), None);
    }

    #[tokio::test]
    async fn inlines_a_readable_local_image_and_reports_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        std::fs::write(workspace.join("pic.png"), PNG_1X1).unwrap();
        std::fs::write(workspace.join("notes.txt"), "hello").unwrap();
        let inliner = ImageInliner::new(Some(policy_for(workspace.clone())), None);

        let source = r#"<img src="pic.png"><img src="pic.png"><img src="notes.txt"><img src="missing.png"><img src="https://example.com/a.png">"#;
        let result = inliner.inline("html", source).await;

        let data = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(PNG_1X1)
        );
        assert_eq!(result.content.matches(&data).count(), 2);
        assert!(result.content.contains(r#"src="notes.txt""#));
        assert!(
            result
                .content
                .contains(r#"src="https://example.com/a.png""#)
        );
        assert_eq!(result.notes.len(), 4);
        assert!(matches!(
            result.notes[0].outcome,
            ImageOutcome::Inlined { .. }
        ));
        assert!(
            matches!(&result.notes[1].outcome, ImageOutcome::Left(r) if r.contains("not a png"))
        );
        assert!(
            matches!(&result.notes[2].outcome, ImageOutcome::Left(r) if r.contains("cannot open"))
        );
        assert!(
            matches!(&result.notes[3].outcome, ImageOutcome::Left(r) if r.contains("web_fetch is disabled"))
        );
        assert!(
            result
                .summary()
                .contains("pic.png: inlined (png 1×1, 29 bytes)"),
            "{}",
            result.summary()
        );
    }

    #[tokio::test]
    async fn refuses_files_outside_the_agent_policy() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().canonicalize().unwrap().join("secret.png");
        std::fs::write(&outside_file, PNG_1X1).unwrap();
        let policy = Arc::new(SecurityPolicy {
            workspace_dir: workspace.path().canonicalize().unwrap(),
            workspace_only: true,
            allowed_roots: Vec::new(),
            forbidden_paths: Vec::new(),
            ..SecurityPolicy::default()
        });
        let inliner = ImageInliner::new(Some(policy), None);
        let source = format!(r#"<img src="{}">"#, outside_file.display());
        let result = inliner.inline("html", &source).await;
        assert_eq!(result.content, source);
        assert!(matches!(&result.notes[0].outcome, ImageOutcome::Left(r) if r.contains("outside")));
    }

    #[tokio::test]
    async fn leaves_text_frames_alone() {
        let inliner = ImageInliner::new(None, None);
        let result = inliner.inline("markdown", "![x](a.png)").await;
        assert_eq!(result.content, "![x](a.png)");
        assert!(result.notes.is_empty());
        assert!(result.summary().is_empty());
    }
}
