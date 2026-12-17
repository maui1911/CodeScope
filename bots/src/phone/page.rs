//! The phone page's own files, in the binary. They hold nothing of the host's, so they are served
//! before a phone is paired; what they show, they ask for like anyone else.

use axum::Router;
use axum::http::{HeaderName, header};
use axum::body::Bytes;
use axum::routing::get;
use sha2::{Digest, Sha256};

/// What the page may do in the browser: load its own files and talk to its own address. It can
/// build no HTML from text either (`require-trusted-types-for`), so what a customer wrote stays
/// text even if the script slips. `worker` is the one policy it makes, for its own `sw.js`.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                      connect-src 'self'; manifest-src 'self'; worker-src 'self'; \
                      base-uri 'none'; form-action 'none'; frame-ancestors 'none'; \
                      require-trusted-types-for 'script'; trusted-types worker";

const SCRIPT: &str = "text/javascript; charset=utf-8";
const MANIFEST: &str = "application/manifest+json";

pub(super) const FILES: [(&str, &str, &[u8]); 12] = [
    ("/", "text/html; charset=utf-8", include_bytes!("page/index.html")),
    ("/app.js", SCRIPT, include_bytes!("page/app.js")),
    ("/read.js", SCRIPT, include_bytes!("page/read.js")),
    ("/self.js", SCRIPT, include_bytes!("page/self.js")),
    ("/connect.js", SCRIPT, include_bytes!("page/connect.js")),
    ("/cockpit.js", SCRIPT, include_bytes!("page/cockpit.js")),
    ("/sw.js", SCRIPT, include_bytes!("page/sw.js")),
    ("/style.css", "text/css; charset=utf-8", include_bytes!("page/style.css")),
    ("/manifest.webmanifest", MANIFEST, include_bytes!("page/manifest.webmanifest")),
    ("/logo.svg", "image/svg+xml", include_bytes!("page/logo.svg")),
    ("/icon-192.png", "image/png", include_bytes!("page/icon-192.png")),
    ("/icon-512.png", "image/png", include_bytes!("page/icon-512.png")),
];

/// `sw.js` with the release it keeps: a digest of every file, so a page is never made of two.
fn worker() -> String {
    let mut digest = Sha256::new();
    for (path, _, bytes) in FILES {
        digest.update(path);
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    let release = &crate::passkey::encode(&digest.finalize())[..16];
    format!("const RELEASE = '{release}';\n{}", include_str!("page/sw.js"))
}

#[cfg(test)]
#[test]
fn the_service_worker_names_its_release_and_keeps_only_files_the_host_has() {
    let worker = worker();
    let (release, rest) = worker.split_once('\n').unwrap();
    assert!(release.starts_with("const RELEASE = '") && release.len() > 30, "{release}");
    let list = rest.split_once("const FILES = [").unwrap().1.split_once(']').unwrap().0;
    for path in list.split(", ").map(|path| path.trim_matches('\'')) {
        assert!(FILES.iter().any(|(known, ..)| *known == path), "{path}");
    }
}

pub(super) fn router() -> Router {
    let files = FILES.into_iter().map(|(path, kind, bytes)| match path {
        "/sw.js" => (path, kind, Bytes::from(worker())),
        _ => (path, kind, Bytes::from_static(bytes)),
    });
    files.fold(Router::new(), |router, (path, kind, bytes)| {
        let headers: [(HeaderName, &str); 2] =
            [(header::CONTENT_TYPE, kind), (header::CONTENT_SECURITY_POLICY, POLICY)];
        router.route(path, get(move || async move { (headers, bytes.clone()) }))
    })
}
