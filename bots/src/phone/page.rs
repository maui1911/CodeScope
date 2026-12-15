//! The phone page's own files, in the binary. They hold nothing of the host's, so they are served
//! before a phone is paired; what they show, they ask for like anyone else.

use axum::Router;
use axum::http::{HeaderName, header};
use axum::routing::get;

/// What the page may do in the browser: load its own files and talk to its own address. It can
/// build no HTML from text either (`require-trusted-types-for`), so what a customer wrote stays
/// text even if the script slips. `worker` is the one policy it makes, for its own `sw.js`.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                      connect-src 'self'; manifest-src 'self'; worker-src 'self'; \
                      base-uri 'none'; form-action 'none'; frame-ancestors 'none'; \
                      require-trusted-types-for 'script'; trusted-types worker";

const SCRIPT: &str = "text/javascript; charset=utf-8";
const MANIFEST: &str = "application/manifest+json";

pub(super) const FILES: [(&str, &str, &[u8]); 9] = [
    ("/", "text/html; charset=utf-8", include_bytes!("page/index.html")),
    ("/app.js", SCRIPT, include_bytes!("page/app.js")),
    ("/read.js", SCRIPT, include_bytes!("page/read.js")),
    ("/sw.js", SCRIPT, include_bytes!("page/sw.js")),
    ("/style.css", "text/css; charset=utf-8", include_bytes!("page/style.css")),
    ("/manifest.webmanifest", MANIFEST, include_bytes!("page/manifest.webmanifest")),
    ("/logo.svg", "image/svg+xml", include_bytes!("page/logo.svg")),
    ("/icon-192.png", "image/png", include_bytes!("page/icon-192.png")),
    ("/icon-512.png", "image/png", include_bytes!("page/icon-512.png")),
];

pub(super) fn router() -> Router {
    FILES.into_iter().fold(Router::new(), |router, (path, kind, bytes)| {
        let headers: [(HeaderName, &str); 2] =
            [(header::CONTENT_TYPE, kind), (header::CONTENT_SECURITY_POLICY, POLICY)];
        router.route(path, get(move || async move { (headers, bytes) }))
    })
}
