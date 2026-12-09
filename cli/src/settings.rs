//! What the command line remembers between runs: which API to talk to and
//! the token of the last `auth login`, per profile.
//!
//! Kept in `~/.config/caimanos/config.json`, readable by its owner only.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::fail::{Done, Fail};

pub const LOCAL_API: &str = "http://127.0.0.1:8765";

#[derive(Default, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

#[derive(Default, Serialize, Deserialize, Debug)]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

pub fn file() -> PathBuf {
    if let Some(given) = std::env::var_os("CAIMANOS_CONFIG") {
        return PathBuf::from(given);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("caimanos").join("config.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read_to_string(file()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Done {
        let path = file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| Fail::other(e.to_string()))?;
        // Written under another name and with its final permissions, then
        // moved into place: the token is never in a file others can read.
        let draft = path.with_extension("json.new");
        {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&draft)?;
            file.write_all(text.as_bytes())?;
        }
        std::fs::rename(&draft, &path)?;
        Ok(())
    }

    /// The profile in use: the one asked for, else the current one, else
    /// `default`.
    pub fn name_of(&self, asked: Option<&str>) -> String {
        asked.map(str::to_string).or_else(|| self.current.clone()).unwrap_or_else(|| "default".into())
    }

    pub fn profile(&self, name: &str) -> Profile {
        self.profiles.get(name).cloned().unwrap_or_default()
    }
}
