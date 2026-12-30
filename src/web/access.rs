//! Shared origin policy. Each listener owns a distinct host and token.
use super::Panel;
use anyhow::{Context, Result, ensure};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

pub(super) fn project_id(headers: &HeaderMap) -> Result<&str> {
    ensure!(
        headers.get_all("x-hiai-project").iter().count() == 1,
        "请指定唯一项目"
    );
    headers
        .get("x-hiai-project")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .context("请从项目库选择项目")
}

pub(super) fn allow(
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    host: &str,
    auth: &str,
) -> bool {
    let origin = format!("http://{host}");
    if headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(host) {
        return false;
    }
    if let Some(value) = headers.get(header::ORIGIN) {
        if value.as_bytes() != origin.as_bytes() {
            return false;
        }
    } else if method == Method::POST {
        return false;
    }
    if headers
        .get("sec-fetch-site")
        .is_some_and(|v| v != "same-origin" && v != "none")
    {
        return false;
    }
    if path.starts_with("/api/")
        && !headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| v.as_bytes() == auth.as_bytes())
    {
        return false;
    }
    true
}
pub(super) async fn secure(State(s): State<Panel>, req: Request, next: Next) -> Response {
    if !allow(
        req.headers(),
        req.method(),
        req.uri().path(),
        &s.host,
        &s.auth,
    ) {
        return (
            StatusCode::FORBIDDEN,
            "HIAI: open the URL printed by this instance.",
        )
            .into_response();
    }
    harden(next.run(req).await)
}

pub(super) fn harden(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; connect-src 'self'; img-src 'self' data:"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_api_requires_host_secret_and_same_origin_for_actions() {
        let mut headers = HeaderMap::new();
        let host = "127.0.0.1:48165";
        let key = "Bearer test";
        let method = |h: &HeaderMap, m: Method| allow(h, &m, "/api/action", host, key);
        headers.insert(header::HOST, HeaderValue::from_static(host));
        assert!(!method(&headers, Method::GET));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static(key));
        assert!(method(&headers, Method::GET));
        assert!(!method(&headers, Method::POST));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:48165"),
        );
        assert!(method(&headers, Method::POST));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!method(&headers, Method::POST));
        headers.remove("sec-fetch-site");
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://other.example"),
        );
        assert!(!method(&headers, Method::POST));
        headers.remove(header::ORIGIN);
        headers.insert(
            header::HOST,
            HeaderValue::from_static("other.example:48165"),
        );
        assert!(!method(&headers, Method::GET));
    }
}
