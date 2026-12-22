//! State's logo and icons (built by tools/logo.py into web/brand/), at the addresses browsers,
//! phones and install prompts look for, on both the local server and the cloud.

use axum::{
    http::header,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};

/// (address, content type, bytes)
const FILES: &[(&str, &str, &[u8])] = &[
    ("/favicon.ico", "image/x-icon", include_bytes!("../web/brand/favicon.ico")),
    ("/favicon.svg", "image/svg+xml", include_bytes!("../web/brand/favicon.svg")),
    ("/apple-touch-icon.png", "image/png", include_bytes!("../web/brand/apple-touch-icon.png")),
    ("/icon-192.png", "image/png", include_bytes!("../web/brand/icon-192.png")),
    ("/icon-512.png", "image/png", include_bytes!("../web/brand/icon-512.png")),
    ("/icon-maskable-512.png", "image/png", include_bytes!("../web/brand/icon-maskable-512.png")),
    ("/site.webmanifest", "application/manifest+json", include_bytes!("../web/brand/site.webmanifest")),
    ("/brand/logo.svg", "image/svg+xml", include_bytes!("../web/brand/logo.svg")),
    ("/brand/logo-square.svg", "image/svg+xml", include_bytes!("../web/brand/logo-square.svg")),
    ("/brand/mark.svg", "image/svg+xml", include_bytes!("../web/brand/mark.svg")),
    ("/brand/logo-512.png", "image/png", include_bytes!("../web/brand/logo-512.png")),
    ("/brand/logo-1024.png", "image/png", include_bytes!("../web/brand/logo-1024.png")),
];

fn serve(ctype: &'static str, bytes: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "public, max-age=86400")], bytes).into_response()
}

/// Adds the icon routes to a router.
pub fn routes<S: Clone + Send + Sync + 'static>(mut r: Router<S>) -> Router<S> {
    for &(path, ctype, bytes) in FILES {
        r = r.route(path, get(move || async move { serve(ctype, bytes) }));
    }
    r
}

#[cfg(test)]
mod tests {
    /// The `<head>` lines every page carries for its icons (web/*.html and the docs template).
    const HEAD: &str = r##"<link rel="icon" href="/favicon.ico" sizes="48x48">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<link rel="manifest" href="/site.webmanifest">
<meta name="theme-color" content="#111111">"##;

    #[test]
    fn every_page_links_the_icons_that_are_served() {
        for line in HEAD.lines().filter_map(|l| l.split("href=\"").nth(1)) {
            let href = line.split('"').next().unwrap();
            assert!(super::FILES.iter().any(|(p, _, _)| *p == href), "{href} is linked but not served");
        }
        for page in [crate::docs::TEMPLATE, crate::cloud_api::LANDING, crate::cloud_api::APP, crate::cloud_api::PRIVACY, crate::cloud_api::TERMS, crate::api::INDEX] {
            assert!(page.contains(HEAD), "a page lacks the icon links");
        }
    }
}
