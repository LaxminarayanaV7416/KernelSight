use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
pub struct Config {
    pub polling_rate: u64,
}
