//! r7-webview T3: web-ui source resolution for the web hosting face.
//!
//! Resolution order (first hit wins, logged at info):
//! 1. `OPENBITFUN_GPUI_WEBUI_DEV_URL` — a dev server URL (the desktop dev loop
//!    equivalent: vite serves the same sources on localhost:1422), no
//!    existence check.
//! 2. `OPENBITFUN_GPUI_WEBUI_DIST` — an explicit `dist-gpui-host` directory
//!    override, must contain `index.html`.
//! 3. Conventional locations next to the executable and the working
//!    directory, must contain `index.html` (the root `pnpm run build:gpui-host`
//!    lands there during development):
//!    - `<exe_dir>/dist-gpui-host` — portable archive layout
//!    - `<exe_dir>/../share/openbitfun/dist-gpui-host` — FHS layout
//!      (`/usr/bin` + `/usr/share`, the Debian package)
//!    - `<exe_dir>/../../share/openbitfun/dist-gpui-host` — lib-style layout
//!      (`<prefix>/lib/<name>/<exe>`)
//!    - `<cwd>/dist-gpui-host`
//!
//! No source, no face: the caller degrades loudly instead of guessing.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebUiSource {
    /// A full URL loaded directly (dev loop against the vite dev server).
    DevUrl(String),
    /// A dist directory served through the `dtkasset://localhost/` protocol.
    Dist(PathBuf),
}

const DIST_DIR_NAME: &str = "dist-gpui-host";

/// Reads the environment and probes the conventional locations.
pub fn resolve() -> Option<WebUiSource> {
    let dev_url = std::env::var("OPENBITFUN_GPUI_WEBUI_DEV_URL").ok();
    let dist_override = std::env::var("OPENBITFUN_GPUI_WEBUI_DIST").ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    let candidates = candidate_dirs(exe_dir.as_deref(), cwd.as_deref());
    let source = pick_source(dev_url.as_deref(), dist_override.as_deref(), &candidates);
    match &source {
        Some(WebUiSource::DevUrl(url)) => tracing::info!("web face dev url: {url}"),
        Some(WebUiSource::Dist(dir)) => tracing::info!("web face dist: {}", dir.display()),
        None => tracing::info!("no web face source resolved; web face unavailable"),
    }
    source
}

/// Filesystem candidates in probe order (pure, so the packaged layouts stay
/// covered by unit tests).
fn candidate_dirs(exe_dir: Option<&Path>, cwd: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        // Portable archive: the bundle sits beside the executable.
        candidates.push(dir.to_path_buf());
        // FHS: /usr/bin next to /usr/share/openbitfun (the Debian package).
        candidates.push(dir.join("../share/openbitfun"));
        // lib-style: <prefix>/lib/<name>/<exe> next to <prefix>/share/openbitfun.
        candidates.push(dir.join("../../share/openbitfun"));
    }
    if let Some(dir) = cwd {
        candidates.push(dir.to_path_buf());
    }
    candidates
}

/// Pure resolution core (unit-testable): `Some` dev url wins, then a dist
/// override that actually contains `index.html`, then the first candidate
/// directory containing `index.html`.
pub fn pick_source(
    dev_url: Option<&str>,
    dist_override: Option<&str>,
    candidate_dirs: &[PathBuf],
) -> Option<WebUiSource> {
    if let Some(url) = dev_url.map(str::trim).filter(|url| !url.is_empty()) {
        return Some(WebUiSource::DevUrl(url.to_string()));
    }
    if let Some(dir) = dist_override.map(str::trim).filter(|dir| !dir.is_empty()) {
        let dir = PathBuf::from(dir);
        if has_entry_file(&dir) {
            return Some(WebUiSource::Dist(dir));
        }
        tracing::warn!(
            "OPENBITFUN_GPUI_WEBUI_DIST={} has no index.html; ignoring",
            dir.display()
        );
    }
    candidate_dirs
        .iter()
        .map(|dir| dir.join(DIST_DIR_NAME))
        .find(|dir| has_entry_file(dir))
        .map(WebUiSource::Dist)
}

fn has_entry_file(dir: &Path) -> bool {
    dir.join("index.html").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with_entry(root: &Path) -> PathBuf {
        let dir = root.join(DIST_DIR_NAME);
        std::fs::create_dir_all(&dir).expect("create dist dir");
        std::fs::write(dir.join("index.html"), b"<!doctype html>").expect("write entry");
        dir
    }

    #[test]
    fn dev_url_wins_over_everything() {
        let tmp = std::env::temp_dir().join("webhost-dev-wins");
        let _ = std::fs::remove_dir_all(&tmp);
        let dist = dir_with_entry(&tmp);
        let source = pick_source(
            Some(" http://localhost:1422/ "),
            dist.join(DIST_DIR_NAME).to_str(),
            &[tmp.clone()],
        );
        assert_eq!(
            source,
            Some(WebUiSource::DevUrl("http://localhost:1422/".to_string()))
        );
    }

    #[test]
    fn dist_override_requires_entry_file() {
        let tmp = std::env::temp_dir().join("webhost-override-check");
        let _ = std::fs::remove_dir_all(&tmp);
        let dist = dir_with_entry(&tmp);
        // A missing index.html demotes the override to the candidates.
        assert_eq!(
            pick_source(
                None,
                Some(tmp.to_str().unwrap()),
                &[dist.parent().unwrap().to_path_buf()]
            ),
            Some(WebUiSource::Dist(dist))
        );
        assert_eq!(pick_source(None, Some(tmp.to_str().unwrap()), &[]), None);
    }

    #[test]
    fn first_candidate_with_entry_wins() {
        let tmp = std::env::temp_dir().join("webhost-candidates");
        let _ = std::fs::remove_dir_all(&tmp);
        let first = dir_with_entry(&tmp.join("one"));
        let _second = dir_with_entry(&tmp.join("two"));
        let source = pick_source(None, None, &[tmp.join("one"), tmp.join("two")]);
        assert_eq!(source, Some(WebUiSource::Dist(first)));
    }

    #[test]
    fn empty_candidates_resolve_to_none() {
        assert_eq!(pick_source(None, None, &[]), None);
        assert_eq!(pick_source(Some("  "), Some(""), &[]), None);
    }

    #[test]
    fn candidate_dirs_order_exe_then_fhs_then_lib_then_cwd() {
        let exe = PathBuf::from("/opt/app/bin");
        let cwd = PathBuf::from("/work");
        assert_eq!(
            candidate_dirs(Some(&exe), Some(&cwd)),
            vec![
                PathBuf::from("/opt/app/bin"),
                PathBuf::from("/opt/app/bin/../share/openbitfun"),
                PathBuf::from("/opt/app/bin/../../share/openbitfun"),
                PathBuf::from("/work"),
            ]
        );
    }

    #[test]
    fn deb_layout_resolves_usr_share_before_cwd() {
        // Simulate the Debian layout: usr/bin/openbitfun-app plus
        // usr/share/openbitfun/dist-gpui-host, with a cwd that has no dist.
        let tmp = std::env::temp_dir().join("webhost-deb-layout");
        let _ = std::fs::remove_dir_all(&tmp);
        let bin = tmp.join("usr/bin");
        let cwd = tmp.join("cwd");
        std::fs::create_dir_all(&bin).expect("create bin");
        std::fs::create_dir_all(&cwd).expect("create cwd");
        let dist = bin.join("../share/openbitfun").join(DIST_DIR_NAME);
        std::fs::create_dir_all(&dist).expect("create dist");
        std::fs::write(dist.join("index.html"), b"<!doctype html>").expect("write entry");

        let candidates = candidate_dirs(Some(&bin), Some(&cwd));
        assert_eq!(
            pick_source(None, None, &candidates),
            Some(WebUiSource::Dist(dist))
        );
    }
}
