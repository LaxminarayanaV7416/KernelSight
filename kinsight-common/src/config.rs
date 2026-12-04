use serde::Deserialize;
use std::path::PathBuf;

/// Selects the output destination.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "writer_type", rename_all = "lowercase")]
pub enum WriterType {
    Tui,
    ConsoleLog,
    WriteToFile { path: PathBuf },
    Parquet { path: PathBuf },
}

#[derive(Debug, Deserialize)]
pub struct Config {
    pub polling_rate: u64,
    pub message_pool: u64,
    pub writer_type: WriterType,
}
