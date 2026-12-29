// SPDX-License-Identifier: GPL-3.0-only

//! What the app library shows and what its controls do, with no drawing or I/O.

use std::collections::HashSet;
use std::sync::Arc;

use cosmic_services::applications::Application;

use crate::groups::{AppGroup, AppLibraryConfig};

pub const COLUMNS: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
}

/// What is open on top of the grid. At most one thing is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Overlay {
    #[default]
    None,
    /// The context menu of the app at this index of [`Library::shown`].
    Menu(usize),
    NewGroup,
    ConfirmDelete(usize),
}

#[derive(Default)]
pub struct Library {
    apps: Vec<Arc<Application>>,
    pub config: AppLibraryConfig,
    search: String,
    group: Option<usize>,
    shown: Vec<Arc<Application>>,
    /// The app Enter starts.
    pub selected: usize,
    pub overlay: Overlay,
    /// Whether the open group's name is being edited.
    pub renaming: bool,
}

impl Library {
    /// Replaces the installed apps, keeping what the user is looking at.
    pub fn set_apps(&mut self, mut apps: Vec<Application>) {
        apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.id.clone()));
        self.apps = apps
            .into_iter()
            .filter(|app| app.exec.is_some())
            .map(Arc::new)
            .collect();
        // The indexes a menu holds may now point at something else.
        if matches!(self.overlay, Overlay::Menu(_)) {
            self.overlay = Overlay::None;
        }
        self.refresh();
    }

    pub fn shown(&self) -> &[Arc<Application>] {
        &self.shown
    }

    pub fn group(&self) -> Option<usize> {
        self.group
    }

    pub fn current_group(&self) -> &AppGroup {
        self.group
            .and_then(|i| self.config.groups.get(i))
            .unwrap_or_else(|| AppLibraryConfig::home())
    }

    /// The names that two or more installed apps share, which need their source
    /// to be told apart.
    pub fn ambiguous_names(&self) -> HashSet<String> {
        let mut seen = HashSet::new();
        self.apps
            .iter()
            .map(|app| app.name.trim().to_lowercase())
            .filter(|name| !seen.insert(name.clone()))
            .collect()
    }

    fn refresh(&mut self) {
        self.shown = self.config.filtered(self.group, &self.search, &self.apps);
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
    }

    fn rewind(&mut self) {
        self.selected = 0;
        self.overlay = Overlay::None;
        self.refresh();
    }

    /// Back to how it looks when first opened.
    pub fn reset(&mut self) {
        self.search.clear();
        self.group = None;
        self.renaming = false;
        self.rewind();
    }

    pub fn search(&mut self, text: &str) {
        if self.search != text {
            self.search = text.to_string();
            self.rewind();
        }
    }

    pub fn select_group(&mut self, group: Option<usize>) {
        self.search.clear();
        self.group = group.filter(|i| *i < self.config.groups.len());
        self.renaming = false;
        self.rewind();
    }

    /// Moves along the group row, wrapping through the library's home.
    pub fn cycle_group(&mut self, forward: bool) {
        // Home is position 0 and group `i` is position `i + 1`.
        let count = self.config.groups.len() + 1;
        let now = self.group.map_or(0, |i| i + 1);
        let next = (now + if forward { 1 } else { count - 1 }) % count;
        self.select_group(next.checked_sub(1));
    }

    /// Moves the selection around the grid, stopping at its edges.
    pub fn step(&mut self, step: Step) {
        let Some(last) = self.shown.len().checked_sub(1) else {
            return;
        };
        self.selected = match step {
            Step::Left => self.selected.saturating_sub(1),
            Step::Right => (self.selected + 1).min(last),
            Step::Up if self.selected >= COLUMNS => self.selected - COLUMNS,
            Step::Up => self.selected,
            // The last row may be short; its end is below every column.
            Step::Down if self.selected / COLUMNS < last / COLUMNS => {
                (self.selected + COLUMNS).min(last)
            }
            Step::Down => self.selected,
        };
    }

    /// Creates a group, or does nothing if the name is blank.
    pub fn add_group(&mut self, name: &str) -> bool {
        let name = name.trim();
        self.overlay = Overlay::None;
        if name.is_empty() {
            return false;
        }
        self.config.add(name.to_string());
        true
    }

    pub fn rename_group(&mut self, name: &str) -> bool {
        self.renaming = false;
        let name = name.trim();
        match self.group {
            Some(group) if !name.is_empty() => {
                self.config.set_name(group, name.to_string());
                true
            }
            _ => false,
        }
    }

    /// Deletes the group the open confirmation is about.
    pub fn confirm_delete(&mut self) -> bool {
        let Overlay::ConfirmDelete(group) = self.overlay else {
            return false;
        };
        self.config.remove(group);
        self.select_group(None);
        true
    }

    /// Moves the group at `from` to where the group at `to` is.
    pub fn move_group(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.config.groups.len() || to >= self.config.groups.len() {
            return false;
        }
        let open = self.group.map(|open| {
            if open == from {
                to
            } else if from < open && open <= to {
                open - 1
            } else if to <= open && open < from {
                open + 1
            } else {
                open
            }
        });
        self.config.reorder(from, to);
        self.group = open;
        self.refresh();
        true
    }

    /// An app was dropped on a group, or on the home button (`None`): it moves
    /// there out of the open group.
    pub fn drop_app(&mut self, target: Option<usize>, id: &str) -> bool {
        if target == self.group || self.apps.iter().all(|app| app.id != id) {
            return false;
        }
        if self.group.is_some() {
            self.config.remove_entry(self.group, id);
        }
        self.config.add_entry(target, id);
        self.refresh();
        true
    }

    /// Takes the app out of the open group, back to the library's home.
    pub fn remove_from_group(&mut self, id: &str) -> bool {
        if self.group.is_none() {
            return false;
        }
        self.config.remove_entry(self.group, id);
        self.overlay = Overlay::None;
        self.refresh();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, category: &str) -> Application {
        Application {
            id: id.into(),
            name: id.into(),
            exec: Some(id.into()),
            categories: vec![category.into()],
            ..Application::default()
        }
    }

    fn library() -> Library {
        let mut library = Library::default();
        library.set_apps(vec![
            app("writer", "Office"),
            app("top", "System"),
            app("game", "Game"),
        ]);
        library
    }

    fn shown(library: &Library) -> Vec<&str> {
        library.shown().iter().map(|app| app.id.as_str()).collect()
    }

    #[test]
    fn home_leaves_out_grouped_apps_until_searched_for() {
        let mut library = library();
        assert_eq!(shown(&library), ["game"]);
        library.search("WRI");
        assert_eq!(shown(&library), ["writer"]);
    }

    #[test]
    fn entries_that_cannot_run_are_not_listed() {
        let mut library = Library::default();
        library.set_apps(vec![Application {
            exec: None,
            ..app("link", "Game")
        }]);
        assert!(library.shown().is_empty());
    }

    #[test]
    fn cycling_wraps_through_home() {
        let mut library = library();
        library.cycle_group(false);
        assert_eq!(library.group(), Some(2));
        library.cycle_group(true);
        assert_eq!(library.group(), None);
        library.cycle_group(true);
        assert_eq!(library.group(), Some(0));
        assert_eq!(shown(&library), ["writer"]);
    }

    #[test]
    fn the_selection_stays_inside_the_grid() {
        let mut library = Library::default();
        library.set_apps((10..20).map(|i| app(&i.to_string(), "Game")).collect());
        library.step(Step::Up);
        library.step(Step::Left);
        assert_eq!(library.selected, 0);
        library.step(Step::Right);
        library.step(Step::Down);
        assert_eq!(library.selected, 8);
        // There is no third row.
        library.step(Step::Down);
        assert_eq!(library.selected, 8);
        library.selected = 6;
        library.step(Step::Down);
        assert_eq!(library.selected, 9);
    }

    #[test]
    fn dragging_moves_an_app_between_groups_and_home() {
        let mut library = library();
        assert!(library.drop_app(Some(0), "game"));
        assert!(shown(&library).is_empty());
        library.select_group(Some(0));
        assert_eq!(shown(&library), ["game", "writer"]);
        assert!(library.drop_app(None, "game"));
        assert_eq!(shown(&library), ["writer"]);
        assert!(!library.drop_app(Some(1), "not installed"));
        assert!(!library.drop_app(Some(0), "writer"));
    }

    #[test]
    fn reordering_keeps_the_open_group_open() {
        let mut library = library();
        library.select_group(Some(1));
        assert!(library.move_group(0, 2));
        assert_eq!(library.current_group().name, "cosmic-system");
        assert_eq!(library.group(), Some(0));
        assert!(library.move_group(0, 2));
        assert_eq!(library.group(), Some(2));
        assert!(!library.move_group(0, 3));
    }

    #[test]
    fn blank_names_are_refused_and_deleting_goes_home() {
        let mut library = library();
        assert!(!library.add_group("  "));
        assert!(library.add_group(" Games "));
        library.select_group(Some(3));
        assert_eq!(library.current_group().name, "Games");
        assert!(!library.rename_group(""));
        assert!(!library.confirm_delete());
        library.overlay = Overlay::ConfirmDelete(3);
        assert!(library.confirm_delete());
        assert_eq!(library.group(), None);
        assert_eq!(library.config.groups.len(), 3);
    }
}
