//! Which of the unit's top-level windows viewers get, and as what.
//!
//! Every program owns invisible helper windows (input method, COM, text
//! services), and menus, dropdowns and tooltips are top-level windows of
//! their own on Windows. Viewers get main windows and dialogs. Menus and
//! dropdowns are drawn into the picture of the window under them by the
//! capture (cut at that window's edge, devlanes-run/devlanes#261), so they
//! are not sent as windows of their own; tooltips appear in neither.

use devlanes_gui_proto::WindowKind;

/// `WS_CHILD`.
const CHILD: u32 = 0x4000_0000;
/// `WS_CAPTION`: a title bar (`WS_BORDER | WS_DLGFRAME`).
pub(crate) const CAPTION: u32 = 0x00c0_0000;
/// `WS_EX_TOOLWINDOW`: floating palettes, tooltips, dropdown lists.
const TOOL_WINDOW: u32 = 0x0000_0080;
/// `WS_EX_APPWINDOW`: on the taskbar even when owned.
const APP_WINDOW: u32 = 0x0004_0000;

/// Window classes of helper windows that every program may own, from the
/// Windows spike: they are invisible, but a program may show one briefly.
const HELPERS: [&str; 9] = [
    "IME",
    "MSCTFIME UI",
    "OleMainThreadWndClass",
    "CicMarshalWndClass",
    "ShellHandwritingWorkerWindowClass",
    "SystemUserAdapterWindowClass",
    "PseudoConsoleWindow",
    "ConsoleWindowClass",
    "tooltips_class32",
];

/// Window classes of menus and dropdown lists.
const MENUS: [&str; 3] = ["#32768", "ComboLBox", "DropDown"];

/// The class of standard dialog boxes.
const DIALOG: &str = "#32770";

/// What the host knows of a window when it decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shape<'a> {
    /// Its window class.
    pub(crate) class: &'a str,
    /// `WS_*` bits.
    pub(crate) style: u32,
    /// `WS_EX_*` bits.
    pub(crate) ex_style: u32,
    /// It has an owner window.
    pub(crate) owned: bool,
    /// It has the visible style and the desktop window manager shows it.
    pub(crate) shown: bool,
    /// Its visible frame's size.
    pub(crate) size: (u32, u32),
}

/// What a window is to viewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Not a window anyone sees: hidden, a helper, a child.
    Ignored,
    /// A menu, dropdown or tooltip: the capture of the window under it shows
    /// menus and dropdowns, so viewers do not get it as a window.
    Secondary(WindowKind),
    /// A window viewers get.
    Window(WindowKind),
}

/// What `shape` is to viewers.
pub(crate) fn classify(shape: &Shape<'_>) -> Verdict {
    if !shape.shown || shape.size.0 == 0 || shape.size.1 == 0 || HELPERS.contains(&shape.class) {
        return Verdict::Ignored;
    }
    // A combo box's list is a top-level window with the child style.
    if MENUS.contains(&shape.class) {
        return Verdict::Secondary(WindowKind::Popup);
    }
    if shape.style & CHILD != 0 {
        return Verdict::Ignored;
    }
    let caption = shape.style & CAPTION == CAPTION;
    if shape.ex_style & TOOL_WINDOW != 0 && !caption {
        // Tooltips and dropdown lists drawn by toolkits are tool windows
        // without a title bar; a palette with one is a window of its own.
        return Verdict::Secondary(WindowKind::Tooltip);
    }
    if !shape.owned || shape.ex_style & APP_WINDOW != 0 {
        return Verdict::Window(WindowKind::Toplevel);
    }
    if caption || shape.class == DIALOG {
        return Verdict::Window(WindowKind::Dialog);
    }
    // An owned window without a title bar: a toolkit's own popup.
    Verdict::Secondary(WindowKind::Popup)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows with the class and styles such programs give them (the
    /// spike's target, menu, dropdown and dialog were read from running
    /// windows), and what viewers must get.
    #[test]
    fn windows_are_sorted_as_viewers_need_them() {
        let shape = |class, style, ex_style, owned| Shape {
            class,
            style,
            ex_style,
            owned,
            shown: true,
            size: (800, 600),
        };
        let cases = [
            // A plain framed main window (`WS_OVERLAPPEDWINDOW | WS_VISIBLE`).
            (
                shape("GuiSpikeTarget", 0x14cf_0000, 0x100, false),
                Verdict::Window(WindowKind::Toplevel),
            ),
            // A winit window without decorations, which the fixture opens.
            (
                shape("Window Class", 0x9604_0000, 0x0, false),
                Verdict::Window(WindowKind::Toplevel),
            ),
            // An owned message box (`#32770`, `WS_POPUP` with a caption).
            (
                shape("#32770", 0x94c8_01c5, 0x10101, true),
                Verdict::Window(WindowKind::Dialog),
            ),
            // A popup menu, unowned.
            (
                shape("#32768", 0x9480_0000, 0x0001_0101, false),
                Verdict::Secondary(WindowKind::Popup),
            ),
            // A combo box's dropdown list: a topmost tool window.
            (
                shape("ComboLBox", 0x5480_8041, 0x88, false),
                Verdict::Secondary(WindowKind::Popup),
            ),
            // A tracking tooltip: owned, topmost, a tool window.
            (
                shape("Chrome_WidgetWin_1", 0x9480_0003, 0x88, true),
                Verdict::Secondary(WindowKind::Tooltip),
            ),
            // A floating palette with a title bar.
            (
                shape("Palette", 0x16c8_0000, 0x80, true),
                Verdict::Window(WindowKind::Dialog),
            ),
            // An owned window that asks for a taskbar button, as Electron's
            // second windows can.
            (
                shape("Chrome_WidgetWin_1", 0x16cf_0000, 0x0004_0100, true),
                Verdict::Window(WindowKind::Toplevel),
            ),
            // An input method window a program showed.
            (shape("IME", 0x8c00_0000, 0x0, false), Verdict::Ignored),
            // A child window that slipped through.
            (shape("Static", 0x5000_0000, 0x0, false), Verdict::Ignored),
        ];
        for (shape, verdict) in cases {
            assert_eq!(classify(&shape), verdict, "{shape:?}");
        }
        let hidden = Shape {
            shown: false,
            ..shape("GuiSpikeTarget", 0x14cf_0000, 0x100, false)
        };
        assert_eq!(classify(&hidden), Verdict::Ignored);
    }
}
