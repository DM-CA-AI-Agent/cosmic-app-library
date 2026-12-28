// SPDX-License-Identifier: GPL-3.0-only

//! How an app's source is shown, to tell apart apps that share a name.

use std::borrow::Cow;

use cosmic_services::applications::Source;
use gpui::{AssetSource, SharedString};
use rust_embed::RustEmbed;

use crate::fl;

/// The badge icons, compiled in.
#[derive(RustEmbed)]
#[folder = "data/icons/"]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(Assets::get(path).map(|file| file.data))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Assets::iter()
            .filter(|name| name.starts_with(path))
            .map(|name| name.to_string().into())
            .collect())
    }
}

/// The source's name, and the path of its badge among the [`Assets`].
pub fn describe(source: Source) -> (String, &'static str) {
    match source {
        Source::Local => (fl!("local"), "app-source-local-symbolic.svg"),
        Source::System => (fl!("system"), "app-source-system-symbolic.svg"),
        Source::Flatpak => (fl!("flatpak"), "app-source-flatpak.svg"),
        Source::Snap => (fl!("snap"), "app-source-snap.svg"),
        Source::Nix => (fl!("nix"), "app-source-nix.svg"),
    }
}
