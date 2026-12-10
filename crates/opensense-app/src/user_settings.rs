//! This user's settings (how the app looks and behaves), saved shortly after they change (C#'s `SettingsService`).
//! What the laptop does lives in the engine: see [`crate::session::Session::settings`].

use std::time::Duration;

use opensense_contract::settings::{SettingsStore, UserSettings, paths};

pub const SAVE_DELAY: Duration = Duration::from_millis(400);

pub struct UserSettingsService {
    store: SettingsStore<UserSettings>,
    current: UserSettings,
    /// Counts changes, so only the last one's delayed save writes.
    generation: u64,
}

impl UserSettingsService {
    pub fn load() -> Self {
        let store = SettingsStore::new(paths::user());
        let current = store.load();
        Self {
            store,
            current,
            generation: 0,
        }
    }

    pub fn current(&self) -> &UserSettings {
        &self.current
    }

    /// Changes the settings; returns the change's number when something changed, for [`Self::save_if_last`] after
    /// [`SAVE_DELAY`].
    pub fn update(&mut self, change: impl FnOnce(&mut UserSettings)) -> Option<u64> {
        let mut updated = self.current.clone();
        change(&mut updated);
        if updated == self.current {
            return None;
        }
        self.current = updated;
        self.generation += 1;
        Some(self.generation)
    }

    /// Saves unless another change came after change `generation` (its own delayed save follows).
    pub fn save_if_last(&self, generation: u64) {
        if generation == self.generation {
            self.flush();
        }
    }

    pub fn flush(&self) {
        if let Err(error) = self.store.save(&self.current) {
            log::error!("Could not save settings to {}: {error}", self.store.path().display());
        }
    }
}

/// C#'s ReleasedSettingsTests, its user.json part: the files released versions wrote (with every member changed from its
/// default) load without losing a value. The settings.json and state.json part is the contract crate's, over the same
/// folders.
#[cfg(test)]
mod released {
    use std::collections::BTreeMap;
    use std::path::Path;

    use opensense_contract::settings::{SettingsStore, UserSettings, disk_json};
    use serde_json::Value;

    /// Every value in `node` by its path (list items by their index).
    fn values(node: &Value, path: &str, found: &mut BTreeMap<String, String>) {
        let at = |name: &str| {
            if path.is_empty() {
                name.to_owned()
            } else {
                format!("{path}.{name}")
            }
        };
        match node {
            Value::Object(members) => members.iter().for_each(|(name, child)| values(child, &at(name), found)),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .for_each(|(i, item)| values(item, &at(&i.to_string()), found)),
            other => {
                found.insert(path.to_owned(), other.to_string());
            }
        }
    }

    fn values_of(text: &str) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        values(
            &serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap(),
            "",
            &mut found,
        );
        found
    }

    #[test]
    fn a_user_file_a_release_wrote_loads_with_every_value() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../opensense-contract/tests/fixtures/settings");
        let dir = std::env::temp_dir().join(format!("OpenSense.Tests.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut checked = 0;
        for release in std::fs::read_dir(&fixtures).unwrap().map(|entry| entry.unwrap().path()) {
            let source = release.join("user.json");
            if !source.is_file() {
                continue;
            }
            let path = dir.join("user.json");
            std::fs::copy(&source, &path).unwrap();
            let now = values_of(&disk_json::to_string(&SettingsStore::<UserSettings>::new(&path).load()).unwrap());

            let name = release.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                !dir.join("user.json.bad").exists(),
                "{name}/user.json was taken for a corrupt one"
            );
            let lost: Vec<String> = values_of(&std::fs::read_to_string(&source).unwrap())
                .into_iter()
                .filter(|(at, value)| now.get(at) != Some(value))
                .map(|(at, value)| {
                    format!(
                        "{at} = {value}, read as {}",
                        now.get(&at).map_or("nothing", |v| v.as_str())
                    )
                })
                .collect();
            assert!(lost.is_empty(), "{name}/user.json lost {lost:#?}");
            checked += 1;
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(checked >= 4, "only {checked} released user.json files found");
    }
}
