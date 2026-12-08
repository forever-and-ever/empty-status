use std::{collections::HashMap, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use tracing::{error, info};
use xdg::BaseDirectories;

use crate::{
    probe_io::ProbeIo,
    reactor::{Reactor, Slot},
    state::{SlotIdentity, Store},
    units::{Unit, positive_duration},
};

const CONFIG_PREFIX: &str = "empty-status";
const CONFIG_FILE: &str = "config.toml";
const SAMPLE_CONFIG: &str = r#"# Units are declared from rightmost to leftmost.

[global]
padding = 1

[[units]]
type = "Time"
poll_interval = 1.0
format = "%a %b %d %Y - %H:%M"
"#;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RootConfig {
    #[serde(default)]
    global: GlobalConfig,
    #[serde(default)]
    units: Vec<toml::Value>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GlobalConfig {
    padding: u8,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self { padding: 1 }
    }
}

pub fn load() -> Result<Reactor> {
    let path = config_path()?;
    let text = if path.exists() {
        fs::read_to_string(&path)?
    } else {
        fs::write(&path, SAMPLE_CONFIG)?;
        SAMPLE_CONFIG.to_owned()
    };
    let root: RootConfig =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let mut slots = Vec::with_capacity(root.units.len());
    let mut occurrences = HashMap::new();
    for (index, raw) in root.units.into_iter().enumerate() {
        let identity = SlotIdentity::from_config(&raw);
        let occurrence = occurrences.entry(identity).or_insert(0);
        let state_key = identity.key(*occurrence);
        *occurrence += 1;
        match decode_unit(raw) {
            Ok((unit, cadence)) => {
                info!(index, kind = unit.name(), ?cadence, "loaded unit");
                slots.push(Slot::live(index, state_key, unit, cadence));
            }
            Err(fault) => {
                error!(index, error = %fault, "unit configuration rejected");
                slots.push(Slot::broken(index, &clipped(&fault.to_string())));
            }
        }
    }
    Ok(Reactor::new(
        slots,
        root.global.padding,
        ProbeIo::new()?,
        Store::load(),
    ))
}

fn config_path() -> Result<PathBuf> {
    BaseDirectories::with_prefix(CONFIG_PREFIX)
        .place_config_file(CONFIG_FILE)
        .map_err(Into::into)
}

fn decode_unit(raw: toml::Value) -> Result<(Unit, std::time::Duration)> {
    let toml::Value::Table(mut table) = raw else {
        return Err(anyhow!("unit must be a TOML table"));
    };
    let Some(toml::Value::String(kind)) = table.remove("type") else {
        return Err(anyhow!("unit requires a string `type`"));
    };
    let poll_interval = table
        .remove("poll_interval")
        .map(|value| {
            let seconds = match value {
                toml::Value::Float(seconds) => seconds,
                toml::Value::Integer(seconds) => seconds as f64,
                _ => return Err("poll_interval must be a number".to_owned()),
            };
            positive_duration("poll_interval", seconds)
        })
        .transpose()
        .map_err(anyhow::Error::msg)?;
    Unit::decode(&kind, toml::Value::Table(table), poll_interval).map_err(anyhow::Error::msg)
}

fn clipped(message: &str) -> String {
    const LIMIT: usize = 160;
    let mut characters = message.chars();
    let prefix = characters.by_ref().take(LIMIT).collect::<String>();
    if characters.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::{RootConfig, decode_unit};

    #[test]
    fn malformed_unit_does_not_poison_root() -> anyhow::Result<()> {
        let root = toml::from_str::<RootConfig>(
            r#"
                [[units]]
                type = "Time"

                [[units]]
                type = "Disk"

                [[units]]
                type = "Mem"
            "#,
        )?;
        assert!(decode_unit(root.units[0].clone()).is_ok());
        assert!(decode_unit(root.units[1].clone()).is_err());
        assert!(decode_unit(root.units[2].clone()).is_ok());
        Ok(())
    }

    #[test]
    fn example_is_normative() -> anyhow::Result<()> {
        let root = toml::from_str::<RootConfig>(include_str!("../config.example.toml"))?;
        for unit in root.units {
            decode_unit(unit)?;
        }
        Ok(())
    }

    #[test]
    fn absurd_cadence_becomes_a_broken_slot_instead_of_panicking() -> anyhow::Result<()> {
        let unit = toml::from_str::<toml::Value>(
            r#"type = "Time"
               poll_interval = 1e300"#,
        )?;
        assert!(decode_unit(unit).is_err());
        Ok(())
    }
}
