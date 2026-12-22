//! Only editor state crosses this boundary. Never serialize App, grids or connections.
use super::super::*;
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    active: usize,
    workspaces: Vec<Frame>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Frame {
    active: usize,
    sidebar: bool,
    history: bool,
    home: bool,
    tabs: Vec<Tab>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Tab {
    number: u32,
    cursor: usize,
    path: Option<PathBuf>,
    draft: Option<String>,
    dirty: bool,
    baseline: Option<Vec<u8>>,
    #[serde(skip)]
    disk: Option<String>,
}

fn fingerprint(text: &str) -> Vec<u8> {
    digest(&SHA256, text.as_bytes()).as_ref().to_vec()
}

fn sensitive(text: &str) -> bool {
    // Autosave can run while a password or URI is only partly typed.
    let lower = text.to_ascii_lowercase();
    lower.contains("://")
        || lower.contains("password")
        || lower.contains("identified")
        || lower.contains("private key")
        || lower.contains("access_key")
        || lower.contains("secret_key")
        || lower.contains("bearer ")
        || snippets::sensitive(text)
}

impl Snapshot {
    pub(super) fn capture(desktop: &Desktop) -> Self {
        Self {
            active: desktop.active,
            workspaces: desktop
                .workspaces
                .iter()
                .map(|workspace| {
                    let app = &workspace.app;
                    Frame {
                        active: app.active_tab,
                        sidebar: app.sidebar_open,
                        history: app.history_open,
                        home: app.home,
                        tabs: app
                            .tabs
                            .iter()
                            .map(|tab| Tab {
                                number: tab.number,
                                path: tab.file.clone(),
                                cursor: editor::cursor_offset(&tab.editor),
                                draft: (tab.dirty || tab.file.is_none()).then(|| tab.editor.text()),
                                dirty: tab.dirty,
                                baseline: (tab.dirty && tab.file.is_some())
                                    .then(|| fingerprint(&tab.saved_text)),
                                disk: None,
                            })
                            .collect(),
                    }
                })
                .collect(),
        }
    }

    /// Run on the storage worker, before serialization. Preserve the position
    /// of an excluded tab but never persist the sensitive buffer.
    pub(super) fn exclude_secrets(&mut self) -> bool {
        let mut excluded = false;
        for tab in self.workspaces.iter_mut().flat_map(|w| &mut w.tabs) {
            if tab.draft.as_deref().is_some_and(sensitive)
                || tab
                    .path
                    .as_ref()
                    .is_some_and(|p| snippets::sensitive(&p.to_string_lossy()))
            {
                excluded |= tab.dirty;
                tab.dirty = false;
                tab.draft = None;
                tab.baseline = None;
                tab.path = None;
                tab.cursor = 0;
            }
        }
        excluded
    }

    pub(super) fn read_files(&mut self) -> Result<(), String> {
        if self.active >= self.workspaces.len() {
            return Err("Invalid session workspace.".into());
        }
        for frame in &mut self.workspaces {
            if frame.active >= frame.tabs.len() {
                return Err("Invalid session tab.".into());
            }
            for tab in &mut frame.tabs {
                if let Some(path) = &tab.path {
                    // A previous SQL file may have been replaced by a device or pipe.
                    tab.disk = if path.is_file() {
                        std::fs::read_to_string(path).ok()
                    } else {
                        None
                    };
                }
            }
        }
        Ok(())
    }

    pub(super) fn restore(self, desktop: &mut Desktop) -> Task<Action> {
        let mut missing = false;
        let mut detached = false;
        for (index, frame) in self.workspaces.into_iter().enumerate() {
            if index > 0 {
                let _ = desktop.add();
            }
            let app = desktop.active_app();
            app.home = frame.home;
            app.sidebar_open = frame.sidebar;
            app.history_open = frame.history;
            app.active_tab = frame.active;
            app.tabs = frame
                .tabs
                .into_iter()
                .map(|saved| {
                    let mut tab = QueryTab::new(saved.number);
                    if let Some(path) = saved.path {
                        if let Some(text) = saved.disk {
                            tab.load_file(path, &text);
                        } else {
                            missing = true;
                        }
                        if saved.draft.is_some()
                            && (tab.file.is_none() || Some(fingerprint(&tab.saved_text)) != saved.baseline)
                        {
                            // Never let Ctrl+S overwrite another writer's changes.
                            detached = true;
                            tab = QueryTab::new(saved.number);
                            tab.title = format!("Recovered {}", saved.number);
                        }
                    }
                    if let Some(text) = saved.draft {
                        tab.editor = text_editor::Content::with_text(&text);
                        tab.dirty = saved.dirty;
                    }
                    tab.editor.move_to(text_editor::Cursor {
                        position: editor::position_at(&tab.editor, saved.cursor),
                        selection: None,
                    });
                    tab
                })
                .collect();
            app.next_tab_number = app.tabs.iter().map(|t| t.number).max().unwrap_or(0) + 1;
        }
        let task = desktop.activate(self.active);
        if detached {
            desktop.active_app().notice =
                Some("Files changed or were unavailable. Recovered drafts opened separately.".into());
        } else if missing {
            desktop.active_app().notice =
                Some("Some SQL files were unavailable. Their tabs are blank.".into());
        }
        task
    }
}
