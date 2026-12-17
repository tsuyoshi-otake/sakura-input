//! Geometry and painting for Sakura Pad credentials. Native EDIT controls
//! retain password masking, selection, clipboard and accessibility behavior.
//! The painter only receives geometry, focus and public button captions.
use crate::pad_icon::{self, PadIcon};
use crate::theme::{fill_color, rounded_box, scaled, text, Palette};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, SetBkMode, DT_CENTER, DT_END_ELLIPSIS, HDC, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, TRANSPARENT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsZoomed, SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOCOPYBITS, SWP_NOZORDER,
};

pub(crate) const WIDTH: i32 = 408;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Unlock,
    UnlockKey,
    Enroll,
    EnrollKey,
    Legacy,
    LegacyKey,
    Recovery,
    Check,
}

impl Form {
    pub(crate) fn height(self) -> i32 {
        match self {
            Self::Unlock | Self::LegacyKey => 204,
            Self::EnrollKey => 166,
            Self::UnlockKey => 156,
            Self::Enroll | Self::Recovery => 294,
            Self::Legacy | Self::Check => 232,
        }
    }

    pub(crate) fn layout(self, client: RECT, dpi: u32) -> Layout {
        let left = client.left + ((client.right - client.left - scaled(WIDTH, dpi)) / 2).max(0);
        let top =
            client.top + ((client.bottom - client.top - scaled(self.height(), dpi)) / 2).max(0);
        let area = |x, y, w, h| rect(left, top, x, y, w, h, dpi);
        let bottom = self.height() - 54;
        let enroll = matches!(self, Self::Enroll | Self::EnrollKey);
        let unlock = matches!(self, Self::Unlock | Self::UnlockKey);
        let legacy = matches!(self, Self::Legacy | Self::LegacyKey);
        let mut plan = Layout {
            badge: area(24, 20, 32, 32),
            title: area(66, 20, if enroll { 136 } else { 318 }, 32),
            method: if enroll {
                area(206, 20, 178, 32)
            } else {
                area(24, 62, 360, 21)
            },
            label: area(24, 66, 360, 20),
            input: area(24, 90, 360, 36),
            confirm_label: area(24, 136, 360, 20),
            confirm: area(24, 160, 360, 36),
            primary: area(244, bottom, 140, 36),
            secondary: area(128, bottom, 106, 36),
            message: area(24, bottom - 38, 360, 36),
        };
        if unlock {
            plan.message = area(24, 60, 360, 36);
            plan.input = area(24, 96, 360, 36);
            plan.method = area(18, bottom, 158, 36);
        } else if legacy {
            plan.method = area(24, 62, 170, 22);
            plan.confirm_label = area(200, 58, 184, 30);
            // The method already identifies the field on legacy memos.
            plan.label = RECT::default();
        } else if self == Self::Recovery {
            plan.input = area(24, 90, 360, 96);
        }
        if matches!(self, Self::UnlockKey | Self::LegacyKey | Self::EnrollKey) {
            plan.input = RECT::default();
        }
        if self != Self::Enroll {
            plan.confirm = RECT::default();
        }
        plan
    }
}

pub(crate) struct Layout {
    pub badge: RECT,
    pub title: RECT,
    pub method: RECT,
    pub label: RECT,
    pub input: RECT,
    pub confirm_label: RECT,
    pub confirm: RECT,
    pub primary: RECT,
    pub secondary: RECT,
    pub message: RECT,
}

fn rect(left: i32, top: i32, x: i32, y: i32, w: i32, h: i32, dpi: u32) -> RECT {
    RECT {
        left: left + scaled(x, dpi),
        top: top + scaled(y, dpi),
        right: left + scaled(x + w, dpi),
        bottom: top + scaled(y + h, dpi),
    }
}

pub(crate) fn edit(frame: RECT, dpi: u32) -> RECT {
    let x = scaled(10, dpi);
    let y = scaled(7, dpi);
    RECT {
        left: frame.left + x,
        top: frame.top + y,
        right: frame.right - x,
        bottom: frame.bottom - y,
    }
}

pub(crate) fn badge(dc: HDC, bounds: RECT, colors: Palette, dpi: u32) {
    rounded_box(dc, bounds, colors.selected, None, 1, scaled(10, dpi));
    pad_icon::draw(
        dc,
        pad_icon::box_in(bounds, dpi),
        PadIcon::Lock,
        colors.action,
    );
}

pub(crate) fn field(dc: HDC, bounds: RECT, focused: bool, colors: Palette, dpi: u32) {
    if bounds.right <= bounds.left {
        return;
    }
    rounded_box(
        dc,
        bounds,
        colors.paper,
        Some(if focused {
            colors.action
        } else {
            colors.border
        }),
        scaled(if focused { 2 } else { 1 }, dpi),
        scaled(7, dpi),
    );
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(crate) enum Button {
    Primary,
    Secondary,
    Method,
    Link,
}

pub(crate) fn button(item: &DRAWITEMSTRUCT, label: &str, kind: Button, colors: Palette, dpi: u32) {
    let dc = item.hDC;
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let (fill, ink) = if disabled {
        (colors.selected, colors.annotation)
    } else {
        match kind {
            Button::Primary => (
                if pressed { colors.rail } else { colors.action },
                colors.surface,
            ),
            Button::Method if !pressed => (colors.selected, colors.selected_ink),
            Button::Method => (colors.surface, colors.ink),
            _ if pressed => (colors.selected, colors.selected_ink),
            Button::Secondary => (colors.surface, colors.ink),
            Button::Link => (colors.surface, colors.action),
        }
    };
    let frame = if focused {
        Some(colors.ink)
    } else if kind == Button::Secondary {
        Some(colors.border)
    } else {
        None
    };
    fill_color(dc, &item.rcItem, colors.surface);
    rounded_box(
        dc,
        item.rcItem,
        fill,
        frame,
        scaled(if focused { 2 } else { 1 }, dpi),
        scaled(7, dpi),
    );
    // SAFETY: the parent received this HDC for the current owner-draw callback.
    unsafe {
        let _ = SetBkMode(dc, TRANSPARENT);
    }
    text(dc, label, item.rcItem, ink, DT_CENTER | DT_END_ELLIPSIS);
}

/// Keep the editor's previous dimensions across prompt switches. Position
/// follows the user if the compact window is moved to another monitor.
pub(crate) fn resize(window: HWND, width: i32, height: i32) {
    // SAFETY: the Pad owns this window. Monitor and window rectangles are
    // stack outputs, and no pointer escapes this call.
    unsafe {
        if IsZoomed(window).as_bool() || IsIconic(window).as_bool() {
            return;
        }
        let mut old = RECT::default();
        if GetWindowRect(window, &mut old).is_err() {
            return;
        }
        let mut x = old.left + (old.right - old.left - width) / 2;
        let mut y = old.top + (old.bottom - old.top - height) / 2;
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(
            MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
        {
            let work = monitor.rcWork;
            x = x.clamp(work.left, (work.right - width).max(work.left));
            y = y.clamp(work.top, (work.bottom - height).max(work.top));
        }
        let _ = SetWindowPos(
            window,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_FRAMECHANGED,
        );
    }
}
