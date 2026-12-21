//! Embedded Lucide SVG icons powered by `fastframe-icons`.
//!
//! Uses `fastframe-icons`' shared Lucide set for standard desktop actions and
//! lean Lucide-compatible 24 px white SVGs for Kestrel-specific icons, served
//! through `fastframe_icons::install` so textures never disappear across zoom
//! or size changes.

use egui::{Atom, Color32, Context, Ui};

fastframe_icons::icons! {
    /// Semantic icon set for Kestrel's native desktop shell.
    pub enum Icon {
        prefix: "kestrel-icon-",
        directory: "../assets/icons/",
        NewChat => lucide "square-pen",
        TemporaryChat => lucide "clock",
        Search => lucide "search",
        Projects => "projects",
        Folder => "folder",
        Assistants => "assistants",
        Models => "models",
        Providers => "providers",
        Settings => lucide "settings",
        Download => "download",
        Share => "share",
        MoreHorizontal => lucide "ellipsis",
        SidebarToggle => lucide "panel-left",
        Columns2 => "columns-2",
        Sliders => "sliders",
        SendArrow => "arrow-up",
        ArrowDown => "arrow-down",
        StopSquare => lucide "square",
        ChevronDown => lucide "chevron-down",
        ChevronLeft => lucide "chevron-left",
        ChevronRight => lucide "chevron-right",
        ChevronUpDown => "chevrons-up-down",
        CircleCheck => lucide "circle-check",
        CircleAlert => lucide "circle-alert",
        CircleX => lucide "circle-x",
        Info => lucide "info",
        Plus => lucide "plus",
        Edit => lucide "pencil",
        Trash => lucide "trash-2",
        Close => lucide "x",
        Image => "image",
        Paperclip => "paperclip",
        FileText => "file-text",
        Globe => "globe",
        Lightbulb => "lightbulb",
        MessageSquare => "message-square",
        Code => "code",
        Activity => "activity",
        BookOpen => "book-open",
        Wrench => "wrench",
        LayoutGrid => "layout-grid",
        Terminal => "terminal",
    }
}

/// Registers `egui_extras` SVG loaders and Kestrel's persistent `fastframe-icons`
/// bytes loader on `ctx`. Safe to call once per `egui::Context`.
pub fn install_icons(ctx: &Context) {
    egui_extras::install_image_loaders(ctx);
    fastframe_icons::install::<Icon>(ctx);
}

/// Returns an [`egui::Atom`] rendering `icon` as a tinted crisp SVG at `size` logical points.
#[must_use]
pub fn icon_atom(icon: Icon, size: f32, color: Color32) -> Atom<'static> {
    icon.image(color, size).into()
}

/// Renders `icon` directly as a non-interactive tinted SVG image inside `ui`.
pub fn show_icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) {
    ui.add(icon.image(color, size));
}
