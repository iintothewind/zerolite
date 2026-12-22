//! `POST /api/upload?agent=<alias>&name=<file name>` — web dashboard file upload.
//!
//! Accepts raw file bytes in the request body, types them by their content
//! (never the client-declared Content-Type or filename), and writes them to
//! `/tmp/zeroclaw/<agent>/uploads/` (falling back to `<agent workspace>/webui_uploads/`
//! when that directory is unusable) under a server-generated `zerolite_<uuid>`
//! name. Accepted, by content only:
//!
//! - images the provider can send (PNG, JPEG, GIF, WebP), answered with the
//!   `[IMAGE:<path>]` marker the multimodal provider path resolves into image
//!   content at request time (`zeroclaw_providers::multimodal`);
//! - documents the agent reads with its tools: PDF, Office Open XML
//!   (docx/xlsx/pptx, macro-free), OpenDocument (odt/ods/odp), and UTF-8 text
//!   (source code and scripts included), answered with the
//!   `[Document: <name>] <path>` marker channels already use.
//!
//! Everything else is refused: executables, archives, media, legacy Office
//! files (their container is the one Windows installers use). The design
//! record is `docs/design/agent-temp-dir.md` R8.
//!
//! Image acceptance is decided by [`zeroclaw_api::media::image_mime_from_magic`]
//! filtered through [`zeroclaw_api::media::is_provider_image_mime`] — the same
//! canonical contract channels consult — so this endpoint can never save an
//! image the provider loader would then drop. The saved file's extension comes
//! from the detected type (for text, from the client name when it is a plain
//! extension), and the client name only ever appears in the marker, cleaned.

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read};
use zeroclaw_api::media::{image_mime_from_magic, is_provider_image_mime};

use super::AppState;
use super::api::require_auth;

/// Hard ceiling for the route's body limit, matching the upper clamp of
/// `MultimodalConfig::effective_max_image_size_mb` (20 MB). Images are held to the
/// configured multimodal limit inside the handler; documents to this ceiling.
pub const UPLOAD_BODY_CEILING_BYTES: usize = 20 * 1024 * 1024;

/// Largest document (PDF, Office, OpenDocument, text) the dashboard accepts.
pub const MAX_DOCUMENT_BYTES: usize = UPLOAD_BODY_CEILING_BYTES;

/// Longest file name shown in a `[Document: …]` marker, in characters.
const MAX_DISPLAY_NAME_CHARS: usize = 120;

/// What the refusal message lists.
const ACCEPTED_KINDS: &str = "images (PNG, JPEG, GIF, WebP), PDF, Word/Excel/PowerPoint \
     (docx, xlsx, pptx), OpenDocument (odt, ods, odp), and UTF-8 text files";

#[derive(Deserialize)]
pub struct UploadQuery {
    /// Configured agent alias whose workspace receives the file. Required —
    /// mirrors the WebSocket chat contract (`/ws/chat?agent=`): no default
    /// agent exists.
    pub agent: Option<String>,
    /// The user's file name. Shown in the `[Document: …]` marker (cleaned) and
    /// the source of a text file's extension; never part of the saved path.
    pub name: Option<String>,
}

#[derive(Serialize)]
pub struct UploadResponse {
    /// Absolute path of the saved file.
    pub path: String,
    /// `[IMAGE:<path>]` or `[Document: <name>] <path>`, ready to embed in a
    /// chat message.
    pub marker: String,
    /// `image` or `document`.
    pub kind: &'static str,
}

/// Why an upload payload was refused. Carries everything the HTTP layer needs
/// so the decision itself stays pure and unit-testable.
#[derive(Debug, PartialEq, Eq)]
pub enum UploadReject {
    Empty,
    TooLarge { limit_bytes: usize, image: bool },
    Executable,
    Unsupported,
}

/// What an accepted payload is, and the extension its saved file gets.
#[derive(Debug, PartialEq, Eq)]
pub enum Accepted {
    Image(&'static str),
    Document(String),
}

impl Accepted {
    fn ext(&self) -> &str {
        match self {
            Accepted::Image(ext) => ext,
            Accepted::Document(ext) => ext,
        }
    }
}

/// The whole acceptance decision. Pure: the type comes from the bytes alone;
/// `name` only supplies a text file's extension, so a client name or
/// Content-Type can never widen acceptance.
pub fn classify_upload(
    data: &[u8],
    name: Option<&str>,
    max_image_bytes: usize,
    max_document_bytes: usize,
) -> Result<Accepted, UploadReject> {
    if data.is_empty() {
        return Err(UploadReject::Empty);
    }
    let too_large =
        |limit_bytes: usize, image: bool| Err(UploadReject::TooLarge { limit_bytes, image });
    if let Some(mime) = image_mime_from_magic(data).filter(|mime| is_provider_image_mime(mime)) {
        if data.len() > max_image_bytes {
            return too_large(max_image_bytes, true);
        }
        return match mime {
            "image/png" => Ok(Accepted::Image("png")),
            "image/jpeg" => Ok(Accepted::Image("jpg")),
            "image/gif" => Ok(Accepted::Image("gif")),
            "image/webp" => Ok(Accepted::Image("webp")),
            _ => Err(UploadReject::Unsupported),
        };
    }
    if is_executable(data) {
        return Err(UploadReject::Executable);
    }
    if data.len() > max_document_bytes {
        return too_large(max_document_bytes, false);
    }
    if data.starts_with(b"%PDF-") {
        return Ok(Accepted::Document("pdf".into()));
    }
    if data.starts_with(b"PK\x03\x04") {
        return office_extension(data)
            .map(|ext| Accepted::Document(ext.into()))
            .ok_or(UploadReject::Unsupported);
    }
    if is_utf8_text(data) {
        return Ok(Accepted::Document(text_extension(name)));
    }
    Err(UploadReject::Unsupported)
}

/// Native executables and WebAssembly, by their headers: ELF, Windows PE
/// (`MZ`), Mach-O (both byte orders, 32/64-bit, and universal), wasm.
fn is_executable(data: &[u8]) -> bool {
    const HEADERS: &[&[u8]] = &[
        b"\x7fELF",
        b"MZ",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"\x00asm",
    ];
    HEADERS.iter().any(|header| data.starts_with(header))
}

/// UTF-8 (an optional BOM allowed) without NUL bytes. UTF-16 text has NULs
/// and is refused with the binaries.
fn is_utf8_text(data: &[u8]) -> bool {
    let body = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    !body.contains(&0) && std::str::from_utf8(body).is_ok()
}

/// The extension of a zip that is a macro-free Office Open XML or OpenDocument
/// file; `None` for any other zip (plain archives, jar, apk, macro-enabled
/// Office files).
fn office_extension(data: &[u8]) -> Option<&'static str> {
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).ok()?;
    let names: Vec<String> = archive
        .file_names()
        .filter_map(Result::ok)
        .map(|name| name.into_owned())
        .collect();
    let has = |name: &str| names.iter().any(|n| n == name);
    let has_dir = |dir: &str| names.iter().any(|n| n.starts_with(dir));
    if has("[Content_Types].xml") {
        // Macros live in vbaProject.bin; those files are code carriers.
        if names.iter().any(|n| n.ends_with("vbaProject.bin")) {
            return None;
        }
        return if has_dir("word/") {
            Some("docx")
        } else if has_dir("xl/") {
            Some("xlsx")
        } else if has_dir("ppt/") {
            Some("pptx")
        } else {
            None
        };
    }
    let mut mimetype = String::new();
    archive
        .by_name("mimetype")
        .ok()?
        .take(128)
        .read_to_string(&mut mimetype)
        .ok()?;
    match mimetype.trim() {
        "application/vnd.oasis.opendocument.text" => Some("odt"),
        "application/vnd.oasis.opendocument.spreadsheet" => Some("ods"),
        "application/vnd.oasis.opendocument.presentation" => Some("odp"),
        _ => None,
    }
}

/// A text file keeps the client's extension when it is plain (1–10 ASCII
/// letters or digits); otherwise it is saved as `.txt`.
fn text_extension(name: Option<&str>) -> String {
    name.and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            (1..=10).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| "txt".into())
}

/// The client's file name as shown in a `[Document: …]` marker: the last path
/// component, without control characters or brackets (which would end the
/// marker), whitespace collapsed, at most [`MAX_DISPLAY_NAME_CHARS`].
pub fn display_name(name: Option<&str>, ext: &str) -> String {
    let base = name
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '[' | ']') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let shown: String = cleaned.chars().take(MAX_DISPLAY_NAME_CHARS).collect();
    if shown.is_empty() {
        format!("file.{ext}")
    } else {
        shown
    }
}

pub async fn handle_upload(
    State(state): State<AppState>,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<UploadResponse>, (StatusCode, Json<serde_json::Value>)> {
    require_auth(&state, &headers)?;

    let Some(agent_alias) = query
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|alias| !alias.is_empty())
    else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "missing_agent",
            "Missing required `agent` query parameter — pass `?agent=<alias>` \
             matching a configured [agents.<alias>] entry.",
        ));
    };

    // Resolve workspace and image size limit from live config at use time.
    let (workspace, max_image_bytes, policy) = {
        let cfg = state.config.read();
        if cfg.agent(agent_alias).is_none() {
            return Err(err(
                StatusCode::NOT_FOUND,
                "unknown_agent",
                &format!(
                    "Unknown agent `{agent_alias}` — no [agents.{agent_alias}] entry configured."
                ),
            ));
        }
        let max_image_size_mb = cfg.multimodal.effective_max_image_size_mb();
        (
            cfg.agent_workspace_dir(agent_alias),
            max_image_size_mb.saturating_mul(1024 * 1024),
            zeroclaw_config::policy::SecurityPolicy::for_agent(&cfg, agent_alias).ok(),
        )
    };

    let client_name = query.name.as_deref();
    let accepted = classify_upload(&body, client_name, max_image_bytes, MAX_DOCUMENT_BYTES)
        .map_err(|reject| match reject {
            UploadReject::Empty => {
                err(StatusCode::BAD_REQUEST, "empty_body", "Empty request body.")
            }
            UploadReject::TooLarge {
                limit_bytes,
                image: true,
            } => err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                &format!(
                    "Image exceeds the configured multimodal.max_image_size_mb limit ({limit_bytes} bytes)."
                ),
            ),
            UploadReject::TooLarge {
                limit_bytes,
                image: false,
            } => err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                &format!("File exceeds the {limit_bytes}-byte upload limit."),
            ),
            UploadReject::Executable => err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                &format!("Executable files are not accepted — accepted: {ACCEPTED_KINDS}."),
            ),
            UploadReject::Unsupported => err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                &format!("Unsupported file — accepted: {ACCEPTED_KINDS}."),
            ),
        })?;
    let ext = accepted.ext();

    // `/tmp/zeroclaw/<agent>/uploads` when the agent's policy permits it,
    // otherwise the workspace's `webui_uploads`.
    let fallback = workspace.join("webui_uploads");
    let save_dir = match &policy {
        Some(policy) => {
            policy.agent_file_dir(zeroclaw_config::policy::AGENT_TEMP_UPLOADS, &fallback)
        }
        None => fallback,
    };
    if let Err(e) = tokio::fs::create_dir_all(&save_dir).await {
        ::zeroclaw_log::record!(
            WARN,
            ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Note)
                .with_outcome(::zeroclaw_log::EventOutcome::Unknown)
                .with_attrs(::serde_json::json!({"error": zeroclaw_runtime::security::scrub(&format!("{e}"))})),
            "Failed to create upload directory"
        );
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "upload_io_error",
            "Failed to create upload directory.",
        ));
    }

    // Server-generated name; the detected extension keeps name and payload in
    // agreement, and nothing from the client but a plain text extension
    // reaches the filesystem path.
    let file_name = format!("zerolite_{}.{ext}", uuid::Uuid::new_v4().simple());
    let local_path = save_dir.join(&file_name);
    if let Err(e) = tokio::fs::write(&local_path, &body).await {
        ::zeroclaw_log::record!(
            WARN,
            ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Note)
                .with_outcome(::zeroclaw_log::EventOutcome::Unknown)
                .with_attrs(::serde_json::json!({"error": zeroclaw_runtime::security::scrub(&format!("{e}"))})),
            "Failed to save webui upload"
        );
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "upload_io_error",
            "Failed to save upload.",
        ));
    }

    let path = local_path.display().to_string();
    let (marker, kind) = match &accepted {
        Accepted::Image(_) => (format!("[IMAGE:{path}]"), "image"),
        Accepted::Document(ext) => (
            format!("[Document: {}] {path}", display_name(client_name, ext)),
            "document",
        ),
    };
    Ok(Json(UploadResponse { path, marker, kind }))
}

/// `{code, message}` mirrors the structured error envelope the dashboard's
/// central `apiFetch` already parses into a typed `ApiError`.
fn err(status: StatusCode, code: &str, message: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        status,
        Json(serde_json::json!({ "code": code, "message": message })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0];
    const GIF: &[u8] = b"GIF89a\x00\x00";
    const WEBP: &[u8] = b"RIFF\x00\x00\x00\x00WEBP";
    const BMP: &[u8] = b"BM\x00\x00\x00\x00";
    const MB: usize = 1024 * 1024;

    fn classify(data: &[u8], name: Option<&str>) -> Result<Accepted, UploadReject> {
        classify_upload(data, name, MB, MB)
    }

    fn doc(ext: &str) -> Result<Accepted, UploadReject> {
        Ok(Accepted::Document(ext.into()))
    }

    /// A zip holding `entries` (name, content), stored or deflated.
    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            for (name, content) in entries {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                zip.start_file(*name, options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn accepts_the_four_provider_formats_with_matching_extensions() {
        assert_eq!(classify(PNG, None), Ok(Accepted::Image("png")));
        assert_eq!(classify(JPEG, None), Ok(Accepted::Image("jpg")));
        assert_eq!(classify(GIF, None), Ok(Accepted::Image("gif")));
        assert_eq!(classify(WEBP, None), Ok(Accepted::Image("webp")));
    }

    #[test]
    fn the_client_name_never_changes_what_a_payload_is() {
        assert_eq!(
            classify(PNG, Some("report.pdf")),
            Ok(Accepted::Image("png"))
        );
        assert_eq!(
            classify(b"\x7fELF\x02\x01", Some("notes.txt")),
            Err(UploadReject::Executable)
        );
    }

    #[test]
    fn rejects_empty_body() {
        assert_eq!(classify(&[], None), Err(UploadReject::Empty));
    }

    #[test]
    fn images_use_the_image_limit_and_documents_their_own() {
        assert_eq!(
            classify_upload(PNG, None, PNG.len() - 1, MB),
            Err(UploadReject::TooLarge {
                limit_bytes: PNG.len() - 1,
                image: true
            })
        );
        // Exactly at the limit is allowed.
        assert_eq!(
            classify_upload(PNG, None, PNG.len(), MB),
            Ok(Accepted::Image("png"))
        );
        let text = b"hello world";
        assert_eq!(
            classify_upload(text, None, MB, text.len() - 1),
            Err(UploadReject::TooLarge {
                limit_bytes: text.len() - 1,
                image: false
            })
        );
        // A document is not held to the (smaller) image limit.
        assert_eq!(classify_upload(text, None, 1, text.len()), doc("txt"));
    }

    #[test]
    fn rejects_executables_by_header() {
        for header in [
            &b"\x7fELF\x02\x01\x01"[..],
            b"MZ\x90\x00\x03",
            b"\xcf\xfa\xed\xfe\x07\x00",
            b"\xfe\xed\xfa\xce\x00",
            b"\xca\xfe\xba\xbe\x00\x00",
            b"\x00asm\x01\x00\x00\x00",
        ] {
            assert_eq!(
                classify(header, Some("x.txt")),
                Err(UploadReject::Executable),
                "{header:?}"
            );
        }
    }

    #[test]
    fn accepts_pdf() {
        assert_eq!(
            classify(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n", Some("a.pdf")),
            doc("pdf")
        );
    }

    #[test]
    fn accepts_utf8_text_and_scripts_keeping_a_plain_extension() {
        assert_eq!(classify(b"# Title\n\nbody", Some("notes.md")), doc("md"));
        assert_eq!(
            classify(b"#!/bin/sh\necho hi\n", Some("deploy.SH")),
            doc("sh")
        );
        assert_eq!(
            classify("\u{feff}a,b\n1,2\n".as_bytes(), Some("data.csv")),
            doc("csv")
        );
        assert_eq!(
            classify("中文内容".as_bytes(), Some("说明.txt")),
            doc("txt")
        );
        assert_eq!(classify(b"plain text", None), doc("txt"));
        // An extension that is not plain falls back to .txt.
        assert_eq!(classify(b"x", Some("a.tar.g z")), doc("txt"));
        assert_eq!(classify(b"x", Some("noext")), doc("txt"));
        assert_eq!(classify(b"x", Some("a.verylongextension")), doc("txt"));
        // SVG is text the agent can read; it is not sent as an image.
        assert_eq!(
            classify(b"<svg xmlns='http://www.w3.org/2000/svg'/>", Some("i.svg")),
            doc("svg")
        );
    }

    #[test]
    fn rejects_binaries_that_are_not_accepted_documents() {
        // BMP sniffs as an image the provider path refuses to send.
        assert_eq!(classify(BMP, None), Err(UploadReject::Unsupported));
        // UTF-16 text, gzip, 7z, legacy Office / MSI, invalid UTF-8.
        assert_eq!(
            classify(b"\xff\xfeh\x00i\x00", None),
            Err(UploadReject::Unsupported)
        );
        assert_eq!(
            classify(b"\x1f\x8b\x08\x00", None),
            Err(UploadReject::Unsupported)
        );
        assert_eq!(
            classify(b"7z\xbc\xaf\x27\x1c", None),
            Err(UploadReject::Unsupported)
        );
        assert_eq!(
            classify(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", Some("a.doc")),
            Err(UploadReject::Unsupported)
        );
        assert_eq!(
            classify(b"abc\xff\xfe", None),
            Err(UploadReject::Unsupported)
        );
    }

    #[test]
    fn tells_office_and_opendocument_files_from_other_zips() {
        let docx = zip_of(&[
            ("[Content_Types].xml", b"<Types/>"),
            ("word/document.xml", b"<w/>"),
        ]);
        let xlsx = zip_of(&[
            ("[Content_Types].xml", b"<Types/>"),
            ("xl/workbook.xml", b"<x/>"),
        ]);
        let pptx = zip_of(&[
            ("[Content_Types].xml", b"<Types/>"),
            ("ppt/presentation.xml", b"<p/>"),
        ]);
        assert_eq!(classify(&docx, Some("a.zip")), doc("docx"));
        assert_eq!(classify(&xlsx, None), doc("xlsx"));
        assert_eq!(classify(&pptx, None), doc("pptx"));
        let odt = zip_of(&[
            ("mimetype", b"application/vnd.oasis.opendocument.text"),
            ("content.xml", b"<c/>"),
        ]);
        let ods = zip_of(&[(
            "mimetype",
            b"application/vnd.oasis.opendocument.spreadsheet",
        )]);
        let odp = zip_of(&[(
            "mimetype",
            b"application/vnd.oasis.opendocument.presentation",
        )]);
        assert_eq!(classify(&odt, None), doc("odt"));
        assert_eq!(classify(&ods, None), doc("ods"));
        assert_eq!(classify(&odp, None), doc("odp"));

        // Macro-enabled Office, a jar, an apk-like zip, a plain archive.
        let docm = zip_of(&[
            ("[Content_Types].xml", b"<Types/>"),
            ("word/document.xml", b"<w/>"),
            ("word/vbaProject.bin", b"\x00"),
        ]);
        let jar = zip_of(&[
            ("META-INF/MANIFEST.MF", b"Main-Class: A\n"),
            ("A.class", b"\xca\xfe"),
        ]);
        let apk = zip_of(&[
            ("AndroidManifest.xml", b"\x03\x00"),
            ("classes.dex", b"dex\n"),
        ]);
        let plain = zip_of(&[("readme.txt", b"hi")]);
        for zip in [&docm, &jar, &apk, &plain] {
            assert_eq!(
                classify(zip, Some("a.docx")),
                Err(UploadReject::Unsupported)
            );
        }
        // A truncated zip is refused, not an error.
        assert_eq!(
            classify(b"PK\x03\x04garbage", None),
            Err(UploadReject::Unsupported)
        );
    }

    #[test]
    fn display_name_is_cleaned_and_bounded() {
        assert_eq!(display_name(Some("report.pdf"), "pdf"), "report.pdf");
        assert_eq!(display_name(Some("../../etc/passwd"), "txt"), "passwd");
        assert_eq!(
            display_name(Some("C:\\Users\\me\\a b.docx"), "docx"),
            "a b.docx"
        );
        assert_eq!(
            display_name(Some("x] [IMAGE:evil.png"), "txt"),
            "x IMAGE:evil.png"
        );
        assert_eq!(display_name(Some("a\nb\tc.txt"), "txt"), "a b c.txt");
        assert_eq!(display_name(None, "pdf"), "file.pdf");
        assert_eq!(display_name(Some("  "), "md"), "file.md");
        let long = "长".repeat(300);
        assert_eq!(
            display_name(Some(&long), "txt").chars().count(),
            MAX_DISPLAY_NAME_CHARS
        );
    }
}
