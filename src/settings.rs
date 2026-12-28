// SPDX-License-Identifier: GPL-3.0-only

//! Reading and writing the groups, and the dock's pinned apps.

use cosmic_config::{Config, ConfigGet, ConfigSet, CosmicConfigEntry};

use crate::config::APP_ID;
use crate::groups::AppLibraryConfig;

const DOCK_ID: &str = "com.system76.CosmicAppList";
const PINNED: &str = "favorites";

pub fn load_groups() -> AppLibraryConfig {
    let Ok(config) = Config::new(APP_ID, AppLibraryConfig::VERSION) else {
        return AppLibraryConfig::default();
    };
    AppLibraryConfig::get_entry(&config).unwrap_or_else(|(errors, entry)| {
        for error in errors.into_iter().filter(cosmic_config::Error::is_err) {
            tracing::error!(%error, "could not read the groups");
        }
        entry
    })
}

pub fn save_groups(groups: &AppLibraryConfig) {
    let saved = Config::new(APP_ID, AppLibraryConfig::VERSION)
        .and_then(|config| groups.write_entry(&config));
    if let Err(error) = saved {
        tracing::error!(%error, "could not save the groups");
    }
}

/// The apps pinned to the dock. An error means the list exists but could not be
/// read, so it must not be written over.
pub fn pinned() -> Result<Vec<String>, cosmic_config::Error> {
    match Config::new(DOCK_ID, 1)?.get::<Vec<String>>(PINNED) {
        Err(error) if !error.is_err() => Ok(Vec::new()),
        result => result,
    }
}

/// Pins or unpins `id` and returns the new list.
pub fn set_pinned(id: &str, pin: bool) -> Result<Vec<String>, cosmic_config::Error> {
    let mut apps = pinned()?;
    apps.retain(|app| app != id);
    if pin {
        apps.push(id.to_string());
    }
    Config::new(DOCK_ID, 1)?.set(PINNED, &apps)?;
    Ok(apps)
}
