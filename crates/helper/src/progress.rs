//! How an update goes, the app's or the microcontroller's, for the page and
//! the car's screen.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Starting,
    Downloading,
    /// From the phone.
    Receiving,
    Checking,
    /// Received and checked: the page can install it.
    Ready,
    /// Ready to install, once the car stands still.
    Waiting,
    Installing,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// The version it brings.
    pub version: String,
    pub step: Step,
    /// Of the download, or of what the phone sends.
    #[serde(default)]
    pub percent: Option<u8>,
    /// Why it failed.
    #[serde(default)]
    pub error: Option<String>,
}

impl Progress {
    pub fn at(version: &str, step: Step) -> Self {
        Self {
            version: version.into(),
            step,
            percent: None,
            error: None,
        }
    }

    pub fn failed(version: &str, error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::at(version, Step::Failed)
        }
    }

    pub fn running(&self) -> bool {
        !matches!(self.step, Step::Ready | Step::Done | Step::Failed)
    }
}
