use axum::extract::Request;
use axum::http::HeaderValue;
use axum::http::header::{HeaderMap, HeaderName};
use axum::middleware::Next;
use axum::response::Response;

const DASHBOARD_CSP: &str = "default-src 'self'; \
     script-src 'self' 'unsafe-inline'; \
     style-src 'self' 'unsafe-inline'; \
     img-src 'self' data: https: http:; \
     font-src 'self'; \
     connect-src 'self' ws: wss:; \
     object-src 'none'; \
     frame-ancestors 'none'; \
     base-uri 'none'; \
     form-action 'self'";

/// The CSP of the Canvas window page when `[canvas] allow_network` is on.
///
/// A canvas frame is an `srcdoc` iframe, and an `srcdoc` document inherits
/// its parent's CSP on top of its own: with the dashboard CSP above, a frame
/// could never load an http(s) script or `fetch` cross-origin, whatever its
/// own policy says. Only this page widens `script-src`, `style-src`,
/// `font-src` (CDN libraries, web font stylesheets and their fonts) and
/// `connect-src`; every other dashboard page keeps [`DASHBOARD_CSP`].
pub(crate) fn canvas_page_network_csp() -> String {
    DASHBOARD_CSP
        .replace(
            "script-src 'self' 'unsafe-inline';",
            "script-src 'self' 'unsafe-inline' https: http:;",
        )
        .replace(
            "style-src 'self' 'unsafe-inline';",
            "style-src 'self' 'unsafe-inline' https: http:;",
        )
        .replace("font-src 'self';", "font-src 'self' data: https: http:;")
        .replace(
            "connect-src 'self' ws: wss:;",
            "connect-src 'self' ws: wss: https: http:;",
        )
}

const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    ("referrer-policy", "no-referrer"),
    ("content-security-policy", DASHBOARD_CSP),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-permitted-cross-domain-policies", "none"),
    (
        "permissions-policy",
        "geolocation=(), microphone=(self), on-device-speech-recognition=(self), camera=()",
    ),
];

const HSTS_HEADER: (&str, &str) = (
    "strict-transport-security",
    "max-age=63072000; includeSubDomains",
);

pub async fn apply(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    inject(response.headers_mut(), false);
    response
}

pub async fn apply_with_hsts(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    inject(response.headers_mut(), true);
    response
}

pub(crate) fn inject(headers: &mut HeaderMap, hsts: bool) {
    for (name, value) in SECURITY_HEADERS {
        set_if_absent(headers, name, value);
    }
    if hsts {
        set_if_absent(headers, HSTS_HEADER.0, HSTS_HEADER.1);
    }
}

fn set_if_absent(headers: &mut HeaderMap, name: &'static str, value: &'static str) {
    let header_name = HeaderName::from_static(name);
    if headers.contains_key(&header_name) {
        return;
    }
    headers.insert(header_name, HeaderValue::from_static(value));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_network_csp_widens_only_network_directives() {
        let csp = canvas_page_network_csp();
        assert!(csp.contains("script-src 'self' 'unsafe-inline' https: http:;"));
        assert!(csp.contains("style-src 'self' 'unsafe-inline' https: http:;"));
        assert!(csp.contains("font-src 'self' data: https: http:;"));
        assert!(csp.contains("connect-src 'self' ws: wss: https: http:;"));
        assert_ne!(csp, DASHBOARD_CSP);
        // Everything else is the dashboard policy, unchanged.
        fn rest(policy: &str) -> Vec<&str> {
            policy
                .split(';')
                .map(str::trim)
                .filter(|d| {
                    !["script-src", "style-src", "font-src", "connect-src"]
                        .iter()
                        .any(|widened| d.starts_with(widened))
                })
                .collect()
        }
        assert_eq!(rest(&csp), rest(DASHBOARD_CSP));
    }

    #[test]
    fn a_handler_csp_is_not_overwritten() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-security-policy",
            HeaderValue::from_str(&canvas_page_network_csp()).unwrap(),
        );
        inject(&mut headers, false);
        assert_eq!(
            headers.get("content-security-policy").unwrap(),
            canvas_page_network_csp().as_str()
        );
    }

    #[test]
    fn injects_baseline_headers_without_hsts() {
        let mut headers = HeaderMap::new();
        inject(&mut headers, false);
        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");
        assert!(headers.get("strict-transport-security").is_none());
    }

    #[test]
    fn csp_permits_same_origin_dashboard_assets() {
        let mut headers = HeaderMap::new();
        inject(&mut headers, false);
        let csp = headers
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("img-src 'self' data: https: http:"));
        assert!(csp.contains("connect-src 'self' ws: wss:"));
        assert!(csp.contains("frame-ancestors 'none'"));
    }

    #[test]
    fn speech_permission_is_same_origin_only() {
        let mut headers = HeaderMap::new();
        inject(&mut headers, false);
        assert_eq!(
            headers.get("permissions-policy").unwrap(),
            "geolocation=(), microphone=(self), on-device-speech-recognition=(self), camera=()"
        );
    }

    #[test]
    fn injects_hsts_only_when_requested() {
        let mut headers = HeaderMap::new();
        inject(&mut headers, true);
        assert_eq!(
            headers.get("strict-transport-security").unwrap(),
            "max-age=63072000; includeSubDomains"
        );
    }

    #[test]
    fn preserves_existing_header_values() {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static("default-src 'self'"),
        );
        inject(&mut headers, false);
        assert_eq!(
            headers.get("content-security-policy").unwrap(),
            "default-src 'self'"
        );
    }
}
