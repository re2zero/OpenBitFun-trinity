//! DTK control adapters for the shell (r6 T4).
//!
//! The shell's pages were written against the gpui-kit component surface
//! (`Button`/`Switch`/`Checkbox`/`Input`). The DTK migration keeps each call
//! site's `ElementId` and observable behaviour while the painted control comes
//! from `dtk-gpui::widgets`. This module is that seam:
//!
//! - [`ShellButton`] picks the DTK button class from the gpui-kit variant
//!   (`Primary`→DSuggestButton, `Danger`→DWarningButton, `Secondary`→
//!   DPushButton, `Ghost`→DToolButton / DIconButton, `Link`/`Text`→
//!   DCommandLinkButton).
//! - [`ShellSwitch`] and [`ShellCheckbox`] wrap DSwitchButton / DCheckBox.
//! - [`line_edit`] and [`search_edit`] re-export the DTK input facades, whose
//!   kernel is the same gpui-kit `Input` entity (state, events and selectors
//!   stay intact).
//!
//! Selector equivalence (mapping doc D6): DTK widgets do not register with
//! the test observation layer, so every adapter's wrapper element owns the
//! call site's `ElementId` and `debug_selector` and — in test builds —
//! `test_support()`. `window.click("<id>")` therefore keeps hitting the same
//! target id, and the click lands on the DTK control inside the wrapper.
//!
//! Deliberate gaps (documented in `.relay/spec/r6-dtk-migration/dtk-mapping.md`
//! §5): DTK has no per-call size variants (`small()`/`xsmall()` are inert; the
//! global DSizeMode decides), no `outline` branch, no loading state, and no
//! generic dropdown-menu host. Those are C-class gaps; this adapter never
//! falls back silently to gpui-kit styling, it renders the closest DTK class.

// The full builder surface stays compiled while T5-T8 move the remaining call
// sites; until then some methods have no caller yet.
#![allow(dead_code)]

use std::rc::Rc;

use dtk_gpui::icons::DtkIcon;
use dtk_gpui::widgets::{
    CheckBox, CommandLinkButton, HoverToolTip, IconButton, PushButton, SwitchButton, ToolButton,
    ToolTipState,
};
#[cfg(test)]
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::button::{ButtonRounded, ButtonVariant};
use gpui_kit::{
    AnyElement, App, ClickEvent, Element, ElementId, Hitbox, InteractiveElement, IntoElement,
    RenderOnce, SharedString, StyleRefinement, Styled, Window, div, prelude::*, px,
};

/// Re-exported DTK input facades: the kernel is the same gpui-kit `Input`
/// entity the call sites already own, so input state/events/selectors survive.
/// `spin_box`/`text_edit` wrap the same `NumberInput`/`Textarea` subjects the
/// settings cards already hold.
#[allow(unused_imports)]
pub(crate) use dtk_gpui::widgets::{line_edit, search_edit, spin_box, text_edit};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Registers the adapter wrapper with the test observation layer.
///
/// The wrapper already carries the public `ElementId`; `test_support()` makes
/// `window.click("<id>")` and `window.find("<id>")` see it again (DTK widgets
/// do not observe themselves).
fn observed(
    wrapper: impl IntoElement + Element<PrepaintState = Option<Hitbox>> + InteractiveElement,
) -> AnyElement {
    #[cfg(test)]
    {
        wrapper.test_support().into_any_element()
    }
    #[cfg(not(test))]
    {
        wrapper.into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Button
// ---------------------------------------------------------------------------

/// One DTK button, built from the gpui-kit variant surface the shell uses.
///
/// Mirrors `gpui_kit::component::button::Button` for the methods the pages
/// call; styles refine the wrapper (which also carries the public id), so
/// `.flex_shrink_0()`, `.w(..)` and margins keep working unchanged.
#[derive(Clone, gpui_kit::IntoElement)]
pub(crate) struct ShellButton {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<IconName>,
    variant: ButtonVariant,
    disabled: bool,
    loading: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
    style: StyleRefinement,
    debug_selector: Option<Rc<dyn Fn() -> String + 'static>>,
}

impl ShellButton {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            variant: ButtonVariant::Default,
            disabled: false,
            loading: false,
            tooltip: None,
            on_click: None,
            style: StyleRefinement::default(),
            debug_selector: None,
        }
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub(crate) fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    pub(crate) fn debug_selector(mut self, selector: impl Fn() -> String + 'static) -> Self {
        self.debug_selector = Some(Rc::new(selector));
        self
    }

    /// DTK sizes controls from the global `DSizeMode`; per-call sizing has no
    /// DTK counterpart (mapping doc G-2). Kept so call sites read unchanged.
    pub(crate) fn small(self) -> Self {
        self
    }

    /// See [`Self::small`].
    pub(crate) fn xsmall(self) -> Self {
        self
    }

    /// DTK `DPushButton` has no outline branch (mapping doc G-1); the call
    /// site keeps reading unchanged and renders the plain push button.
    pub(crate) fn outline(self) -> Self {
        self
    }

    /// DTK buttons have one fixed corner radius (mapping doc G-1); the pill
    /// send/stop buttons therefore render as DTK rounded rectangles. Kept so
    /// the call site reads unchanged.
    pub(crate) fn rounded(self, _radius: ButtonRounded) -> Self {
        self
    }

    fn dtk_button(&self) -> AnyElement {
        let disabled = self.disabled || self.loading;
        let id = self.id.clone();
        let label = self.label.clone().unwrap_or_default();
        let icon = self.icon.map(dtk_icon);
        match (label.is_empty(), icon) {
            // Text-only: the variant picks the DTK button class.
            (false, None) => match self.variant {
                ButtonVariant::Primary => with_click(
                    PushButton::suggest(id, label).disabled(disabled),
                    &self.on_click,
                ),
                ButtonVariant::Danger | ButtonVariant::Warning => with_click(
                    PushButton::warning(id, label).disabled(disabled),
                    &self.on_click,
                ),
                ButtonVariant::Ghost => with_click(
                    ToolButton::new(id, label).disabled(disabled),
                    &self.on_click,
                ),
                ButtonVariant::Link | ButtonVariant::Text => with_click(
                    CommandLinkButton::new(id, label).disabled(disabled),
                    &self.on_click,
                ),
                // Secondary/Default/Info/Success (and Custom, which has no DTK
                // branch): the plain DTK push button.
                _ => with_click(
                    PushButton::new(id, label).disabled(disabled),
                    &self.on_click,
                ),
            },
            // Icon-only: flat for Ghost, the panel button otherwise.
            (true, Some(icon)) => {
                let flat = self.variant == ButtonVariant::Ghost;
                with_click(
                    IconButton::new(id, icon).flat(flat).disabled(disabled),
                    &self.on_click,
                )
            }
            // Icon + label: only DToolButton carries both.
            (false, Some(icon)) => with_click(
                ToolButton::new(id, label).icon(icon).disabled(disabled),
                &self.on_click,
            ),
            // Neither: an empty DTK push button keeps the element (and its
            // state) in the tree; no shell call site renders this shape.
            (true, None) => with_click(PushButton::new(id, "").disabled(disabled), &self.on_click),
        }
    }
}

impl Styled for ShellButton {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ShellButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = self.id.clone();
        let tooltip = self.tooltip.clone();
        let style = self.style.clone();
        let debug_selector = self.debug_selector.clone();
        let inner = self.dtk_button();
        let inner = match tooltip {
            Some(text) => {
                let state = window.use_keyed_state(
                    ElementId::from((id.clone(), SharedString::from("dtk-tooltip"))),
                    cx,
                    |_, _| ToolTipState::new(),
                );
                HoverToolTip::new(
                    ElementId::from((id.clone(), SharedString::from("dtk-tooltip-host"))),
                    inner,
                    state,
                    text,
                )
                .into_any_element()
            }
            None => inner,
        };
        let mut wrapper = div().id(id).child(inner).refine_style(&style);
        if let Some(selector) = debug_selector {
            wrapper = wrapper.debug_selector(move || selector());
        }
        observed(wrapper)
    }
}

fn with_click(mut button: impl DtkClickable, on_click: &Option<ClickHandler>) -> AnyElement {
    if let Some(cb) = on_click.clone() {
        button = button.set_on_click(cb);
    }
    button.into_any()
}

/// The DTK button types share one click shape; the trait keeps [`with_click`]
/// single-sourced instead of one wrapper per class.
trait DtkClickable: IntoElement {
    fn set_on_click(self, handler: ClickHandler) -> Self;
    fn into_any(self) -> AnyElement;
}

macro_rules! dtk_clickable {
    ($ty:ty) => {
        impl DtkClickable for $ty {
            fn set_on_click(self, handler: ClickHandler) -> Self {
                self.on_click(move |event, window, cx| handler(event, window, cx))
            }
            fn into_any(self) -> AnyElement {
                self.into_any_element()
            }
        }
    };
}

dtk_clickable!(PushButton);
dtk_clickable!(ToolButton);
dtk_clickable!(CommandLinkButton);
dtk_clickable!(IconButton);

// ---------------------------------------------------------------------------
// Switch
// ---------------------------------------------------------------------------

/// One DTK switch (DSwitchButton) with the gpui-kit callback shape.
#[derive(Clone, gpui_kit::IntoElement)]
pub(crate) struct ShellSwitch {
    id: ElementId,
    label: Option<SharedString>,
    checked: bool,
    disabled: bool,
    on_click: Option<Rc<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
    style: StyleRefinement,
}

impl ShellSwitch {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            label: None,
            checked: false,
            disabled: false,
            on_click: None,
            style: StyleRefinement::default(),
        }
    }

    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Accessible name (DSwitchButton has no visible text; the DTK label is
    /// the a11y name). Mirrors the gpui-kit `accessibility_label` builder.
    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Styled for ShellSwitch {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ShellSwitch {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let ShellSwitch {
            id,
            label,
            checked,
            disabled,
            on_click,
            style,
        } = self;
        let mut switch = SwitchButton::new(id.clone())
            .checked(checked)
            .disabled(disabled);
        if let Some(label) = label {
            switch = switch.label(label);
        }
        if let Some(cb) = on_click {
            switch = switch.on_change(move |next, window, cx| cb(next, window, cx));
        }
        let wrapper = div()
            .id(id)
            .child(switch.into_any_element())
            .refine_style(&style);
        observed(wrapper)
    }
}

// ---------------------------------------------------------------------------
// Checkbox
// ---------------------------------------------------------------------------

/// One DTK checkbox (DCheckBox) with the gpui-kit callback shape.
#[derive(Clone, gpui_kit::IntoElement)]
pub(crate) struct ShellCheckbox {
    id: ElementId,
    label: Option<SharedString>,
    checked: bool,
    disabled: bool,
    tooltip: Option<SharedString>,
    on_click: Option<Rc<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
    style: StyleRefinement,
}

impl ShellCheckbox {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            label: None,
            checked: false,
            disabled: false,
            tooltip: None,
            on_click: None,
            style: StyleRefinement::default(),
        }
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Styled for ShellCheckbox {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ShellCheckbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ShellCheckbox {
            id,
            label,
            checked,
            disabled,
            tooltip,
            on_click,
            style,
        } = self;
        let mut checkbox = CheckBox::new(id.clone())
            .checked(checked)
            .disabled(disabled);
        if let Some(label) = label {
            checkbox = checkbox.label(label);
        }
        if let Some(cb) = on_click {
            checkbox = checkbox.on_change(move |next, window, cx| cb(next, window, cx));
        }
        let inner = checkbox.into_any_element();
        let inner = match tooltip {
            Some(text) => {
                let state = window.use_keyed_state(
                    ElementId::from((id.clone(), SharedString::from("dtk-tooltip"))),
                    cx,
                    |_, _| ToolTipState::new(),
                );
                HoverToolTip::new(
                    ElementId::from((id.clone(), SharedString::from("dtk-tooltip-host"))),
                    inner,
                    state,
                    text,
                )
                .into_any_element()
            }
            None => inner,
        };
        let wrapper = div().id(id).child(inner).refine_style(&style);
        observed(wrapper)
    }
}

// ---------------------------------------------------------------------------
// Tooltip
// ---------------------------------------------------------------------------

/// One DTK hover tooltip around an arbitrary shell element (the call sites
/// that used gpui-kit's `div().tooltip(..)` builder instead of a control's
/// own tooltip surface).
///
/// The wrapper owns the target and the delayed DToolTip card; the keyed
/// `ToolTipState` is created per wrapper id so two tooltips never share one
/// timer. `target_height` is the DTK placement input (card top = target
/// height + 9, the Qt `QTipLabel` offset); callers pass the real target
/// height when it is not the DTK control default 36.
#[derive(gpui_kit::IntoElement)]
pub(crate) struct ShellTooltip {
    id: ElementId,
    text: SharedString,
    target: AnyElement,
    target_height: f64,
    style: StyleRefinement,
}

impl ShellTooltip {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        target: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            target: target.into_any_element(),
            target_height: 36.0,
            style: StyleRefinement::default(),
        }
    }

    /// The hovered element's height (DTK positions the card below it).
    pub(crate) fn target_height(mut self, height: f64) -> Self {
        self.target_height = height;
        self
    }
}

impl Styled for ShellTooltip {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ShellTooltip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ShellTooltip {
            id,
            text,
            target,
            target_height,
            style,
        } = self;
        let state = window.use_keyed_state(
            ElementId::from((id.clone(), SharedString::from("dtk-tooltip-state"))),
            cx,
            |_, _| ToolTipState::new(),
        );
        let host_id = ElementId::from((id, SharedString::from("dtk-tooltip-host")));
        let tooltip = HoverToolTip::new(host_id, target, state, text).target_height(target_height);
        // The style wrapper keeps the call site's flex/box refinements on the
        // element the surrounding layout sees (the HoverToolTip host is not
        // styleable).
        div().child(tooltip).refine_style(&style)
    }
}

// ---------------------------------------------------------------------------
// Icons (G-7)
// ---------------------------------------------------------------------------

/// Maps a gpui-kit asset icon to a DTK icon-theme name.
///
/// Unlisted icons fall back to their lower-cased debug name; the DTK lookup
/// chain then renders an empty box instead of failing, so the gap is visible
/// but never crashes a frame. T5 extends the table as the toolbar/dialog
/// families migrate.
fn dtk_icon(icon: IconName) -> DtkIcon {
    let name = match icon {
        IconName::Plus => "list-add",
        IconName::X => "window-close",
        IconName::Trash => "edit-delete",
        IconName::RefreshCw => "view-refresh",
        IconName::ChevronDown => "go-down",
        IconName::ChevronUp => "go-up",
        IconName::ChevronRight => "go-next",
        IconName::ChevronLeft => "go-previous",
        IconName::Search => "search",
        IconName::Folder | IconName::FolderOpen => "folder",
        IconName::Copy => "edit-copy",
        IconName::Check => "object-select",
        IconName::Play => "media-playback-start",
        IconName::Pause => "media-playback-pause",
        IconName::Square => "media-playback-stop",
        IconName::Settings => "preferences-system",
        IconName::Terminal => "terminal",
        IconName::Download => "document-save",
        IconName::Upload => "document-open",
        IconName::File => "text-plain",
        IconName::Image => "image-x-generic",
        other => {
            let fallback = format!("{other:?}");
            return DtkIcon::from_theme(fallback.to_lowercase()).size(px(16.));
        }
    };
    DtkIcon::from_theme(name).size(px(16.))
}
