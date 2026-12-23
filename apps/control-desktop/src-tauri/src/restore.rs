//! What Control remembers between starts: connected trips with their driver
//! links. Sharing is never switched on by itself, and the Gateway secret is not
//! stored.

use super::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StoredSession {
    token: String,
    folder_path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredControl {
    #[serde(default)]
    sessions: Vec<StoredSession>,
}

fn read(path: &Path) -> StoredControl {
    let Ok(text) = fs::read_to_string(path) else {
        return StoredControl::default();
    };
    serde_json::from_str(&text).unwrap_or_else(|_| {
        // A damaged file is set aside, never overwritten.
        let _ = fs::rename(path, path.with_extension("damaged"));
        StoredControl::default()
    })
}

fn write(path: &Path, stored: &StoredControl) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(stored)?)?;
    fs::rename(&temporary, path)
}

impl DesktopControlService {
    pub(crate) fn with_memory(path: PathBuf) -> Self {
        Self {
            memory: Some(path),
            ..Self::default()
        }
    }

    fn change_memory(&self, change: impl FnOnce(&mut StoredControl)) -> Result<(), String> {
        let Some(path) = &self.memory else {
            return Ok(());
        };
        let _guard = self
            .memory_lock
            .lock()
            .map_err(|_| "Не вдалося запам'ятати рейси Control".to_owned())?;
        let mut stored = read(path);
        change(&mut stored);
        write(path, &stored)
            .map_err(|error| format!("Не вдалося запам'ятати рейси Control: {error}"))
    }

    /// Keeps one entry per trip folder: a new link replaces the older one.
    pub(crate) fn remember_session(&self, token: &str, folder_path: &str) -> Result<(), String> {
        let session = StoredSession {
            token: token.trim().to_owned(),
            folder_path: folder_path.trim().to_owned(),
        };
        // The trip may have been connected again by hand, from the same folder.
        if let Ok(mut unopened) = self.unopened.lock() {
            unopened.retain(|trip| trip.folder != session.folder_path);
        }
        self.change_memory(|stored| {
            stored.sessions.retain(|known| {
                known.folder_path != session.folder_path && known.token != session.token
            });
            stored.sessions.push(session);
        })
    }

    /// A closed trip is not connected again.
    pub(crate) fn forget_session(&self, token: &str) -> Result<(), String> {
        self.change_memory(|stored| stored.sessions.retain(|known| known.token != token.trim()))
    }

    /// Connects the trips of the previous session with the same driver links. A
    /// folder that cannot be opened now stays remembered and is shown with the
    /// reason.
    pub(crate) async fn restore(&self) {
        let Some(path) = &self.memory else {
            return;
        };
        let stored = read(path);
        for session in stored.sessions {
            let _ = self.reopen(session.token, session.folder_path).await;
        }
    }

    async fn reopen(&self, token: String, folder_path: String) -> Result<(), String> {
        // Only active trips are remembered, so a report in such a folder
        // comes from a close that did not finish.
        let _ = discard_unfinished_close(Path::new(&folder_path));
        let opened = self
            .register_trip(RegisterTripInput {
                folder_path: folder_path.clone(),
                token: token.clone(),
            })
            .await;
        let mut unopened = self
            .unopened
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?;
        let shown = unopened.iter().position(|trip| trip.token == token);
        match opened {
            Ok(_) => {
                if let Some(index) = shown {
                    unopened.remove(index);
                }
                Ok(())
            }
            Err(problem) => {
                let trip = UnopenedTrip {
                    reason: unopened_reason(Path::new(&folder_path)),
                    token,
                    folder: folder_path,
                };
                match shown {
                    Some(index) => unopened[index] = trip,
                    None => unopened.push(trip),
                }
                Err(problem)
            }
        }
    }

    pub(crate) async fn retry_unopened(&self, token: &str) -> Result<ControlUiStatus, String> {
        let folder = self
            .unopened
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .iter()
            .find(|trip| trip.token == token)
            .map(|trip| trip.folder.clone())
            .ok_or_else(|| "Сесію не знайдено".to_owned())?;
        self.reopen(token.to_owned(), folder).await?;
        self.status().await
    }

    pub(crate) async fn forget_unopened(&self, token: &str) -> Result<ControlUiStatus, String> {
        self.forget_session(token)?;
        self.unopened
            .lock()
            .map_err(|_| "Список сесій тимчасово недоступний".to_owned())?
            .retain(|trip| trip.token != token);
        self.status().await
    }
}

fn unopened_reason(folder: &Path) -> UnopenedReason {
    if !folder.is_dir() {
        return UnopenedReason::FolderMissing;
    }
    match TripFolder::open_detected(folder) {
        Err(error) => match DamagedDocument::from_error(&error) {
            Some(document) => UnopenedReason::Document(document.original_name.clone()),
            None => UnopenedReason::Unreadable,
        },
        Ok(_) => UnopenedReason::Unreadable,
    }
}
