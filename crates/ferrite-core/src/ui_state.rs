//! Small view settings remembered between runs (`ui.toml` in the config
//! dir): column widths and similar choices made in the UI, not in the
//! config files. Missing or broken values fall back to the defaults.

use serde::{Deserialize, Serialize};

/// Default width of a Miller column (the design's 310 px).
pub const DEFAULT_COLUMN_WIDTH: f32 = 310.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    /// Preferred widths of the parent, current and child columns.
    pub columns: [f32; 3],
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            columns: [DEFAULT_COLUMN_WIDTH; 3],
        }
    }
}

impl UiState {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_fills_in_missing_values() {
        let state = UiState {
            columns: [200.0, 450.5, 300.0],
        };
        assert_eq!(UiState::from_toml(&state.to_toml()).unwrap(), state);
        assert_eq!(UiState::from_toml("").unwrap(), UiState::default());
        assert!(UiState::from_toml("columns = \"wide\"").is_err());
    }
}
