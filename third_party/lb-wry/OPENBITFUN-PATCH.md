# Linux webkit pin relaxation for the GPUI webview host

Source: crates.io `lb-wry` 0.53.3, published from longbridge's `wry` fork
(github.com/longbridge/gpui-kit, crate `lb-wry`). The published Rust sources,
manifest, README, CHANGELOG, SECURITY/MOBILE notes and the Apache-2.0 / MIT
licenses are retained.

`lb-wry` 0.53.3 pins `webkit2gtk =2.0.1` and `webkit2gtk-sys =2.0.1` on Linux.
The desktop Tauri train in the same workspace (tauri 2.11 → tauri-runtime-wry
→ wry 0.55/0.56) pins `webkit2gtk =2.0.2` with the same exact syntax. Cargo
cannot resolve two exact requirements on one crate, so the r7-webview lane
(gpui-shell webview feature → dtk-gpui webview crate → gpui-webview 0.11 →
lb-wry 0.53.3) could not coexist with the desktop app in one `Cargo.lock`.

Both webkit pins relax to a caret (`^2.0`). The graph then resolves a single
webkit2gtk/webkit2gtk-sys 2.0.2 for wry and lb-wry alike. 2.0.2 is an
additive binding regen over 2.0.1 (new webkit 2.46/2.48 API behind version
gates), so the 0.53.3 sources compile unchanged and the engine behavior
validated by the dtk-gpui T6/T9 runs (WebKitGTK 2.50.4) is preserved.

No product code, engine call sites, feature set or platform handling changes.

Removal condition: upstream `lb-wry` publishes a release with a ranged
webkit2gtk requirement (or `gpui-webview` rebases onto the upstream wry
train, as 0.12.0 does with wry 0.57); the workspace then drops this vendored
copy and the `[patch.crates-io]` entry in favor of the plain crate.
