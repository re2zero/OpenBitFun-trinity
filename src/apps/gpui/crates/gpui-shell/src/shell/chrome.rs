// All items resolve through the parent `shell` scope (see shell.rs).

#![allow(unused_imports)]

use super::*;

use crate::dtk_controls::{text_edit, ShellButton};

impl ShellWindow {
    /// The scene top bar (web `SceneTopBar`, the desktop's right 45px chrome
    /// row): the tab strip leads — horizontally scrollable, so a full strip
    /// never covers the trailing actions — then the active session's chrome
    /// (usage, quick actions, the right resource panel toggle), then the
    /// window controls. The empty stretch between tabs and actions drags the
    /// window; double-click zooms, the contract the removed component
    /// `TitleBar` used to honor.
    pub(super) fn render_scene_top_bar(
        &self,
        window: &mut Window,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut tabs = div()
            .id("shell-top-tabs")
            .debug_selector(|| "shell-top-tabs".to_string())
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .overflow_x_scroll();
        for (index, kind) in self.tabs.kinds().iter().enumerate() {
            let active = self.tabs.active_index() == Some(index);
            let (icon, label, tab_id) = match kind {
                TabKind::Session(session_id) => (
                    IconName::Sparkles,
                    self.chat_for(session_id)
                        .map(|chat| chat.name.clone())
                        .unwrap_or_else(|| session_id.clone()),
                    format!("top-tab-session-{index}"),
                ),
                TabKind::Scene(scene) => {
                    let def = crate::tabs::builtin_scenes()
                        .into_iter()
                        .find(|row| row.id == *scene);
                    let (icon, label) = match scene {
                        // Plugin scenes carry icon and title in the
                        // contribution; the builtin table has no row.
                        SceneId::External(reference) => (
                            self.plugin_scene_icon(*reference),
                            self.plugin_scene_label(*reference, text),
                        ),
                        _ => {
                            let mut label = crate::tabs::scene_title(*scene, text)
                                .unwrap_or_default()
                                .to_string();
                            // M5: the the-host scene keeps one tab while its
                            // five sections are nav destinations, so the tab
                            // names the active section (v2: 主理人 · 总览).
                            if *scene == SceneId::TheHost {
                                label =
                                    format!("{} · {}", label, self.the_host.section.label(text));
                            }
                            (def.map(|row| row.icon).unwrap_or(IconName::Square), label)
                        }
                    };
                    (
                        icon,
                        label,
                        format!(
                            "top-tab-scene-{}-{index}",
                            format!("{scene:?}").to_lowercase()
                        ),
                    )
                }
            };
            let close_label = text.tab_close.clone();
            tabs = tabs.child(
                div()
                    .id(tab_id)
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl_2()
                    .pr_1()
                    .h_7()
                    .rounded(cx.theme().radius)
                    .text_sm()
                    .flex_shrink_0()
                    .max_w(px(220.))
                    .when(active, |chip| {
                        chip.bg(cx.theme().secondary)
                            .text_color(cx.theme().secondary_foreground)
                    })
                    .when(!active, |chip| {
                        chip.text_color(cx.theme().muted_foreground)
                            .hover(|style| style.bg(cx.theme().muted))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tabs.activate(index);
                        this.list_sync_reset(cx);
                        cx.notify();
                    }))
                    .child(icon)
                    .child(
                        div()
                            .min_w_0()
                            .line_clamp(1)
                            .child(SharedString::from(label)),
                    )
                    .child(
                        ShellButton::new(SharedString::from(format!("top-tab-close-{index}")))
                            .icon(IconName::X)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .tooltip(close_label)
                            .disabled(!active)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_top_tab(index, cx);
                            })),
                    ),
            );
        }

        // Session chrome rides the top bar only while a session tab is the
        // active one (web SceneChromeHost: the active scene contributes).
        let session_active = matches!(self.tabs.active_kind(), Some(TabKind::Session(_)));
        let panel_icon = if self.resource_panel.is_some() {
            IconName::PanelRightClose
        } else {
            IconName::PanelRightOpen
        };
        let panel_label = if self.resource_panel.is_some() {
            text.panel_close.clone()
        } else {
            text.panel_open.clone()
        };

        // Window controls: the same gating the component TitleBar applies —
        // none on macOS (traffic lights), none under server-side decorations
        // on Linux, and only the buttons the window manager can honor. The
        // cluster renders at the end of the bar; the divider is painted only
        // when the cluster exists, so it is folded into the element itself.

        div()
            .id("shell-scene-top-bar")
            .debug_selector(|| "shell-scene-top-bar".to_string())
            .h(px(TOP_BAR_HEIGHT))
            .flex_none()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .bg(cx.theme().background)
            // The folded-nav floating strip owns the corner; keep the tabs
            // clear of it.
            .when(!self.sidebar_open, |bar| {
                bar.pl(px(NAV_COLLAPSED_STRIP_WIDTH))
            })
            .on_double_click(|_, window, _| window.zoom_window())
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            // The terminal dock toggle lives on the window chrome (any scene
            // can dock the terminal); the footer keeps only the settings gear,
            // like the desktop.
            .child({
                let terminal_variant = if self.terminal_open {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                };
                ShellButton::new("top-bar-terminal")
                    .icon(IconName::SquareTerminal)
                    .small()
                    .with_variant(terminal_variant)
                    .tooltip(text.terminal_title.clone())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.toggle_terminal_panel(window, cx)),
                    )
            })
            .child(self.render_notification_button(&text, cx))
            .when(session_active, |bar| {
                bar.child(self.render_usage_button(cx))
                    .child(self.render_quick_actions_menu(text, cx))
                    .child(
                        ShellButton::new("top-bar-resource-panel")
                            .icon(panel_icon)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .tooltip(panel_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.resource_panel.is_some() {
                                    this.close_resource_panel(cx);
                                } else {
                                    // The page entity is created on first dock;
                                    // docking without it renders an empty body.
                                    this.ensure_resource_page(ResourcePanelKind::Files, window, cx);
                                    this.dock_resource_panel(ResourcePanelKind::Files, cx);
                                }
                            })),
                    )
            })
            .children(self.render_window_controls(window))
    }

    /// The notification center (G-X6, web `NotificationCenter` behind the
    /// title bar's bell): the unread turns the tray badge counts, listed by
    /// session. The shell keeps no general notification history, so the panel
    /// projects exactly the completion facts it has. Opening a row opens that
    /// session (which clears its unread count); the last entry clears them
    /// all. The dot mirrors the tray: red when a turn failed.
    pub(super) fn render_notification_button(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let unread: Vec<(String, String, u32, bool)> = self
            .unread_turns
            .iter()
            .map(|(session_id, (count, failed))| {
                let name = self
                    .chat_for(session_id)
                    .map(|chat| chat.name.clone())
                    .or_else(|| {
                        self.sessions
                            .iter()
                            .find(|row| &row.id == session_id)
                            .map(|row| row.name.clone())
                    })
                    .unwrap_or_else(|| session_id.clone());
                (session_id.clone(), name, *count, *failed)
            })
            .collect();
        let total: u32 = unread.iter().map(|(_, _, count, _)| *count).sum();
        let any_failed = unread.iter().any(|(_, _, _, failed)| *failed);
        let view = cx.entity().downgrade();
        let menu_view = cx.entity().downgrade();
        let button = Button::new("top-bar-notifications")
            .debug_selector(|| "top-bar-notifications".to_string())
            .icon(IconName::Bell)
            .small()
            .with_variant(ButtonVariant::Ghost)
            .tooltip(text.notifications_title.clone())
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _window, cx| {
                let text = i18n::current(cx);
                let mut menu = menu.max_h(px(320.));
                if unread.is_empty() {
                    return menu
                        .item(PopupMenuItem::new(text.notifications_empty.clone()).disabled(true));
                }
                for (session_id, name, count, failed) in &unread {
                    let view = view.clone();
                    let session_id = session_id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(i18n::notifications_row(name, *count, cx))
                            .icon(if *failed {
                                IconName::ShieldAlert
                            } else {
                                IconName::Check
                            })
                            .on_click(move |_, window, cx| {
                                if let Some(shell) = view.upgrade() {
                                    let session_id = session_id.clone();
                                    shell.update(cx, |this, cx| {
                                        this.open_session_row(session_id, None, window, cx);
                                    });
                                }
                            }),
                    );
                }
                let menu_view = menu_view.clone();
                menu.separator().item(
                    PopupMenuItem::new(text.notifications_clear_all.clone()).on_click(
                        move |_, _, cx| {
                            if let Some(shell) = menu_view.upgrade() {
                                shell.update(cx, |this, cx| this.clear_all_unread(cx));
                            }
                        },
                    ),
                )
            });
        div()
            .relative()
            .child(button)
            .when(total > 0, |this| {
                this.child(
                    div()
                        .debug_selector(|| "notification-badge".to_string())
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(if any_failed {
                            cx.theme().danger
                        } else {
                            cx.theme().accent
                        }),
                )
            })
            .into_any_element()
    }

    /// Clears every unread completion (the notification center's "Clear All").
    pub(super) fn clear_all_unread(&mut self, cx: &mut Context<Self>) {
        if self.unread_turns.is_empty() {
            return;
        }
        tracing::info!(
            "Clearing {} unread turn notifications",
            self.unread_turns.len()
        );
        self.unread_turns.clear();
        self.sync_tray_unread();
        cx.notify();
    }

    /// The window control cluster (minimize / zoom / close), shaped after the
    /// component `TitleBar`'s private `WindowControls`: client-side
    /// decorations only, and only the buttons the platform supports. Close
    /// keeps the M22 semantics — quit goes through the event pump so the
    /// terminal PTYs shut down first, otherwise the window minimizes to the
    /// tray.
    pub(super) fn render_window_controls(
        &self,
        window: &mut Window,
    ) -> Option<gpui_kit::AnyElement> {
        if cfg!(target_os = "macos") || cfg!(target_family = "wasm") {
            return None;
        }
        #[cfg(target_os = "linux")]
        if !matches!(
            window.window_decorations(),
            gpui_kit::Decorations::Client { .. }
        ) {
            return None;
        }
        let supported = window.window_controls();
        let maximized = window.is_maximized();
        let quit_tx = self.event_tx.clone();
        Some(
            div()
                .id("window-controls")
                .flex()
                .items_center()
                .flex_shrink_0()
                .when(supported.minimize, |this| {
                    this.child(
                        ShellButton::new("window-minimize")
                            .icon(IconName::Minus)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .on_click(|_, window, _| window.minimize_window()),
                    )
                })
                .when(supported.maximize, |this| {
                    this.child(
                        ShellButton::new("window-zoom")
                            .icon(if maximized {
                                IconName::Copy
                            } else {
                                IconName::Square
                            })
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .on_click(|_, window, _| window.zoom_window()),
                    )
                })
                .child(
                    ShellButton::new("window-close")
                        .icon(IconName::X)
                        .small()
                        .with_variant(ButtonVariant::Ghost)
                        .on_click(move |_, window, _| {
                            if CLOSE_QUITS.load(std::sync::atomic::Ordering::Relaxed) {
                                let _ = quit_tx.send(RuntimeEvent::QuitRequested);
                            } else {
                                window.minimize_window();
                            }
                        }),
                )
                .into_any_element(),
        )
    }

    /// The nav column's top bar (web `NavBar`): the sidebar drawer toggle and
    /// the brand at the left, the rest a native drag area. The window
    /// controls sit on the scene top bar, matching the desktop split.
    pub(super) fn render_nav_top_bar(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings_nav_active =
            self.tabs.active_kind() == Some(&TabKind::Scene(SceneId::Settings));
        div()
            .id("shell-nav-top-bar")
            .debug_selector(|| "shell-nav-top-bar".to_string())
            .h(px(TOP_BAR_HEIGHT))
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .on_double_click(|_, window, _| window.zoom_window())
            .child(
                ShellButton::new("sidebar-toggle")
                    .icon(IconName::PanelLeftClose)
                    .small()
                    .with_variant(ButtonVariant::Ghost)
                    .tooltip(text.sidebar_toggle.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_open = false;
                        cx.notify();
                    })),
            )
            // The desktop NavBar: the panel toggle, the history arrows, then
            // the active scene nav's title. The brand wordmark stands in for
            // the title while the default (MainNav) navigation is showing.
            .when(!settings_nav_active, |this| {
                this.child(div().text_sm().font_medium().child("OpenBitFun"))
            })
            // The desktop NavBar arrows: tab-activation history (scene and
            // session tabs alike, entries keyed by kind so closes survive).
            .child(
                ShellButton::new("nav-back")
                    .icon(IconName::ArrowLeft)
                    .small()
                    .with_variant(ButtonVariant::Ghost)
                    .disabled(!self.tabs.can_go_back())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tabs.go_back();
                        this.list_sync_reset(cx);
                        cx.notify();
                    })),
            )
            .child(
                ShellButton::new("nav-forward")
                    .icon(IconName::ArrowRight)
                    .small()
                    .with_variant(ButtonVariant::Ghost)
                    .disabled(!self.tabs.can_go_forward())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tabs.go_forward();
                        this.list_sync_reset(cx);
                        cx.notify();
                    })),
            )
            .when(settings_nav_active, |this| {
                this.child(
                    div()
                        .id("nav-scene-title")
                        .debug_selector(|| "nav-scene-title".to_string())
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .child(text.settings_title.clone()),
                )
            })
            // Workspace switching at the window chrome (the desktop keeps it
            // in the nav's workspace section and the composer strip pill).
            .child(self.render_workspace_button(text, cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
    }

    /// The docked terminal panel: header (new-tab menu, one chip per tab,
    /// close) above the active pane. Each pane owns focus, keyboard, wheel
    /// scrollback, and reflows to whatever size the panel gives it.
    pub(super) fn render_terminal_panel(
        &self,
        text: &ShellText,
        dock: TerminalDock,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let active_title = self
            .terminals
            .get(self.active_terminal)
            .map(|tab| {
                let fallback = tab.label.clone();
                tab.pane.read(cx).title_label(fallback)
            })
            .unwrap_or_else(|| text.terminal_title.clone().into());

        // New-tab menu: the default shell plus every configured profile, and
        // the settings entry that manages the list (labels resolve here, in
        // the menu builder, like the insights range menu; item clicks carry
        // the window so pane creation goes through the ordinary path).
        let profiles = settings::ShellConfig::current(cx).terminal.profiles.clone();
        let menu_view = cx.entity().downgrade();
        let new_tab_button = Button::new("terminal-new-tab")
            .icon(IconName::Plus)
            .small()
            .with_variant(ButtonVariant::Ghost)
            .tooltip(text.terminal_new_tab.clone())
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _window, cx| {
                let default_label = gpui_foundation::i18n::current(cx)
                    .terminal_new_tab_default
                    .clone();
                let manage_label = gpui_foundation::i18n::current(cx)
                    .terminal_profiles_manage
                    .clone();
                let mut popup = menu.item(PopupMenuItem::new(default_label).on_click({
                    let menu_view = menu_view.clone();
                    move |_, window, cx| {
                        if let Some(shell) = menu_view.upgrade() {
                            shell.update(cx, |this, cx| this.open_terminal_tab(None, window, cx));
                        }
                    }
                }));
                for profile in &profiles {
                    let profile_id = profile.id.clone();
                    let menu_view = menu_view.clone();
                    popup = popup.item(PopupMenuItem::new(profile.name.clone()).on_click(
                        move |_, window, cx| {
                            if let Some(shell) = menu_view.upgrade() {
                                shell.update(cx, |this, cx| {
                                    this.open_terminal_tab(Some(profile_id.clone()), window, cx)
                                });
                            }
                        },
                    ));
                }
                popup = popup.item(PopupMenuItem::new(manage_label).on_click({
                    let menu_view = menu_view.clone();
                    move |_, _window, cx| {
                        if let Some(shell) = menu_view.upgrade() {
                            shell.update(cx, |this, cx| this.open_settings_view(cx));
                        }
                    }
                }));
                popup
            });

        let mut tab_bar = div().flex().items_center().gap_1().min_w_0();
        for (index, tab) in self.terminals.iter().enumerate() {
            let active = index == self.active_terminal;
            let fallback = tab.label.clone();
            let label = tab.pane.read(cx).title_label(fallback);
            let close_view = cx.entity();
            // G-T2: a profile tab that ran a startup command carries the
            // marker (the web's badge); its tooltip is the command.
            let startup_command = tab.startup_command.clone();
            let label_hover = startup_command.clone();
            let select = div()
                .id(SharedString::from(format!("terminal-tab-select-{index}")))
                .cursor_pointer()
                .max_w_32()
                .truncate()
                .text_xs()
                .text_color(if active {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                })
                .on_click({
                    let this = cx.entity();
                    move |_, _, cx| {
                        this.update(cx, |this, cx| this.select_terminal_tab(index, cx));
                    }
                })
                .child(label);
            // The startup command rides the DTK hover tooltip (T5): the tab
            // label itself stays the hover target.
            let select = match label_hover {
                Some(command) => crate::dtk_controls::ShellTooltip::new(
                    SharedString::from(format!("terminal-tab-tooltip-{index}")),
                    command,
                    select,
                )
                .target_height(20.0)
                .into_any_element(),
                None => select.into_any_element(),
            };
            let mut tab_entry = div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded(cx.theme().radius)
                .when(active, |style| style.bg(cx.theme().sidebar_accent))
                .when(startup_command.is_some(), |this| {
                    this.child(
                        gpui_kit::component::Icon::new(IconName::SquareTerminal)
                            .size_3()
                            .text_color(cx.theme().muted_foreground),
                    )
                })
                .child(select);
            // G-T2: reveal the tab's launch directory in the platform file
            // manager (the web's `reveal-directory` action; the pane tracks no
            // live cwd, so this is where the shell started the terminal).
            if let Some(directory) = tab.directory.clone() {
                tab_entry = tab_entry.child(
                    ShellButton::new(SharedString::from(format!("terminal-tab-reveal-{index}")))
                        .debug_selector(move || format!("terminal-tab-reveal-{index}"))
                        .icon(IconName::FolderOpen)
                        .xsmall()
                        .with_variant(ButtonVariant::Ghost)
                        .tooltip(text.terminal_reveal.clone())
                        .on_click(move |_, _, _cx| {
                            crate::settings::open_path_in_file_manager(std::path::Path::new(
                                &directory,
                            ));
                        }),
                );
            }
            tab_bar = tab_bar.child(
                tab_entry.child(
                    div()
                        .id(SharedString::from(format!("terminal-tab-close-{index}")))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            close_view.update(cx, |this, cx| this.close_terminal_tab(index, cx));
                        })
                        .child(
                            Icon::new(IconName::Close)
                                .size_3()
                                .text_color(cx.theme().muted_foreground),
                        ),
                ),
            );
        }

        div()
            .id("shell-terminal-dock")
            .debug_selector(|| "shell-terminal-dock".to_string())
            .v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            // The seam sits on the edge the divider is on: above the bottom
            // dock, left of the right one.
            .when(dock == TerminalDock::Bottom, |this| this.border_t_1())
            .when(dock == TerminalDock::Right, |this| this.border_l_1())
            .border_color(cx.theme().title_bar_border)
            .bg(cx.theme().background)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(new_tab_button)
                    .child(
                        div()
                            .id("terminal-tabbar-scroll")
                            .flex_1()
                            .min_w_0()
                            .overflow_x_scroll()
                            .child(div().flex().items_center().gap_1().child(tab_bar)),
                    )
                    .when(dock == TerminalDock::Bottom, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .max_w_48()
                                .child(active_title),
                        )
                    })
                    .child(
                        ShellButton::new("terminal-close")
                            .icon(IconName::X)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .tooltip(text.terminal_close.clone())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_terminal_panel(window, cx)
                            })),
                    ),
            )
            .child(match self.terminals.get(self.active_terminal) {
                Some(tab) => div()
                    .flex_1()
                    .min_h_0()
                    .child(tab.pane.clone())
                    .into_any_element(),
                None => div().flex_1().min_h_0().into_any_element(),
            })
            .into_any_element()
    }

    /// The chat surface: session header, transcript, busy marker, composer.
    /// One per session tab; the session id comes from the active tab.
    pub(super) fn render_chat_column(
        &self,
        session_id: &str,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let chat_area = self.render_chat_area(session_id, text, cx);
        div()
            .debug_selector(|| "chat-column".to_string())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .v_flex()
            // External file drags land anywhere on the chat surface; the
            // highlight only marks the composer card as the drop target.
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let paths: Vec<PathBuf> = paths.0.to_vec();
                this.attach_image_paths(paths, cx);
            }))
            .child(self.render_chat_header(text, cx))
            // T5: the run header sits between the (child-view) chat header and
            // the transcript; it only mounts for an attributed session.
            .child(self.render_run_head(session_id, text, cx))
            .when_some(self.chat_error.clone(), |this, error| {
                this.child(
                    div()
                        .mx_4()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(chat_area)
            .when_some(self.busy_label(text), |this, label| {
                this.child(
                    div()
                        .w_full()
                        .max_w(px(READING_COLUMN_WIDTH))
                        .mx_auto()
                        .px_4()
                        .pb_1()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        // The streaming marker sweeps a highlight across the
                        // label; the component degrades to plain text under
                        // reduced motion.
                        .child(ShimmerText::new(label)),
                )
            })
            .child(self.render_composer(text, cx))
            .into_any_element()
    }

    /// The session tab's main area (R2c): the chat column, plus the right
    /// resource panel when one is docked — a horizontal split whose divider
    /// drags the panel width. The panel is a workspace-scoped preference, so
    /// it reappears on every session tab; with it hidden the chat column
    /// takes the full width. One `children` call: the group *replaces* its
    /// panel list (upstream 0.7.1), so the toggle between one and two panels
    /// is a full re-set — the same rule the terminal dock follows.
    pub(super) fn render_session_main(
        &self,
        session_id: &str,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let Some(kind) = self.resource_panel else {
            return self.render_chat_column(session_id, text, cx);
        };
        let panel = self.render_resource_panel(kind, text, cx);
        // Maximized (G-F8, web `content-only`): the panel fills the scene body
        // and the chat column steps aside; the head's restore button is the
        // way back.
        if self.resource_panel_maximized {
            return panel;
        }
        let chat = self.render_chat_column(session_id, text, cx);
        let sized = || {
            resizable_panel()
                .size(self.panel_width)
                .size_range(px(MIN_RESOURCE_PANEL_WIDTH)..px(MAX_RESOURCE_PANEL_WIDTH))
                .child(panel)
        };
        let panels = match self.resource_panel_side {
            PanelSide::Right => [resizable_panel().child(chat), sized()],
            PanelSide::Left => [sized(), resizable_panel().child(chat)],
        };
        h_resizable("session-panel-split")
            .with_state(&self.panel_split_state())
            .children(panels)
            .into_any_element()
    }

    /// The docked resource panel: a slim header (title, pop-out, close) over
    /// the page body. The pages render unchanged — the same entities the main
    /// scene tabs mount, moved to the docked mount point.
    pub(super) fn render_resource_panel(
        &self,
        kind: ResourcePanelKind,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let title = match kind {
            ResourcePanelKind::Files => text.files_title.clone(),
            ResourcePanelKind::Git => text.git_title.clone(),
            ResourcePanelKind::Case => text.the_host_run_rail_title.clone(),
        };
        // The two pages are different entity types: each arm wraps its own
        // mount into the same panel-body shape.
        let body = match kind {
            ResourcePanelKind::Files => self.files.clone().map(|page| {
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(page)
                    .into_any_element()
            }),
            ResourcePanelKind::Git => self.git.clone().map(|panel| {
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .child(panel)
                    .into_any_element()
            }),
            // T5: the case rail is a pure projection (no page entity): it
            // re-derives from the active session + ledger snapshot on render.
            ResourcePanelKind::Case => Some(
                div()
                    .id("the-host-run-rail-scroll")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .child(div().p_3().child(self.render_case_rail_body(text, cx)))
                    .into_any_element(),
            ),
        };
        let maximize_label = if self.resource_panel_maximized {
            text.panel_restore.clone()
        } else {
            text.panel_maximize.clone()
        };
        let maximize_icon = if self.resource_panel_maximized {
            IconName::Minimize
        } else {
            IconName::Maximize
        };
        let head = div()
            .debug_selector(|| "resource-panel-head".to_string())
            .h_9()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().px_1().text_sm().font_medium().child(title))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .child(
                        ShellButton::new("resource-panel-maximize")
                            .icon(maximize_icon)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .tooltip(maximize_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_resource_panel_maximized(cx);
                            })),
                    )
                    .child(
                        ShellButton::new("resource-panel-swap")
                            .icon(IconName::Replace)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .tooltip(text.panel_swap.clone())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.swap_resource_panel_side(cx);
                            })),
                    )
                    // The case rail has no full-page form: no pop-out button.
                    .when(kind.scene().is_some(), |actions| {
                        actions.child(
                            ShellButton::new("resource-panel-pop-out")
                                .icon(IconName::ExternalLink)
                                .small()
                                .with_variant(ButtonVariant::Ghost)
                                .tooltip(text.panel_pop_out.clone())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pop_out_resource_panel(cx);
                                })),
                        )
                    })
                    .child(
                        ShellButton::new("resource-panel-close")
                            .icon(IconName::X)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .tooltip(text.panel_close.clone())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_resource_panel(cx);
                            })),
                    ),
            );
        div()
            .debug_selector(|| "resource-panel".to_string())
            .h_full()
            .min_w_0()
            .flex_1()
            .v_flex()
            .overflow_hidden()
            .when(self.resource_panel_side == PanelSide::Left, |this| {
                this.border_r_1()
            })
            .when(self.resource_panel_side == PanelSide::Right, |this| {
                this.border_l_1()
            })
            .border_color(cx.theme().border)
            .child(head)
            .child(match body {
                Some(body) => body,
                None => div().into_any_element(),
            })
            .into_any_element()
    }

    /// The tabless landing face (R2b, the web `WelcomeScene`): the brand line
    /// and slogan stand in for a session, and one input starts one —
    /// submitting creates the session and sends the text as its opening turn
    /// (`create_session_with_first_message`, so the tab opens before the
    /// reply stream starts). The composer card's visual language carries over
    /// so the hand-off to the session composer reads as one surface. The web
    /// typewriter cycles seven phrases; the shell pins the brand line
    /// ("把如果变成真。") — the web reduced-motion form — instead of ticking a
    /// timer through the whole shell every frame.
    pub(super) fn render_welcome_face(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let draft_value = self.draft.read(cx).value().to_string();
        let draft = self.draft.clone();
        let tx = self.event_tx.clone();
        // The welcome card shares the session composer's round send button
        // (web WelcomeScene: one primary circle with an up arrow).
        let send = ShellButton::new("welcome-send")
            .icon(IconName::ArrowUp)
            .with_variant(ButtonVariant::Primary)
            .rounded(ButtonRounded::Size(px(999.)))
            .disabled(draft_value.trim().is_empty())
            .on_click(move |_, window, cx| {
                let body = draft.read(cx).value().to_string();
                if body.trim().is_empty() {
                    return;
                }
                draft.update(cx, |state, cx| state.set_value("", window, cx));
                if let Some(handle) = runtime::runtime_handle() {
                    handle.create_session_with_first_message(body, tx.clone());
                }
            });
        div()
            .debug_selector(|| "welcome-face".to_string())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_6()
            .child(
                div()
                    .debug_selector(|| "welcome-brand".to_string())
                    .v_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(28.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(text.welcome_title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(28.))
                            .text_color(cx.theme().muted_foreground)
                            .child(text.welcome_slogan.clone()),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "welcome-input-card".to_string())
                    .w_full()
                    .max_w(px(READING_COLUMN_WIDTH))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(cx.theme().radius_2xl())
                    .shadow_sm()
                    .p_2()
                    .child(
                        text_edit(&self.draft, cx)
                            .appearance(false)
                            .flex_1()
                            .h(px(COMPOSER_HEIGHT)),
                    )
                    .child(send),
            )
            .into_any_element()
    }

    pub(super) fn render_chat_header(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        match self.active_chat() {
            Some(chat) => {
                // The tab strip names the session and the top bar carries the
                // session chrome (usage, quick actions, right panel), so the
                // in-content header only exists while a hidden child view is
                // shown — the badge names what the pane shows and "back"
                // returns to the parent (M20). The busy label lives above the
                // composer (the shimmer line), not here.
                let Some(child) = chat.child_context.as_ref() else {
                    return div();
                };
                let review_label = child
                    .agent_type
                    .as_deref()
                    .and_then(review_activity_kind)
                    .map(|_| text.sidebar_review_running.clone());
                let label = match (child.kind, child.agent_type.as_deref()) {
                    (ChildKind::Subagent, Some(agent_type)) => {
                        let kind_label =
                            review_label.unwrap_or_else(|| text.subagent_badge.clone());
                        format!("{kind_label} · {agent_type}")
                    }
                    (ChildKind::Subagent, None) => text.subagent_badge.clone(),
                    (ChildKind::Btw, _) => text.btw_badge.clone(),
                };
                let back_label = text.child_back.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .py_1()
                    .border_b_1()
                    .border_color(cx.theme().title_bar_border)
                    .gap_2()
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().selection)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(
                        ShellButton::new("chat-child-back")
                            .label(back_label)
                            .small()
                            .with_variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.return_from_child(cx);
                            })),
                    )
            }
            None => div(),
        }
    }

    /// T5 (M3 运行归因): the attributed session's run header — the case title
    /// with its seven-state badge, the attribution chips (case / trigger /
    /// window / the R1 identity placeholder), and the phase bar derived from
    /// the case's work items. Mounted only when the ledger linked this session
    /// (= run) to a case; an unattributed session keeps the plain chat face.
    ///
    /// Everything here is a ledger or session-clock fact: the trigger comes
    /// from the run's own first turn id (a cron turn maps to its standing
    /// order), the window from the session's turn clocks (falling back to the
    /// ledger's run-link time), the identity from the subject stamps on the
    /// run's events, and the steps from the work-item states. Events that
    /// predate the identity contract render 「未注入」 instead of a guess.
    pub(super) fn render_run_head(
        &self,
        session_id: &str,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let Some(chat) = self.chat_for(session_id) else {
            return div().into_any_element();
        };
        // Hidden child sessions (subagent / /btw) never carry run attribution.
        if chat.child_context.is_some() {
            return div().into_any_element();
        }
        let Some(case) = crate::the_host::case_for_run(&self.the_host.snapshot.cases, session_id)
        else {
            return div().into_any_element();
        };

        // The run's own trigger: the first user prompt's turn id. A cron turn
        // carries `cronjob_{job}_{ms}` and resolves through the managed
        // standing-order registry; everything else is a manual session.
        let first_turn_id = chat.entries.iter().find_map(|entry| match entry {
            ChatEntry::User { turn_id, .. } => turn_id.clone(),
            _ => None,
        });
        let trigger =
            crate::the_host::run_trigger(first_turn_id.as_deref(), &self.the_host.standing_orders);
        let trigger_text = match &trigger {
            crate::the_host::RunTrigger::StandingOrder(order) => {
                format!("{} · {}", order.id, order.schedule_ref)
            }
            crate::the_host::RunTrigger::CronJob(job_id) => {
                gpui_foundation::i18n::the_host_trigger_cron(job_id, cx)
            }
            crate::the_host::RunTrigger::Manual => text.the_host_run_manual_trigger.clone(),
        };

        // Window = earliest turn start through latest turn end; a live turn
        // keeps it open. A turn whose only persisted message carries one
        // timestamp is a point, not a span, so it renders the start alone.
        // Without a transcript clock the ledger's run-link time is the
        // fallback start and the end stays explicitly unrecorded.
        let window = crate::the_host::run_window(&chat.turn_times);
        let window_text = match window.start_ms {
            Some(start) => {
                let start_text = crate::runtime::format_month_day_clock(start);
                if window.is_open() {
                    format!("{start_text} – {}", text.the_host_run_window_running)
                } else {
                    match window.end_ms {
                        Some(end) if end > start => format!(
                            "{start_text} – {}",
                            crate::runtime::format_window_end(start, end)
                        ),
                        _ => start_text,
                    }
                }
            }
            None => match crate::the_host::run_linked_at_ms(
                &case.id,
                session_id,
                &self.the_host.snapshot.recent_events,
            ) {
                Some(linked) => format!(
                    "{} – {}",
                    crate::runtime::format_month_day_clock(linked.max(0) as u64),
                    text.the_host_run_window_unknown
                ),
                None => text.the_host_run_window_unknown.clone(),
            },
        };

        let state_tone = crate::the_host::case_state_tone(case.state).color(cx);
        let state_badge = div()
            .debug_selector(|| "the-host-run-state".to_string())
            .child(crate::the_host::badge(
                crate::the_host::case_state_label(case.state, text).to_string(),
                state_tone,
                cx,
            ));

        let mut title_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .debug_selector(|| "the-host-run-title".to_string())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(case.title.clone()),
            )
            .child(state_badge);

        let open_case_id = case.id.clone();
        title_row = title_row.child(
            ShellButton::new("the-host-run-open-case")
                .debug_selector(|| "the-host-run-open-case".to_string())
                .label(text.the_host_run_open_case.clone())
                .small()
                .with_variant(ButtonVariant::Ghost)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.the_host.section = crate::the_host::TheHostSection::Workbench;
                    this.the_host.selected_case = Some(open_case_id.clone());
                    this.tabs.open(TabKind::Scene(SceneId::TheHost));
                    cx.notify();
                })),
        );

        // The case rail toggle docks the case context card into the session's
        // right resource panel (the shell's established right rail).
        let rail_open = self.resource_panel == Some(ResourcePanelKind::Case);
        title_row = title_row.child(
            ShellButton::new("the-host-run-rail-toggle")
                .debug_selector(|| "the-host-run-rail-toggle".to_string())
                .icon(if rail_open {
                    IconName::PanelRightClose
                } else {
                    IconName::PanelRightOpen
                })
                .small()
                .with_variant(if rail_open {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                })
                .tooltip(text.the_host_run_rail_title.clone())
                .on_click(cx.listener(|this, _, _, cx| this.toggle_case_rail(cx))),
        );

        let chip = |selector: &'static str, label: String, value: String| {
            div()
                .debug_selector(move || selector.to_string())
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded(cx.theme().radius)
                .bg(cx.theme().muted)
                .text_xs()
                .child(div().text_color(cx.theme().muted_foreground).child(label))
                .child(div().text_color(cx.theme().foreground).child(value))
        };
        let chips = div()
            .debug_selector(|| "the-host-run-chips".to_string())
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(chip(
                "the-host-run-chip-case",
                text.the_host_run_case_label.clone(),
                case.id.clone(),
            ))
            .child(chip(
                "the-host-run-chip-trigger",
                text.the_host_run_trigger_label.clone(),
                trigger_text,
            ))
            .child(chip(
                "the-host-run-chip-window",
                text.the_host_run_window_label.clone(),
                window_text,
            ))
            // Identity lane: the subject contract version and the focus hash
            // are stamped on the run's ledger events by the runtime chain. An
            // older run whose events predate the contract says 「未注入」 — it
            // never borrows a version or invents a hash.
            .child(
                match crate::the_host::run_subject_identity(
                    session_id,
                    &self.the_host.snapshot.recent_events,
                ) {
                    Some(identity) => div()
                        .debug_selector(|| "the-host-run-chip-identity".to_string())
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(chip(
                            "the-host-run-identity-subject",
                            text.the_host_run_subject_label.clone(),
                            format!("v{}", identity.version),
                        ))
                        .child(
                            div()
                                .debug_selector(|| "the-host-run-identity-focus".to_string())
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py_0p5()
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().muted)
                                .text_xs()
                                .child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(text.the_host_run_focus_label.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().foreground)
                                        .child(identity.focus_hash.clone()),
                                ),
                        ),
                    None => div()
                        .debug_selector(|| "the-host-run-chip-identity".to_string())
                        .flex_shrink_0()
                        .child(
                            div()
                                .debug_selector(|| "the-host-run-identity-missing".to_string())
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded(cx.theme().radius)
                                .border_1()
                                .border_dashed()
                                .border_color(cx.theme().border)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(text.the_host_run_identity_missing.clone()),
                        ),
                },
            );

        // Phase bar: one step per work item, in ledger order. The marks keep
        // the verification boundary (only the host's stamp is success).
        let steps = crate::the_host::run_steps(case);
        let (verified_count, total_count) = crate::the_host::run_verified_count(case);
        let mut stepper = div()
            .debug_selector(|| "the-host-run-stepper".to_string())
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_3()
            .min_w_0();
        if steps.is_empty() {
            stepper = stepper.child(
                div()
                    .debug_selector(|| "the-host-run-steps-empty".to_string())
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(text.the_host_run_steps_empty.clone()),
            );
        }
        for (index, step) in steps.iter().enumerate() {
            let (dot_tone, label_tone, suffix) = match step.mark {
                crate::the_host::RunStepMark::Done => {
                    (cx.theme().success, cx.theme().muted_foreground, None)
                }
                crate::the_host::RunStepMark::Awaiting => (
                    cx.theme().warning,
                    cx.theme().foreground,
                    Some(text.the_host_verify_needs.clone()),
                ),
                crate::the_host::RunStepMark::Current => (
                    cx.theme().info,
                    cx.theme().foreground,
                    Some(text.the_host_item_in_progress.clone()),
                ),
                crate::the_host::RunStepMark::Failed => (
                    cx.theme().danger,
                    cx.theme().danger,
                    Some(text.the_host_item_failed.clone()),
                ),
                crate::the_host::RunStepMark::Pending => (
                    cx.theme().muted_foreground,
                    cx.theme().muted_foreground,
                    None,
                ),
            };
            let mut item = div()
                .debug_selector(move || format!("the-host-run-step-{index}"))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .text_xs()
                .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(dot_tone))
                .child(div().text_color(label_tone).child(step.title.to_string()));
            if let Some(suffix) = suffix {
                item = item.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("· {suffix}")),
                );
            }
            stepper = stepper.child(item);
        }
        if total_count > 0 {
            let verify_tone = if verified_count == total_count {
                cx.theme().success
            } else if verified_count > 0 {
                cx.theme().warning
            } else {
                cx.theme().muted_foreground
            };
            stepper = stepper.child(div().flex_1()).child(
                div()
                    .debug_selector(|| "the-host-run-verify".to_string())
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(verify_tone)
                    .child(gpui_foundation::i18n::the_host_run_verify_summary(
                        verified_count,
                        total_count,
                        cx,
                    )),
            );
        }

        div()
            .debug_selector(|| "the-host-run-head".to_string())
            .w_full()
            .flex_none()
            .px_4()
            .py_2()
            .v_flex()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(title_row)
            .child(chips)
            .child(stepper)
            .into_any_element()
    }

    /// T5: the case-context card of the session's right resource panel. A
    /// pure ledger projection: state / next action / verification / PR / runs
    /// / trigger. A session the ledger never linked says so instead of
    /// rendering a half-empty case card.
    pub(super) fn render_case_rail_body(&self, text: &ShellText, cx: &App) -> gpui_kit::AnyElement {
        let session_id = self.tabs.active_session_id().map(str::to_string);
        let case = session_id
            .as_deref()
            .and_then(|id| crate::the_host::case_for_run(&self.the_host.snapshot.cases, id));
        let Some(case) = case else {
            return div()
                .debug_selector(|| "the-host-run-rail-empty".to_string())
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_run_rail_empty.clone())
                .into_any_element();
        };

        let trigger = session_id
            .as_deref()
            .and_then(|id| self.chat_for(id))
            .and_then(|chat| {
                chat.entries.iter().find_map(|entry| match entry {
                    ChatEntry::User { turn_id, .. } => turn_id.clone(),
                    _ => None,
                })
            });
        let trigger =
            crate::the_host::run_trigger(trigger.as_deref(), &self.the_host.standing_orders);
        let trigger_text = match &trigger {
            crate::the_host::RunTrigger::StandingOrder(order) => {
                format!("{} · {}", order.id, order.schedule_ref)
            }
            crate::the_host::RunTrigger::CronJob(job_id) => {
                gpui_foundation::i18n::the_host_trigger_cron(job_id, cx)
            }
            crate::the_host::RunTrigger::Manual => text.the_host_run_manual_trigger.clone(),
        };

        let (next_label, next_text) = if case.state.is_terminal() {
            (
                text.the_host_case_outcome.clone(),
                case.outcome
                    .clone()
                    .unwrap_or_else(|| text.the_host_case_outcome_none.clone()),
            )
        } else {
            (
                text.the_host_case_next.clone(),
                case.next_action
                    .clone()
                    .unwrap_or_else(|| text.the_host_case_awaiting_owner.clone()),
            )
        };
        let (verify_label, verify_tone) = crate::the_host::case_verification(case, text);
        let (verified, total) = crate::the_host::run_verified_count(case);
        let verify_tone = verify_tone.color(cx);
        let runs_text = if case.run_ids.is_empty() {
            text.the_host_case_runs_none.clone()
        } else {
            case.run_ids.join(" · ")
        };
        let pr =
            crate::the_host::case_pull_request_url(&case.id, &self.the_host.snapshot.recent_events);

        let row = |selector: &'static str, label: String, value: gpui_kit::AnyElement| {
            div()
                .debug_selector(move || selector.to_string())
                .flex()
                .flex_row()
                .items_start()
                .gap_3()
                .min_w_0()
                .child(
                    div()
                        .w(px(56.))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().text_sm().child(value))
        };

        let pr_value = match pr {
            Some(url) => {
                let open = url.to_string();
                let label = url.to_string();
                div()
                    .id("the-host-run-rail-pr-link")
                    .min_w_0()
                    .cursor_pointer()
                    .text_color(cx.theme().info)
                    .truncate()
                    .hover(|style| style.underline())
                    .on_click(move |_, _, cx| {
                        crate::markdown::open_external(&open);
                        cx.stop_propagation();
                    })
                    .child(label)
                    .into_any_element()
            }
            None => div()
                .text_color(cx.theme().muted_foreground)
                .child(text.the_host_case_pr_none.clone())
                .into_any_element(),
        };

        let head = div()
            .debug_selector(|| "the-host-run-rail-case".to_string())
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(case.id.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().foreground)
                    .child(case.title.clone()),
            )
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "the-host-run-rail-state".to_string())
                    .child(crate::the_host::badge(
                        crate::the_host::case_state_label(case.state, text).to_string(),
                        crate::the_host::case_state_tone(case.state).color(cx),
                        cx,
                    )),
            );

        scene_card("the-host-run-rail", cx)
            .child(div().px_4().pt_4().pb_2().child(head))
            .child(
                scene_card_row(false, cx)
                    .child(row(
                        "the-host-run-rail-next",
                        next_label,
                        div()
                            .text_color(cx.theme().foreground)
                            .child(next_text)
                            .into_any_element(),
                    ))
                    // A case with no work items has nothing for the host
                    // verifier to stamp; an 0/0 line would invent a ratio.
                    .children((total > 0).then(|| {
                        div().mt_2().child(row(
                            "the-host-run-rail-verify",
                            text.the_host_case_verify.clone(),
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(crate::the_host::badge(verify_label, verify_tone, cx))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(gpui_foundation::i18n::the_host_run_verify_summary(
                                            verified, total, cx,
                                        )),
                                )
                                .into_any_element(),
                        ))
                    }))
                    .child(div().mt_2().child(row(
                        "the-host-run-rail-pr",
                        text.the_host_case_pr.clone(),
                        pr_value,
                    )))
                    .child(
                        div().mt_2().child(row(
                            "the-host-run-rail-runs",
                            text.the_host_case_runs.clone(),
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(if case.run_ids.is_empty() {
                                    cx.theme().muted_foreground
                                } else {
                                    cx.theme().foreground
                                })
                                .truncate()
                                .child(runs_text)
                                .into_any_element(),
                        )),
                    )
                    .child(
                        div().mt_2().child(row(
                            "the-host-run-rail-trigger",
                            text.the_host_run_trigger_label.clone(),
                            div()
                                .text_color(cx.theme().foreground)
                                .child(trigger_text)
                                .into_any_element(),
                        )),
                    ),
            )
            .into_any_element()
    }

    /// Header quick-actions menu (T2-10, the web SessionFilesBadge actions
    /// section): one entry per enabled `app.ai_experience.quick_actions`
    /// item. Clicking sends the action's prompt as a normal message (web
    /// sends through FlowChatManager.sendMessage with the same gating:
    /// nothing while the session is processing). Hidden when no action is
    /// enabled or no session is open.
    pub(super) fn render_quick_actions_menu(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let enabled: Vec<(String, String, IconName)> = settings::ShellConfig::try_current(cx)
            .map(|config| config.quick_actions)
            .unwrap_or_default()
            .iter()
            .filter(|action| action.enabled)
            .map(|action| {
                let (label, prompt) = resolve_quick_action_text(action, text);
                let icon = match action.id.as_str() {
                    "commit" => IconName::GitCommitHorizontal,
                    "create_pr" => IconName::GitPullRequest,
                    _ => IconName::Zap,
                };
                (label, prompt, icon)
            })
            .collect();
        if enabled.is_empty() {
            return div().into_any_element();
        }
        let busy = chat.busy || chat.submitting;
        let session_id = chat.session_id.clone();
        let tx = self.event_tx.clone();
        Button::new("chat-quick-actions")
            .icon(IconName::Zap)
            .small()
            .with_variant(ButtonVariant::Ghost)
            .tooltip(text.quick_action_title.clone())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _window, _cx| {
                let mut menu = menu;
                for (label, prompt, icon) in &enabled {
                    let prompt = prompt.clone();
                    let session_id = session_id.clone();
                    let tx = tx.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .icon(icon.clone())
                            .disabled(busy)
                            .on_click(move |_, _, _| {
                                if let Some(handle) = runtime::runtime_handle() {
                                    handle.send_message(
                                        session_id.clone(),
                                        prompt.clone(),
                                        Vec::new(),
                                        tx.clone(),
                                    );
                                }
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// The composer boost button (web "+" boost): a round ghost button whose
    /// menu carries the shell-capable subset of the web boost items — a new
    /// session and the global search palette. Image and file context keep
    /// their existing entrances (paste, drag, drop): the shell has no native
    /// file picker to back a menu entry, and a dead entry would be a fake.
    pub(super) fn render_composer_boost_menu(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let tx = self.event_tx.clone();
        let view = cx.entity().downgrade();
        let new_session_label = text.sessions_new.clone();
        let search_label = text.search_trigger.clone();
        Button::new("composer-boost")
            .icon(IconName::Plus)
            .small()
            .with_variant(ButtonVariant::Ghost)
            .rounded(ButtonRounded::Size(px(999.)))
            .tooltip(text.sessions_new.clone())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _window, _cx| {
                menu.item(
                    PopupMenuItem::new(new_session_label.clone())
                        .icon(IconName::Plus)
                        .on_click({
                            let tx = tx.clone();
                            move |_, _, _| {
                                if let Some(handle) = runtime::runtime_handle() {
                                    handle.create_session(tx.clone());
                                }
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new(search_label.clone())
                        .icon(IconName::Search)
                        .on_click({
                            let view = view.clone();
                            move |_, window, cx| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |shell, cx| {
                                        shell.open_search_overlay(window, cx)
                                    });
                                }
                            }
                        }),
                )
            })
            .into_any_element()
    }

    /// Header usage button: asks the runtime for the session usage report;
    /// the dialog opens when [`RuntimeEvent::SessionUsage`] arrives.
    pub(super) fn render_usage_button(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let session_id = chat.session_id.clone();
        let tx = self.event_tx.clone();
        let text = i18n::current(cx);
        ShellButton::new("session-usage")
            .icon(IconName::ChartPie)
            .small()
            .with_variant(ButtonVariant::Ghost)
            .tooltip(text.usage_title.clone())
            .on_click(
                move |_: &gpui_kit::ClickEvent, _window: &mut Window, _cx: &mut App| {
                    if let Some(handle) = runtime::runtime_handle() {
                        handle.session_usage(session_id.clone(), tx.clone());
                    }
                },
            )
            .into_any_element()
    }

    /// Model picker for the open session (R2a: moved from the chat header
    /// into the composer's action row, the web end-actions cluster). The
    /// trigger shows the current model and the menu offers every enabled
    /// configured model. The selection is applied through the runtime
    /// (persisted per session), so the trigger only changes after
    /// [`RuntimeEvent::SessionModelChanged`] confirms it.
    pub(super) fn render_model_picker(
        &self,
        text: &ShellText,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let session_id = chat.session_id.clone();
        let current = chat.model_id.clone();
        let catalog = cx
            .try_global::<runtime::ModelCatalog>()
            .cloned()
            .unwrap_or_default();
        let label = match current.as_deref() {
            Some(id) => catalog
                .models
                .iter()
                .find(|model| model.id == id)
                .map(|model| model.label())
                .unwrap_or_else(|| i18n::model_alias_label(id, cx)),
            None => text.model_default.clone(),
        };
        let options: Vec<(String, String, bool)> = catalog
            .models
            .iter()
            .filter(|model| model.enabled)
            .map(|model| {
                (
                    model.id.clone(),
                    model.label(),
                    current.as_deref() == Some(model.id.as_str()),
                )
            })
            .collect();
        let empty = options.is_empty();
        let tx = self.event_tx.clone();
        Button::new("chat-model-picker")
            .label(label)
            .small()
            .with_variant(ButtonVariant::Ghost)
            .dropdown_caret(true)
            .disabled(empty)
            .tooltip(if empty {
                text.model_picker_empty.clone()
            } else {
                text.model_picker.clone()
            })
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _window, _cx| {
                let mut menu = menu;
                for (id, option_label, checked) in &options {
                    let id = id.clone();
                    let tx = tx.clone();
                    let session_id = session_id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option_label.clone())
                            .checked(*checked)
                            .on_click(move |_, _, _| {
                                if let Some(handle) = runtime::runtime_handle() {
                                    handle.update_session_model(
                                        session_id.clone(),
                                        id.clone(),
                                        tx.clone(),
                                    );
                                }
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}
