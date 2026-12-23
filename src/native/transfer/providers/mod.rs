//! The same provider names drive import parsing and export routing.
mod github;

use super::{http::Client, Adapter, Config};
use crate::error::Result;
use clap::ValueEnum;

#[derive(Clone, Copy, Debug, ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Github,
}

impl Provider {
    pub(super) fn target(to: Option<&str>) -> Option<Self> {
        Self::from_str(to?, false).ok()
    }

    pub(super) fn adapter(self, config: Config, client: Client) -> Result<Box<dyn Adapter>> {
        match self {
            Self::Github => Ok(Box::new(github::Github::new(config, client)?)),
        }
    }
}
