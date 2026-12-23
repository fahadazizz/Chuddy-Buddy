//! What a control is, in words a model understands. Mapped from UI Automation
//! control types in `buddy-win`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    AppBar,
    Button,
    Calendar,
    CheckBox,
    ComboBox,
    Custom,
    DataGrid,
    DataItem,
    Document,
    Edit,
    Group,
    Header,
    HeaderItem,
    Hyperlink,
    Image,
    List,
    ListItem,
    Menu,
    MenuBar,
    MenuItem,
    Pane,
    ProgressBar,
    RadioButton,
    ScrollBar,
    SemanticZoom,
    Separator,
    Slider,
    Spinner,
    SplitButton,
    StatusBar,
    Tab,
    TabItem,
    Table,
    Text,
    Thumb,
    TitleBar,
    ToolBar,
    ToolTip,
    Tree,
    TreeItem,
    Window,
    Unknown,
}

impl Role {
    /// Roles a person can act on even when the app exposes no action pattern.
    pub const fn is_actionable(self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::CheckBox
                | Self::ComboBox
                | Self::DataItem
                | Self::Edit
                | Self::HeaderItem
                | Self::Hyperlink
                | Self::ListItem
                | Self::MenuItem
                | Self::RadioButton
                | Self::Slider
                | Self::Spinner
                | Self::SplitButton
                | Self::TabItem
                | Self::TreeItem
        )
    }

    /// Roles that only hold text a person reads.
    pub const fn is_text(self) -> bool {
        matches!(self, Self::Text | Self::Header | Self::StatusBar)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AppBar => "app_bar",
            Self::Button => "button",
            Self::Calendar => "calendar",
            Self::CheckBox => "checkbox",
            Self::ComboBox => "combobox",
            Self::Custom => "custom",
            Self::DataGrid => "data_grid",
            Self::DataItem => "data_item",
            Self::Document => "document",
            Self::Edit => "edit",
            Self::Group => "group",
            Self::Header => "header",
            Self::HeaderItem => "header_item",
            Self::Hyperlink => "link",
            Self::Image => "image",
            Self::List => "list",
            Self::ListItem => "list_item",
            Self::Menu => "menu",
            Self::MenuBar => "menu_bar",
            Self::MenuItem => "menu_item",
            Self::Pane => "pane",
            Self::ProgressBar => "progress_bar",
            Self::RadioButton => "radio",
            Self::ScrollBar => "scrollbar",
            Self::SemanticZoom => "semantic_zoom",
            Self::Separator => "separator",
            Self::Slider => "slider",
            Self::Spinner => "spinner",
            Self::SplitButton => "split_button",
            Self::StatusBar => "status_bar",
            Self::Tab => "tab_list",
            Self::TabItem => "tab",
            Self::Table => "table",
            Self::Text => "text",
            Self::Thumb => "thumb",
            Self::TitleBar => "title_bar",
            Self::ToolBar => "toolbar",
            Self::ToolTip => "tooltip",
            Self::Tree => "tree",
            Self::TreeItem => "tree_item",
            Self::Window => "window",
            Self::Unknown => "unknown",
        }
    }
}
