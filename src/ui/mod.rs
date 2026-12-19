//! Interfaz GPUI: arranque de la app, tema, recursos y utilidades compartidas.
//! (Solo macOS; en Windows usa src/ui/windows.rs)
#[cfg(target_os = "macos")]

#[cfg(target_os = "macos")]
mod about;
#[cfg(target_os = "macos")]
mod accounts;
#[cfg(target_os = "macos")]
mod clipboard;
#[cfg(target_os = "macos")]
mod dialogs;
#[cfg(target_os = "macos")]
mod gpu;
#[cfg(target_os = "macos")]
mod history;
#[cfg(target_os = "macos")]
mod main_view;
#[cfg(target_os = "macos")]
mod measured;
#[cfg(target_os = "macos")]
mod meters;
#[cfg(target_os = "macos")]
mod settings;
#[cfg(target_os = "macos")]
mod chat;
#[cfg(target_os = "macos")]
mod live_panel;
#[cfg(target_os = "macos")]
mod twitch;
#[cfg(target_os = "macos")]
mod update;
#[cfg(target_os = "macos")]
mod youtube;
#[cfg(test)]
mod mouse_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod ui_tests;

use crate::config::{Config, Platform};
use crate::i18n::tr;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;

actions!(
    midulive,
    [
        Quit, ShowAbout, OpenSettings, ToggleStream, ToggleRecord, DeleteSelected, NudgeLeft, NudgeRight, NudgeUp, NudgeDown,
        Scene1, Scene2, Scene3, Scene4, Scene5, Scene6, Scene7, Scene8, Scene9, Undo, Redo, CopyItem, PasteItem,
        ToggleChatPanel, ChatZoomIn, ChatZoomOut, CheckForUpdates
    ]
);
