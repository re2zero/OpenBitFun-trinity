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

# Adopted-window teardown order (r7-webview T17)

`X11Data::drop` destroyed the X window before closing the GTK window. For the
adopted-window path (`is_child == false`, the path the GPUI webview host uses),
`x11_window` is the host application's own window: destroying it underneath the
live GDK wrapper makes GDK treat the follow-up geometry work as a fatal X
error (`BadWindow`) when the host keeps running, and leaks a double destroy
when the host later tears the window down. The drop now closes the GTK window
first and only destroys the X window when this layer created it as a child
window.

No engine rendering, navigation, IPC or feature behavior changes; only the
native teardown order.

Removal condition: upstream lb-wry closes the GTK window before destroying the
X window (or stops adopting the host window), at which point this hunk goes
away with the webkit pin relaxation above.

# Adopted GdkWindow registration (r7-webview T18)

`create_gtk_window` adopted the foreign X11 window through a `realize` signal
handler calling `gtk_widget_set_window`. In GTK 3.24 that setter only assigns
the pointer; the older implementation also (un)registered the window with the
widget. The adopted window therefore never carried the widget's
`gdk-window-user-data`, and destroying the GTK window aborted the host process
in `gtk_widget_unregister_window` (`user_data == widget`) — reproduced when an
embedded browser child webview closed at runtime. The window is now realized
first, adopted, and registered with `gtk_widget_register_window` explicitly, so
the teardown unregisters a registered window.

No engine rendering, navigation, IPC or feature behavior changes; only the
widget/window registration bookkeeping.

Removal condition: upstream lb-wry adopts the foreign window on a GTK version
where `gtk_widget_set_window` still registers it, or moves to a teardown that
does not rely on GTK's registered-window list.

